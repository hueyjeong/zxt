//! OS 파일 끌어놓기·클립보드와 앱 사이의 공용 계층이다.
//! - 웹뷰에 놓인 로컬 파일의 실제 경로 받기(`take_dropped`)
//! - Windows 클립보드에 복사된 로컬 파일 경로 읽기(`clipboard_paths`)
//! - 원격 파일을 가상 파일로 클립보드에 올리거나 끌어내기(`set_clipboard`, `start_drag`)
//! - 로컬 경로 목록을 상대 경로가 붙은 항목으로 펼치기(`local_tree`)

use std::{fs, io, path::PathBuf, sync::Arc};

use tauri::{AppHandle, Runtime};

#[cfg(windows)]
mod win;

/// 한 번에 펼칠 수 있는 로컬 항목 수의 상한이다.
const MAX_LOCAL_ITEMS: usize = 100_000;

/// 가상 파일 목록의 한 항목이다. `path`는 `\`로 구분한 상대 경로이고 폴더는 파일보다 먼저 온다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VirtualEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

/// 가상 파일의 내용 공급자다. 메서드는 UI 스레드에서 동기로 불리므로 한 번에 짧게 끝나야 한다.
pub(crate) trait VirtualSource: Send + Sync + 'static {
    /// 탐색기가 목록을 처음 요청할 때 한 번 불린다. 결과는 호출자가 보관한다.
    fn entries(&self) -> std::io::Result<Vec<VirtualEntry>>;
    /// `index`번 항목의 `offset`부터 최대 `buf.len()` 바이트를 읽는다. 0은 파일 끝이다.
    fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("이 플랫폼에서는 지원하지 않습니다")]
    Unsupported,
    #[error("놓은 파일 경로를 받지 못했습니다")]
    DropMissing,
    #[error("클립보드 작업 실패: {0}")]
    Clipboard(String),
    #[error("끌어놓기 실패: {0}")]
    Drag(String),
    #[error("로컬 파일 읽기 실패: {0}")]
    Io(#[from] std::io::Error),
}

/// 끌어놓기 결과다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragOutcome {
    Copied,
    Cancelled,
    /// 끌기를 시작한 창 안에서 놓았다. 좌표는 창 클라이언트 기준 물리 픽셀이다.
    Inside { x: i32, y: i32 },
}

/// 로컬 경로를 펼친 한 항목이다. `relative`는 `/`로 구분하며 놓인 항목의 이름부터 시작한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalItem {
    pub absolute: PathBuf,
    pub relative: String,
    pub is_dir: bool,
    pub size: u64,
}

/// 웹뷰 준비 시 놓인 파일 경로를 받는 처리기를 등록한다.
pub(crate) fn plugin<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("shell-files")
        .on_webview_ready(|webview| {
            #[cfg(windows)]
            if let Err(error) = webview.with_webview(win::register_drop_handler) {
                eprintln!("놓은 파일 처리기 등록 실패: {error}");
            }
            #[cfg(not(windows))]
            let _ = webview;
        })
        .build()
}

#[cfg(any(windows, test))]
mod dropped {
    use std::{
        path::PathBuf,
        sync::{Mutex, PoisonError},
        time::{Duration, Instant},
    };

    /// 토큰 하나에 보관하는 경로 수의 상한이다.
    pub(super) const MAX_PATHS: usize = 4096;
    const TTL: Duration = Duration::from_secs(30);

    struct Dropped {
        token: String,
        at: Instant,
        paths: Vec<PathBuf>,
    }

    static DROPPED: Mutex<Vec<Dropped>> = Mutex::new(Vec::new());

    /// `{"zxtDrop":"<토큰>"}` 형태의 메시지에서만 토큰을 꺼낸다.
    pub(super) fn token(message: &str) -> Option<String> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Message {
            #[serde(rename = "zxtDrop")]
            token: String,
        }
        let token = serde_json::from_str::<Message>(message).ok()?.token;
        let valid = !token.is_empty() && token.len() <= 64 && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        valid.then_some(token)
    }

    pub(super) fn store(token: String, mut paths: Vec<PathBuf>) {
        paths.truncate(MAX_PATHS);
        let mut dropped = DROPPED.lock().unwrap_or_else(PoisonError::into_inner);
        dropped.retain(|item| item.at.elapsed() < TTL && item.token != token);
        dropped.push(Dropped { token, at: Instant::now(), paths });
    }

    pub(super) fn take(token: &str) -> Option<Vec<PathBuf>> {
        let mut dropped = DROPPED.lock().unwrap_or_else(PoisonError::into_inner);
        dropped.retain(|item| item.at.elapsed() < TTL);
        let index = dropped.iter().position(|item| item.token == token)?;
        Some(dropped.swap_remove(index).paths)
    }
}

