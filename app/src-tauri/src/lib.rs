pub mod ai;
mod navigation;
mod connections;
mod desktop_dialog;
mod editor;
#[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
mod elevation;
mod home;
mod local_ipc;
mod rdp;
mod secrets;
mod settings;
mod shell_files;
mod ssh;
pub mod ssm;
mod storage;
mod terminal;
mod tray;
mod tunnels;
mod transfer;
mod vnc;
mod workspace_window;

pub mod editor_cli {
    pub use crate::editor::cli::{CliError, run};
}

// askpass 코어는 기본 빌드에도 들어간다. Bitwarden과 sudo 경로는 stored-auth에만 있다.
#[cfg(any(windows, target_os = "linux"))]
#[path = "auth"]
pub mod local_auth {
    #[path = "mod.rs"]
    #[cfg_attr(not(feature = "stored-auth"), allow(dead_code))]
    mod implementation;
    pub use self::implementation::run_askpass;
    pub(crate) use self::implementation::{Askpass, Error, Exchange, MAX_PASSWORD, Process};
    pub(crate) use self::implementation::vault_ipc;
    #[cfg(feature = "stored-auth")]
    pub(crate) use self::implementation::{
        Approval, Bitwarden, Document, HelperTrust, Pending, TrustedFile, installed_helper,
    };
    #[cfg(feature = "stored-auth")]
    pub(crate) use self::implementation::sudo::{
        failure as sudo_failure, program as sudo_program, spawn as spawn_sudo,
    };
    #[cfg(feature = "stored-auth")]
    pub(crate) use self::implementation::vault::valid_item;
}

// 금고 가져오기는 OS 자격 증명 저장소가 있는 OS에만 있다. 프런트는 `connection_capabilities`의 `savedPassword`로 버튼을 숨긴다.
#[cfg(any(windows, target_os = "linux"))]
use local_auth::vault_ipc::VaultSession;
#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Default)]
struct VaultSession;
#[cfg(not(any(windows, target_os = "linux")))]
impl VaultSession {
    fn end_later(&self, _: &str) {}
    async fn shutdown(&self) {}
}

