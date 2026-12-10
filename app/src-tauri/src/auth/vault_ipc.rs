//! 금고 항목의 비밀번호를 OS 자격 증명 저장소의 저장 비밀번호로 가져온다.
//! WebView에는 항목 ID·이름·사용자 이름과 저장 결과만 간다. 세션 키는 가져오기 창이 열린 동안만 Rust 메모리에 있고,
//! 그 문서가 끝나거나(이동, 창 닫기, 앱 종료) 유휴 한도가 지나면 `bw lock`으로 잠근다.

use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

use tauri::{Manager, State, Webview, ipc::Invoke};

use super::{Error, onepassword::OnePassword, vault::{Bitwarden, Failure, Item, Provider, Vault}};
use crate::{connections::ipc::{EditError, PasswordIdentity}, desktop_dialog::{Charset, PromptSpec}, terminal::Sessions};

const PROMPT: PromptSpec = PromptSpec {
    title: "Bitwarden 잠금 해제",
    labels: &["마스터 비밀번호"],
    max_len: 1024,
    charset: Charset::Utf8,
};
const IDLE: Duration = Duration::from_secs(5 * 60);
// 앱 종료가 멈춘 `bw lock`을 기다리는 한도다.
const EXIT_LIMIT: Duration = Duration::from_secs(3);

/// 잠금을 푼 금고와 그 금고를 연 창·문서 번호, 마지막 사용 시각이다.
struct Open {
    label: String,
    document: u64,
    used: Instant,
    vault: Vault,
}

/// 앱에 하나인 금고 세션 칸이다. 명령은 쓰는 동안 금고를 꺼내 쓰고, 끝나면 문서가 그대로일 때만 되돌린다.
#[derive(Clone)]
pub(crate) struct VaultSession {
    open: Arc<Mutex<Option<Open>>>,
    /// 창마다 닫기 요청을 센다. 금고를 꺼내 쓰는 동안 값이 바뀌었으면 되돌리지 않고 잠근다.
    closes: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    idle: Duration,
}

impl Default for VaultSession {
    fn default() -> Self {
        Self::with_idle(IDLE)
    }
}

impl VaultSession {
    fn with_idle(idle: Duration) -> Self {
        Self { open: Arc::default(), closes: Arc::default(), idle }
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Open>> {
        self.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 이 창의 닫기 요청 수다. 금고를 꺼내기 전에 읽어 `keep`에 넘긴다.
    fn closes(&self, label: &str) -> u64 {
        self.closes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(label).copied().unwrap_or(0)
    }

    /// 같은 창·문서가 유휴 한도 안에 연 금고만 꺼낸다. 다른 창·문서의 금고나 오래된 금고는 잠근다.
    async fn take(&self, label: &str, document: u64) -> Option<Vault> {
        let open = self.slot().take()?;
        if open.label == label && open.document == document && open.used.elapsed() < self.idle {
            return Some(open.vault);
        }
        let mut vault = open.vault;
        vault.lock().await;
        None
    }

    /// 꺼낸 금고를 되돌린다. 그 문서가 이미 끝났거나(`alive`가 거짓) 꺼낸 뒤 닫기 요청이 왔으면(`seen`과 다름) 잠근다.
    /// 유휴 한도가 지나면 스스로 잠근다.
    async fn keep(&self, label: &str, document: u64, mut vault: Vault, alive: bool, seen: u64) {
        if !alive || self.closes(label) != seen {
            vault.lock().await;
            return;
        }
        let replaced = self.slot().replace(Open { label: label.into(), document, used: Instant::now(), vault });
        if let Some(mut old) = replaced {
            old.vault.lock().await;
        }
        let session = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(session.idle).await;
            let expired = {
                let mut slot = session.slot();
                if slot.as_ref().is_some_and(|open| open.used.elapsed() >= session.idle) { slot.take() } else { None }
            };
            if let Some(mut open) = expired {
                open.vault.lock().await;
            }
        });
    }

