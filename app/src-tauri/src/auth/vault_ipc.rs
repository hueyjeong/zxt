//! 금고 항목의 비밀번호를 OS 자격 증명 저장소의 저장 비밀번호로 가져온다.
//! WebView에는 항목 ID·이름·사용자 이름과 저장 결과만 간다. 세션 키는 가져오기 창이 열린 동안만 이 상태에 있다.

use tauri::{Manager, State, Webview, ipc::Invoke};
use tokio::sync::Mutex;

use super::{Error, vault::{Bitwarden, Item, valid_item}};
use crate::{connections::ipc::{EditError, PasswordIdentity}, desktop_dialog::{Charset, PromptSpec}};

const PROMPT: PromptSpec = PromptSpec {
    title: "Bitwarden 잠금 해제",
    labels: &["마스터 비밀번호"],
    max_len: 1024,
    charset: Charset::Utf8,
};

/// 잠금을 푼 창의 이름과 금고다. 한 번에 한 창만 쓴다.
#[derive(Default)]
pub(crate) struct VaultSession(Mutex<Option<(String, Bitwarden)>>);

pub(crate) fn handles(command: &str) -> bool {
    matches!(command, "vault_search" | "vault_import" | "vault_close")
}

pub(crate) fn dispatch(invoke: Invoke) {
    let handler: fn(Invoke) -> bool = tauri::generate_handler![vault_search, vault_import, vault_close];
    handler(invoke);
}

fn message(error: Error) -> String {
    match error {
        Error::VaultUnavailable => "Bitwarden CLI 없음",
        Error::UntrustedExecutable => "Bitwarden CLI 위치를 신뢰할 수 없음",
        Error::VaultUnauthenticated => "Bitwarden CLI 로그인 필요",
        Error::VaultLocked => "금고 잠금 해제 실패",
        Error::ItemMissing => "금고 항목 없음",
        Error::InvalidPassword => "금고 항목의 비밀번호 형식 오류",
        Error::InvalidRequest => "검색어 오류",
        _ => "Bitwarden CLI 실패",
    }
    .into()
}

/// 이 창의 열린 금고를 돌려준다. 없으면 네이티브 창에서 마스터 비밀번호를 받아 잠금을 푼다.
async fn opened<'a>(slot: &'a mut Option<(String, Bitwarden)>, caller: &Webview) -> Result<&'a Bitwarden, String> {
    if slot.as_ref().is_some_and(|(label, _)| label != caller.label()) {
        return Err("다른 창에서 금고를 쓰는 중입니다".into());
    }
    if slot.is_none() {
        let mut vault = Bitwarden::locate().map_err(message)?;
        let Some(master) = crate::secrets::prompt(caller, &PROMPT, "Bitwarden".into()).await? else {
            return Err("잠금 해제 취소됨".into());
        };
        let master = std::str::from_utf8(&master).map_err(|_| message(Error::VaultLocked))?;
        vault.unlock(master).await.map_err(message)?;
        *slot = Some((caller.label().into(), vault));
    }
    Ok(&slot.as_ref().expect("위에서 채웠다").1)
}

async fn close(slot: &mut Option<(String, Bitwarden)>) {
    if let Some((_, mut vault)) = slot.take() {
        vault.lock().await;
    }
}

/// 확인 창 문구다. 항목 이름, 항목의 사용자 이름, 저장할 대상의 계정·호스트·포트가 들어간다.
pub(crate) fn confirm_text(item: &Item, shown: &str) -> String {
    format!(
        "금고 항목: {}\n항목 계정: {}\n대상: {shown}\n\n이 항목의 비밀번호를 대상의 저장 비밀번호로 저장할까요?",
        item.name,
        item.username.as_deref().unwrap_or("없음"),
    )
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
async fn vault_search(webview: Webview, state: State<'_, VaultSession>, query: String) -> Result<Vec<Item>, String> {
    let mut slot = state.0.lock().await;
    opened(&mut slot, &webview).await?.search(&query).await.map_err(message)
}

/// 확인하면 항목의 비밀번호를 저장하고 `true`, 취소하면 `false`다. `close`면 끝난 뒤 금고를 잠근다.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn vault_import(
    webview: Webview, state: State<'_, VaultSession>, target_id: String, host: String, port: u16, account: String,
    item_id: String, close: bool,
) -> Result<bool, String> {
    let identity = PasswordIdentity::new(&target_id, host, port, account).map_err(|error| match error {
        EditError::Failed { message } => message,
        _ => "접속 정보 오류".into(),
    })?;
    if !valid_item(&item_id) {
        return Err(message(Error::InvalidRequest));
    }
    let mut slot = state.0.lock().await;
    let result = async {
        let vault = opened(&mut slot, &webview).await?;
        let item = vault.item(&item_id).await.map_err(message)?;
        if !confirm(&webview, confirm_text(&item, &identity.shown)).await? {
            return Ok(false);
        }
        let mut password = vault.password(&item_id).await.map_err(message)?;
        let name = identity.name;
        tokio::task::spawn_blocking(move || crate::secrets::replace(&name, &mut password))
            .await
            .map_err(|_| "OS 자격 증명 저장소를 사용할 수 없습니다".to_string())?
            .map_err(|_| "OS 자격 증명 저장소에 저장하지 못했습니다".to_string())?;
        Ok(true)
    }
    .await;
    if close {
        self::close(&mut slot).await;
    }
    result
}

/// 가져오기 창을 닫을 때 부른다. 이 창이 연 금고만 잠근다.
#[tauri::command]
async fn vault_close(webview: Webview, state: State<'_, VaultSession>) -> Result<(), String> {
    let mut slot = state.0.lock().await;
    if slot.as_ref().is_some_and(|(label, _)| label == webview.label()) {
        close(&mut slot).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_names_the_item_the_target_host_and_account() {
        let item = Item { id: "21eb36c3-234d-439d-9e1f-1d3cc5ba8125".into(), name: "fixture server".into(), username: Some("deploy".into()) };
        let text = confirm_text(&item, "admin@dev.example.test:2222");
        for part in ["fixture server", "deploy", "admin@dev.example.test:2222"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(confirm_text(&Item { username: None, ..item }, "a@h:22").contains("항목 계정: 없음"));
    }

    #[test]
    fn vault_commands_allow_only_the_local_main_webview() {
        use tauri::ipc::Origin;
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let acl = context.runtime_authority_mut();
        let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
        for command in ["vault_search", "vault_import", "vault_close"] {
            assert!(handles(command));
            assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some(), "{command}");
            assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none(), "{command}");
            assert!(acl.resolve_access(command, "main", "main", &remote).is_none(), "{command}");
        }
    }
}
