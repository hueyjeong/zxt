use std::{io, path::Path, process::Stdio};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use zeroize::Zeroizing;

use super::{Error, MAX_PASSWORD, peer::TrustedFile};

const BW: &str = if cfg!(windows) { "bw.exe" } else { "bw" };
// 마스터 비밀번호는 이 이름의 자식 환경 변수로만 넘긴다(`bw unlock --passwordenv`).
const MASTER_ENV: &str = "ZXT_BW_MASTER";
const MAX_LIST: usize = 4 << 20;

/// 금고 검색 결과의 로그인 항목이다. 비밀번호는 담지 않는다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) username: Option<String>,
}

pub struct Bitwarden {
    program: TrustedFile,
    session: Option<Zeroizing<String>>,
}

impl Bitwarden {
    /// 관리자가 검증하여 설치한 실행기의 절대 경로와 네이티브에서 얻은 선택적 세션이다.
    pub fn new(path: &Path, session: Option<Zeroizing<String>>) -> Result<Self, Error> {
        if !path.is_absolute()
            || path
                .file_name()
                .is_none_or(|name| !name.eq_ignore_ascii_case(BW))
        {
            return Err(Error::UntrustedExecutable);
        }
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::VaultUnavailable),
            Err(_) => return Err(Error::UntrustedExecutable),
            Ok(_) => (),
        }
        Ok(Self {
            program: TrustedFile::check(path, BW)?,
            session,
        })
    }

    /// 관리자·소유자가 보호한 고정 경로에서만 찾는다. 세션 키는 앱 프로세스 환경에서만
    /// 읽고 자식 환경·argv·로그로 내보내지 않는다.
    pub fn discover() -> Result<Self, Error> {
        let session = std::env::var("BW_SESSION").ok().map(Zeroizing::new);
        let mut installed = candidates().into_iter().filter(|path| path.symlink_metadata().is_ok());
        let path = installed.next().ok_or(Error::VaultUnavailable)?;
        Self::new(&path, session)
    }

    /// 승인 창을 열기 전에 금고 상태를 확인한다. 실패하면 직접 입력으로 되돌린다.
    pub(crate) async fn ready(&self) -> Result<(), Error> {
        self.status().await
    }

    pub(crate) fn has_session(&self) -> bool {
        self.session.is_some()
    }

    async fn status(&self) -> Result<(), Error> {
        let (ok, status, _) = self.run(&["status"], 8192, None).await?;
        if !ok {
            return Err(Error::VaultFailed);
        }
        #[derive(Deserialize)]
        struct Status<'a> {
            #[serde(borrow)]
            status: &'a str,
        }
        match serde_json::from_slice::<Status<'_>>(&status)
            .map_err(|_| Error::VaultFailed)?
            .status
        {
            "locked" => Err(Error::VaultLocked),
            "unauthenticated" => Err(Error::VaultUnauthenticated),
            "unlocked" => Ok(()),
            _ => Err(Error::VaultFailed),
        }
    }

    pub(crate) async fn password(&self, item: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.status().await?;
        let (ok, password, error) = self.run(&["get", "password", item], MAX_PASSWORD, None).await?;
        if !ok {
            return Err(failure(&error));
        }
        if password.is_empty() || password.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
            return Err(Error::InvalidPassword);
        }
        Ok(password)
    }

    /// 고정 경로 다음에 `PATH`에서 찾는다. 어느 쪽에서 찾든 같은 소유자·ACL 검사를 거친다. 세션 없이 시작한다.
    pub(crate) fn locate() -> Result<Self, Error> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::first_installed(candidates().into_iter().chain(std::env::split_paths(&path).map(|dir| dir.join(BW))))
    }

    fn first_installed(paths: impl IntoIterator<Item = std::path::PathBuf>) -> Result<Self, Error> {
        let path = paths
            .into_iter()
            .find(|path| path.is_absolute() && path.symlink_metadata().is_ok())
            .ok_or(Error::VaultUnavailable)?;
        Self::new(&path, None)
    }

    /// 마스터 비밀번호로 잠금을 풀고 세션 키를 이 값에만 둔다. 비밀번호는 자식 환경으로만 간다.
    pub(crate) async fn unlock(&mut self, master: &str) -> Result<(), Error> {
        self.session = None;
        match self.status().await {
            Ok(()) | Err(Error::VaultLocked) => (),
            Err(error) => return Err(error),
        }
        let (ok, key, error) = self
            .run(&["unlock", "--passwordenv", MASTER_ENV], 4096, Some((MASTER_ENV, master)))
            .await?;
        if !ok {
            return Err(match error.trim_ascii() {
                b"Invalid master password." => Error::VaultLocked,
                other => failure(other),
            });
        }
        let key = std::str::from_utf8(key.trim_ascii()).map_err(|_| Error::VaultFailed)?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::VaultFailed);
        }
        self.session = Some(Zeroizing::new(key.into()));
        Ok(())
    }

    /// `bw lock`으로 세션 키를 무효화하고 메모리에서도 지운다.
    pub(crate) async fn lock(&mut self) {
        if self.session.is_some() {
            let _ = self.run(&["lock"], 8192, None).await;
        }
        self.session = None;
    }

    /// 이름·사용자 이름으로 로그인 항목을 찾는다. 출력의 비밀번호는 읽은 버퍼와 함께 지워진다.
    pub(crate) async fn search(&self, query: &str) -> Result<Vec<Item>, Error> {
        let query = query.trim();
        // `-`로 시작하는 검색어는 CLI 옵션으로 읽힐 수 있다.
        if query.is_empty() || query.len() > 256 || query.starts_with('-') || query.chars().any(char::is_control) {
            return Err(Error::InvalidRequest);
        }
        self.status().await?;
        let (ok, output, error) = self.run(&["list", "items", "--search", query], MAX_LIST, None).await?;
        if !ok {
            return Err(failure(&error));
        }
        let raw: Vec<RawItem> = serde_json::from_slice(&output).map_err(|_| Error::VaultFailed)?;
        Ok(raw.into_iter().filter_map(RawItem::login).collect())
    }

    /// 확인 창에 보일 항목 이름과 사용자 이름이다.
    pub(crate) async fn item(&self, id: &str) -> Result<Item, Error> {
        if !valid_item(id) {
            return Err(Error::InvalidRequest);
        }
        self.status().await?;
        let (ok, output, error) = self.run(&["get", "item", id], MAX_LIST, None).await?;
        if !ok {
            return Err(failure(&error));
        }
        serde_json::from_slice::<RawItem>(&output)
            .ok()
            .and_then(RawItem::login)
            .ok_or(Error::ItemMissing)
    }

    async fn run(&self, args: &[&str], limit: usize, secret_env: Option<(&str, &str)>) -> Result<(bool, Secret, Secret), Error> {
        let mut command = Command::new(self.program.path());
        command
            .current_dir(
                self.program
                    .path()
                    .parent()
                    .ok_or(Error::UntrustedExecutable)?,
            )
            .env_clear()
            .envs(
                [
                    "HOME",
                    "USERPROFILE",
                    "APPDATA",
                    "LOCALAPPDATA",
                    "SYSTEMROOT",
                    "WINDIR",
                ]
                .into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
            )
            .envs(
                self.session
                    .as_ref()
                    .map(|key| ("BW_SESSION", key.as_str())),
            )
            .envs(secret_env)
            .env("NO_COLOR", "1")
            .args(["--raw", "--nointeraction"])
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
        let (stdout, stderr, status) =
            tokio::try_join!(capture(stdout, limit), capture(stderr, 8192), async {
                child.wait().await.map_err(|_| Error::VaultFailed)
            },)?;
        Ok((status.success(), stdout, stderr))
    }

    #[cfg(test)]
    pub(crate) fn fixture(program: TrustedFile, session: Zeroizing<String>) -> Self {
        Self {
            program,
            session: Some(session),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_at(path: &Path, session: &str) -> Self {
        Self {
            program: TrustedFile::fixture(path),
            session: Some(Zeroizing::new(session.into())),
        }
    }
}

/// `bw`가 실패하며 남긴 표준 오류를 복구 행동이 다른 오류로 나눈다.
fn failure(error: &[u8]) -> Error {
    match error.trim_ascii() {
        b"Not found." => Error::ItemMissing,
        b"Vault is locked." => Error::VaultLocked,
        b"You are not logged in." => Error::VaultUnauthenticated,
        _ => Error::VaultFailed,
    }
}

/// `bw` JSON 항목에서 읽는 필드다. `login.password`는 읽지 않는다.
#[derive(Deserialize)]
struct RawItem {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: u8,
    login: Option<RawLogin>,
}

#[derive(Deserialize)]
struct RawLogin {
    username: Option<String>,
}

impl RawItem {
    /// 로그인 항목(type 1)만 남긴다.
    fn login(self) -> Option<Item> {
        (self.kind == 1 && valid_item(&self.id)).then(|| Item {
            id: self.id,
            name: self.name,
            username: self.login.and_then(|login| login.username),
        })
    }
}

#[cfg(windows)]
fn candidates() -> Vec<std::path::PathBuf> {
    ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| std::path::PathBuf::from(root).join("Bitwarden CLI").join(BW))
        .collect()
}

