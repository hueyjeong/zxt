use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use bytes::Bytes;
use russh_sftp::protocol::{Attrs, Data, File as NameEntry, Handle, Name, Packet, Version};
use tokio::io::{self, AsyncReadExt, AsyncWriteExt};

use super::{super::*, plan};
use crate::shell_files::LocalItem;

const ROOT: &str = "/r";
// 짧은 DATA로 나눠 읽기가 이어 붙이는 위치를 확인한다.
const READ_CAP: usize = 10_000;

enum Open {
    Dir(Option<Vec<NameEntry>>),
    File(fs::File),
}

/// 원격 `/r`을 로컬 디렉터리에 대응시키는 SFTP 서버다.
struct Disk {
    root: PathBuf,
    handles: HashMap<Vec<u8>, Open>,
    next: u32,
    read_opens: usize,
}

impl Disk {
    fn local(&self, path: &str) -> PathBuf {
        let relative = path.strip_prefix(ROOT).unwrap_or_else(|| panic!("예상하지 않은 경로: {path}"));
        self.root.join(relative.trim_start_matches('/'))
    }

    fn attrs(path: &Path) -> Option<FileAttributes> {
        let meta = fs::metadata(path).ok()?;
        Some(FileAttributes {
            permissions: Some(if meta.is_dir() { 0o040755 } else { 0o100644 }),
            size: Some(meta.len()),
            ..FileAttributes::empty()
        })
    }

    fn handle(&mut self, id: u32, open: Open) -> Packet {
        self.next += 1;
        let handle = self.next.to_string();
        self.handles.insert(handle.clone().into_bytes(), open);
        Handle { id, handle: handle.as_str().into() }.into()
    }

    fn respond(&mut self, packet: Packet) -> Packet {
        let id = packet.get_request_id();
        let ok = Packet::status(id, StatusCode::Ok, "", "");
        match packet {
            Packet::Init(_) => Version::new().into(),
            Packet::RealPath(request) => {
                let path = request.path.to_str().unwrap();
                let resolved = if path == "." { ROOT } else { path };
                Name { id, files: vec![NameEntry::dummy(resolved)] }.into()
            }
            Packet::Lstat(request) => match Self::attrs(&self.local(request.path.to_str().unwrap())) {
                Some(attrs) => Attrs { id, attrs }.into(),
                None => Packet::error(id, StatusCode::NoSuchFile),
            },
            Packet::OpenDir(request) => {
                let mut files: Vec<_> = fs::read_dir(self.local(request.path.to_str().unwrap())).unwrap().map(|entry| {
                    let entry = entry.unwrap();
                    NameEntry::new(entry.file_name().to_str().unwrap(), Self::attrs(&entry.path()).unwrap())
                }).collect();
                files.sort_by_key(|file| file.filename.to_str().unwrap().to_owned());
                self.handle(id, Open::Dir(Some(files)))
            }
            Packet::ReadDir(request) => match self.handles.get_mut(request.handle.as_bytes()) {
                Some(Open::Dir(files)) => match files.take() {
                    Some(files) => Name { id, files }.into(),
                    None => Packet::error(id, StatusCode::Eof),
                },
                _ => panic!("디렉터리 핸들이 아님"),
            },
            Packet::Open(request) => {
                let path = self.local(request.filename.to_str().unwrap());
                let file = if request.pflags.bits() == OpenFlags::READ.bits() {
                    self.read_opens += 1;
                    fs::File::open(path)
                } else {
                    assert_eq!(request.pflags.bits(), (OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE).bits());
                    fs::OpenOptions::new().write(true).create(true).truncate(true).open(path)
                };
                match file {
                    Ok(file) => self.handle(id, Open::File(file)),
                    Err(_) => Packet::error(id, StatusCode::Failure),
                }
            }
            Packet::Read(request) => {
                let Some(Open::File(file)) = self.handles.get_mut(request.handle.as_bytes()) else { panic!("파일 핸들이 아님") };
                file.seek(SeekFrom::Start(request.offset)).unwrap();
                let mut data = vec![0; (request.len as usize).min(READ_CAP)];
                let count = file.read(&mut data).unwrap();
                if count == 0 {
                    return Packet::error(id, StatusCode::Eof);
                }
                data.truncate(count);
                Data { id, data }.into()
            }
            Packet::Write(request) => {
                let Some(Open::File(file)) = self.handles.get_mut(request.handle.as_bytes()) else { panic!("파일 핸들이 아님") };
                file.seek(SeekFrom::Start(request.offset)).unwrap();
                file.write_all(&request.data).unwrap();
                ok
            }
            Packet::MkDir(request) => match fs::create_dir(self.local(request.path.to_str().unwrap())) {
                Ok(()) => ok,
                Err(_) => Packet::error(id, StatusCode::Failure),
            },
            Packet::Rename(request) => {
                let (from, to) = (self.local(request.oldpath.to_str().unwrap()), self.local(request.newpath.to_str().unwrap()));
                // OpenSSH처럼 같은 이름이 있으면 거부한다.
                if to.exists() || fs::rename(from, to).is_err() { Packet::error(id, StatusCode::Failure) } else { ok }
            }
            Packet::Remove(request) => match fs::remove_file(self.local(request.filename.to_str().unwrap())) {
                Ok(()) => ok,
                Err(_) => Packet::error(id, StatusCode::Failure),
            },
            Packet::RmDir(request) => match fs::remove_dir(self.local(request.path.to_str().unwrap())) {
                Ok(()) => ok,
                Err(_) => Packet::error(id, StatusCode::Failure),
            },
            Packet::Close(request) => {
                assert!(self.handles.remove(request.handle.as_bytes()).is_some());
                ok
            }
            other => panic!("예상하지 않은 요청: {other:?}"),
        }
    }