    /// 창의 문서가 끝나면 그 창이 연 금고를 잠근다. `None`이면 앱 종료라 창과 관계없이 잠근다.
    pub(crate) async fn end(&self, label: Option<&str>) {
        if let Some(label) = label {
            *self.closes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(label.into()).or_default() += 1;
        }
        let open = {
            let mut slot = self.slot();
            if slot.as_ref().is_some_and(|open| label.is_none_or(|label| open.label == label)) { slot.take() } else { None }
        };
        if let Some(mut open) = open {
            open.vault.lock().await;
        }
    }

    /// 앱 종료에서 부른다. `bw lock`이 한도 안에 끝나지 않으면 자식을 끝내고 세션 키를 지운 채 돌아온다.
    pub(crate) async fn shutdown(&self) {
        self.end_within(EXIT_LIMIT).await;
    }

    async fn end_within(&self, limit: Duration) {
        // 시간이 넘으면 꺼낸 금고와 실행 중인 `bw` 자식(`kill_on_drop`)이 함께 버려진다.
        let _ = tokio::time::timeout(limit, self.end(None)).await;
    }

    /// 문서 이동과 창 닫기 콜백에서 부른다. `bw lock`은 백그라운드에서 끝낸다.
    pub(crate) fn end_later(&self, label: &str) {
        let (session, label) = (self.clone(), label.to_owned());
        tauri::async_runtime::spawn(async move { session.end(Some(&label)).await });
    }
}

pub(crate) fn dispatch(invoke: Invoke) {
    let handler: fn(Invoke) -> bool = tauri::generate_handler![vault_search, vault_import, vault_reimport, vault_close];
    handler(invoke);
}

fn message(provider: Provider, failure: impl Into<Failure>) -> String {
    let Failure { error, detail } = failure.into();
    let name = provider.name();
    let text = match error {
        Error::VaultUnavailable => format!("{name} CLI 없음"),
        Error::UntrustedExecutable => format!("{name} CLI 위치를 신뢰할 수 없음"),
        Error::VaultUnauthenticated => format!("{name} CLI 로그인 필요"),
        Error::VaultLocked => "금고 잠금 해제 실패".into(),
        Error::ItemMissing => "금고 항목 없음".into(),
        Error::InvalidPassword => "금고 항목의 비밀번호 형식 오류".into(),
        Error::InvalidRequest => "검색어 오류".into(),
        Error::ResponseUnknown => format!("{name} 응답 형식을 읽을 수 없음"),
        _ => format!("{name} CLI 실패"),
    };
    match detail {
        Some(detail) => format!("{text}: {}", shown(&detail)),
        None => text,
    }
}

/// 이 창의 현재 문서 번호다. 창이 닫히는 중이거나 앱이 끝나는 중이면 오류다.
fn current_document(caller: &Webview) -> Result<u64, String> {
    let sessions = caller.state::<Sessions>();
    let document = sessions.document(caller.label());
    sessions.with_probes(caller.label(), document, |_| Ok(()))?;
    Ok(document)
}

fn alive(caller: &Webview, document: u64) -> bool {
    caller.state::<Sessions>().with_probes(caller.label(), document, |_| Ok(())).is_ok()
}

/// 이 문서의 열린 금고를 꺼낸다. 종류가 다르면 잠그고 새로 연다.
/// Bitwarden은 네이티브 창에서 마스터 비밀번호를 받아 잠금을 풀고, 1Password는 데스크톱 앱 연동이 인증한다.
async fn opened(session: &VaultSession, caller: &Webview, document: u64, provider: Provider) -> Result<Vault, String> {
    if let Some(mut vault) = session.take(caller.label(), document).await {
        if vault.provider() == provider { return Ok(vault); }
        vault.lock().await;
    }
    if provider == Provider::OnePassword {
        return OnePassword::locate().map(Vault::OnePassword).map_err(|failure| message(provider, failure));
    }
    let message = |error: Error| message(provider, error);
    let mut vault = Bitwarden::locate().map_err(message)?;
    let Some(master) = crate::secrets::prompt(caller, &PROMPT, "Bitwarden".into()).await? else {
        return Err("잠금 해제 취소됨".into());
    };
    let master = std::str::from_utf8(&master).map_err(|_| message(Error::VaultLocked))?;
    vault.unlock(master).await.map_err(message)?;
    Ok(Vault::Bitwarden(vault))
}