#[cfg(target_os = "linux")]
fn candidates() -> Vec<std::path::PathBuf> {
    ["/usr/bin", "/usr/local/bin"]
        .into_iter()
        .map(|root| std::path::Path::new(root).join(BW))
        .collect()
}

pub(super) type Secret = Zeroizing<Vec<u8>>;

pub(super) async fn capture(mut pipe: impl AsyncRead + Unpin, limit: usize) -> Result<Secret, Error> {
    // 읽은 조각을 재할당하며 남기지 않도록 최대 크기와 초과 확인용 한 바이트를 함께 잡는다.
    let mut output = Zeroizing::new(vec![0; limit + 1]);
    let mut len = 0;
    while len <= limit {
        let count = pipe
            .read(&mut output[len..])
            .await
            .map_err(|_| Error::VaultFailed)?;
        if count == 0 {
            output.truncate(len);
            return Ok(output);
        }
        len += count;
    }
    Err(Error::VaultFailed)
}

/// 가져와 저장을 지원하는 금고 종류다. 항목 ID 형식으로 구별한다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub(crate) enum Provider {
    #[serde(rename = "bitwarden")]
    Bitwarden,
    #[serde(rename = "1password")]
    OnePassword,
}

impl Provider {
    /// 항목 ID의 금고 종류다. 어느 형식도 아니면 `None`이다.
    pub(crate) fn of(item: &str) -> Option<Self> {
        if valid_item(item) { Some(Self::Bitwarden) }
        else if super::onepassword::valid_item(item) { Some(Self::OnePassword) }
        else { None }
    }

