use super::*;

fn service(name: &str) -> String {
    format!("{name}-{}", std::process::id())
}

#[test]
fn development_builds_use_a_separate_service() {
    assert_eq!(SERVICE, if cfg!(debug_assertions) { "app-dev" } else { "app" });
}

#[test]
fn classify_separates_in_use_from_other_errors() {
    #[cfg(unix)]
    let in_use = io::Error::from(io::ErrorKind::WouldBlock);
    #[cfg(windows)]
    let in_use = io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32);
    assert!(matches!(classify(Err(in_use)), Bind::InUse));
    assert!(matches!(classify(Err(io::ErrorKind::NotFound.into())), Bind::Failed(_)));
    assert!(matches!(classify(Err(io::ErrorKind::InvalidInput.into())), Bind::Failed(_)));
    assert!(matches!(bind("잘못된 이름"), Bind::Failed(error) if error.kind() == io::ErrorKind::InvalidInput));
}

#[tokio::test]
async fn a_second_bind_of_the_same_service_is_in_use() {
    let name = service("single-test");
    let Bind::Bound(first) = bind(&name) else { panic!("첫 bind가 실패했습니다") };
    let second = Endpoint::for_service(&name).and_then(|endpoint| Listener::bind(&endpoint));
    assert!(matches!(classify(second), Bind::InUse));
    drop(first);
    assert!(matches!(bind(&name), Bind::Bound(_)));
}