/// 확인 창에 넣는 금고 값이다. 제어 문자는 `\u{..}`로 바꾸고 80자에서 자른다.
fn shown(text: &str) -> String {
    // 제어 문자, 줄 구분 문자, 보이지 않거나 글자 순서를 바꾸는 서식 문자(Cf)를 드러낸다.
    // 표준 라이브러리와 의존성에 유니코드 범주 판정이 없어 해당 범위를 직접 적는다.
    let hidden = |c: char| c.is_control()
        || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}');
    let mut shown: String = text.chars().take(80).flat_map(|c| {
        if hidden(c) { c.escape_unicode().collect::<Vec<_>>() } else { vec![c] }
    }).collect();
    if text.chars().nth(80).is_some() {
        shown.push('…');
    }
    shown
}

/// 확인 창 문구다. 항목 이름, 항목의 사용자 이름, 저장할 대상의 이름과 계정·호스트·포트가 들어간다.
pub(crate) fn confirm_text(item: &Item, target: &str, identity: &str) -> String {
    format!(
        "금고 항목: {}\n항목 계정: {}\n대상: {} ({identity})\n\n이 항목의 비밀번호를 대상의 저장 비밀번호로 저장할까요?",
        shown(&item.name),
        item.username.as_deref().map_or_else(|| "없음".into(), shown),
        shown(target),
    )
}

/// 저장된 대상의 표시 이름이다. 편집 창에서 저장 전에 가져오면 대상 ID를 보인다.
fn target_name(caller: &Webview, target_id: &str) -> String {
    caller.path().app_config_dir().ok()
        .and_then(|directory| crate::connections::saved_name(&directory, target_id))
        .unwrap_or_else(|| format!("저장 전 대상 {target_id}"))
}

async fn confirm(caller: &Webview, text: String) -> Result<bool, String> {
    #[cfg(windows)]
    let window = caller.app_handle().get_webview_window(caller.label()).ok_or("창을 찾을 수 없습니다")?;
    #[cfg(windows)]
    let shown = move || Ok::<_, String>(crate::desktop_dialog::confirm_box(&window, "금고에서 가져오기", &text, false));
    #[cfg(target_os = "linux")]
    let window = caller.window();
    #[cfg(target_os = "linux")]
    let shown = move || crate::ssh::registration::confirm_vault_import(&window, text);
    tokio::task::spawn_blocking(shown).await.map_err(|_| "확인 창을 열 수 없습니다".to_string())?
}

#[tauri::command]
async fn vault_search(webview: Webview, state: State<'_, VaultSession>, query: String, provider: Option<Provider>) -> Result<Vec<Item>, String> {
    let provider = provider.unwrap_or(Provider::Bitwarden);
    let document = current_document(&webview)?;
    let seen = state.closes(webview.label());
    let vault = opened(&state, &webview, document, provider).await?;
    let result = vault.search(&query).await.map_err(|failure| message(provider, failure));
    state.keep(webview.label(), document, vault, alive(&webview, document), seen).await;
    result
}

/// 확인하면 항목의 비밀번호를 저장하고 `true`, 취소하면 `false`다. `close`면 끝난 뒤 금고를 잠근다.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn vault_import(
    webview: Webview, state: State<'_, VaultSession>, target_id: String, host: String, port: u16, account: String,
    item_id: String, close: bool,
) -> Result<bool, String> {
    let target = target_name(&webview, &target_id);
    let identity = PasswordIdentity::new(&target_id, host, port, account).map_err(|error| match error {
        EditError::Failed { message } => message,
        _ => "접속 정보 오류".into(),
    })?;
    let provider = Provider::of(&item_id).ok_or_else(|| message(Provider::Bitwarden, Error::InvalidRequest))?;
    let message = |failure: Failure| message(provider, failure);
    let document = current_document(&webview)?;
    let seen = state.closes(webview.label());
    let mut vault = opened(&state, &webview, document, provider).await?;
    let result = async {
        let item = vault.item(&item_id).await.map_err(message)?;
        if !confirm(&webview, confirm_text(&item, &target, &identity.shown)).await? {
            return Ok(false);
        }
        // 확인 창이 열린 동안 문서가 바뀌었거나 창이 닫히는 중이면 저장하지 않는다.
        let unchanged = || current_document(&webview).and_then(|now| if now == document { Ok(()) } else { Err("창이 바뀌었습니다".into()) });
        let name = identity.name;
        store_password(&vault, &item_id, provider, unchanged, move |mut password| crate::secrets::replace(&name, &mut password)).await
    }
    .await;
    if close {
        vault.lock().await;
    } else {
        state.keep(webview.label(), document, vault, alive(&webview, document), seen).await;
    }
    result
}

