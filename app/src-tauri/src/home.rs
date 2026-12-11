//! ZXT 파일 위치를 한 곳에서 계산한다. 위치를 바꾸는 환경 변수는 두지 않는다. 시험은 경로를 인자로 넣는다.

use std::path::PathBuf;

/// 사용자가 직접 편집하거나 가져다 놓는 파일의 위치(`~/.zxt`)다.
pub(crate) fn zxt_home() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".zxt"))
}

/// 앱이 쓰는 파일의 위치다. Tauri `app_config_dir()`와 같은 경로를 앱 핸들 없이 계산한다.
pub(crate) fn app_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|config| config.join(env!("ZXT_APP_IDENTIFIER")))
}

/// OS의 여는 프로그램(Windows `explorer.exe`, macOS `open`, Linux `xdg-open`)에 대상 하나를 넘긴 명령이다.
pub(crate) fn opener(target: &std::ffi::OsStr) -> std::io::Result<tokio::process::Command> {
    #[cfg(windows)]
    let program = {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = [0u16; 260];
        // 길이는 UTF-16 코드 단위다. 버퍼를 넘는 경로는 거부한다.
        let len = unsafe { windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 || len >= buf.len() { return Err(std::io::ErrorKind::NotFound.into()); }
        PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])).join("explorer.exe")
    };
    #[cfg(target_os = "macos")]
    let program = "/usr/bin/open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let program = "/usr/bin/xdg-open";
    let mut command = tokio::process::Command::new(program);
    command.arg(target).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    Ok(command)
}

/// 대상을 OS의 여는 프로그램으로 연다.
/// 창이 닫힐 때까지 돌아오지 않는 여는 프로그램이 있어 기다리지 않는다. 끝난 자식은 tokio가 회수한다.
/// explorer.exe는 성공해도 1로 끝날 수 있어 종료 코드도 보지 않는다.
pub(crate) fn open_with_os(target: &std::ffi::OsStr) -> std::io::Result<()> {
    opener(target)?.spawn().map(drop)
}
