//! 패널과 따로 연 전송 전용 세션의 올리기와 내려받기다. 대용량 전송이 끊기지 않도록 요청마다 제한 시간을 건다.

use std::{collections::VecDeque, task::Poll, time::Duration};

use russh_sftp::{
    client::error::Error as ProtocolError,
    protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode},
};
use tokio::io::AsyncReadExt;

use crate::shell_files::LocalItem;

use super::super::{Connection, child_path, status, valid_component, validate_absolute};
use super::{Error, Process, Result, Session};

const PART: usize = 32 * 1024;
const WINDOW: usize = 16;
/// 쓰기 조각 크기다. OpenSSH sftp-server의 요청 상한(256KiB)보다 작게 둔다.
const WRITE_PART: usize = 128 * 1024;
const TREE_LIMIT: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Upload {
    Conflict(Vec<String>),
    Done { files: u64, bytes: u64 },
}

/// 내려받을 원격 항목이다. `relative`는 `\`로 구분한 상대 경로다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteItem {
    pub(crate) path: String,
    pub(crate) relative: String,
    pub(crate) is_dir: bool,
    pub(crate) size: Option<u64>,
}

async fn step<T>(
    process: &mut Process, deadline: Duration, request: impl Future<Output = Result<T, ProtocolError>>,
) -> Result<T> {
    process.run(deadline, async { request.await.map_err(Error::from) }).await
}

impl Session {
    /// `directory`가 None이면 시작 디렉터리에 올린다. 덮어쓰지 않을 때 같은 이름이 있으면 아무것도 쓰지 않는다.
    pub(crate) async fn upload(&mut self, directory: Option<&str>, items: &[LocalItem], overwrite: bool) -> Result<Upload> {
        if items.iter().any(|item| !item.relative.split('/').all(valid_component)) {
            return Err(Error::InvalidPath);
        }
        let Self { connection, process, deadline } = self;
        let (connection, deadline) = (&*connection, *deadline);
        let target = process.run(deadline, connection.canonical(directory.unwrap_or("."))).await?;
        let destination = |item: &LocalItem| {
            let path = child_path(&target, &item.relative);
            validate_absolute(&path).map(|()| path)
        };
        if !overwrite {
            let mut names = Vec::new();
            for item in items.iter().filter(|item| !item.relative.contains('/')) {
                let path = destination(item)?;
                match step(process, deadline, connection.channel.lstat(path.as_str())).await {
                    Ok(_) => names.push(item.relative.clone()),
                    Err(Error::Protocol(error)) if status(&error, StatusCode::NoSuchFile) => (),
                    Err(error) => return Err(error),
                }
            }
            if !names.is_empty() {
                return Ok(Upload::Conflict(names));
            }
        }
        let (mut files, mut bytes) = (0, 0);
        for item in items {
            let path = destination(item)?;
            if item.is_dir {
                if let Err(error) = step(process, deadline, connection.channel.mkdir(path.as_str(), FileAttributes::empty())).await {
                    // 덮어쓰기에서는 이미 있는 폴더에 합친다.
                    let existing = step(process, deadline, connection.channel.lstat(path.as_str())).await;
                    if !existing.is_ok_and(|reply| reply.attrs.is_dir()) {
                        return Err(error);
                    }
                }
                continue;
            }
            let mut local = tokio::fs::File::open(&item.absolute).await.map_err(Error::Local)?;
            let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
            let handle = step(process, deadline, connection.channel.open(path.as_str(), flags, FileAttributes::empty())).await?.handle;
            let written = write_file(process, deadline, connection, &handle, &mut local).await;
            let closed = step(process, deadline, connection.channel.close(handle)).await;
            bytes += written?;
            closed?;
            files += 1;
        }
        Ok(Upload::Done { files, bytes })
    }

    /// 선택 항목을 하위까지 펼친다. 폴더가 파일보다 먼저 온다.
    pub(crate) async fn tree(&mut self, selected: Vec<RemoteItem>) -> Result<Vec<RemoteItem>> {
        let (mut folders, mut files) = (Vec::new(), Vec::new());
        let mut stack = selected;
        stack.reverse();
        while let Some(item) = stack.pop() {
            if folders.len() + files.len() >= TREE_LIMIT {
                return Err(Error::LimitExceeded);
            }
            if !item.is_dir {
                files.push(item);
                continue;
            }
            for entry in self.list(Some(&item.path)).await?.into_iter().rev() {
                stack.push(RemoteItem {
                    relative: format!("{}\\{}", item.relative, entry.name()),
                    path: entry.path().into(),
                    is_dir: entry.is_directory(),
                    size: entry.size(),
                });
            }
            folders.push(item);
        }
        folders.append(&mut files);
        Ok(folders)
    }

