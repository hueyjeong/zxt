//! 1Password CLI(`op`) 어댑터다. 잠금 해제는 1Password 데스크톱 앱 연동(앱의 생체·시스템 인증)에 맡기고
//! ZXT는 계정 비밀번호·비밀 키·세션 토큰을 받거나 보관하지 않는다.

use std::{process::Stdio, time::Duration};

use serde::Deserialize;
use tokio::process::Command;
use zeroize::Zeroizing;

use super::{Error, MAX_PASSWORD, peer::TrustedFile, vault::{Item, Secret, capture}};

const OP: &str = if cfg!(windows) { "op.exe" } else { "op" };
const MAX_LIST: usize = 4 << 20;
// 앱 연동의 인증 창에 사용자가 답할 시간을 포함한 한도다. 넘으면 자식을 끝낸다(`kill_on_drop`).
const LIMIT: Duration = Duration::from_secs(120);

pub(crate) struct OnePassword {
    program: TrustedFile,
}

impl OnePassword {
    /// 고정 경로 다음에 `PATH`에서 찾는다. Bitwarden CLI와 같은 소유자·ACL 검사를 거친다.
    pub(crate) fn locate() -> Result<Self, Error> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::first_installed(candidates().into_iter().chain(std::env::split_paths(&path).map(|dir| dir.join(OP))))
    }

    fn first_installed(paths: impl IntoIterator<Item = std::path::PathBuf>) -> Result<Self, Error> {
        let path = paths.into_iter()
            .find(|path| path.is_absolute() && path.symlink_metadata().is_ok())
            .ok_or(Error::VaultUnavailable)?;
        Ok(Self { program: TrustedFile::check(&path, OP)? })
    }

    /// 제목·사용자 이름에 검색어가 들어간 로그인 항목이다. `op`에는 문자열 검색이 없어 목록을 받아 거른다.
    pub(crate) async fn search(&self, query: &str) -> Result<Vec<Item>, Error> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || query.len() > 256 || query.chars().any(char::is_control) {
            return Err(Error::InvalidRequest);
        }
        Ok(self.list().await?.into_iter()
            .filter(|item| item.name.to_lowercase().contains(&query)
                || item.username.as_deref().is_some_and(|name| name.to_lowercase().contains(&query)))
            .collect())
    }

    /// 확인 창에 보일 항목이다. 비밀번호가 함께 오는 `op item get` 대신 목록에서 찾는다.
    pub(crate) async fn item(&self, id: &str) -> Result<Item, Error> {
        if !valid_item(id) { return Err(Error::InvalidRequest); }
        self.list().await?.into_iter().find(|item| item.id == id).ok_or(Error::ItemMissing)
    }

    /// `op read op://<보관함 ID>/<항목 ID>/password`의 표준 출력이다. 이 값은 OS 저장소 쓰기에만 넘긴다.
    pub(crate) async fn password(&self, id: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let (vault, item) = id.split_once('/').filter(|_| valid_item(id)).ok_or(Error::InvalidRequest)?;
        let reference = format!("op://{vault}/{item}/password");
        let password = self.run(&["read", "--no-newline", &reference], MAX_PASSWORD).await?;
        if password.is_empty() || password.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
            return Err(Error::InvalidPassword);
        }
        Ok(password)
    }

    async fn list(&self) -> Result<Vec<Item>, Error> {
        let output = self.run(&["item", "list", "--categories", "Login", "--format", "json"], MAX_LIST).await?;
        let raw: Vec<RawItem> = serde_json::from_slice(&output).map_err(|_| Error::VaultFailed)?;
        Ok(raw.into_iter().filter_map(RawItem::login).collect())
    }

    async fn run(&self, args: &[&str], limit: usize) -> Result<Secret, Error> {
        let mut command = Command::new(self.program.path());
        command
            .current_dir(self.program.path().parent().ok_or(Error::UntrustedExecutable)?)
            // `OP_ACCOUNT`, `OP_SERVICE_ACCOUNT_TOKEN`, `OP_CONNECT_*`, `OP_SESSION_*` 같은 앱 밖 설정은 넘기지 않는다.
            .env_clear()
            .envs(["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "SYSTEMROOT", "WINDIR", "TEMP", "TMP",
                "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"]
                .into_iter().filter_map(|key| std::env::var_os(key).map(|value| (key, value))))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|_| Error::VaultUnavailable)?;
        let stdout = child.stdout.take().ok_or(Error::VaultFailed)?;
        let stderr = child.stderr.take().ok_or(Error::VaultFailed)?;
        let finished = async {
            tokio::try_join!(capture(stdout, limit), capture(stderr, 8192), async {
                child.wait().await.map_err(|_| Error::VaultFailed)
            })
        };
        // 한도를 넘으면 `finished`와 함께 자식이 버려져 끝난다.
        let (stdout, stderr, status) = tokio::time::timeout(LIMIT, finished).await.map_err(|_| Error::VaultLocked)??;
        if status.success() { Ok(stdout) } else { Err(failure(&stderr)) }
    }

    #[cfg(test)]
    pub(crate) fn fixture_at(path: &std::path::Path) -> Self {
        Self { program: TrustedFile::fixture(path) }
    }
}

