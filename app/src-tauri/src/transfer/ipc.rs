//! 내보내기·가져오기 명령이다. 비밀번호는 네이티브 창에서만 받고, WebView에는 파일 이름·개수·이름만 보낸다.

use std::{collections::BTreeSet, sync::Mutex};

use serde::Serialize;
use tauri::Manager;
use zeroize::Zeroizing;

use super::{Applied, Checked, Dirs, Item, OsKeys, Summary};

/// 미리 본 묶음이다. 적용하거나 버리거나 만료되면 비운다.
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
/// 미리 보기가 유효한 시간이다.
const EXPIRY: std::time::Duration = std::time::Duration::from_secs(600);

pub(super) struct Pending { pub(super) id: u64, pub(super) at: std::time::Instant, pub(super) checked: Checked }

/// 만료된 미리 보기를 버린다.
pub(super) fn expire(slot: &mut Option<Pending>, now: std::time::Instant) {
    if slot.as_ref().is_some_and(|pending| now.duration_since(pending.at) > EXPIRY) { *slot = None; }
}

/// `id`의 미리 보기를 꺼낸다. 다른 `id`면 그대로 두고 오류다.
pub(super) fn take(slot: &mut Option<Pending>, id: u64, now: std::time::Instant) -> Result<Checked, String> {
    expire(slot, now);
    match slot.take() {
        Some(pending) if pending.id == id => Ok(pending.checked),
        other => { *slot = other; Err("미리 보기가 끝났습니다".into()) }
    }
}
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(any(windows, target_os = "linux"))]
const EXPORT_PROMPT: crate::desktop_dialog::PromptSpec = crate::desktop_dialog::PromptSpec {
    title: "내보내기 비밀번호", labels: &["비밀번호", "비밀번호 확인"], max_len: 256, charset: crate::desktop_dialog::Charset::Utf8,
};
#[cfg(any(windows, target_os = "linux"))]
const IMPORT_PROMPT: crate::desktop_dialog::PromptSpec = crate::desktop_dialog::PromptSpec {
    title: "가져오기 비밀번호", labels: &["비밀번호"], max_len: 256, charset: crate::desktop_dialog::Charset::Utf8,
};

#[cfg(any(windows, target_os = "linux"))]
async fn prompt(webview: &tauri::Webview, spec: &'static crate::desktop_dialog::PromptSpec, description: String) -> Result<Option<Zeroizing<String>>, String> {
    let Some(bytes) = crate::secrets::prompt(webview, spec, description).await? else { return Ok(None) };
    String::from_utf8(bytes.to_vec()).map(|text| Some(Zeroizing::new(text))).map_err(|_| "비밀번호 형식 오류".into())
}

#[cfg(not(any(windows, target_os = "linux")))]
async fn prompt(_: &tauri::Webview, _: &'static (), _: String) -> Result<Option<Zeroizing<String>>, String> {
    Err("이 OS에서는 비밀번호 입력 창을 열 수 없습니다".into())
}
#[cfg(not(any(windows, target_os = "linux")))]
const EXPORT_PROMPT: () = ();
#[cfg(not(any(windows, target_os = "linux")))]
const IMPORT_PROMPT: () = ();

fn dirs(webview: &tauri::Webview) -> Result<Dirs, String> {
    let config = webview.path().app_config_dir().map_err(|_| "앱 설정 폴더를 찾을 수 없습니다")?;
    let home = crate::home::zxt_home().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    Ok(Dirs { config, home })
}

#[derive(Serialize)]
pub(crate) struct ExportResult { file: String, files: usize, secrets: usize, skipped: Vec<String> }

