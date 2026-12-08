//! 로컬 파일을 원격에 붙여넣을 때 잠시 붙이는 읽기 전용 드라이브(RDPDR)다.
//! 붙여넣을 항목만 루트에 보이고, 서버가 장치를 받아들인 뒤에만 `\\tsclient\ZXT\<항목>` 경로를 알린다.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{Read as _, Seek as _, SeekFrom},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ironrdp::{
    core::{AsAny, ReadCursor},
    pdu::{PduResult, gcc::ChannelName},
    rdpdr::{
        Rdpdr, RdpdrBackend,
        pdu::{
            PacketId, RdpdrPdu, SharedHeader,
            efs::{
                Boolean, ClientDriveQueryDirectoryResponse, ClientDriveQueryInformationResponse,
                ClientDriveQueryVolumeInformationResponse, ClientDriveSetInformationResponse, CreateDisposition,
                CreateOptions, DeviceCloseResponse, DeviceControlRequest, DeviceControlResponse, DeviceCreateRequest,
                DeviceCreateResponse, DeviceIoRequest, DeviceIoResponse, DeviceReadRequest, DeviceReadResponse,
                DeviceWriteResponse, FileAttributeTagInformation, FileAttributes, FileBasicInformation,
                FileBothDirectoryInformation, FileDirectoryInformation, FileFsAttributeInformation,
                FileFsDeviceInformation, FileFsFullSizeInformation, FileFsSizeInformation, FileFsVolumeInformation,
                FileFullDirectoryInformation, FileInformationClass, FileInformationClassLevel, FileNamesInformation,
                FileStandardInformation, FileSystemAttributes, FileSystemInformationClass,
                FileSystemInformationClassLevel, Characteristics, Information, NtStatus,
                ServerDeviceAnnounceResponse, ServerDriveIoRequest, ServerDriveQueryDirectoryRequest,
                ServerDriveQueryInformationRequest, ServerDriveQueryVolumeInformationRequest,
            },
            esc::{ScardCall, ScardIoCtlCode},
        },
    },
    rdpsnd::client::{NoopRdpsndBackend, Rdpsnd},
    session::ActiveStage,
    svc::{CompressionCondition, SvcClientProcessor, SvcMessage, SvcProcessor, SvcProcessorMessages},
};
use tokio::time::Instant;

use crate::shell_files::LocalItem;

use super::Error;

/// 원격 탐색기에 `\\tsclient\ZXT`로 보이는 드라이브 이름이다. 붙일 때마다 같은 이름을 쓴다.
pub(super) const DRIVE_NAME: &str = "ZXT";
/// 장치 알림에 대한 서버 응답을 기다리는 시간이다. 지나면 이 세션에서는 드라이브를 쓰지 않는다.
pub(super) const DRIVE_WAIT: Duration = Duration::from_secs(2);
/// 열린 핸들이 없고 이만큼 접근이 없으면 드라이브를 뗀다.
const IDLE: Duration = Duration::from_secs(30);
/// 읽기 요청 한 건에 읽는 최대 크기다. 세션 루프가 디스크 읽기로 오래 멈추지 않게 한다.
const MAX_READ: u32 = 1 << 20;

const OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
const INVALID_HANDLE: u32 = 0xC000_0008;
const FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
/// 쓰기·삭제·속성 변경으로 이어지는 접근 권한이다.
const WRITE_ACCESS: u32 = 0x0000_0002 // FILE_WRITE_DATA
    | 0x0000_0004 // FILE_APPEND_DATA
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0040 // FILE_DELETE_CHILD
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x1000_0000 // GENERIC_ALL
    | 0x4000_0000; // GENERIC_WRITE

/// 채널 처리 오류로 세션 전체가 끝나지 않게 감싼다. 해석하지 못한 PDU는 `fallback`의 응답으로 대신한다.
#[derive(Debug)]
pub(super) struct Lenient<T> {
    pub(super) inner: T,
    fallback: fn(&[u8]) -> Vec<SvcMessage>,
}

impl<T: 'static> AsAny for Lenient<T> {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl<T: SvcProcessor> SvcProcessor for Lenient<T> {
    fn channel_name(&self) -> ChannelName {
        self.inner.channel_name()
    }
    fn compression_condition(&self) -> CompressionCondition {
        self.inner.compression_condition()
    }
    fn start(&mut self) -> PduResult<Vec<SvcMessage>> {
        self.inner.start()
    }
    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        Ok(self.inner.process(payload).unwrap_or_else(|_| (self.fallback)(payload)))
    }
}