/// 확인 뒤 단계다. 금고에서 읽은 비밀번호는 `store`(OS 저장소 쓰기)에만 넘기고, 결과에는 저장 여부만 남는다.
async fn store_password<E: Send + 'static>(
    vault: &Vault, item_id: &str, provider: Provider, unchanged: impl FnOnce() -> Result<(), String>,
    store: impl FnOnce(zeroize::Zeroizing<Vec<u8>>) -> Result<(), E> + Send + 'static,
) -> Result<bool, String> {
    let password = vault.password(item_id).await.map_err(|failure| message(provider, failure))?;
    unchanged()?;
    tokio::task::spawn_blocking(move || store(password))
        .await
        .map_err(|_| "OS 자격 증명 저장소를 사용할 수 없습니다".to_string())?
        .map_err(|_| "OS 자격 증명 저장소에 저장하지 못했습니다".to_string())?;
    Ok(true)
}

/// 설정에 남은 대상의 금고 항목 ID다.
fn vault_item(settings: &crate::settings::Settings, target_id: &str) -> Option<String> {
    let item = settings.get("profiles")?.get(target_id)?.get("vaultItem")?.as_str()?;
    Provider::of(item).map(|_| item.into())
}

/// 터미널 탭의 저장 비밀번호 인증 실패 뒤 부른다. 접속 신원은 저장된 연결 설정에서,
/// 항목 ID는 `profiles.<대상 ID>.vaultItem`에서 읽고 WebView 인자로 받지 않는다. 끝나면 금고를 잠근다.
#[tauri::command]
async fn vault_reimport(webview: Webview, state: State<'_, VaultSession>, target_id: String) -> Result<bool, String> {
    let directory = webview.path().app_config_dir().map_err(|_| "앱 설정 디렉터리를 찾을 수 없습니다".to_string())?;
    let ssh = crate::connections::with_saved_ssh(&directory, &target_id, |saved| saved.map(|(_, ssh)| ssh))?
        .filter(|ssh| matches!(ssh.auth, crate::connections::profile::SshAuth::SavedPassword {}))
        .ok_or("저장 비밀번호 SSH 대상이 아닙니다")?;
    let home = crate::home::zxt_home().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let item = vault_item(&crate::settings::load(&home)?.settings, &target_id).ok_or("금고 항목 기록 없음")?;
    vault_import(webview, state, target_id, ssh.host, ssh.port, ssh.account, item, true).await
}

