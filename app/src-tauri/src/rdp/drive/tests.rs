use std::path::Path;

use ironrdp::rdpdr::pdu::efs::{
    DesiredAccess, DeviceCloseRequest, DeviceWriteRequest, FileEndOfFileInformation, MajorFunction, MinorFunction,
    ServerDriveNotifyChangeDirectoryRequest, ServerDriveSetInformationRequest, SharedAccess,
};

use super::*;

const GENERIC_READ: u32 = 0x8000_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;

/// `top/a/c.txt`("hello"), `top/b.txt`, `single.txt`를 펼친 항목이다.
fn tree(root: &Path) -> Vec<LocalItem> {
    let top = root.join("top");
    fs::create_dir_all(top.join("a")).unwrap();
    fs::write(top.join("a").join("c.txt"), b"hello").unwrap();
    fs::write(top.join("b.txt"), b"bb").unwrap();
    fs::write(root.join("single.txt"), b"1").unwrap();
    crate::shell_files::local_tree(&[top, root.join("single.txt")]).unwrap()
}

fn rdpdr_header(packet: u16) -> Vec<u8> {
    [0x4472_u16, packet].iter().flat_map(|value| value.to_le_bytes()).collect()
}

fn logged_on() -> Redirect {
    let mut redirect = channel();
    assert!(redirect.process(&rdpdr_header(0x554C)).unwrap().is_empty());
    redirect
}

fn device_reply(redirect: &mut Redirect, device_id: u32, status: u32) {
    let mut pdu = rdpdr_header(0x6472);
    pdu.extend(device_id.to_le_bytes());
    pdu.extend(status.to_le_bytes());
    assert!(redirect.process(&pdu).unwrap().is_empty());
}