use editor::registry::LocalEditors;
use editor::sftp_ipc::SftpIpc;
use storage::ipc::{self as storage_ipc, StorageIpc};
use tauri::Manager;
use terminal::{Sessions, ipc::*};
use workspace_window::workspace_window;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let other_commands: fn(tauri::ipc::Invoke) -> bool = tauri::generate_handler![
        terminal_start, terminal_input, terminal_resize, terminal_ack, terminal_close, terminal_ai_report,
        workspace_window,
        ssm::target_login::ssm_target_relogin, ssm::target_login::ssm_target_relogin_cancel,
        settings::settings_get, settings::settings_update, settings::settings_themes,
        ai::skills::ai_extensions, ai::skills::ai_instructions_import, ai::skills::ai_skill_import, ai::skills::ai_instructions_open, ai::skills::ai_skills_open,
        transfer::ipc::transfer_export, transfer::ipc::transfer_preview, transfer::ipc::transfer_apply, transfer::ipc::transfer_cancel,
        ai::mcp::ai_mcp_status, ai::mcp::ai_mcp_restart, ai::mcp::ai_mcp_open, ai::mcp::ai_mcp_import,
        ai::agent::store::ai_conversations_list, ai::agent::store::ai_conversation_open, ai::agent::store::ai_conversation_delete,
    ];
    // tokio 리스너라 런타임 안에서 bind한다.
    let mut listener = match tauri::async_runtime::block_on(ai::cli::claim(local_ipc::SERVICE)) {
        ai::cli::Startup::Exit => {
            eprintln!("ZXT가 이미 실행 중입니다");
            std::process::exit(0);
        }
        ai::cli::Startup::Continue(listener) => listener,
    };
    tauri::Builder::default()
        .manage(Sessions::default())
        .manage(LocalEditors::default())
        .manage(SftpIpc::default())
        .manage(editor::nano_bridge::NanoBridge::default())
        .manage(StorageIpc::default())
        .manage(VaultSession::default())
        .manage(ai::ipc::State::default())
        .manage(ai::agent::State::default())
        .manage(ai::execution::State::default())
        .manage(ai::session_selection::State::default())
        .manage(tunnels::ipc::TunnelTabs::default())
        .manage(rdp::ipc::Sessions::default())
        .manage(vnc::ipc::Sessions::default())
        .manage(ssm::target_login::TargetLogins::default())
        .register_asynchronous_uri_scheme_protocol("rdp-packet", rdp::ipc::protocol)
        .register_asynchronous_uri_scheme_protocol("vnc-packet", vnc::output::protocol)
        .plugin(ssm::ipc::lifecycle())
        .plugin(navigation::guard())
        .plugin(navigation::clipboard_read())
        .plugin(shell_files::plugin())
        .setup(move |app| {
            if let Ok(registration) = connections::ipc::initialize_ssh_registration(app) {
                app.manage(registration);
            }
            if let Some(listener) = listener.take() {
                ai::cli::start(app.handle().clone(), listener);
            }
            tray::install(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            // MCP 설정은 창으로 돌아올 때 다시 읽어 바뀐 서버만 끝낸다.
            if window.label() == workspace_window::MAIN && matches!(event, tauri::WindowEvent::Focused(true)) && let Some(home) = home::zxt_home() {
                tauri::async_runtime::spawn(async move { ai::mcp::manager().refresh(&home).await });
            }
            if window.label() == workspace_window::MAIN
                && let tauri::WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                match tray::close_action(tray::installed(window.app_handle())) {
                    tray::CloseAction::Hide => { let _ = window.hide(); }
                    tray::CloseAction::Close => workspace_window::request_close(window, None),
                }
            }
        })
        .on_page_load(|webview, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Started {
                webview.state::<LocalEditors>().navigate(webview.label());
                let main = webview.label() == "main" && webview.window_ref().label() == "main";
                if main {
                    webview.state::<rdp::ipc::Sessions>().retire();
                    webview.state::<vnc::ipc::Sessions>().retire(false);
                    webview.state::<ai::execution::State>().cancel_all();
                    webview.state::<ssm::target_login::TargetLogins>().cancel_all();
                }
                if let Some(registration) = webview.try_state::<ssh::registration::Registration>() {
                    registration.document_changed(webview.label());
                }
                let sessions = webview.state::<Sessions>();
                sessions.navigate(webview.label());
                if main { webview.state::<ai::agent::State>().navigate(sessions.document(webview.label())); }
                webview.state::<ai::session_selection::State>()
                    .document_changed(webview.label(), sessions.document(webview.label()));
                webview.state::<SftpIpc>().navigate(webview.label(), sessions.document(webview.label()));
                webview.state::<StorageIpc>().navigate(webview.label());
                webview.state::<VaultSession>().end_later(webview.label());
                if main {
                    webview.state::<tunnels::ipc::TunnelTabs>().navigate(false);
                }
            } else if payload.event() == tauri::webview::PageLoadEvent::Finished {
                rdp::ipc::issue_document(&webview, payload.url());
                vnc::ipc::issue_document(&webview, payload.url());
            }
        })
        .invoke_handler(move |invoke| {
            if invoke.message.command() == "terminal_open" {
                terminal_open(invoke);
                true
            } else if invoke.message.command() == "elevation_open" {
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                {
                    elevation_open(invoke);
                    true
                }
                #[cfg(not(all(feature = "stored-auth", any(windows, target_os = "linux"))))]
                {
                    invoke.resolver.reject("이 빌드에서는 저장 인증 기반 sudo 승격을 사용할 수 없습니다");
                    true
                }
            } else if invoke.message.command() == "elevation_open_remote" {
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                {
                    elevation_open_remote(invoke);
                    true
                }
                #[cfg(not(all(feature = "stored-auth", any(windows, target_os = "linux"))))]
                {
                    invoke.resolver.reject("이 빌드에서는 저장 인증 기반 sudo 승격을 사용할 수 없습니다");
                    true
                }
            } else if matches!(invoke.message.command(), "vault_search" | "vault_import" | "vault_reimport" | "vault_close") {
                #[cfg(any(windows, target_os = "linux"))]
                local_auth::vault_ipc::dispatch(invoke);
                #[cfg(not(any(windows, target_os = "linux")))]
                invoke.resolver.reject("이 OS에서는 금고에서 가져올 수 없습니다");
                true
            } else if ai::session_selection::handles(invoke.message.command()) {
                ai::session_selection::dispatch(invoke);
                true
            } else if ai::ipc::handles(invoke.message.command()) {
                ai::ipc::dispatch(invoke);
                true
            } else if invoke.message.command() == ssm::ipc::COMMAND {
                ssm::ipc::dispatch(invoke);
                true
            } else if tunnels::ipc::handles(invoke.message.command()) {
                tunnels::ipc::dispatch(invoke);
                true
            } else if rdp::ipc::handles(invoke.message.command()) {
                rdp::ipc::dispatch(invoke);
                true
            } else if vnc::ipc::COMMANDS.contains(&invoke.message.command()) {
                vnc::ipc::dispatch(invoke);
                true
            } else if invoke.message.command().starts_with("editor_sftp_") {
                editor::sftp_ipc::dispatch(invoke)
            } else if invoke.message.command().starts_with("editor_remote_nano_") {
                editor::nano_ipc::dispatch(invoke)
            } else if invoke.message.command().starts_with("storage_") {
                storage_ipc::dispatch(invoke)
            } else {
                match editor::ipc::dispatch(invoke) {
                    Ok(()) => true,
                    Err(invoke) => connections::ipc::handle(invoke, other_commands),
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| match event {
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::CloseRequested { api, .. }, .. } => {
                if label != workspace_window::MAIN && !app.state::<Sessions>().close_ssh_probes(Some(&label)) {
                    api.prevent_close();
                }
            }
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                let sessions = app.state::<Sessions>();
                if workspace_window::request_exit(app, code) {
                    api.prevent_exit();
                } else if !sessions.consume_control_exit_approval(code) && !sessions.close_ssh_probes(None) {
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Destroyed, .. } => {
                if label == "main" {
                    app.state::<rdp::ipc::Sessions>().retire();
                    app.state::<vnc::ipc::Sessions>().retire(true);
                    app.state::<ssm::target_login::TargetLogins>().cancel_all();
                }
                if let Some(registration) = app.try_state::<ssh::registration::Registration>() {
                    registration.document_changed(&label);
                }
                let sessions = app.state::<Sessions>();
                let exit_code = sessions.destroy(&label);
                if label == "main" { app.state::<ai::agent::State>().navigate(sessions.document(&label)); }
                app.state::<ai::session_selection::State>()
                    .document_changed(&label, sessions.document(&label));
                app.state::<SftpIpc>().destroy(&label);
                app.state::<LocalEditors>().destroy(&label);
                app.state::<StorageIpc>().navigate(&label);
                app.state::<VaultSession>().end_later(&label);
                if label == "main" {
                    app.state::<tunnels::ipc::TunnelTabs>().navigate(true);
                }
                // Wry는 이 콜백 뒤 마지막 창의 자동 종료 이벤트를 보낸다.
                // 명시적 종료만 재예약하고, 자동 이벤트에는 그 승인 코드를 소비시키지 않는다.
                if let Some(code) = exit_code { app.exit(code); }
            }
            tauri::RunEvent::Exit => {
                app.state::<ssm::target_login::TargetLogins>().cancel_all();
                app.state::<rdp::ipc::Sessions>().retire();
                app.state::<vnc::ipc::Sessions>().retire(true);
                app.state::<tunnels::ipc::TunnelTabs>().navigate(true);
                app.state::<LocalEditors>().destroy("main");
                app.state::<SftpIpc>().shutdown();
                app.state::<StorageIpc>().shutdown();
                tauri::async_runtime::block_on(app.state::<VaultSession>().shutdown());
                tauri::async_runtime::block_on(async { let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ai::mcp::manager().shutdown()).await; });
                app.state::<Sessions>().shutdown();
            }
            _ => {}
        });
}