    async fn run(mut self, mut stream: impl io::AsyncRead + io::AsyncWrite + Unpin) -> Self {
        while let Ok(len) = stream.read_u32().await {
            let mut bytes = vec![0; len as usize];
            stream.read_exact(&mut bytes).await.unwrap();
            let response = self.respond(Packet::try_from(&mut Bytes::from(bytes)).unwrap());
            stream.write_all(&Bytes::try_from(response).unwrap()).await.unwrap();
        }
        self
    }
}

async fn session(root: &Path) -> (Session, tokio::task::JoinHandle<Disk>) {
    let remote = root.join("remote");
    fs::create_dir_all(&remote).unwrap();
    let disk = Disk { root: remote, handles: HashMap::new(), next: 0, read_opens: 0 };
    let (client, server) = io::duplex(256 * 1024);
    let server = tokio::spawn(disk.run(server));
    let (stdout, stdin) = io::split(client);
    let connection = Connection::from_subsystem(plan(&root.join("trust"), "editor"), stdin, stdout, 5).await.unwrap();
    (Session::in_memory(connection), server)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|index| (index % 251) as u8).collect()
}

fn item(root: &Path, relative: &str) -> LocalItem {
    let absolute = root.join(relative);
    let meta = fs::metadata(&absolute).unwrap();
    LocalItem { absolute, relative: relative.into(), is_dir: meta.is_dir(), size: meta.len() }
}

#[tokio::test]
async fn upload_reports_top_level_conflicts_before_writing_then_overwrites_and_merges() {
    let root = tempfile::tempdir().unwrap();
    let local = root.path().join("local");
    fs::create_dir_all(local.join("폴더")).unwrap();
    let large = pattern(200_000);
    fs::write(local.join("폴더/큰.bin"), &large).unwrap();
    fs::write(local.join("b.txt"), "새 글").unwrap();
    let (mut session, _server) = session(root.path()).await;
    let remote = root.path().join("remote");
    fs::write(remote.join("b.txt"), "기존 내용이 더 김").unwrap();
    let items = [item(&local, "폴더"), item(&local, "폴더/큰.bin"), item(&local, "b.txt")];

    assert_eq!(session.upload(None, &items, false).await.unwrap(), Upload::Conflict(vec!["b.txt".into()]));
    assert!(!remote.join("폴더").exists());
    assert_eq!(fs::read_to_string(remote.join("b.txt")).unwrap(), "기존 내용이 더 김");

    let bytes = (large.len() + "새 글".len()) as u64;
    for _ in 0..2 {
        assert_eq!(session.upload(Some(ROOT), &items, true).await.unwrap(), Upload::Done { files: 2, bytes });
        assert_eq!(fs::read(remote.join("폴더/큰.bin")).unwrap(), large);
        assert_eq!(fs::read_to_string(remote.join("b.txt")).unwrap(), "새 글");
    }

    let outside = LocalItem { relative: "../밖.txt".into(), ..item(&local, "b.txt") };
    assert!(matches!(session.upload(None, &[outside], true).await, Err(Error::InvalidPath)));
    assert!(!root.path().join("밖.txt").exists());
}