fn encoded(message: &SvcMessage) -> Vec<u8> {
    message.encode_unframed_pdu().unwrap()
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// 장치 I/O 응답의 상태와 그 뒤 바이트다.
fn completion(message: Option<SvcMessage>) -> (u32, Vec<u8>) {
    let bytes = encoded(&message.expect("응답이 있어야 한다"));
    assert_eq!(&bytes[..4], rdpdr_header(0x4943).as_slice(), "장치 I/O 완료 PDU");
    (u32_at(&bytes, 12), bytes[16..].to_vec())
}

fn io(file_id: u32, major_function: MajorFunction) -> DeviceIoRequest {
    DeviceIoRequest { device_id: 1, file_id, completion_id: 7, major_function, minor_function: MinorFunction::from(0) }
}

fn create(path: &str, access: u32, disposition: CreateDisposition, options: CreateOptions) -> ServerDriveIoRequest {
    ServerDriveIoRequest::ServerCreateDriveRequest(DeviceCreateRequest {
        device_io_request: io(0, MajorFunction::Create),
        desired_access: DesiredAccess::from_bits_retain(access),
        allocation_size: 0,
        file_attributes: FileAttributes::empty(),
        shared_access: SharedAccess::FILE_SHARE_READ,
        create_disposition: disposition,
        create_options: options,
        path: path.into(),
    })
}

fn open_read(drive: &mut Drive, path: &str) -> (u32, u32) {
    let (status, rest) = completion(drive.serve(create(path, GENERIC_READ | SYNCHRONIZE, CreateDisposition::FILE_OPEN, CreateOptions::empty())));
    (status, u32_at(&rest, 0))
}

fn list(drive: &mut Drive, file_id: u32, path: &str) -> Vec<String> {
    let mut names = Vec::new();
    for initial_query in [1].into_iter().chain(std::iter::repeat(0)) {
        let request = ServerDriveQueryDirectoryRequest {
            device_io_request: io(file_id, MajorFunction::DirectoryControl),
            file_info_class_lvl: FileInformationClassLevel::FILE_NAMES_INFORMATION,
            initial_query,
            path: path.into(),
        };
        let (status, rest) = completion(drive.serve(ServerDriveIoRequest::ServerDriveQueryDirectoryRequest(request)));
        if status == u32::from(NtStatus::NO_MORE_FILES) {
            return names;
        }
        assert_eq!(status, 0);
        // Length, NextEntryOffset, FileIndex, FileNameLength, FileName 순이다.
        let length = u32_at(&rest, 12) as usize;
        let units: Vec<u16> = rest[16..16 + length].chunks(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        names.push(String::from_utf16(&units).unwrap());
    }
    unreachable!()
}

/// 로그온한 채널에 드라이브를 붙이고 서버가 받아들인 상태다.
fn ready(items: &[LocalItem]) -> Redirect {
    let mut redirect = logged_on();
    let (shared, _) = share(&mut redirect, items, Instant::now());
    assert_eq!(shared, Shared::Pending);
    device_reply(&mut redirect, 1, 0);
    redirect
}

#[test]
fn drive_serves_only_announced_items_and_refuses_changes() {
    let temp = tempfile::tempdir().unwrap();
    let items = tree(temp.path());
    let mut redirect = ready(&items);
    let drive = drive(&mut redirect);

    let (status, root) = open_read(drive, "");
    assert_eq!(status, 0);
    assert_eq!(list(drive, root, "\\*"), ["top", "single.txt"]);
    assert_eq!(list(drive, root, "\\top\\*.TXT"), ["b.txt"]);
    assert_eq!(list(drive, root, "\\top\\a\\*"), ["c.txt"]);
    assert!(list(drive, root, "\\..\\*").is_empty(), "알린 항목 밖은 목록에 없다");

    let (status, file) = open_read(drive, "\\TOP\\a\\c.txt");
    assert_eq!(status, 0);
    let read = |drive: &mut Drive, file_id, offset, length| {
        let request = DeviceReadRequest { device_io_request: io(file_id, MajorFunction::Read), length, offset };
        let (status, rest) = completion(drive.serve(ServerDriveIoRequest::DeviceReadRequest(request)));
        (status, rest[4..4 + u32_at(&rest, 0) as usize].to_vec())
    };
    assert_eq!(read(drive, file, 1, 3), (0, b"ell".to_vec()));
    assert_eq!(read(drive, file, 9, 3), (0, Vec::new()), "파일 끝 뒤는 빈 읽기다");
    assert_eq!(read(drive, root, 0, 3).0, u32::from(NtStatus::ACCESS_DENIED), "폴더는 읽지 않는다");

    let info = |drive: &mut Drive, file_info_class_lvl| {
        let request = ServerDriveQueryInformationRequest { device_io_request: io(file, MajorFunction::QueryInformation), file_info_class_lvl };
        completion(drive.serve(ServerDriveIoRequest::ServerDriveQueryInformationRequest(request)))
    };
    let (status, standard) = info(drive, FileInformationClassLevel::FILE_STANDARD_INFORMATION);
    assert_eq!((status, i64::from_le_bytes(standard[12..20].try_into().unwrap())), (0, 5), "EndOfFile");
    let (status, basic) = info(drive, FileInformationClassLevel::FILE_BASIC_INFORMATION);
    assert_eq!((status, u32_at(&basic, 36)), (0, FileAttributes::FILE_ATTRIBUTE_ARCHIVE.bits()));
    let volume = ServerDriveQueryVolumeInformationRequest {
        device_io_request: io(file, MajorFunction::QueryVolumeInformation),
        fs_info_class_lvl: FileSystemInformationClassLevel::FILE_FS_ATTRIBUTE_INFORMATION,
    };
    let (status, attributes) = completion(drive.serve(ServerDriveIoRequest::ServerDriveQueryVolumeInformationRequest(volume)));
    assert_eq!(status, 0);
    assert_ne!(u32_at(&attributes, 4) & FileSystemAttributes::FILE_READ_ONLY_VOLUME.bits(), 0);

    let denied = u32::from(NtStatus::ACCESS_DENIED);
    let write = DeviceWriteRequest { device_io_request: io(file, MajorFunction::Write), offset: 0, write_data: b"x".to_vec() };
    assert_eq!(completion(drive.serve(ServerDriveIoRequest::DeviceWriteRequest(write))).0, denied);
    let set = ServerDriveSetInformationRequest {
        device_io_request: io(file, MajorFunction::SetInformation),
        set_buffer: FileInformationClass::EndOfFile(FileEndOfFileInformation { end_of_file: 0 }),
    };
    assert_eq!(completion(drive.serve(ServerDriveIoRequest::ServerDriveSetInformationRequest(set))).0, denied);
    let attempt = |drive: &mut Drive, path, access, disposition, options| completion(drive.serve(create(path, access, disposition, options))).0;
    assert_eq!(attempt(drive, "\\new.txt", GENERIC_READ, CreateDisposition::FILE_CREATE, CreateOptions::empty()), denied);
    assert_eq!(attempt(drive, "\\single.txt", GENERIC_READ, CreateDisposition::FILE_OVERWRITE_IF, CreateOptions::empty()), denied);
    assert_eq!(attempt(drive, "\\single.txt", 0x4000_0000, CreateDisposition::FILE_OPEN, CreateOptions::empty()), denied, "GENERIC_WRITE");
    assert_eq!(attempt(drive, "\\single.txt", 0x0001_0000, CreateDisposition::FILE_OPEN, CreateOptions::empty()), denied, "DELETE");
    assert_eq!(attempt(drive, "\\single.txt", GENERIC_READ, CreateDisposition::FILE_OPEN, CreateOptions::FILE_DELETE_ON_CLOSE), denied);
    assert_eq!(attempt(drive, "\\missing.txt", GENERIC_READ, CreateDisposition::FILE_OPEN_IF, CreateOptions::empty()), denied, "없는 항목 만들기");
    for escape in ["\\top\\..\\single.txt", "\\..\\x", "\\top\\a\\c.txt:stream", "\\C:\\Windows", "\\top/a"] {
        assert_eq!(attempt(drive, escape, GENERIC_READ, CreateDisposition::FILE_OPEN, CreateOptions::empty()), denied, "{escape}");
    }
    assert_eq!(attempt(drive, "\\missing.txt", GENERIC_READ, CreateDisposition::FILE_OPEN, CreateOptions::empty()), OBJECT_NAME_NOT_FOUND);
    assert_eq!(attempt(drive, "\\top", GENERIC_READ, CreateDisposition::FILE_OPEN, CreateOptions::FILE_NON_DIRECTORY_FILE), FILE_IS_A_DIRECTORY);
    assert_eq!(attempt(drive, "\\single.txt", GENERIC_READ, CreateDisposition::FILE_OPEN, CreateOptions::FILE_DIRECTORY_FILE), u32::from(NtStatus::NOT_A_DIRECTORY));

    let notify = ServerDriveNotifyChangeDirectoryRequest { device_io_request: io(root, MajorFunction::DirectoryControl), watch_tree: 0, completion_filter: 0 };
    assert!(drive.serve(ServerDriveIoRequest::ServerDriveNotifyChangeDirectoryRequest(notify)).is_none());
    let close = |drive: &mut Drive, file_id| completion(drive.serve(ServerDriveIoRequest::DeviceCloseRequest(DeviceCloseRequest { device_io_request: io(file_id, MajorFunction::Close) }))).0;
    assert_eq!(close(drive, file), 0);
    assert_eq!(close(drive, file), INVALID_HANDLE);
    assert_eq!(read(drive, file, 0, 1).0, INVALID_HANDLE);
}

/// 보낼 메시지가 없는 결과의 상태다.
fn quiet(result: (Shared, Vec<SvcMessage>)) -> Shared {
    assert!(result.1.is_empty(), "보낼 PDU가 없어야 한다");
    result.0
}

fn idle(result: (Vec<SvcMessage>, bool)) -> bool {
    result.0.is_empty() && !result.1
}

fn announced_device(message: &SvcMessage) -> u32 {
    let bytes = encoded(message);
    assert_eq!(&bytes[..4], rdpdr_header(0x4441).as_slice(), "DEVICELIST_ANNOUNCE");
    assert_eq!((u32_at(&bytes, 4), u32_at(&bytes, 8)), (1, 8), "장치 하나, 파일 시스템");
    assert_eq!((u32_at(&bytes, 24), &bytes[28..32]), (4, b"ZXT\0".as_slice()), "같은 드라이브 이름");
    u32_at(&bytes, 12)
}

fn removed_device(message: &SvcMessage) -> u32 {
    let bytes = encoded(message);
    assert_eq!(&bytes[..4], rdpdr_header(0x444D).as_slice(), "DEVICELIST_REMOVE");
    assert_eq!(u32_at(&bytes, 4), 1);
    u32_at(&bytes, 8)
}

/// 서버가 보내는 장치 I/O 요청(열기, 닫기) 바이트다.
fn irp(device_id: u32, file_id: u32, major: u32, body: &[u8]) -> Vec<u8> {
    let mut pdu = rdpdr_header(0x4952);
    for field in [device_id, file_id, 9, major, 0] {
        pdu.extend(field.to_le_bytes());
    }
    pdu.extend_from_slice(body);
    pdu
}

fn create_body(path: &str) -> Vec<u8> {
    let name: Vec<u8> = path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let mut body = Vec::new();
    body.extend(GENERIC_READ.to_le_bytes());
    body.extend(0_u64.to_le_bytes());
    for field in [0_u32, 1, 1, 0, name.len() as u32] {
        body.extend(field.to_le_bytes());
    }
    body.extend(name);
    body
}

#[test]
fn drive_is_announced_on_paste_reused_replaced_and_removed_after_idle() {
    let temp = tempfile::tempdir().unwrap();
    let items = tree(temp.path());
    let now = Instant::now();

    let mut redirect = channel();
    assert_eq!(quiet(share(&mut redirect, &items, now)), Shared::Unavailable, "로그온 전에는 붙이지 않는다");
    let mut redirect = logged_on();
    let (shared, messages) = share(&mut redirect, &items, now);
    assert_eq!(shared, Shared::Pending);
    assert_eq!(messages.len(), 1);
    assert_eq!(announced_device(&messages[0]), 1);
    assert_eq!(deadline(&mut redirect), Some(now + DRIVE_WAIT));
    device_reply(&mut redirect, 1, 0);
    let paths = vec!["\\\\tsclient\\ZXT\\top".to_owned(), "\\\\tsclient\\ZXT\\single.txt".to_owned()];
    assert_eq!(status(&mut redirect), Shared::Ready(paths.clone()));
    assert_eq!(quiet(share(&mut redirect, &items, now)), Shared::Ready(paths), "같은 내용이면 다시 알리지 않는다");

    // 서버 요청 바이트가 채널을 거쳐 드라이브에 닿고, 열린 핸들이 있으면 떼지 않는다.
    let replies = redirect.process(&irp(1, 0, 0, &create_body("\\top\\b.txt"))).unwrap();
    let (status_code, rest) = completion(replies.into_iter().next());
    assert_eq!(status_code, 0);
    let file_id = u32_at(&rest, 0);
    assert_eq!(deadline(&mut redirect), None);
    assert!(idle(expire(&mut redirect, now + IDLE * 4)));
    let replies = redirect.process(&irp(1, file_id, 2, &[0; 32])).unwrap();
    assert_eq!(completion(replies.into_iter().next()).0, 0);
    let idle_at = deadline(&mut redirect).expect("핸들이 모두 닫히면 쉬는 시간을 잰다");
    assert!(idle_at >= now + IDLE);
    assert!(idle(expire(&mut redirect, idle_at - Duration::from_millis(1))));
    let (messages, detached) = expire(&mut redirect, idle_at);
    assert!(detached);
    assert_eq!(removed_device(&messages[0]), 1);
    assert_eq!(status(&mut redirect), Shared::Unavailable);
    assert!(redirect.process(&irp(1, 0, 0, &create_body("\\top"))).unwrap().is_empty(), "뗀 장치 요청은 무시한다");

    // 다시 붙이면 같은 이름, 새 장치 번호다. 내용이 바뀌면 앞 장치를 먼저 뗀다.
    let (_, messages) = share(&mut redirect, &items, now);
    assert_eq!(announced_device(&messages[0]), 2);
    let (shared, messages) = share(&mut redirect, &items[4..], now);
    assert_eq!(shared, Shared::Pending);
    assert_eq!((removed_device(&messages[0]), announced_device(&messages[1])), (2, 3));
    assert_eq!(detach(&mut redirect).iter().map(removed_device).collect::<Vec<_>>(), [3], "세션을 끝낼 때 뗀다");
}

#[test]
fn refused_or_silent_server_disables_the_drive_for_the_session() {
    let temp = tempfile::tempdir().unwrap();
    let items = tree(temp.path());
    let now = Instant::now();
    let mut redirect = logged_on();
    share(&mut redirect, &items, now);
    device_reply(&mut redirect, 1, u32::from(NtStatus::ACCESS_DENIED));
    assert_eq!(status(&mut redirect), Shared::Unavailable);
    assert_eq!(quiet(share(&mut redirect, &items[4..], now)), Shared::Unavailable);

    let mut redirect = logged_on();
    share(&mut redirect, &items, now);
    assert!(idle(expire(&mut redirect, now + DRIVE_WAIT)));
    assert_eq!(status(&mut redirect), Shared::Unavailable);
    assert_eq!(quiet(share(&mut redirect, &items, now)), Shared::Unavailable);
    let (status_code, _) = completion(drive(&mut redirect).serve(create("", GENERIC_READ, CreateDisposition::FILE_OPEN, CreateOptions::empty())));
    assert_eq!(status_code, u32::from(NtStatus::ACCESS_DENIED), "받아들여지지 않은 드라이브는 열지 않는다");
}

#[test]
fn undecodable_requests_are_answered_without_ending_the_session() {
    let temp = tempfile::tempdir().unwrap();
    let mut redirect = ready(&tree(temp.path()));
    // IRP_MJ_SET_VOLUME_INFORMATION은 라이브러리가 해석하지 못한다.
    let replies = redirect.process(&irp(1, 1, 0x0B, &[0; 32])).unwrap();
    assert_eq!(completion(replies.into_iter().next()).0, u32::from(NtStatus::NOT_SUPPORTED));
    assert!(redirect.process(&[1, 2, 3]).unwrap().is_empty());
    let mut sound = sound();
    assert!(sound.process(&[0xFF; 3]).unwrap().is_empty());
}

#[test]
fn wildcards_and_paths() {
    assert!(wildcard("*", "a.txt"));
    assert!(wildcard("*.TXT", "b.txt"));
    assert!(wildcard("a?c", "abc"));
    assert!(wildcard("<.txt", "x.txt"));
    assert!(!wildcard("*.txt", "a.bin"));
    assert!(!wildcard("a", "ab"));
    // 별표가 많아도 이름 길이에 비례해 끝난다.
    assert!(!wildcard(&"*a".repeat(100), &"a".repeat(99)));
    assert_eq!(clean("\\top\\a\\"), Some("top\\a".into()));
    assert_eq!(clean("\\"), Some(String::new()));
    for bad in ["\\a\\\\b", "\\.", "\\a\\..", "\\a:b", "\\a*"] {
        assert_eq!(clean(bad), None, "{bad}");
    }
}