/// `op`가 실패하며 남긴 표준 오류를 복구 행동이 다른 오류로 나눈다. 문구는 공식 문서에 없어 알려진 문구만 맞춘다.
fn failure(error: &[u8]) -> Error {
    let text = String::from_utf8_lossy(error).to_lowercase();
    if text.contains("no accounts configured") || text.contains("not currently signed in") || text.contains("not signed in") {
        Error::VaultUnauthenticated
    } else if text.contains("isn't an item") || text.contains("not found") {
        Error::ItemMissing
    } else if text.contains("dismissed") || text.contains("authorization") {
        Error::VaultLocked
    } else {
        Error::VaultFailed
    }
}

/// `op item list --format json` 항목에서 읽는 필드다. 목록에는 비밀번호가 없다.
#[derive(Deserialize)]
struct RawItem {
    id: String,
    title: String,
    category: String,
    vault: RawVault,
    /// 로그인 항목에서는 사용자 이름이다.
    additional_information: Option<String>,
}

#[derive(Deserialize)]
struct RawVault {
    id: String,
}

impl RawItem {
    fn login(self) -> Option<Item> {
        let id = format!("{}/{}", self.vault.id, self.id);
        (self.category == "LOGIN" && valid_item(&id)).then(|| Item {
            id,
            name: self.title,
            username: self.additional_information.filter(|name| !name.is_empty()),
        })
    }
}

/// 1Password 항목 ID는 `<보관함 ID>/<항목 ID>`이고 각 ID는 26자 영숫자다.
pub(crate) fn valid_item(id: &str) -> bool {
    let valid = |part: &str| part.len() == 26 && part.bytes().all(|b| b.is_ascii_alphanumeric());
    id.split_once('/').is_some_and(|(vault, item)| valid(vault) && valid(item))
}

#[cfg(windows)]
fn candidates() -> Vec<std::path::PathBuf> {
    ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"].into_iter()
        .filter_map(std::env::var_os)
        .map(|root| std::path::PathBuf::from(root).join("1Password CLI").join(OP))
        .collect()
}

#[cfg(target_os = "linux")]
fn candidates() -> Vec<std::path::PathBuf> {
    ["/usr/bin", "/usr/local/bin"].into_iter().map(|root| std::path::Path::new(root).join(OP)).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::Path;

    pub(crate) const ITEM: &str = "abcdefghijklmnopqrstuvwxy0/0123456789abcdefghijklmnmn";

    /// 가짜 `op`를 임시 폴더에 빌드한다.
    pub(crate) fn fixture() -> (tempfile::TempDir, OnePassword) {
        let dir = tempfile::tempdir().unwrap();
        let op = dir.path().join(OP);
        let source = Path::new(file!()).parent().unwrap().join("tests/op_fixture.rs");
        assert!(std::process::Command::new("rustc").arg(source).arg("-o").arg(&op).status().unwrap().success());
        (dir, OnePassword::fixture_at(&op))
    }

    fn events(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join("events")).unwrap_or_default()
    }

    #[tokio::test]
    async fn item_list_is_parsed_into_login_items_without_passwords() {
        let (dir, op) = fixture();
        let items = op.search(" SERVER ").await.unwrap();
        assert_eq!(items, [Item { id: ITEM.into(), name: "fixture server".into(), username: Some("deploy".into()) }]);
        assert_eq!(op.search("deploy").await.unwrap(), items);
        assert_eq!(op.item(ITEM).await.unwrap(), items[0]);
        assert_eq!(op.item("abcdefghijklmnopqrstuvwxy0/zzzzzzzzzzzzzzzzzzzzzzzzzz").await, Err(Error::ItemMissing));
        let response = serde_json::to_string(&items).unwrap();
        assert!(!response.contains("only-a-fixture-password"), "{response}");
        // 보안 메모와 문서 항목, ID 형식이 다른 항목은 빠진다.
        assert!(op.search("note").await.unwrap().is_empty());
        for query in ["", "  ", "a\nb"] {
            assert_eq!(op.search(query).await, Err(Error::InvalidRequest), "{query:?}");
        }
        assert!(events(&dir).lines().all(|line| line == "item list --categories Login --format json"), "{}", events(&dir));
    }

    #[tokio::test]
    async fn op_read_output_is_returned_only_as_the_password_bytes() {
        let (dir, op) = fixture();
        assert_eq!(op.password(ITEM).await.unwrap().as_slice(), b"only-a-fixture-password");
        let log = events(&dir);
        assert_eq!(log, format!("read --no-newline op://{}/password\n", ITEM));
        assert!(!log.contains("only-a-fixture-password"));
        for id in ["../x", "op://a/b", "abcdefghijklmnopqrstuvwxy0", "abcdefghijklmnopqrstuvwxy0/0123456789abcdefghijklm-"] {
            assert_eq!(op.password(id).await, Err(Error::InvalidRequest), "{id}");
        }
        std::fs::write(dir.path().join("mode"), "signed-out").unwrap();
        assert_eq!(op.password(ITEM).await, Err(Error::VaultUnauthenticated));
        assert_eq!(op.search("server").await, Err(Error::VaultUnauthenticated));
        std::fs::write(dir.path().join("mode"), "multiline").unwrap();
        assert_eq!(op.password(ITEM).await, Err(Error::InvalidPassword));
    }

    #[test]
    fn path_lookup_applies_the_same_owner_check() {
        let temp = tempfile::tempdir().unwrap();
        let copied = temp.path().join(OP);
        assert!(matches!(OnePassword::first_installed([copied.clone()]), Err(Error::VaultUnavailable)));
        std::fs::copy(std::env::current_exe().unwrap(), &copied).unwrap();
        let paths = [std::path::PathBuf::from(OP), copied];
        assert!(matches!(OnePassword::first_installed(paths), Err(Error::UntrustedExecutable)));
    }
}