    pub(crate) fn name(self) -> &'static str {
        match self { Self::Bitwarden => "Bitwarden", Self::OnePassword => "1Password" }
    }
}

/// 금고 명령의 실패다. `detail`은 화면 문구 뒤에 붙는 짧은 사실(거부된 경로, 종료 코드)이고 비밀을 담지 않는다.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub(crate) error: Error,
    pub(crate) detail: Option<String>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self { error, detail: None }
    }
}

/// 두 금고가 공유하는 동작(검색, 항목, 비밀번호)이다. 잠금 해제 방식은 금고마다 다르다.
pub(crate) enum Vault {
    Bitwarden(Bitwarden),
    OnePassword(super::onepassword::OnePassword),
}

impl Vault {
    pub(crate) fn provider(&self) -> Provider {
        match self { Self::Bitwarden(_) => Provider::Bitwarden, Self::OnePassword(_) => Provider::OnePassword }
    }

    pub(crate) async fn search(&self, query: &str) -> Result<Vec<Item>, Failure> {
        match self { Self::Bitwarden(vault) => Ok(vault.search(query).await?), Self::OnePassword(vault) => vault.search(query).await }
    }

    pub(crate) async fn item(&self, id: &str) -> Result<Item, Failure> {
        match self { Self::Bitwarden(vault) => Ok(vault.item(id).await?), Self::OnePassword(vault) => vault.item(id).await }
    }

