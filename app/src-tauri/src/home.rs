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