impl<T: SvcProcessor> SvcClientProcessor for Lenient<T> {}

pub(super) type Redirect = Lenient<Rdpdr>;

/// 서버는 RDPSND 채널이 없으면 RDPDR로 아무것도 보내지 않는다(MS-RDPEFS 부록 A<1>). 소리는 받지 않는다.
pub(super) fn sound() -> Lenient<Rdpsnd> {
    Lenient { inner: Rdpsnd::new(Box::new(NoopRdpsndBackend)), fallback: |_| Vec::new() }
}

/// 드라이브 능력만 알리고 장치는 붙여넣을 때 알린다.
pub(super) fn channel() -> Redirect {
    Lenient { inner: Rdpdr::new(Box::<Drive>::default(), DRIVE_NAME.into()).with_drives(None), fallback: unsupported }
}

/// 라이브러리가 해석하지 못한 장치 I/O 요청에는 STATUS_NOT_SUPPORTED로 답해 서버 쪽 요청이 끝나게 한다.
fn unsupported(payload: &[u8]) -> Vec<SvcMessage> {
    let mut src = ReadCursor::new(payload);
    let Ok(header) = SharedHeader::decode(&mut src) else { return Vec::new() };
    if header.packet_id != PacketId::CoreDeviceIoRequest {
        return Vec::new();
    }
    match DeviceIoRequest::decode(&mut src) {
        Ok(request) => vec![failure(request, NtStatus::NOT_SUPPORTED)],
        Err(_) => Vec::new(),
    }
}