    pub(crate) async fn password(&self, id: &str) -> Result<Zeroizing<Vec<u8>>, Failure> {
        match self { Self::Bitwarden(vault) => Ok(vault.password(id).await?), Self::OnePassword(vault) => vault.password(id).await }
    }

    /// Bitwarden은 `bw lock`으로 세션 키를 무효화한다. 1Password는 ZXT가 세션을 갖지 않아 할 일이 없다.
    pub(crate) async fn lock(&mut self) {
        if let Self::Bitwarden(vault) = self { vault.lock().await; }
    }
}

pub(crate) fn valid_item(item: &str) -> bool {
    item.len() == 36
        && item.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const ITEM: &str = "21eb36c3-234d-439d-9e1f-1d3cc5ba8125";

    /// 가짜 `bw`를 임시 폴더에 빌드한다. 세션 없이 시작한다.
    pub(crate) fn fixture() -> (tempfile::TempDir, Bitwarden) {
        let dir = tempfile::tempdir().unwrap();
        let bw = dir.path().join(BW);
        let source = Path::new(file!()).parent().unwrap().join("tests/bw_fixture.rs");
        assert!(std::process::Command::new("rustc").arg(source).arg("-o").arg(&bw).status().unwrap().success());
        let vault = Bitwarden { program: TrustedFile::fixture(&bw), session: None };
        (dir, vault)
    }

    pub(crate) fn events(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join("events")).unwrap_or_default()
    }

    #[tokio::test]
    async fn unlock_passes_the_master_password_only_through_the_child_environment() {
        let (dir, mut vault) = fixture();
        assert_eq!(vault.unlock("wrong-master").await, Err(Error::VaultLocked));
        assert!(!vault.has_session());
        vault.unlock("fixture-master").await.unwrap();
        assert!(vault.has_session());
        vault.search("fixture").await.unwrap();
        let log = events(&dir);
        assert!(log.contains("unlock --raw --nointeraction unlock --passwordenv ZXT_BW_MASTER"), "{log}");
        assert!(!log.contains("fixture-master") && !log.contains("master-leak"), "{log}");
        std::fs::write(dir.path().join("mode"), "unauthenticated").unwrap();
        assert_eq!(vault.unlock("fixture-master").await, Err(Error::VaultUnauthenticated));
    }

    #[tokio::test]
    async fn search_keeps_login_items_and_the_response_has_no_password() {
        let (_dir, mut vault) = fixture();
        vault.unlock("fixture-master").await.unwrap();
        let items = vault.search(" fixture ").await.unwrap();
        assert_eq!(items, [Item { id: ITEM.into(), name: "fixture server".into(), username: Some("deploy".into()) }]);
        let response = serde_json::to_string(&items).unwrap();
        assert_eq!(response, format!(r#"[{{"id":"{ITEM}","name":"fixture server","username":"deploy"}}]"#));
        assert!(!response.contains("only-a-fixture-password"));
        assert_eq!(vault.item(ITEM).await.unwrap(), items[0]);
        for query in ["", "  ", "--session", "a\nb"] {
            assert_eq!(vault.search(query).await, Err(Error::InvalidRequest), "{query:?}");
        }
    }

    #[tokio::test]
    async fn closing_locks_the_vault_once_and_forgets_the_session() {
        let (dir, mut vault) = fixture();
        vault.unlock("fixture-master").await.unwrap();
        vault.lock().await;
        vault.lock().await;
        assert!(!vault.has_session());
        assert_eq!(events(&dir).matches("lock\n").count(), 1);
    }

    #[test]
    fn path_lookup_applies_the_same_owner_check() {
        let temp = tempfile::tempdir().unwrap();
        let copied = temp.path().join(BW);
        assert!(matches!(Bitwarden::first_installed([copied.clone()]), Err(Error::VaultUnavailable)));
        std::fs::copy(std::env::current_exe().unwrap(), &copied).unwrap();
        // 상대 경로는 건너뛰고, 사용자가 쓸 수 있는 폴더의 `bw`는 고정 경로와 같이 거부한다.
        let paths = [std::path::PathBuf::from(BW), temp.path().join("missing").join(BW), copied];
        assert!(matches!(Bitwarden::first_installed(paths), Err(Error::UntrustedExecutable)));
    }
}
