//! SFTP 패널과 OS 파일 끌어놓기·클립보드 사이의 전송 명령이다. 전송은 패널 세션을 막지 않도록 별도 세션으로 한다.

use std::{collections::HashMap, io, path::PathBuf, sync::Arc};

use russh_sftp::protocol::SftpHandle;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Webview};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::{
    shell_files::{self, VirtualEntry, VirtualSource},
    terminal::Sessions,
};

use super::{Attachment, Browser, Error, Result, SftpIpc, Slot, check_panel, sftp::{self, RemoteItem, Session, Upload}};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Source {
    Drop { token: String },
    Clipboard,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(super) enum Uploaded {
    Conflict { names: Vec<String> },
    Done { files: u64, bytes: u64 },
}

/// 명령을 보낸 패널이다. 항목 ID는 이 패널의 현재 목록에서만 찾는다.
pub(super) struct Panel {
    pub(super) webview: Webview,
    pub(super) generation: u64,
    pub(super) id: String,
    pub(super) slot: Slot,
    pub(super) token: Arc<CancellationToken>,
}

impl Panel {
    async fn browse<T>(&self, read: impl FnOnce(&Browser) -> Result<T>) -> Result<T> {
        let guard = self.slot.state.lock().await;
        self.webview.state::<SftpIpc>().current(self.webview.label(), self.generation, &self.id, &self.slot)?;
        check_panel(&self.token)?;
        let Attachment::Active(attached) = &*guard else {
            return Err(Error::Unavailable);
        };
        read(&attached.browser)
    }

    async fn connect(&self) -> Result<Session> {
        Ok(self.webview.state::<Sessions>().connect_sftp(self.webview.label(), &self.id).await?)
    }

    /// `entry`가 None이면 시작 디렉터리, 아니면 경로나 현재 목록의 폴더다.
    async fn directory(&self, entry: Option<&str>) -> Result<Option<String>> {
        self.browse(|browser| entry.map(|key| {
            browser.route.iter().find(|(id, _)| id == key).map(|(_, entry)| entry)
                .or_else(|| browser.entries.get(key))
                .filter(|entry| entry.is_directory())
                .map(|entry| entry.path().to_owned())
                .ok_or(Error::InvalidEntry)
        }).transpose()).await
    }

    /// 현재 목록에서 고른 항목이다.
    async fn selected(&self, entry_ids: &[String]) -> Result<Vec<RemoteItem>> {
        self.browse(|browser| {
            if entry_ids.is_empty() {
                return Err(Error::InvalidEntry);
            }
            entry_ids.iter().map(|key| browser.entries.get(key).map(|entry| RemoteItem {
                path: entry.path().into(),
                relative: entry.name().into(),
                is_dir: entry.is_directory(),
                size: entry.size(),
            }).ok_or(Error::InvalidEntry)).collect()
        }).await
    }

    /// 전송 세션 하나로 작업을 실행하고 닫는다. 패널이 닫히면 중단한다.
    async fn with_session<T>(&self, run: impl AsyncFnOnce(&mut Session) -> Result<T, sftp::Error>) -> Result<T> {
        let mut session = self.connect().await?;
        let result = tokio::select! {
            result = run(&mut session) => result,
            () = self.token.cancelled() => Err(sftp::Error::Disconnected),
        };
        // 결과가 정해진 뒤의 프로세스 회수 실패는 결과를 바꾸지 않는다.
        let _ = session.close().await;
        Ok(result?)
    }

    pub(super) async fn move_into(self, entry_ids: Vec<String>, target: Option<String>) -> Result<()> {
        let selected = self.selected(&entry_ids).await?;
        let target = self.directory(target.as_deref()).await?;
        let paths: Vec<String> = selected.into_iter().map(|item| item.path).collect();
        self.with_session(async |session| session.move_into(target.as_deref(), &paths).await).await
    }

    pub(super) async fn remove(self, entry_ids: Vec<String>) -> Result<()> {
        let selected = self.selected(&entry_ids).await?;
        self.with_session(async |session| session.remove(selected).await).await
    }

    pub(super) async fn upload(self, entry: Option<String>, source: Source, overwrite: bool) -> Result<Uploaded> {
        let target = self.directory(entry.as_deref()).await?;
        let paths = match &source {
            Source::Drop { token } => {
                // 충돌 확인 뒤 다시 보낸 토큰은 이미 소비됐으므로 보관한 경로를 쓴다.
                let kept = self.slot.dropped.lock().unwrap().take();
                match kept {
                    Some((kept, paths)) if &kept == token => paths,
                    _ => shell_files::take_dropped(token).await?,
                }
            }
            Source::Clipboard => shell_files::clipboard_paths()?.filter(|paths| !paths.is_empty()).ok_or(Error::ClipboardEmpty)?,
        };
        let walk = paths.clone();
        let items = tauri::async_runtime::spawn_blocking(move || shell_files::local_tree(&walk)).await.map_err(|_| Error::LocalFailure)??;
        let result = self.with_session(async |session| session.upload(target.as_deref(), &items, overwrite).await).await?;
        Ok(match result {
            Upload::Conflict(names) => {
                if let Source::Drop { token } = source {
                    *self.slot.dropped.lock().unwrap() = Some((token, paths));
                }
                Uploaded::Conflict { names }
            }
            Upload::Done { files, bytes } => Uploaded::Done { files, bytes },
        })
    }

    /// 선택 항목을 가상 파일로 클립보드에 올리거나 끌기를 시작한다.
    /// 끌기가 이 창 안에서 끝나면 놓은 위치(창 기준 물리 픽셀)를 돌려준다.
    pub(super) async fn share(self, entry_ids: Vec<String>, drag: bool) -> Result<Option<(i32, i32)>> {
        let selected = self.selected(&entry_ids).await?;
        let app = self.webview.app_handle().clone();
        let source = Arc::new(RemoteSource {
            app: app.clone(), label: self.webview.label().into(), id: self.id, selected, state: AsyncMutex::default(),
        });
        if drag {
            #[cfg(windows)]
            let window = self.webview.window().hwnd().map_err(|_| Error::Unavailable)?.0 as isize;
            // Windows 밖에서는 start_drag가 Unsupported를 돌려주므로 창 핸들이 쓰이지 않는다.
            #[cfg(not(windows))]
            let window = 0;
            if let shell_files::DragOutcome::Inside { x, y } = shell_files::start_drag(&app, source, window).await? {
                return Ok(Some((x, y)));
            }
        } else {
            // 붙여넣을 때 UI 스레드에서 목록을 펼치지 않도록 미리 준비한다.
            let mut remote = source.state.lock().await;
            source.ready(&mut remote).await?;
            drop(remote);
            shell_files::set_clipboard(&app, source).await?;
        }
        Ok(None)
    }
}

/// 원격 항목을 탐색기에 가상 파일로 공급한다. 전송 세션은 처음 필요할 때 열고 공급자가 사라지면 닫는다.
struct RemoteSource {
    app: AppHandle,
    label: String,
    id: String,
    selected: Vec<RemoteItem>,
    state: AsyncMutex<Remote>,
}

#[derive(Default)]
struct Remote {
    session: Option<Session>,
    items: Option<Vec<RemoteItem>>,
    handles: HashMap<usize, SftpHandle>,
}

impl RemoteSource {
    async fn ready(&self, remote: &mut Remote) -> Result<(), sftp::Error> {
        if remote.session.is_none() {
            remote.handles.clear();
            remote.session = Some(self.app.state::<Sessions>().connect_sftp(&self.label, &self.id).await?);
        }
        if remote.items.is_none() {
            let session = remote.session.as_mut().expect("연결된 전송 세션");
            remote.items = Some(session.tree(self.selected.clone()).await?);
        }
        Ok(())
    }

    async fn read_part(&self, remote: &mut Remote, index: usize, offset: u64, length: usize) -> Result<Vec<u8>, sftp::Error> {
        self.ready(remote).await?;
        let Remote { session: Some(session), items: Some(items), handles } = remote else {
            unreachable!("준비된 전송 세션");
        };
        let path = items.get(index).filter(|item| !item.is_dir).ok_or(sftp::Error::InvalidPath)?.path.clone();
        let handle = match handles.get(&index) {
            Some(handle) => handle.clone(),
            None => {
                let handle = session.open_read(&path).await?;
                handles.insert(index, handle.clone());
                handle
            }
        };
        let data = session.read_at(&handle, offset, length).await?;
        if data.is_empty() {
            handles.remove(&index);
            let _ = session.close_handle(handle).await;
        }
        Ok(data)
    }
}

/// 연결이 끊기면 다음 요청에서 새 세션을 연다.
fn settle<T>(remote: &mut Remote, result: Result<T, sftp::Error>) -> io::Result<T> {
    result.map_err(|error| {
        let code = Error::from(&error);
        if matches!(code, Error::Disconnected | Error::TimedOut) {
            remote.session = None;
            remote.handles.clear();
        }
        io::Error::other(format!("{code:?}"))
    })
}

impl VirtualSource for RemoteSource {
    fn entries(&self) -> io::Result<Vec<VirtualEntry>> {
        tauri::async_runtime::block_on(async {
            let mut remote = self.state.lock().await;
            let result = self.ready(&mut remote).await;
            settle(&mut remote, result)?;
            Ok(remote.items.iter().flatten().map(|item| VirtualEntry {
                path: item.relative.clone(), is_dir: item.is_dir, size: item.size,
            }).collect())
        })
    }

    fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        tauri::async_runtime::block_on(async {
            let mut remote = self.state.lock().await;
            let result = self.read_part(&mut remote, index, offset, buf.len()).await;
            let data = settle(&mut remote, result)?;
            buf[..data.len()].copy_from_slice(&data);
            Ok(data.len())
        })
    }
}

impl Drop for RemoteSource {
    fn drop(&mut self) {
        if let Some(session) = self.state.get_mut().session.take() {
            // UI 스레드를 막지 않고 런타임에서 SSH 프로세스를 회수한다.
            tauri::async_runtime::spawn(async move {
                let _ = session.close().await;
            });
        }
    }
}

/// 앞서 충돌로 보관한 놓기 경로다.
pub(super) type Dropped = std::sync::Mutex<Option<(String, Vec<PathBuf>)>>;
