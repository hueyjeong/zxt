//! 1Password CLI(`op`) 어댑터다. 잠금 해제는 1Password 데스크톱 앱 연동(앱의 생체·시스템 인증)에 맡기고
//! ZXT는 계정 비밀번호·비밀 키·세션 토큰을 받거나 보관하지 않는다.

use std::{process::Stdio, time::Duration};

use serde::Deserialize;
use tokio::process::Command;
use zeroize::Zeroizing;

use super::{Error, MAX_PASSWORD, peer::TrustedFile, vault::{Failure, Item, Secret, capture}};

const OP: &str = if cfg!(windows) { "op.exe" } else { "op" };
const MAX_LIST: usize = 4 << 20;
// 앱 연동의 인증 창에 사용자가 답할 시간을 포함한 한도다. 넘으면 자식을 끝낸다(`kill_on_drop`).
const LIMIT: Duration = Duration::from_secs(120);

pub(crate) struct OnePassword {
    program: TrustedFile,
}

impl OnePassword {
    /// 고정 경로 다음에 `PATH`에서 찾는다. Bitwarden CLI와 같은 소유자·ACL 검사(관리자만 쓸 수 있는 위치)를 거친다.
    /// 사용자 폴더 설치본(winget 등)은 거부하고, 거부한 경로를 실패에 담는다.
    pub(crate) fn locate() -> Result<Self, Failure> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::first_installed(candidates().into_iter().chain(std::env::split_paths(&path).map(|dir| dir.join(OP))))
    }

    fn first_installed(paths: impl IntoIterator<Item = std::path::PathBuf>) -> Result<Self, Failure> {
        let path = paths.into_iter()
            .find(|path| path.is_absolute() && path.symlink_metadata().is_ok())
            .ok_or(Error::VaultUnavailable)?;
        TrustedFile::check(&path, OP)
            .map(|program| Self { program })
            .map_err(|error| Failure { error, detail: Some(path.display().to_string()) })
    }

    /// 제목·사용자 이름에 검색어가 들어간 로그인 항목이다. `op`에는 문자열 검색이 없어 목록을 받아 거른다.
    pub(crate) async fn search(&self, query: &str) -> Result<Vec<Item>, Failure> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || query.len() > 256 || query.chars().any(char::is_control) {
            return Err(Error::InvalidRequest.into());
        }
        Ok(self.list().await?.into_iter()
            .filter(|item| item.name.to_lowercase().contains(&query)
                || item.username.as_deref().is_some_and(|name| name.to_lowercase().contains(&query)))
            .collect())
    }

    /// 확인 창에 보일 항목이다. 비밀번호가 함께 오는 `op item get` 대신 목록에서 찾는다.
    pub(crate) async fn item(&self, id: &str) -> Result<Item, Failure> {
        if !valid_item(id) { return Err(Error::InvalidRequest.into()); }
        self.list().await?.into_iter().find(|item| item.id == id).ok_or_else(|| Error::ItemMissing.into())
    }

    /// `op read op://<보관함 ID>/<항목 ID>/password`의 표준 출력이다. 이 값은 OS 저장소 쓰기에만 넘긴다.
    pub(crate) async fn password(&self, id: &str) -> Result<Zeroizing<Vec<u8>>, Failure> {
        let (vault, item) = id.split_once('/').filter(|_| valid_item(id)).ok_or(Error::InvalidRequest)?;
        let reference = format!("op://{vault}/{item}/password");
        let password = self.run(&["read", "--no-newline", &reference], MAX_PASSWORD).await?;
        if password.is_empty() || password.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
            return Err(Error::InvalidPassword.into());
        }
        Ok(password)
    }

    /// 로그인 항목 목록이다. 빈 출력과 빈 배열은 결과 없음이다. 항목이 있는데 하나도 읽지 못하면 형식 오류다.
    async fn list(&self) -> Result<Vec<Item>, Failure> {
        let output = self.run(&["item", "list", "--categories", "Login", "--format", "json"], MAX_LIST).await?;
        if output.trim_ascii().is_empty() { return Ok(Vec::new()); }
        let raw: Vec<RawItem> = serde_json::from_slice(&output).map_err(|_| Error::ResponseUnknown)?;
        let count = raw.len();
        let items: Vec<Item> = raw.into_iter().filter_map(RawItem::login).collect();
        if count > 0 && items.is_empty() { return Err(Error::ResponseUnknown.into()); }
        Ok(items)
    }

    async fn run(&self, args: &[&str], limit: usize) -> Result<Secret, Failure> {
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
        let (stdout, stderr, status) = tokio::time::timeout(LIMIT, finished).await
            .map_err(|_| Failure { error: Error::VaultFailed, detail: Some("응답 시간 초과".into()) })??;
        if status.success() { return Ok(stdout); }
        // 표준 오류 본문은 화면에 보내지 않는다. 알 수 없는 실패에는 종료 코드만 붙인다.
        Err(match failure(&stderr) {
            Error::VaultFailed => Failure { error: Error::VaultFailed, detail: status.code().map(|code| format!("종료 코드 {code}")) },
            error => error.into(),
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture_at(path: &std::path::Path) -> Self {
        Self { program: TrustedFile::fixture(path) }
    }
}

/// `op`가 실패하며 남긴 표준 오류를 복구 행동이 다른 오류로 나눈다. 문구는 공식 문서에 없어 알려진 문구만 맞춘다.
fn failure(error: &[u8]) -> Error {
    let text = String::from_utf8_lossy(error).to_lowercase();
    if text.contains("no accounts configured") || text.contains("not currently signed in") || text.contains("account is not signed in") {
        Error::VaultUnauthenticated
    } else if text.contains("isn't an item") || text.contains("isn't a vault") || (text.contains("item") && text.contains("not found")) {
        Error::ItemMissing
    } else if text.contains("authorization prompt dismissed") || text.contains("authorization timeout") {
        Error::VaultLocked
    } else {
        Error::VaultFailed
    }
}

/// `op item list --format json` 항목에서 읽는 필드다. 목록에는 비밀번호가 없다.
/// 한 항목의 필드 결손이 목록 전체를 막지 않도록 모두 기본값을 둔다. 범주는 `--categories Login`이 거른다.
#[derive(Deserialize)]
struct RawItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    vault: RawVault,
    /// 로그인 항목에서는 사용자 이름이다.
    additional_information: Option<String>,
}

#[derive(Default, Deserialize)]
struct RawVault {
    #[serde(default)]
    id: String,
}

impl RawItem {
    fn login(self) -> Option<Item> {
        let id = format!("{}/{}", self.vault.id, self.id);
        valid_item(&id).then(|| Item {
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
        assert_eq!(op.item("abcdefghijklmnopqrstuvwxy0/zzzzzzzzzzzzzzzzzzzzzzzzzz").await, Err(Error::ItemMissing.into()));
        let response = serde_json::to_string(&items).unwrap();
        assert!(!response.contains("only-a-fixture-password"), "{response}");
        // ID 형식이 다르거나 ID가 없는 항목은 빠지고, 나머지 항목은 그대로 읽힌다.
        assert!(op.search("note").await.unwrap().is_empty());
        for query in ["", "  ", "a\nb"] {
            assert_eq!(op.search(query).await, Err(Error::InvalidRequest.into()), "{query:?}");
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
            assert_eq!(op.password(id).await, Err(Error::InvalidRequest.into()), "{id}");
        }
        std::fs::write(dir.path().join("mode"), "signed-out").unwrap();
        assert_eq!(op.password(ITEM).await, Err(Error::VaultUnauthenticated.into()));
        assert_eq!(op.search("server").await, Err(Error::VaultUnauthenticated.into()));
        std::fs::write(dir.path().join("mode"), "multiline").unwrap();
        assert_eq!(op.password(ITEM).await, Err(Error::InvalidPassword.into()));
        // 알 수 없는 실패는 표준 오류 본문 대신 종료 코드만 남긴다.
        std::fs::write(dir.path().join("mode"), "unknown").unwrap();
        assert_eq!(op.password(ITEM).await, Err(Failure { error: Error::VaultFailed, detail: Some("종료 코드 6".into()) }));
    }

    #[tokio::test]
    async fn empty_or_unreadable_lists_are_told_apart() {
        let (dir, op) = fixture();
        for mode in ["empty-output", "empty-array"] {
            std::fs::write(dir.path().join("mode"), mode).unwrap();
            assert_eq!(op.search("server").await, Ok(Vec::new()), "{mode}");
        }
        for mode in ["other-fields", "not-json"] {
            std::fs::write(dir.path().join("mode"), mode).unwrap();
            assert_eq!(op.search("server").await, Err(Error::ResponseUnknown.into()), "{mode}");
        }
    }

    #[test]
    fn known_error_texts_are_matched_narrowly() {
        let cases = [
            ("[ERROR] You are not currently signed in.", Error::VaultUnauthenticated),
            ("[ERROR] No accounts configured for use with 1Password CLI.", Error::VaultUnauthenticated),
            ("[ERROR] \"x\" isn't an item. Specify the item with its UUID, name, or domain.", Error::ItemMissing),
            ("[ERROR] \"v\" isn't a vault in this account.", Error::ItemMissing),
            ("[ERROR] authorization prompt dismissed, please try again", Error::VaultLocked),
            ("[ERROR] account not found", Error::VaultFailed),
            ("[ERROR] field not found", Error::VaultFailed),
            ("[ERROR] LostConnectionToApp", Error::VaultFailed),
        ];
        for (text, expected) in cases {
            assert_eq!(failure(text.as_bytes()), expected, "{text}");
        }
    }

    #[test]
    fn path_lookup_applies_the_same_owner_check() {
        let temp = tempfile::tempdir().unwrap();
        let copied = temp.path().join(OP);
        assert!(matches!(OnePassword::first_installed([copied.clone()]), Err(Failure { error: Error::VaultUnavailable, detail: None })));
        std::fs::copy(std::env::current_exe().unwrap(), &copied).unwrap();
        let paths = [std::path::PathBuf::from(OP), copied.clone()];
        // 사용자 폴더 설치본은 거부하고 거부한 경로를 알린다.
        let Err(failure) = OnePassword::first_installed(paths) else { panic!("사용자 폴더의 op를 받았다") };
        assert_eq!(failure, Failure { error: Error::UntrustedExecutable, detail: Some(copied.display().to_string()) });
    }
}