/// 가져오기 창을 닫을 때 부른다. 이 창이 연 금고만 잠근다.
#[tauri::command]
async fn vault_close(webview: Webview, state: State<'_, VaultSession>) -> Result<(), String> {
    state.end(Some(webview.label())).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_names_the_item_the_target_host_and_account() {
        let item = Item { id: "21eb36c3-234d-439d-9e1f-1d3cc5ba8125".into(), name: "fixture server".into(), username: Some("deploy".into()) };
        let text = confirm_text(&item, "운영 서버", "admin@dev.example.test:2222");
        for part in ["fixture server", "deploy", "대상: 운영 서버 (admin@dev.example.test:2222)"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(confirm_text(&Item { username: None, ..item.clone() }, "t", "a@h:22").contains("항목 계정: 없음"));
        // 공유 항목 이름이 개행으로 대상 줄을 흉내 내거나 길게 밀어내지 못한다.
        let forged = Item { name: format!("x\n대상: 가짜{}", "a".repeat(200)), ..item };
        let text = confirm_text(&forged, "t", "a@h:22");
        assert_eq!(text.matches('\n').count(), 4, "{text}");
        assert!(text.contains("x\\u{a}대상: 가짜") && text.contains('…'), "{text}");
        let reversed = confirm_text(&Item { name: "a\u{202E}b\u{2066}c\u{200B}".into(), username: None, id: String::new() }, "t", "a@h:22");
        assert!(reversed.contains("a\\u{202e}b\\u{2066}c\\u{200b}"), "{reversed}");
        // 줄 구분 문자로 확인 창의 줄을 위조하지 못한다.
        let forged = confirm_text(&Item { name: "a\u{2028}대상: 가짜\u{2029}\u{00AD}\u{E0041}".into(), username: None, id: String::new() }, "t", "a@h:22");
        assert!(forged.contains("a\\u{2028}대상: 가짜\\u{2029}\\u{ad}\\u{e0041}"), "{forged}");
    }

    #[test]
    fn reimport_reads_only_a_valid_item_recorded_for_the_target() {
        let item = "21eb36c3-234d-439d-9e1f-1d3cc5ba8125";
        let settings = |value: serde_json::Value| value.as_object().unwrap().clone();
        let saved = settings(serde_json::json!({ "profiles": { "server": { "vaultItem": item } } }));
        assert_eq!(vault_item(&saved, "server").as_deref(), Some(item));
        assert_eq!(vault_item(&saved, "other"), None);
        assert_eq!(vault_item(&settings(serde_json::json!({ "profiles": { "server": { "vaultItem": "--session" } } })), "server"), None);
        // 1Password 항목은 `<보관함 ID>/<항목 ID>`로 기록되고 금고 종류도 이 형식으로 정해진다.
        let op = super::super::onepassword::tests::ITEM;
        let saved = settings(serde_json::json!({ "profiles": { "server": { "vaultItem": op } } }));
        assert_eq!(vault_item(&saved, "server").as_deref(), Some(op));
        assert_eq!((Provider::of(item), Provider::of(op)), (Some(Provider::Bitwarden), Some(Provider::OnePassword)));
        for bad in ["op://a/b", "../x/y", "abcdefghijklmnopqrstuvwxy0/../abcdefghijklmnopqrstu"] {
            assert_eq!(Provider::of(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn op_read_output_reaches_only_the_store_function() {
        let (dir, op) = super::super::onepassword::tests::fixture();
        let vault = Vault::OnePassword(op);
        let item = super::super::onepassword::tests::ITEM;
        let stored = Arc::new(Mutex::new(Vec::new()));
        let sink = stored.clone();
        let result = store_password(&vault, item, Provider::OnePassword, || Ok(()), move |password| {
            sink.lock().unwrap().extend_from_slice(&password);
            Ok::<_, ()>(())
        }).await;
        assert_eq!(result, Ok(true));
        assert_eq!(stored.lock().unwrap().as_slice(), b"only-a-fixture-password");
        // 문서가 바뀌었거나 읽기에 실패하면 저장 함수는 불리지 않고, 오류 문구에도 비밀번호가 없다.
        let never = |_| -> Result<(), ()> { panic!("저장하면 안 된다") };
        assert_eq!(store_password(&vault, item, Provider::OnePassword, || Err("창이 바뀌었습니다".into()), never).await,
            Err("창이 바뀌었습니다".into()));
        std::fs::write(dir.path().join("mode"), "multiline").unwrap();
        let error = store_password(&vault, item, Provider::OnePassword, || Ok(()), never).await.unwrap_err();
        assert_eq!(error, "금고 항목의 비밀번호 형식 오류");
        let searched = serde_json::to_string(&vault.search("server").await.unwrap()).unwrap();
        assert!(!searched.contains("fixture-password") && !searched.contains("only-a-fixture"), "{searched}");
    }

    #[test]
    fn messages_name_the_selected_vault() {
        assert_eq!(message(Provider::OnePassword, Error::VaultUnauthenticated), "1Password CLI 로그인 필요");
        assert_eq!(message(Provider::Bitwarden, Error::VaultUnavailable), "Bitwarden CLI 없음");
        let rejected = Failure { error: Error::UntrustedExecutable, detail: Some("C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\op.exe".into()) };
        assert_eq!(message(Provider::OnePassword, rejected),
            "1Password CLI 위치를 신뢰할 수 없음: C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\op.exe");
        let failed = Failure { error: Error::VaultFailed, detail: Some("종료 코드 6".into()) };
        assert_eq!(message(Provider::OnePassword, failed), "1Password CLI 실패: 종료 코드 6");
        assert_eq!(message(Provider::OnePassword, Error::ResponseUnknown), "1Password 응답 형식을 읽을 수 없음");
        let provider: Provider = serde_json::from_value(serde_json::json!("1password")).unwrap();
        assert_eq!(provider, Provider::OnePassword);
    }

    async fn unlocked() -> (tempfile::TempDir, Vault) {
        let (dir, mut vault) = super::super::vault::tests::fixture();
        vault.unlock("fixture-master").await.unwrap();
        (dir, Vault::Bitwarden(vault))
    }

    #[tokio::test]
    async fn another_document_gets_no_session_and_the_old_one_is_locked() {
        let session = VaultSession::default();
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        assert!(session.take("main", 2).await.is_none());
        assert!(session.slot().is_none());
        assert_eq!(super::super::vault::tests::events(&dir).matches("lock\n").count(), 1);
        let (_dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        assert!(session.take("main", 1).await.is_some_and(|vault| matches!(vault, Vault::Bitwarden(vault) if vault.has_session())));
    }

    #[tokio::test]
    async fn ending_the_owner_document_or_app_runs_bw_lock() {
        let session = VaultSession::default();
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        session.end(Some("other")).await;
        assert!(session.slot().is_some());
        session.end(Some("main")).await;
        assert!(session.slot().is_none());
        assert_eq!(super::super::vault::tests::events(&dir).matches("lock\n").count(), 1);
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        session.shutdown().await;
        assert_eq!(super::super::vault::tests::events(&dir).matches("lock\n").count(), 1);
        // 명령이 쓰는 동안 문서가 끝났으면 되돌리지 않고 잠근다.
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, false, 0).await;
        assert!(session.slot().is_none());
        assert_eq!(super::super::vault::tests::events(&dir).matches("lock\n").count(), 1);
    }

    #[tokio::test]
    async fn a_close_while_a_command_holds_the_vault_locks_it_instead_of_keeping_it() {
        let session = VaultSession::default();
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        let seen = session.closes("main");
        let vault = session.take("main", 1).await.unwrap();
        // 명령이 금고를 꺼내 쓰는 동안 검색 칸이 닫혔다.
        session.end(Some("main")).await;
        assert_eq!(super::super::vault::tests::events(&dir).matches("lock\n").count(), 0);
        session.keep("main", 1, vault, true, seen).await;
        assert!(session.slot().is_none());
        assert_eq!(super::super::vault::tests::events(&dir).matches("lock\n").count(), 1);
    }

    #[tokio::test]
    async fn app_exit_stops_waiting_for_a_stuck_bw_lock_and_drops_the_key() {
        let session = VaultSession::default();
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        std::fs::write(dir.path().join("mode"), "stuck-lock").unwrap();
        let started = Instant::now();
        session.end_within(Duration::from_millis(500)).await;
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        assert!(session.slot().is_none());
    }

    #[tokio::test]
    async fn the_session_is_locked_after_the_idle_limit() {
        let session = VaultSession::with_idle(Duration::from_millis(200));
        let (dir, vault) = unlocked().await;
        session.keep("main", 1, vault, true, 0).await;
        for _ in 0..100 {
            if session.slot().is_none() && super::super::vault::tests::events(&dir).contains("lock\n") { return; }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("유휴 한도 뒤에도 세션이 남았다");
    }

    #[test]
    fn vault_commands_allow_only_the_local_main_webview() {
        use tauri::ipc::Origin;
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let acl = context.runtime_authority_mut();
        let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
        for command in ["vault_search", "vault_import", "vault_reimport", "vault_close"] {
            assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some(), "{command}");
            assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none(), "{command}");
            assert!(acl.resolve_access(command, "main", "main", &remote).is_none(), "{command}");
        }
    }
}