fn failure(request: DeviceIoRequest, status: NtStatus) -> SvcMessage {
    SvcMessage::from(RdpdrPdu::DeviceCloseResponse(DeviceCloseResponse { device_io_response: DeviceIoResponse::new(request, status) }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// 장치를 알렸고 기한까지 서버 응답을 기다린다.
    Announced(Instant),
    Ready,
    Refused,
}

#[derive(Debug)]
struct Handle {
    /// `None`은 드라이브 루트다.
    item: Option<usize>,
    file: Option<fs::File>,
    listing: VecDeque<usize>,
}

#[derive(Debug)]
struct Share {
    device_id: u32,
    items: Arc<Vec<LocalItem>>,
    /// 소문자 `\` 상대 경로에서 항목 번호로 가는 표다.
    paths: HashMap<String, usize>,
    status: Status,
    handles: HashMap<u32, Handle>,
    last_access: Instant,
    created: i64,
}

impl Share {
    fn new(device_id: u32, items: &[LocalItem], now: Instant) -> Self {
        let paths = items.iter().enumerate().map(|(index, item)| (key(&item.relative.replace('/', "\\")), index)).collect();
        Self {
            device_id,
            items: Arc::new(items.to_vec()),
            paths,
            status: Status::Announced(now + DRIVE_WAIT),
            handles: HashMap::new(),
            last_access: now,
            created: filetime(SystemTime::now()),
        }
    }

    /// 알린 항목 안의 경로만 찾는다. 루트는 `Ok(None)`이다.
    fn lookup(&self, path: &str) -> Result<Option<usize>, NtStatus> {
        let relative = clean(path).ok_or(NtStatus::ACCESS_DENIED)?;
        if relative.is_empty() {
            return Ok(None);
        }
        self.paths.get(&key(&relative)).copied().map(Some).ok_or(NtStatus::from(OBJECT_NAME_NOT_FOUND))
    }

    fn is_dir(&self, item: Option<usize>) -> bool {
        item.is_none_or(|index| self.items[index].is_dir)
    }

    fn info(&self, item: Option<usize>) -> Info {
        let Some(index) = item else {
            return Info { times: [self.created; 4], size: 0, attributes: FileAttributes::FILE_ATTRIBUTE_DIRECTORY };
        };
        let item = &self.items[index];
        let metadata = fs::metadata(&item.absolute).ok();
        let time = |get: fn(&fs::Metadata) -> std::io::Result<SystemTime>| metadata.as_ref().and_then(|m| get(m).ok()).map_or(self.created, filetime);
        let written = time(fs::Metadata::modified);
        Info {
            times: [time(fs::Metadata::created), time(fs::Metadata::accessed), written, written],
            size: if item.is_dir { 0 } else { metadata.as_ref().map_or(item.size, fs::Metadata::len) },
            // 읽기 전용 속성은 붙이지 않는다. 복사한 파일에 그 속성이 그대로 남는다. 쓰기는 요청 단계에서 막는다.
            attributes: if item.is_dir { FileAttributes::FILE_ATTRIBUTE_DIRECTORY } else { FileAttributes::FILE_ATTRIBUTE_ARCHIVE },
        }
    }

    /// `dir` 바로 아래에서 `pattern`에 맞는 항목이다.
    fn children(&self, dir: Option<usize>, pattern: &str) -> VecDeque<usize> {
        let parent = dir.map_or(String::new(), |index| key(&self.items[index].relative.replace('/', "\\")));
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let relative = key(&item.relative.replace('/', "\\"));
                let (up, name) = relative.rsplit_once('\\').unwrap_or(("", &relative));
                up == parent && wildcard(pattern, name)
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn name(&self, index: usize) -> String {
        let relative = &self.items[index].relative;
        relative.rsplit_once('/').map_or(relative.as_str(), |(_, name)| name).to_owned()
    }
}

struct Info {
    /// 만든·접근·쓴·바꾼 시각(FILETIME)이다.
    times: [i64; 4],
    size: u64,
    attributes: FileAttributes,
}

/// RDPDR 장치 백엔드다. 서버의 드라이브 I/O 요청을 붙여넣을 항목 안에서만 처리한다.
#[derive(Debug, Default)]
pub(super) struct Drive {
    /// 서버가 사용자 로그온을 알려 장치를 받을 수 있다.
    logged_on: bool,
    /// 서버가 장치를 거부했거나 응답하지 않았다. 이 세션에서는 다시 알리지 않는다.
    refused: bool,
    share: Option<Share>,
    next_device: u32,
    next_file: u32,
}

ironrdp::core::impl_as_any!(Drive);

impl RdpdrBackend for Drive {
    fn handle_server_device_announce_response(&mut self, pdu: ServerDeviceAnnounceResponse) -> PduResult<()> {
        if let Some(share) = self.share.as_mut().filter(|share| share.device_id == pdu.device_id) {
            if pdu.result_code == NtStatus::SUCCESS {
                share.status = Status::Ready;
                share.last_access = Instant::now();
            } else {
                share.status = Status::Refused;
                self.refused = true;
            }
        }
        Ok(())
    }

    fn handle_scard_call(&mut self, _: DeviceControlRequest<ScardIoCtlCode>, _: ScardCall) -> PduResult<()> {
        // 스마트카드 장치는 알리지 않으므로 서버가 이 장치로 요청하지 않는다.
        Ok(())
    }

    fn handle_drive_io_request(&mut self, request: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
        Ok(self.serve(request).into_iter().collect())
    }

    fn handle_user_logged_on(&mut self, _: &mut Rdpdr) -> PduResult<Vec<SvcMessage>> {
        self.logged_on = true;
        Ok(Vec::new())
    }
}

impl Drive {
    /// 드라이브 I/O 요청 한 건에 답한다. 디렉터리 변경 알림처럼 답하지 않는 요청은 `None`이다.
    fn serve(&mut self, request: ServerDriveIoRequest) -> Option<SvcMessage> {
        let Some(share) = self.share.as_mut().filter(|share| share.status == Status::Ready) else {
            return Some(failure(header(&request), NtStatus::ACCESS_DENIED));
        };
        share.last_access = Instant::now();
        let pdu = match request {
            ServerDriveIoRequest::ServerCreateDriveRequest(request) => {
                let io = request.device_io_request.clone();
                let next = self.next_file.wrapping_add(1);
                let (status, file_id) = match open(share, &request) {
                    Ok(item) => {
                        self.next_file = next;
                        share.handles.insert(next, Handle { item, file: None, listing: VecDeque::new() });
                        (NtStatus::SUCCESS, next)
                    }
                    Err(status) => (status, 0),
                };
                let information = if status == NtStatus::SUCCESS { Information::FILE_OPENED } else { Information::empty() };
                RdpdrPdu::DeviceCreateResponse(DeviceCreateResponse { device_io_reply: DeviceIoResponse::new(io, status), file_id, information })
            }
            ServerDriveIoRequest::DeviceReadRequest(request) => {
                let (status, read_data) = match read(share, &request) {
                    Ok(data) => (NtStatus::SUCCESS, data),
                    Err(status) => (status, Vec::new()),
                };
                RdpdrPdu::DeviceReadResponse(DeviceReadResponse { device_io_reply: DeviceIoResponse::new(request.device_io_request, status), read_data })
            }
            ServerDriveIoRequest::ServerDriveQueryInformationRequest(request) => query_information(share, request),
            ServerDriveIoRequest::ServerDriveQueryVolumeInformationRequest(request) => query_volume(share, request),
            ServerDriveIoRequest::ServerDriveQueryDirectoryRequest(request) => query_directory(share, request),
            ServerDriveIoRequest::DeviceCloseRequest(request) => {
                let io = request.device_io_request;
                let status = if share.handles.remove(&io.file_id).is_some() { NtStatus::SUCCESS } else { NtStatus::from(INVALID_HANDLE) };
                RdpdrPdu::DeviceCloseResponse(DeviceCloseResponse { device_io_response: DeviceIoResponse::new(io, status) })
            }
            ServerDriveIoRequest::DeviceWriteRequest(request) => RdpdrPdu::DeviceWriteResponse(DeviceWriteResponse {
                device_io_reply: DeviceIoResponse::new(request.device_io_request, NtStatus::ACCESS_DENIED),
                length: 0,
            }),
            ServerDriveIoRequest::ServerDriveSetInformationRequest(request) => {
                let Ok(response) = ClientDriveSetInformationResponse::new(&request, NtStatus::ACCESS_DENIED) else {
                    return Some(failure(request.device_io_request, NtStatus::ACCESS_DENIED));
                };
                RdpdrPdu::ClientDriveSetInformationResponse(response)
            }
            ServerDriveIoRequest::DeviceControlRequest(request) => RdpdrPdu::DeviceControlResponse(DeviceControlResponse::new(request, NtStatus::NOT_SUPPORTED, None)),
            // 응답 형식(DR_DRIVE_LOCK_RSP)이 쓰기 응답과 같다. 읽기 전용이므로 잠금은 그대로 성공시킨다.
            ServerDriveIoRequest::ServerDriveLockControlRequest(request) => RdpdrPdu::DeviceWriteResponse(DeviceWriteResponse {
                device_io_reply: DeviceIoResponse::new(request.device_io_request, NtStatus::SUCCESS),
                length: 0,
            }),
            // 내용이 바뀌지 않으므로 알림 요청은 답하지 않고 둔다. 장치를 떼면 서버가 요청을 취소한다.
            ServerDriveIoRequest::ServerDriveNotifyChangeDirectoryRequest(_) => return None,
        };
        Some(SvcMessage::from(pdu))
    }
}

fn header(request: &ServerDriveIoRequest) -> DeviceIoRequest {
    match request {
        ServerDriveIoRequest::ServerCreateDriveRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::ServerDriveQueryInformationRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::DeviceCloseRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::ServerDriveQueryDirectoryRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::ServerDriveNotifyChangeDirectoryRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::ServerDriveQueryVolumeInformationRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::DeviceControlRequest(r) => r.header.clone(),
        ServerDriveIoRequest::DeviceReadRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::DeviceWriteRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::ServerDriveSetInformationRequest(r) => r.device_io_request.clone(),
        ServerDriveIoRequest::ServerDriveLockControlRequest(r) => r.device_io_request.clone(),
    }
}

/// 열기 요청을 검사한다. 이미 있는 항목을 읽기 권한으로 여는 요청만 받는다.
fn open(share: &Share, request: &DeviceCreateRequest) -> Result<Option<usize>, NtStatus> {
    let disposition = request.create_disposition;
    if request.desired_access.bits() & WRITE_ACCESS != 0
        || request.create_options.contains(CreateOptions::FILE_DELETE_ON_CLOSE)
        || !matches!(disposition, CreateDisposition::FILE_OPEN | CreateDisposition::FILE_OPEN_IF)
    {
        return Err(NtStatus::ACCESS_DENIED);
    }
    let item = match share.lookup(&request.path) {
        // 없는 항목을 FILE_OPEN_IF로 열면 새로 만드는 요청이다.
        Err(status) if status == NtStatus::from(OBJECT_NAME_NOT_FOUND) && disposition == CreateDisposition::FILE_OPEN_IF => return Err(NtStatus::ACCESS_DENIED),
        result => result?,
    };
    let is_dir = share.is_dir(item);
    if request.create_options.contains(CreateOptions::FILE_DIRECTORY_FILE) && !is_dir {
        return Err(NtStatus::NOT_A_DIRECTORY);
    }
    if request.create_options.contains(CreateOptions::FILE_NON_DIRECTORY_FILE) && is_dir {
        return Err(NtStatus::from(FILE_IS_A_DIRECTORY));
    }
    Ok(item)
}

fn read(share: &mut Share, request: &DeviceReadRequest) -> Result<Vec<u8>, NtStatus> {
    let handle = share.handles.get_mut(&request.device_io_request.file_id).ok_or(NtStatus::from(INVALID_HANDLE))?;
    let index = handle.item.filter(|index| !share.items[*index].is_dir).ok_or(NtStatus::ACCESS_DENIED)?;
    let file = match &mut handle.file {
        Some(file) => file,
        file => file.insert(fs::File::open(&share.items[index].absolute).map_err(|_| NtStatus::UNSUCCESSFUL)?),
    };
    let mut data = Vec::new();
    file.seek(SeekFrom::Start(request.offset)).map_err(|_| NtStatus::UNSUCCESSFUL)?;
    (&*file).take(u64::from(request.length.min(MAX_READ))).read_to_end(&mut data).map_err(|_| NtStatus::UNSUCCESSFUL)?;
    Ok(data)
}

fn query_information(share: &Share, request: ServerDriveQueryInformationRequest) -> RdpdrPdu {
    let io = request.device_io_request;
    let (status, buffer) = match share.handles.get(&io.file_id) {
        None => (NtStatus::from(INVALID_HANDLE), None),
        Some(handle) => {
            let info = share.info(handle.item);
            let [creation_time, last_access_time, last_write_time, change_time] = info.times;
            let directory = if share.is_dir(handle.item) { Boolean::True } else { Boolean::False };
            let buffer = match request.file_info_class_lvl {
                FileInformationClassLevel::FILE_BASIC_INFORMATION => Some(FileInformationClass::Basic(FileBasicInformation {
                    creation_time, last_access_time, last_write_time, change_time, file_attributes: info.attributes,
                })),
                FileInformationClassLevel::FILE_STANDARD_INFORMATION => Some(FileInformationClass::Standard(FileStandardInformation {
                    allocation_size: info.size as i64,
                    end_of_file: info.size as i64,
                    number_of_links: 1,
                    delete_pending: Boolean::False,
                    directory,
                })),
                FileInformationClassLevel::FILE_ATTRIBUTE_TAG_INFORMATION => Some(FileInformationClass::AttributeTag(FileAttributeTagInformation {
                    file_attributes: info.attributes,
                    reparse_tag: 0,
                })),
                _ => None,
            };
            (if buffer.is_some() { NtStatus::SUCCESS } else { NtStatus::NOT_SUPPORTED }, buffer)
        }
    };
    RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse { device_io_response: DeviceIoResponse::new(io, status), buffer })
}

fn query_volume(share: &Share, request: ServerDriveQueryVolumeInformationRequest) -> RdpdrPdu {
    let io = request.device_io_request;
    let units = share.items.iter().map(|item| item.size).sum::<u64>().div_ceil(4096) as i64;
    let buffer = match request.fs_info_class_lvl {
        FileSystemInformationClassLevel::FILE_FS_VOLUME_INFORMATION => FileSystemInformationClass::FileFsVolumeInformation(FileFsVolumeInformation {
            volume_creation_time: share.created,
            volume_serial_number: share.device_id,
            supports_objects: Boolean::False,
            volume_label: DRIVE_NAME.into(),
        }),
        FileSystemInformationClassLevel::FILE_FS_SIZE_INFORMATION => FileSystemInformationClass::FileFsSizeInformation(FileFsSizeInformation {
            total_alloc_units: units,
            available_alloc_units: 0,
            sectors_per_alloc_unit: 8,
            bytes_per_sector: 512,
        }),
        FileSystemInformationClassLevel::FILE_FS_FULL_SIZE_INFORMATION => FileSystemInformationClass::FileFsFullSizeInformation(FileFsFullSizeInformation {
            total_alloc_units: units,
            caller_available_alloc_units: 0,
            actual_available_alloc_units: 0,
            sectors_per_alloc_unit: 8,
            bytes_per_sector: 512,
        }),
        FileSystemInformationClassLevel::FILE_FS_ATTRIBUTE_INFORMATION => FileSystemInformationClass::FileFsAttributeInformation(FileFsAttributeInformation {
            file_system_attributes: FileSystemAttributes::FILE_CASE_PRESERVED_NAMES
                | FileSystemAttributes::FILE_UNICODE_ON_DISK
                | FileSystemAttributes::FILE_READ_ONLY_VOLUME,
            max_component_name_len: 255,
            file_system_name: "NTFS".into(),
        }),
        // 라이브러리가 해석하는 마지막 종류는 FILE_FS_DEVICE_INFORMATION뿐이다.
        _ => FileSystemInformationClass::FileFsDeviceInformation(FileFsDeviceInformation {
            device_type: 0x0000_0007, // FILE_DEVICE_DISK
            characteristics: Characteristics::FILE_READ_ONLY_DEVICE | Characteristics::FILE_REMOTE_DEVICE,
        }),
    };
    RdpdrPdu::ClientDriveQueryVolumeInformationResponse(ClientDriveQueryVolumeInformationResponse::new(io, NtStatus::SUCCESS, Some(buffer)))
}

/// 첫 요청에서 경로의 디렉터리와 패턴으로 목록을 만들고, 요청마다 한 항목씩 돌려준다.
fn query_directory(share: &mut Share, request: ServerDriveQueryDirectoryRequest) -> RdpdrPdu {
    let io = request.device_io_request;
    let respond = |io, status, buffer| RdpdrPdu::ClientDriveQueryDirectoryResponse(ClientDriveQueryDirectoryResponse { device_io_reply: DeviceIoResponse::new(io, status), buffer });
    if !share.handles.contains_key(&io.file_id) {
        return respond(io, NtStatus::from(INVALID_HANDLE), None);
    }
    if request.initial_query != 0 {
        let (dir, pattern) = request.path.rsplit_once('\\').unwrap_or(("", &request.path));
        let listing = match share.lookup(dir) {
            Ok(dir) if share.is_dir(dir) && valid_pattern(pattern) => share.children(dir, pattern),
            _ => VecDeque::new(),
        };
        share.handles.get_mut(&io.file_id).expect("checked handle").listing = listing;
    }
    let Some(index) = share.handles.get_mut(&io.file_id).and_then(|handle| handle.listing.pop_front()) else {
        return respond(io, NtStatus::NO_MORE_FILES, None);
    };
    let info = share.info(Some(index));
    let name = share.name(index);
    let [created, accessed, written, changed] = info.times;
    let size = info.size as i64;
    let attributes = info.attributes;
    let buffer = match request.file_info_class_lvl {
        FileInformationClassLevel::FILE_DIRECTORY_INFORMATION => FileInformationClass::Directory(FileDirectoryInformation::new(created, accessed, written, changed, size, attributes, name)),
        FileInformationClassLevel::FILE_FULL_DIRECTORY_INFORMATION => FileInformationClass::FullDirectory(FileFullDirectoryInformation::new(created, accessed, written, changed, size, attributes, name)),
        FileInformationClassLevel::FILE_NAMES_INFORMATION => FileInformationClass::Names(FileNamesInformation::new(name)),
        // 라이브러리가 해석하는 나머지 종류는 FILE_BOTH_DIRECTORY_INFORMATION뿐이다.
        _ => FileInformationClass::BothDirectory(FileBothDirectoryInformation::new(created, accessed, written, changed, size, attributes, name)),
    };
    respond(io, NtStatus::SUCCESS, Some(buffer))
}

/// 서버가 보낸 경로에서 앞뒤 `\`를 걷어 낸 상대 경로다. `.`·`..`, 빈 구성 요소, 경로·스트림 문자가 있으면 거부한다.
fn clean(path: &str) -> Option<String> {
    let trimmed = path.trim_matches('\\');
    if trimmed.is_empty() {
        return Some(String::new());
    }
    trimmed
        .split('\\')
        .all(|part| !part.is_empty() && part != "." && part != ".." && !part.chars().any(|c| c.is_control() || "/:*?\"<>|".contains(c)))
        .then(|| trimmed.to_owned())
}

fn valid_pattern(pattern: &str) -> bool {
    !pattern.is_empty() && pattern.chars().count() <= 255 && !pattern.chars().any(|c| c.is_control() || "/:|".contains(c))
}

fn key(relative: &str) -> String {
    relative.to_lowercase()
}

/// 대소문자를 가리지 않는 `*`·`?` 패턴 일치다. 리디렉터가 바꿔 보내는 DOS 와일드카드(`<`, `>`, `"`)도 받는다.
fn wildcard(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().map(|c| match c { '<' => '*', '>' => '?', c => c }).collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n, mut star, mut mark) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n] || (pattern[p] == '"' && name[n] == '.')) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*' || *c == '"')
}