/// 프런트가 `postMessageWithAdditionalObjects`로 보낸 `token`의 경로를 기다려 가져간다.
pub(crate) async fn take_dropped(token: &str) -> Result<Vec<PathBuf>, Error> {
    #[cfg(not(windows))]
    {
        let _ = token;
        Err(Error::Unsupported)
    }
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};
        // 웹 메시지와 명령 호출은 다른 경로로 오므로 메시지가 늦게 도착할 수 있다.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(paths) = dropped::take(token) {
                return if paths.is_empty() { Err(Error::DropMissing) } else { Ok(paths) };
            }
            if Instant::now() >= deadline {
                return Err(Error::DropMissing);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// 클립보드에 로컬 파일 목록(CF_HDROP)이 있으면 경로를 돌려준다.
pub(crate) fn clipboard_paths() -> Result<Option<Vec<PathBuf>>, Error> {
    #[cfg(windows)]
    return win::clipboard_paths();
    #[cfg(not(windows))]
    Err(Error::Unsupported)
}

/// 가상 파일을 클립보드에 올린다. 탐색기에서 붙여넣으면 `source`에서 내용을 읽는다.
pub(crate) async fn set_clipboard<R: Runtime>(app: &AppHandle<R>, source: Arc<dyn VirtualSource>) -> Result<(), Error> {
    #[cfg(windows)]
    return win::set_clipboard(app, source).await;
    #[cfg(not(windows))]
    {
        let _ = (app, source);
        Err(Error::Unsupported)
    }
}

/// 마우스 버튼이 눌린 동안 호출하면 가상 파일 끌어놓기를 시작하고 놓일 때까지 기다린다.
/// `window`(HWND) 안에서 놓으면 내용을 넘기지 않고 놓은 위치를 돌려준다.
pub(crate) async fn start_drag<R: Runtime>(app: &AppHandle<R>, source: Arc<dyn VirtualSource>, window: isize) -> Result<DragOutcome, Error> {
    #[cfg(windows)]
    return win::start_drag(app, source, window).await;
    #[cfg(not(windows))]
    {
        let _ = (app, source, window);
        Err(Error::Unsupported)
    }
}

/// 경로 목록을 폴더 먼저, 하위 항목까지 펼친다. 심볼릭 링크는 따라가지 않는다.
pub(crate) fn local_tree(paths: &[PathBuf]) -> Result<Vec<LocalItem>, Error> {
    let mut items = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("이름이 없는 경로입니다: {}", path.display())))?;
        let mut stack = vec![(path.clone(), name.to_string_lossy().into_owned())];
        while let Some((absolute, relative)) = stack.pop() {
            let metadata = fs::symlink_metadata(&absolute)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if items.len() >= MAX_LOCAL_ITEMS {
                return Err(io::Error::other(format!("항목이 {MAX_LOCAL_ITEMS}개를 넘습니다")).into());
            }
            let is_dir = metadata.is_dir();
            if is_dir {
                let mut children = fs::read_dir(&absolute)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
                children.sort();
                // 스택에서 이름순으로 꺼내도록 거꾸로 넣는다.
                for child in children.into_iter().rev() {
                    stack.push((absolute.join(&child), format!("{relative}/{}", child.to_string_lossy())));
                }
            }
            items.push(LocalItem { absolute, relative, is_dir, size: if is_dir { 0 } else { metadata.len() } });
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_dir(target: &std::path::Path, link: &std::path::Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(target, link).is_err() {
            // 개발자 모드가 아니면 심볼릭 링크 권한이 없으므로 권한이 필요 없는 정션을 만든다.
            let output = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
    }

    #[test]
    fn local_tree_lists_folders_first_with_relative_paths_and_skips_links() {
        let temp = tempfile::tempdir().unwrap();
        let top = temp.path().join("top");
        fs::create_dir_all(top.join("a")).unwrap();
        fs::write(top.join("a").join("c.txt"), b"c").unwrap();
        fs::write(top.join("b.txt"), b"bbb").unwrap();
        link_dir(&top.join("a"), &top.join("link"));
        let single = temp.path().join("single.txt");
        fs::write(&single, b"12345").unwrap();

        let items = local_tree(&[top.clone(), top.join("link"), single.clone()]).unwrap();
        let summary: Vec<_> = items.iter().map(|item| (item.relative.as_str(), item.is_dir, item.size)).collect();
        assert_eq!(
            summary,
            [("top", true, 0), ("top/a", true, 0), ("top/a/c.txt", false, 1), ("top/b.txt", false, 3), ("single.txt", false, 5)]
        );
        assert_eq!(items[2].absolute, top.join("a").join("c.txt"));
        assert_eq!(items[4].absolute, single);
    }

    #[test]
    fn local_tree_reports_missing_paths() {
        let temp = tempfile::tempdir().unwrap();
        assert!(matches!(local_tree(&[temp.path().join("missing")]), Err(Error::Io(_))));
    }

    #[test]
    fn drop_messages_need_exact_shape_and_expire_after_take() {
        assert_eq!(dropped::token(r#"{"zxtDrop":"a1-b2"}"#).as_deref(), Some("a1-b2"));
        for rejected in [r#"{"zxtDrop":""}"#, r#"{"zxtDrop":"a/b"}"#, r#"{"zxtDrop":"a","cmd":"x"}"#, r#"{"cmd":"x"}"#, "zxtDrop", r#"{"zxtDrop":1}"#] {
            assert_eq!(dropped::token(rejected), None, "{rejected}");
        }
        let many: Vec<PathBuf> = (0..dropped::MAX_PATHS + 5).map(|i| PathBuf::from(format!("C:/f{i}"))).collect();
        dropped::store("tok-test".into(), many);
        assert_eq!(dropped::take("tok-test").map(|paths| paths.len()), Some(dropped::MAX_PATHS));
        assert_eq!(dropped::take("tok-test"), None);
    }
}
