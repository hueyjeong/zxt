use tauri::{
    AppHandle, Manager, Runtime,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

use crate::workspace_window::{self, MAIN};

const ID: &str = "main";
#[cfg(any(test, target_os = "linux"))]
const LIBRARIES: [&str; 2] = ["libayatana-appindicator3.so.1", "libappindicator3.so.1"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CloseAction {
    Hide,
    Close,
}

pub(crate) fn close_action(tray: bool) -> CloseAction {
    if tray { CloseAction::Hide } else { CloseAction::Close }
}

pub(crate) fn installed<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.tray_by_id(ID).is_some()
}

pub(crate) fn show_main<R: Runtime>(app: &AppHandle<R>) -> bool {
    let Some(main) = app.get_webview_window(MAIN) else { return false; };
    let _ = main.show();
    let _ = main.unminimize();
    let _ = main.set_focus();
    true
}

pub(crate) fn install(app: &AppHandle) {
    if !available() {
        return;
    }
    let result = (|| {
        let open = MenuItem::with_id(app, "open", "열기", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "종료", true, None::<&str>)?;
        let mut tray = TrayIconBuilder::with_id(ID)
            .tooltip("ZXT")
            .menu(&Menu::with_items(app, &[&open, &quit])?)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id().as_ref() {
                "open" => { show_main(app); }
                "quit" => { workspace_window::request_exit(app, Some(0)); }
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                    show_main(tray.app_handle());
                }
            });
        if let Some(icon) = app.default_window_icon() {
            tray = tray.icon(icon.clone());
        }
        tray.build(app).map(drop)
    })();
    if let Err(error) = result {
        eprintln!("트레이 생성 실패: {error}");
    }
}

#[cfg(windows)]
fn available() -> bool { true }

// 표시 영역 라이브러리나 감시자가 없으면 트레이 생성이 패닉하므로 미리 확인한다.
#[cfg(target_os = "linux")]
fn available() -> bool {
    // SAFETY: 라이브러리를 열었다 닫기만 하고 심볼은 호출하지 않는다.
    loadable(&LIBRARIES, |name| unsafe { libloading::Library::new(name) }.is_ok(), watcher_owned)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn available() -> bool { false }

#[cfg(any(test, target_os = "linux"))]
fn loadable(libraries: &[&str], open: impl Fn(&str) -> bool, watcher: impl FnOnce() -> bool) -> bool {
    libraries.iter().any(|name| open(name)) && watcher()
}

#[cfg(target_os = "linux")]
fn watcher_owned() -> bool {
    let Ok(connection) = dbus::blocking::SyncConnection::new_session() else { return false; };
    let bus = connection.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", std::time::Duration::from_secs(2));
    let reply: Result<(bool,), dbus::Error> =
        bus.method_call("org.freedesktop.DBus", "NameHasOwner", ("org.kde.StatusNotifierWatcher",));
    matches!(reply, Ok((true,)))
}

#[cfg(test)]
mod tests;