fn filetime(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| (since.as_nanos() / 100) as i64 + 116_444_736_000_000_000)
}

/// 현재 붙인 드라이브의 상태다.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Shared {
    /// 서버 응답을 기다린다.
    Pending,
    /// 서버가 받아들였다. 루트 항목의 `\\tsclient` 경로다.
    Ready(Vec<String>),
    Unavailable,
}

fn drive(redirect: &mut Redirect) -> &mut Drive {
    redirect.inner.downcast_backend_mut::<Drive>().expect("session owns the drive backend")
}

/// `items`를 드라이브로 붙인다. 이미 같은 항목이 붙어 있으면 그대로 쓰고, 다르면 떼고 같은 이름으로 다시 붙인다.
pub(super) fn share(redirect: &mut Redirect, items: &[LocalItem], now: Instant) -> (Shared, Vec<SvcMessage>) {
    let state = drive(redirect);
    if !state.logged_on || state.refused {
        return (Shared::Unavailable, Vec::new());
    }
    if state.share.as_ref().is_some_and(|share| *share.items == items) {
        return (status(redirect), Vec::new());
    }
    let mut messages = detach(redirect);
    let state = drive(redirect);
    state.next_device = state.next_device.wrapping_add(1);
    let device_id = state.next_device;
    state.share = Some(Share::new(device_id, items, now));
    let announce = redirect.inner.add_drive(device_id, DRIVE_NAME.into());
    messages.push(SvcMessage::from(RdpdrPdu::ClientDeviceListAnnounce(announce)));
    (Shared::Pending, messages)
}

