//! SSH 접속 정보에 묶어 OS 자격 증명 저장소에 두는 비밀번호다. 값은 네이티브 입력 창에서만 받는다.

use std::fmt::Write;

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::storage::compatible::KeyAccessError;

const PREFIX: &str = "dev.zxt.desktop.ssh:v1:";
// Windows는 항목 이름의 접두사로, Linux는 Secret Service의 application 속성으로 S3 항목과 구분한다.
#[cfg(windows)]
const APPLICATION: &str = PREFIX;
#[cfg(target_os = "linux")]
const APPLICATION: &str = "dev.zxt.desktop.ssh";
#[cfg(any(windows, target_os = "linux"))]
const LABEL: &str = "ZXT SSH 비밀번호";

/// 이 OS에서 비밀번호를 저장할 수 있는지다. 편집 창의 기능 표시와 저장 검증이 같은 값을 쓴다.
pub(crate) const SUPPORTED: bool = cfg!(any(windows, target_os = "linux"));

#[cfg(any(windows, target_os = "linux"))]
pub(crate) const PROMPT: crate::desktop_dialog::PromptSpec = crate::desktop_dialog::PromptSpec {
    title: "SSH 비밀번호",
    labels: &["비밀번호"],
    max_len: crate::local_auth::MAX_PASSWORD,
    charset: crate::desktop_dialog::Charset::Utf8,
};

/// 대상 ID와 접속 신원에 묶은 항목 이름이다. JSON 배열로 직렬화해 구분자 충돌 없이 해시한다.
pub(crate) fn name(target_id: &str, host: &str, port: u16, account: &str) -> String {
    let identity = serde_json::to_vec(&(target_id, host, port, account)).expect("문자열과 숫자는 직렬화할 수 있다");
    let mut name = String::with_capacity(PREFIX.len() + 64);
    name.push_str(PREFIX);
    for byte in Sha256::digest(identity) {
        write!(name, "{byte:02x}").expect("String 쓰기는 실패하지 않는다");
    }
    name
}

/// askpass가 한 줄로 넘길 수 있는 UTF-8 비밀번호만 받는다.
#[cfg(any(windows, target_os = "linux"))]
fn valid(password: &[u8]) -> bool {
    (1..=crate::local_auth::MAX_PASSWORD).contains(&password.len())
        && std::str::from_utf8(password).is_ok_and(|text| !text.chars().any(char::is_control))
}

pub(crate) fn exists(name: &str) -> Result<bool, KeyAccessError> {
    match read(name) {
        Ok(_) => Ok(true),
        Err(KeyAccessError::Missing) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn read(name: &str) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    let password = crate::storage::compatible::keyring::read_bytes(APPLICATION, name)?;
    if !valid(&password) {
        return Err(KeyAccessError::Invalid);
    }
    Ok(password)
}

/// 옛 값을 지우고 새 값을 쓴다. 쓰기에서 실패하면 옛 값은 이미 지워진 상태다.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn replace(name: &str, password: &mut Zeroizing<Vec<u8>>) -> Result<(), KeyAccessError> {
    if !valid(password) {
        return Err(KeyAccessError::Invalid);
    }
    delete(name)?;
    crate::storage::compatible::keyring::write_bytes(APPLICATION, name, LABEL, password, || Ok(()))
}

/// 없는 항목을 지우는 것은 성공이다.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn delete(name: &str) -> Result<(), KeyAccessError> {
    match crate::storage::compatible::keyring::delete_bytes(APPLICATION, name) {
        Err(KeyAccessError::Missing) => Ok(()),
        result => result,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn read(_: &str) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    Err(KeyAccessError::Unavailable)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn delete(_: &str) -> Result<(), KeyAccessError> {
    Err(KeyAccessError::Unavailable)
}

/// 비밀 입력 창을 띄운다. 취소하거나 규칙에 맞지 않는 입력이면 `None`이다. SSH 비밀번호와 AI API 키가 함께 써서 한 번에 창 하나만 연다.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) async fn prompt(
    caller: &tauri::Webview, spec: &'static crate::desktop_dialog::PromptSpec, description: String,
) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static OPEN: AtomicBool = AtomicBool::new(false);
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) { OPEN.store(false, Ordering::SeqCst); }
    }
    if OPEN.swap(true, Ordering::SeqCst) {
        return Err("열려 있는 창을 먼저 닫으세요".into());
    }
    let _open = Open;
    #[cfg(windows)]
    {
        use tauri::Manager;
        let window = caller.app_handle().get_webview_window(caller.label()).ok_or("창을 찾을 수 없습니다")?;
        Ok(crate::vnc::prompt_secret(&window, spec, description).await)
    }
    #[cfg(target_os = "linux")]
    match crate::storage::compatible::keyring::prompt_secret(caller.window(), spec, description).await {
        Ok(password) => Ok(Some(password)),
        Err(KeyAccessError::Cancelled | KeyAccessError::Invalid) => Ok(None),
        Err(_) => Err("입력 창을 열 수 없습니다".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_bind_the_whole_identity_without_separator_collisions() {
        let base = name("a", "bc", 22, "deploy");
        assert!(base.starts_with(PREFIX));
        assert_eq!(base.len(), PREFIX.len() + 64);
        assert!(base[PREFIX.len()..].bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_eq!(base, name("a", "bc", 22, "deploy"));
        assert_ne!(base, name("ab", "c", 22, "deploy"));
        for other in [name("b", "bc", 22, "deploy"), name("a", "bd", 22, "deploy"), name("a", "bc", 2222, "deploy"), name("a", "bc", 22, "root")] {
            assert_ne!(base, other);
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn passwords_are_utf8_within_the_askpass_limit_without_control_characters() {
        assert!(!valid(b""));
        assert!(valid("비".repeat(340).as_bytes()));
        assert!(valid(&[b'a'; 1022]));
        assert!(!valid(&[b'a'; 1023]));
        for control in ["pass\nword", "pass\tword", "pass\0", "\u{7f}", "\u{85}"] {
            assert!(!valid(control.as_bytes()), "{control:?}");
        }
        assert!(!valid(b"\xff"));
        let mut long = Zeroizing::new(vec![b'a'; 1023]);
        assert_eq!(replace(&name("t", "h", 22, "a"), &mut long), Err(KeyAccessError::Invalid));
        let mut empty = Zeroizing::new(Vec::new());
        assert_eq!(replace(&name("t", "h", 22, "a"), &mut empty), Err(KeyAccessError::Invalid));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "실제 OS 자격 증명 저장소에 시험 항목을 쓴다"]
    fn one_password_round_trips_and_is_replaced_then_deleted() {
        let item = name("zxt-live-test", "dev.example.invalid", 22, "deploy");
        delete(&item).unwrap();
        assert_eq!(exists(&item), Ok(false));
        replace(&item, &mut Zeroizing::new("첫 비밀번호".as_bytes().to_vec())).unwrap();
        replace(&item, &mut Zeroizing::new("둘째 비밀번호".as_bytes().to_vec())).unwrap();
        assert_eq!(read(&item).unwrap().as_slice(), "둘째 비밀번호".as_bytes());
        assert_eq!(exists(&item), Ok(true));
        delete(&item).unwrap();
        delete(&item).unwrap();
        assert_eq!(read(&item).err(), Some(KeyAccessError::Missing));
    }
}