#[tokio::test]
async fn tree_lists_folders_first_and_offset_reads_reuse_one_handle() {
    let root = tempfile::tempdir().unwrap();
    let (mut session, server) = session(root.path()).await;
    let remote = root.path().join("remote");
    fs::create_dir_all(remote.join("d/e")).unwrap();
    let content = pattern(100_000);
    fs::write(remote.join("d/e/f.bin"), &content).unwrap();
    fs::write(remote.join("d/g.txt"), "짧은 글").unwrap();
    fs::write(remote.join("top.txt"), "위").unwrap();

    let selected = vec![
        RemoteItem { path: "/r/d".into(), relative: "d".into(), is_dir: true, size: None },
        RemoteItem { path: "/r/top.txt".into(), relative: "top.txt".into(), is_dir: false, size: Some(3) },
    ];
    let tree = session.tree(selected).await.unwrap();
    assert_eq!(
        tree.iter().map(|item| (item.relative.as_str(), item.is_dir, item.size)).collect::<Vec<_>>(),
        [
            ("d", true, None),
            ("d\\e", true, None),
            ("d\\e\\f.bin", false, Some(content.len() as u64)),
            ("d\\g.txt", false, Some("짧은 글".len() as u64)),
            ("top.txt", false, Some(3)),
        ]
    );
    assert_eq!(tree[2].path, "/r/d/e/f.bin");

    let handle = session.open_read(&tree[2].path).await.unwrap();
    let mut read = Vec::new();
    let mut calls = 0;
    loop {
        let part = session.read_at(&handle, read.len() as u64, 1 << 20).await.unwrap();
        if part.is_empty() {
            break;
        }
        calls += 1;
        read.extend_from_slice(&part);
    }
    assert_eq!(read, content);
    assert!(calls > 1);
    assert_eq!(session.read_at(&handle, 50_000, 5).await.unwrap(), content[50_000..50_005]);
    session.close_handle(handle).await.unwrap();
    drop(session);
    let disk = server.await.unwrap();
    assert_eq!(disk.read_opens, 1);
    assert!(disk.handles.is_empty());
}

#[tokio::test]
async fn move_into_renames_under_target_and_remove_deletes_tree() {
    let root = tempfile::tempdir().unwrap();
    let (mut session, server) = session(root.path()).await;
    let remote = root.path().join("remote");
    fs::create_dir_all(remote.join("d/e")).unwrap();
    fs::write(remote.join("d/e/f.txt"), "f").unwrap();
    fs::write(remote.join("d/g.txt"), "g").unwrap();
    fs::write(remote.join("top.txt"), "위").unwrap();
    fs::write(remote.join("d/top.txt"), "겹침").unwrap();

    session.move_into(Some("/r/d"), &["/r/d/g.txt".into()]).await.unwrap();
    assert!(remote.join("d/g.txt").exists(), "같은 위치로 옮기면 그대로 둔다");
    session.move_into(None, &["/r/d/g.txt".into()]).await.unwrap();
    assert_eq!(fs::read_to_string(remote.join("g.txt")).unwrap(), "g");
    assert!(session.move_into(Some("/r/d"), &["/r/top.txt".into()]).await.is_err(), "같은 이름이 있으면 실패한다");
    assert_eq!(fs::read_to_string(remote.join("top.txt")).unwrap(), "위");

    session.remove(vec![
        RemoteItem { path: "/r/d".into(), relative: "d".into(), is_dir: true, size: None },
        RemoteItem { path: "/r/g.txt".into(), relative: "g.txt".into(), is_dir: false, size: Some(1) },
    ]).await.unwrap();
    assert!(!remote.join("d").exists() && !remote.join("g.txt").exists());
    assert!(remote.join("top.txt").exists());
    drop(session);
    server.await.unwrap();
}