pub(super) fn status(redirect: &mut Redirect) -> Shared {
    match drive(redirect).share.as_ref() {
        Some(share) if share.status == Status::Ready => Shared::Ready(
            share.items.iter().filter(|item| !item.relative.contains('/')).map(|item| format!("\\\\tsclient\\{DRIVE_NAME}\\{}", item.relative)).collect(),
        ),
        Some(share) if matches!(share.status, Status::Announced(_)) => Shared::Pending,
        _ => Shared::Unavailable,
    }
}

/// 붙인 드라이브를 뗀다.
pub(super) fn detach(redirect: &mut Redirect) -> Vec<SvcMessage> {
    let Some(share) = drive(redirect).share.take() else { return Vec::new() };
    redirect
        .inner
        .remove_device(share.device_id)
        .map(|remove| SvcMessage::from(RdpdrPdu::ClientDeviceListRemove(remove)))
        .into_iter()
        .collect()
}

pub(super) fn deadline(redirect: &mut Redirect) -> Option<Instant> {
    let share = drive(redirect).share.as_ref()?;
    match share.status {
        Status::Announced(deadline) => Some(deadline),
        Status::Ready if share.handles.is_empty() => Some(share.last_access + IDLE),
        _ => None,
    }
}

/// 응답 기한이 지난 알림을 거부로 보고, 쉬고 있는 드라이브를 뗀다. 뗐으면 `true`다.
pub(super) fn expire(redirect: &mut Redirect, now: Instant) -> (Vec<SvcMessage>, bool) {
    let state = drive(redirect);
    let Some(share) = state.share.as_mut() else { return (Vec::new(), false) };
    match share.status {
        Status::Announced(deadline) if now >= deadline => {
            share.status = Status::Refused;
            state.refused = true;
            (Vec::new(), false)
        }
        Status::Ready if share.handles.is_empty() && now >= share.last_access + IDLE => (detach(redirect), true),
        _ => (Vec::new(), false),
    }
}

/// 세션 수준 함수가 쓰는 RDPDR 채널이다. 연결에 붙지 않았으면 `None`이다.
pub(super) fn redirect(stage: &mut ActiveStage) -> Option<&mut Redirect> {
    stage.get_svc_processor_mut::<Redirect>()
}

pub(super) fn encode(stage: &mut ActiveStage, messages: Vec<SvcMessage>) -> Result<Vec<u8>, Error> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    stage.process_svc_processor_messages(SvcProcessorMessages::<Redirect>::new(messages)).map_err(|_| Error::Protocol)
}

#[cfg(test)]
mod tests;