/// 항목과 암호화 여부를 받아 저장 창에서 고른 위치에 쓴다. 취소하면 `None`이다.
#[tauri::command]
pub(crate) async fn transfer_export(webview: tauri::Webview, window: tauri::Window, items: BTreeSet<Item>, encrypt: bool) -> Result<Option<ExportResult>, String> {
    if items.is_empty() { return Err("내보낼 항목이 없습니다".into()); }
    if !encrypt && items.iter().any(|item| item.encrypted_only()) { return Err("MCP 설정·대화·저장된 비밀은 비밀번호를 걸어야 내보낼 수 있습니다".into()); }
    let dirs = dirs(&webview)?;
    let password = if encrypt {
        let rule = format!("{}자 이상", super::MIN_PASSWORD);
        let Some(answer) = prompt(&webview, &EXPORT_PROMPT, rule).await? else { return Ok(None) };
        let (first, second) = answer.split_once('\n').ok_or("비밀번호 확인을 입력하세요")?;
        if first != second { return Err("비밀번호가 서로 다릅니다".into()); }
        Some(Zeroizing::new(first.to_owned()))
    } else { None };
    let exported = tokio::task::spawn_blocking(move || match &password {
        Some(password) => super::export_encrypted(&dirs, &items, &OsKeys, password, None),
        None => super::export_plain(&dirs, &items),
    }).await.map_err(|error| error.to_string())??;
    let name = format!("zxt-{}.{}", super::now().format("%Y%m%d"), if encrypt { "age" } else { "json" });
    let Some(target) = rfd::AsyncFileDialog::new().set_parent(&window).set_title("설정 내보내기").set_file_name(&name).save_file().await else { return Ok(None) };
    let path = target.path().to_owned();
    let bytes = exported.bytes;
    tokio::task::spawn_blocking(move || super::write_private(&path, &bytes)).await.map_err(|error| error.to_string())?
        .map_err(|error| format!("파일 쓰기: {error}"))?;
    Ok(Some(ExportResult { file: target.file_name(), files: exported.files, secrets: exported.secrets, skipped: exported.skipped }))
}

#[derive(Serialize)]
pub(crate) struct Preview { id: u64, #[serde(flatten)] summary: Summary }

/// 파일을 고르고 검증한 뒤 요약을 돌려준다. 취소하면 `None`이다.
#[tauri::command]
pub(crate) async fn transfer_preview(webview: tauri::Webview, window: tauri::Window) -> Result<Option<Preview>, String> {
    expire(&mut PENDING.lock().unwrap(), std::time::Instant::now());
    let Some(file) = rfd::AsyncFileDialog::new().set_parent(&window).set_title("설정 가져오기").add_filter("ZXT 설정", &["json", "age"]).pick_file().await else { return Ok(None) };
    let path = file.path().to_owned();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        if std::fs::metadata(&path).map_err(|error| error.to_string())?.len() > super::MAX_BUNDLE { return Err("파일이 너무 큼".into()); }
        std::fs::read(&path).map_err(|error| error.to_string())
    }).await.map_err(|error| error.to_string())??;
    let encrypted = super::encrypted(&bytes);
    let password = if encrypted {
        let Some(password) = prompt(&webview, &IMPORT_PROMPT, file.file_name()).await? else { return Ok(None) };
        Some(password)
    } else { None };
    let dirs = dirs(&webview)?;
    let (checked, summary) = tokio::task::spawn_blocking(move || -> Result<(Checked, Summary), String> {
        let plain = match &password { Some(password) => super::decrypt(&bytes, password)?, None => Zeroizing::new(bytes) };
        let checked = super::check(&plain, encrypted)?;
        let summary = super::summary(&dirs, &checked, &OsKeys)?;
        Ok((checked, summary))
    }).await.map_err(|error| error.to_string())??;
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *PENDING.lock().unwrap() = Some(Pending { id, at: std::time::Instant::now(), checked });
    Ok(Some(Preview { id, summary }))
}

/// 미리 본 묶음을 적용한다. `overwrite`가 거짓이면 같은 ID·경로는 건너뛴다.
#[tauri::command]
pub(crate) async fn transfer_apply(webview: tauri::Webview, id: u64, overwrite: bool) -> Result<Applied, String> {
    let dirs = dirs(&webview)?;
    let checked = take(&mut PENDING.lock().unwrap(), id, std::time::Instant::now())?;
    tokio::task::spawn_blocking(move || super::apply(&dirs, &checked, overwrite, &OsKeys, &|_| Ok(()))).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn transfer_cancel(id: u64) {
    let mut pending = PENDING.lock().unwrap();
    pending.take_if(|pending| pending.id == id);
}