    /// 항목을 `directory`(None이면 시작 디렉터리) 아래로 옮긴다. 같은 이름이 있으면 서버가 거부한다.
    pub(crate) async fn move_into(&mut self, directory: Option<&str>, paths: &[String]) -> Result<()> {
        let Self { connection, process, deadline } = self;
        let (connection, deadline) = (&*connection, *deadline);
        let target = process.run(deadline, connection.canonical(directory.unwrap_or("."))).await?;
        for path in paths {
            let name = path.rsplit('/').next().filter(|name| valid_component(name)).ok_or(Error::InvalidPath)?;
            let destination = child_path(&target, name);
            validate_absolute(&destination)?;
            if destination != *path {
                step(process, deadline, connection.channel.rename(path.as_str(), destination.as_str())).await?;
            }
        }
        Ok(())
    }

    /// 선택 항목을 하위까지 지운다. 목록의 링크는 따라가지 않고 링크 자체를 지운다.
    pub(crate) async fn remove(&mut self, selected: Vec<RemoteItem>) -> Result<()> {
        let items = self.tree(selected).await?;
        let Self { connection, process, deadline } = self;
        // 파일을 먼저, 폴더는 깊은 것부터 지운다.
        for item in items.iter().rev() {
            let path = item.path.as_str();
            if item.is_dir {
                step(process, *deadline, connection.channel.rmdir(path)).await?;
            } else {
                step(process, *deadline, connection.channel.remove(path)).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn open_read(&mut self, path: &str) -> Result<SftpHandle> {
        let Self { connection, process, deadline } = self;
        Ok(step(process, *deadline, connection.channel.open(path, OpenFlags::READ, FileAttributes::empty())).await?.handle)
    }

    pub(crate) async fn close_handle(&mut self, handle: SftpHandle) -> Result<()> {
        let Self { connection, process, deadline } = self;
        step(process, *deadline, connection.channel.close(handle)).await.map(|_| ())
    }

    /// `offset`부터 최대 `length` 바이트를 나눠 동시에 요청한다. 빈 결과는 파일 끝이다.
    pub(crate) async fn read_at(&mut self, handle: &SftpHandle, offset: u64, length: usize) -> Result<Vec<u8>> {
        let Self { connection, process, deadline } = self;
        let wanted: Vec<_> = (0..length.min(PART * WINDOW)).step_by(PART).map(|start| (start, (length - start).min(PART))).collect();
        let requests = wanted.iter().map(|&(start, len)| connection.channel.read(handle.clone(), offset + start as u64, len as u32)).collect();
        let replies = process.run(*deadline, async { Ok(join_all(requests).await) }).await?;
        let mut data = Vec::new();
        for (&(_, len), reply) in wanted.iter().zip(replies) {
            match reply {
                Ok(reply) if reply.data.len() > len => return Err(Error::InvalidReply),
                Ok(reply) => {
                    data.extend_from_slice(&reply.data);
                    // 짧은 응답 뒤의 조각은 이어지지 않으므로 다음 호출에서 다시 읽는다.
                    if reply.data.len() < len {
                        break;
                    }
                }
                Err(error) if status(&error, StatusCode::Eof) => break,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(data)
    }
}

async fn write_file(
    process: &mut Process, deadline: Duration, connection: &Connection, handle: &SftpHandle, local: &mut tokio::fs::File,
) -> Result<u64> {
    let mut buffer = vec![0; WRITE_PART];
    let mut pending = VecDeque::new();
    let mut offset = 0;
    loop {
        let count = local.read(&mut buffer).await.map_err(Error::Local)?;
        if count == 0 {
            break;
        }
        pending.push_back(connection.channel.write_nowait(handle, offset, &buffer[..count])?);
        offset += count as u64;
        if pending.len() == WINDOW {
            step(process, deadline, pending.pop_front().expect("대기 중인 쓰기")).await?;
        }
    }
    while let Some(write) = pending.pop_front() {
        step(process, deadline, write).await?;
    }
    Ok(offset)
}

async fn join_all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut futures: Vec<_> = futures.into_iter().map(Box::pin).collect();
    let mut outputs: Vec<Option<F::Output>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut ready = true;
        for (future, output) in futures.iter_mut().zip(outputs.iter_mut()) {
            if output.is_none() {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => *output = Some(value),
                    Poll::Pending => ready = false,
                }
            }
        }
        if ready { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
    outputs.into_iter().map(|output| output.expect("완료된 요청")).collect()
}
