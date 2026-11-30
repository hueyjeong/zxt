use std::cell::RefCell;

use tauri::{WebviewWindowBuilder, test};

use super::*;

#[test]
fn close_hides_only_with_a_tray() {
    assert_eq!(close_action(true), CloseAction::Hide);
    assert_eq!(close_action(false), CloseAction::Close);
}

#[test]
fn missing_linux_libraries_skip_the_tray_without_asking_the_watcher() {
    let tried = RefCell::new(Vec::new());
    let open = |name: &str| { tried.borrow_mut().push(name.to_owned()); false };
    assert!(!loadable(&LIBRARIES, open, || panic!("라이브러리가 없으면 감시자를 확인하지 않습니다")));
    assert_eq!(*tried.borrow(), LIBRARIES);
}

#[test]
fn the_tray_needs_a_library_and_a_watcher() {
    assert!(loadable(&LIBRARIES, |name| name == LIBRARIES[1], || true));
    assert!(!loadable(&LIBRARIES, |_| true, || false));
}

#[test]
fn show_main_succeeds_only_with_a_main_window() {
    let app = test::mock_builder().build(test::mock_context(test::noop_assets())).unwrap();
    assert!(!show_main(app.handle()));
    assert!(!installed(app.handle()));
    let main = WebviewWindowBuilder::new(&app, MAIN, Default::default()).build().unwrap();
    main.hide().unwrap();
    assert!(show_main(app.handle()));
    assert!(main.is_visible().unwrap());
}
