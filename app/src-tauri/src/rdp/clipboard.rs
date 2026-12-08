use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read as _, Seek as _, SeekFrom},
    sync::{Arc, Mutex, mpsc as sync_mpsc},
    time::Duration,
};

use ironrdp::{
    cliprdr::{
        Client, CliprdrClient, CliprdrSvcMessages,
        backend::CliprdrBackend,
        is_windows_device_name,
        pdu::{
            ClipboardFileAttributes, ClipboardFormat, ClipboardFormatId, ClipboardFormatName,
            ClipboardGeneralCapabilityFlags, ClipboardPdu, FileContentsFlags, FileContentsRequest,
            FileContentsResponse, FileDescriptor, FormatDataRequest, FormatDataResponse, FormatList,
            LockDataId,
        },
    },
    core::impl_as_any,
    session::ActiveStage,
    svc::{ChannelFlags, SvcMessage},
};

use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

use crate::shell_files::{LocalItem, VirtualEntry, VirtualSource};

use super::{Error, Event, Input, drive};

pub(super) const MAX_TEXT: usize = 64 * 1024;
const TEXT: ClipboardFormatId = ClipboardFormatId::CF_UNICODETEXT;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// 로컬 클립보드를 알린 뒤 서버의 FormatListResponse를 기다리는 시간이다. 지나면 붙여넣기 키를 그대로 보낸다.
const OFFER_WAIT: Duration = Duration::from_millis(500);
/// 원격 파일 내용 요청 한 건의 응답을 기다리는 시간이다.
const FILE_WAIT: Duration = Duration::from_secs(30);
/// 서버의 파일 내용 요청 한 건에 읽어 보내는 최대 크기다. 요청보다 짧은 응답은 원격 탐색기가 파일 끝으로 읽으므로 넉넉히 둔다.
const MAX_SERVE: u32 = 8 << 20;
/// 원격 파일 내용을 한 번에 요청하는 크기다. 응답 PDU가 채널 수신 한도(256KiB)를 넘지 않게 한다.
const REMOTE_CHUNK: u32 = 192 * 1024;
/// ironrdp-cliprdr 0.7의 `initiate_file_copy`가 쓰는 FileGroupDescriptorW·Preferred DropEffect 형식 ID다.
/// 형식 목록을 바꿔 보내도 이 ID를 그대로 써야 라이브러리가 두 형식 요청에 계속 답한다.
const LIBRARY_FILE_LIST: u32 = 0xC0FE;
const LIBRARY_DROP_EFFECT: u32 = 0xC0FD;
/// CLIPRDR_FILEDESCRIPTOR 이름 칸(260 UTF-16, 끝 NUL 포함)에 들어가는 상대 경로 길이다.
const MAX_NAME: usize = 259;

#[derive(Default)]
enum ReadState {
    #[default]
    Idle,
    Waiting(Instant),
    /// 원격 파일 목록(FileGroupDescriptorW)을 요청했다.
    Files(Instant),
    // FormatDataResponse has no request ID. Drain this reply before sending another request.
    Draining,
}

/// 원격에 알리는 로컬 클립보드 내용이다. 직전에 받아들여진 내용과 같으면 다시 알리지 않는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Offer {
    Text(String),
    Files(Vec<LocalItem>),
}

/// 원격 파일 내용 요청이다. `range`가 없으면 크기(SIZE)를 묻는다.
pub(crate) struct FileRead {
    index: i32,
    range: Option<(u64, u32)>,
    clip: Option<u32>,
    reply: sync_mpsc::SyncSender<Result<Vec<u8>, Error>>,
}

type Ack = oneshot::Sender<Result<(), Error>>;
type RemoteList = (Vec<(VirtualEntry, i32)>, Option<u32>);

#[derive(Default)]
pub(super) struct TextClipboard {
    pub(super) ready: bool,
    pub(super) remote_text: bool,
    announced: bool,
    local: Option<String>,
    local_request: Option<ClipboardFormatId>,
    read: ReadState,
    incoming: Option<Result<String, Error>>,
    /// 원격 FormatList에 들어 있던 FileGroupDescriptorW 형식이다. 받으면 파일 목록을 요청한다.
    files_format: Option<ClipboardFormatId>,
    remote_files: Option<RemoteList>,
    /// `initiate_file_copy`에 넘긴 설명자와 같은 순서의 로컬 항목이다.
    local_files: Arc<Vec<LocalItem>>,
    locked: HashMap<u32, Arc<Vec<LocalItem>>>,
    file_requests: VecDeque<FileContentsRequest>,
    reads: HashMap<u32, sync_mpsc::SyncSender<Result<Vec<u8>, Error>>>,
    next_stream: u32,
    offered: Option<Offer>,
    /// 알림 응답 기한과 응답을 기다리는 입력의 ACK다.
    offer: Option<(Instant, Option<Ack>)>,
    long_names: bool,
    /// 임시 드라이브가 붙은 파일 알림에서 CF_HDROP으로 줄 `\\tsclient` 경로다.
    hdrop: Option<Vec<String>>,
    /// 드라이브 응답을 기다린 뒤 보낼 파일 알림이다.
    waiting_files: Option<(Vec<FileDescriptor>, Vec<LocalItem>)>,
}

impl std::fmt::Debug for TextClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TextClipboard")
    }
}

impl_as_any!(TextClipboard);

impl CliprdrBackend for TextClipboard {
    fn temporary_directory(&self) -> &str {
        ""
    }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
            | ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA
            | ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED
    }
    fn on_ready(&mut self) {
        self.ready = true;
    }
    fn on_request_format_list(&mut self) {
        self.announced = true;
    }
    fn on_format_list_response(&mut self, ok: bool) {
        if !ok {
            self.offered = None;
        }
        if let Some((_, Some(ack))) = self.offer.take() {
            let _ = ack.send(if ok { Ok(()) } else { Err(Error::Clipboard) });
        }
    }
    fn on_process_negotiated_capabilities(&mut self, flags: ClipboardGeneralCapabilityFlags) {
        self.long_names = flags.contains(ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES);
    }
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        self.remote_text = formats.iter().any(|format| format.id() == TEXT);
        // 원격이 클립보드를 가져갔으므로 다음 붙여넣기에는 로컬 내용을 다시 알린다.
        self.offered = None;
        self.hdrop = None;
        self.files_format = formats
            .iter()
            .find(|format| format.name.as_ref().is_some_and(|name| name.value() == ClipboardFormatName::FILE_LIST.value()))
            .map(ClipboardFormat::id);
    }
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.local_request = Some(request.format);
    }
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        self.expire(Instant::now());
        if matches!(std::mem::take(&mut self.read), ReadState::Waiting(_)) {
            self.incoming = Some(if response.is_error() {
                Err(Error::Clipboard)
            } else if response.data().len() > 2 * (MAX_TEXT + 1) {
                Err(Error::Bounds)
            } else {
                response
                    .to_unicode_string()
                    .map_err(|_| Error::Clipboard)
                    .and_then(|text| {
                        if text.len() <= MAX_TEXT && !text.contains('\0') {
                            Ok(text)
                        } else {
                            Err(Error::Bounds)
                        }
                    })
            });
        }
    }
    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        self.expire(Instant::now());
        if matches!(std::mem::take(&mut self.read), ReadState::Files(_)) {
            self.remote_files = Some((remote_entries(files), clip_data_id));
        }
    }
    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        self.file_requests.push_back(request);
    }
    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        if let Some(reply) = self.reads.remove(&response.stream_id()) {
            let _ = reply.try_send(if response.is_error() { Err(Error::Clipboard) } else { Ok(response.data().to_vec()) });
        }
    }
    fn on_lock(&mut self, id: LockDataId) {
        self.locked.insert(id.0, self.local_files.clone());
    }
    fn on_unlock(&mut self, id: LockDataId) {
        self.locked.remove(&id.0);
    }
}

impl TextClipboard {
    fn expire(&mut self, now: Instant) {
        match self.read {
            ReadState::Waiting(deadline) if now >= deadline => {
                self.read = ReadState::Draining;
                self.incoming = Some(Err(Error::Timeout));
            }
            ReadState::Files(deadline) if now >= deadline => self.read = ReadState::Draining,
            _ => {}
        }
        if self.offer.as_ref().is_some_and(|(deadline, _)| now >= *deadline) {
            if let Some((_, Some(ack))) = self.offer.take() {
                let _ = ack.send(Ok(()));
            }
        }
    }
}

pub(super) fn deadline(stage: &mut ActiveStage) -> Option<Instant> {
    let drive = drive::redirect(stage).and_then(drive::deadline);
    let state = backend(stage.get_svc_processor_mut::<CliprdrClient>()?);
    let read = match state.read {
        ReadState::Waiting(deadline) | ReadState::Files(deadline) => Some(deadline),
        _ => None,
    };
    read.into_iter().chain(state.offer.as_ref().map(|(deadline, _)| *deadline)).chain(drive).min()
}

/// 기한이 지난 읽기·알림과 드라이브를 정리한다. 보낼 PDU와 탭에 넘길 이벤트를 돌려준다.
pub(super) fn expire(stage: &mut ActiveStage) -> Result<(Vec<u8>, Option<Event>), Error> {
    let now = Instant::now();
    let (messages, detached) = drive::redirect(stage).map_or((Vec::new(), false), |redirect| drive::expire(redirect, now));
    let mut bytes = drive::encode(stage, messages)?;
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else { return Ok((bytes, None)) };
    let state = backend(channel);
    // 드라이브를 뗐으면 서버 클립보드에 남은 `\\tsclient` 경로를 파일 스트림 알림으로 바꾼다. 다음 붙여넣기에는 다시 붙인다.
    if detached && state.hdrop.take().is_some() {
        if let Some(Offer::Files(items)) = state.offered.take() {
            let (files, items) = descriptors(&items);
            let messages = send_files(channel, files, items, None)?;
            bytes.extend(stage.process_svc_processor_messages(messages).map_err(|_| Error::Clipboard)?);
        }
    }
    bytes.extend(flush_files(stage)?);
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else { return Ok((bytes, None)) };
    let state = backend(channel);
    state.expire(now);
    Ok((bytes, state.incoming.take().map(Event::ClipboardText)))
}

pub(super) fn backend(channel: &mut CliprdrClient) -> &mut TextClipboard {
    channel
        .downcast_backend_mut::<TextClipboard>()
        .expect("session owns the text clipboard backend")
}

pub(super) fn command(stage: &mut ActiveStage, input: Input) -> Result<Vec<u8>, Error> {
    let channel = stage
        .get_svc_processor_mut::<CliprdrClient>()
        .ok_or(Error::ChannelUnavailable)?;
    if !backend(channel).ready {
        return Err(Error::ChannelUnavailable);
    }
    let messages = match input {
        Input::OfferClipboardText(text) => {
            if text.len() > MAX_TEXT || text.contains('\0') {
                return Err(Error::Bounds);
            }
            let messages = channel
                .initiate_copy(&[ClipboardFormat::new(TEXT)])
                .map_err(|_| Error::Clipboard)?;
            let state = backend(channel);
            state.local = Some(text);
            state.offered = None;
            state.hdrop = None;
            messages
        }
        Input::ReadClipboardText => {
            if !backend(channel).remote_text {
                return Err(Error::ChannelUnavailable);
            }
            if !matches!(backend(channel).read, ReadState::Idle) {
                return Err(Error::Busy);
            }
            let messages = channel.initiate_paste(TEXT).map_err(|_| Error::Clipboard)?;
            backend(channel).read = ReadState::Waiting(Instant::now() + READ_TIMEOUT);
            messages
        }
        Input::OfferLocal(offer) => return offer_local(stage, offer),
        _ => unreachable!("clipboard commands only"),
    };
    stage
        .process_svc_processor_messages(messages)
        .map_err(|_| Error::Clipboard)
}

/// 로컬 클립보드 내용을 원격에 알린다. 파일은 임시 드라이브를 먼저 붙이고, 서버가 장치를 받아들이거나 기한이 지나면 형식 목록을 보낸다.
fn offer_local(stage: &mut ActiveStage, offer: Offer) -> Result<Vec<u8>, Error> {
    let channel = stage.get_svc_processor_mut::<CliprdrClient>().ok_or(Error::ChannelUnavailable)?;
    if backend(channel).offered.as_ref() == Some(&offer) {
        return Ok(Vec::new());
    }
    let (shared, announce) = match (&offer, drive::redirect(stage)) {
        (Offer::Files(items), Some(redirect)) => drive::share(redirect, items, Instant::now()),
        _ => (drive::Shared::Unavailable, Vec::new()),
    };
    let mut bytes = drive::encode(stage, announce)?;
    let channel = stage.get_svc_processor_mut::<CliprdrClient>().ok_or(Error::ChannelUnavailable)?;
    if let Some(messages) = offer_channel(channel, offer, shared)? {
        bytes.extend(stage.process_svc_processor_messages(messages).map_err(|_| Error::Clipboard)?);
    }
    Ok(bytes)
}

/// 클립보드 채널에 보낼 알림이다. 직전에 알린 내용과 같으면 `None`이다. 드라이브 응답을 기다리면 빈 알림을 돌려주고 응답 뒤에 보낸다.
fn offer_channel(channel: &mut CliprdrClient, offer: Offer, shared: drive::Shared) -> Result<Option<CliprdrSvcMessages<Client>>, Error> {
    if backend(channel).offered.as_ref() == Some(&offer) {
        return Ok(None);
    }
    let now = Instant::now();
    let messages = match &offer {
        Offer::Text(text) => {
            if text.len() > MAX_TEXT || text.contains('\0') {
                return Err(Error::Bounds);
            }
            let messages = channel.initiate_copy(&[ClipboardFormat::new(TEXT)]).map_err(|_| Error::Clipboard)?;
            let state = backend(channel);
            state.local = Some(text.clone());
            state.hdrop = None;
            messages
        }
        Offer::Files(items) => {
            let (files, filtered) = descriptors(items);
            if files.is_empty() {
                return Err(Error::Bounds);
            }
            match shared {
                drive::Shared::Pending => {
                    let state = backend(channel);
                    state.waiting_files = Some((files, filtered));
                    state.offered = Some(offer);
                    state.offer = Some((now + drive::DRIVE_WAIT, None));
                    return Ok(Some(CliprdrSvcMessages::new(Vec::new())));
                }
                drive::Shared::Ready(paths) => send_files(channel, files, filtered, Some(paths))?,
                drive::Shared::Unavailable => send_files(channel, files, filtered, None)?,
            }
        }
    };
    let state = backend(channel);
    state.offered = Some(offer);
    state.offer = Some((now + OFFER_WAIT, None));
    Ok(Some(messages))
}

/// 파일 목록을 알린다. 드라이브 경로가 있으면 라이브러리가 만든 형식 목록을 CF_HDROP이 앞에 붙은 목록으로 바꾼다.
/// 서버가 CF_HDROP을 고르면 드라이브로, FileGroupDescriptorW를 고르면 파일 스트림으로 복사한다.
fn send_files(channel: &mut CliprdrClient, files: Vec<FileDescriptor>, items: Vec<LocalItem>, paths: Option<Vec<String>>) -> Result<CliprdrSvcMessages<Client>, Error> {
    let mut messages: Vec<SvcMessage> = channel.initiate_file_copy(files).map_err(|_| Error::ChannelUnavailable)?.into();
    let state = backend(channel);
    state.local_files = Arc::new(items);
    if paths.is_some() {
        // 라이브러리는 잠금 해제 PDU 뒤 마지막에 형식 목록을 둔다.
        messages.pop();
        let formats = [
            ClipboardFormat::new(ClipboardFormatId::CF_HDROP),
            ClipboardFormat::new(ClipboardFormatId::new(LIBRARY_FILE_LIST)).with_name(ClipboardFormatName::FILE_LIST),
            ClipboardFormat::new(ClipboardFormatId::new(LIBRARY_DROP_EFFECT)).with_name(ClipboardFormatName::PREFERRED_DROP_EFFECT),
        ];
        let list = FormatList::new_unicode(&formats, state.long_names).map_err(|_| Error::Clipboard)?;
        messages.push(SvcMessage::from(ClipboardPdu::FormatList(list)).with_flags(ChannelFlags::SHOW_PROTOCOL));
    }
    state.hdrop = paths;
    Ok(CliprdrSvcMessages::new(messages))
}

/// 드라이브 응답을 기다리던 파일 알림을 보낸다. 서버가 받아들였으면 드라이브 경로를 함께 알린다.
fn flush_files(stage: &mut ActiveStage) -> Result<Vec<u8>, Error> {
    let shared = drive::redirect(stage).map_or(drive::Shared::Unavailable, drive::status);
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else { return Ok(Vec::new()) };
    let state = backend(channel);
    if state.waiting_files.is_none() || shared == drive::Shared::Pending {
        return Ok(Vec::new());
    }
    let (files, items) = state.waiting_files.take().expect("waiting files");
    let paths = match shared {
        drive::Shared::Ready(paths) => Some(paths),
        _ => None,
    };
    let messages = send_files(channel, files, items, paths)?;
    // 알림 응답 기한을 새로 잡는다. 기다리는 입력의 ACK는 그대로 둔다.
    if let Some((deadline, _)) = backend(channel).offer.as_mut() {
        *deadline = Instant::now() + OFFER_WAIT;
    }
    stage.process_svc_processor_messages(messages).map_err(|_| Error::Clipboard)
}

/// 알림을 보낸 입력의 ACK를 서버 응답이나 기한까지 미룬다. 기다리는 알림이 없으면 바로 끝낸다.
pub(super) fn hold(stage: &mut ActiveStage, ack: Ack) {
    let pending = stage
        .get_svc_processor_mut::<CliprdrClient>()
        .map(backend)
        .and_then(|state| state.offer.as_mut())
        .filter(|(_, waiting)| waiting.is_none());
    match pending {
        Some((_, waiting)) => *waiting = Some(ack),
        None => {
            let _ = ack.send(Ok(()));
        }
    }
}

pub(super) fn received(stage: &mut ActiveStage) -> Result<(Vec<u8>, Option<Event>), Error> {
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Ok((Vec::new(), None));
    };
    let event = backend(channel).incoming.take().map(Event::ClipboardText);
    let mut bytes = Vec::new();
    for messages in replies(channel)? {
        bytes.extend(
            stage
                .process_svc_processor_messages(messages)
                .map_err(|_| Error::Clipboard)?,
        );
    }
    bytes.extend(flush_files(stage)?);
    Ok((bytes, event))
}

/// 서버 PDU를 처리한 뒤 보낼 응답이다. 형식 데이터, 파일 내용 응답, 원격 파일 목록 요청 순이다.
fn replies(channel: &mut CliprdrClient) -> Result<Vec<CliprdrSvcMessages<Client>>, Error> {
    let mut batches = Vec::new();
    let state = backend(channel);
    if let Some(format) = state.local_request.take() {
        let response = match (format, state.local.as_deref(), state.hdrop.as_deref()) {
            (TEXT, Some(text), _) => FormatDataResponse::new_unicode_string(text),
            (ClipboardFormatId::CF_HDROP, _, Some(paths)) => FormatDataResponse::new_data(dropfiles(paths)),
            _ => FormatDataResponse::new_error(),
        };
        batches.push(channel.submit_format_data(response).map_err(|_| Error::Clipboard)?);
    } else if std::mem::take(&mut state.announced) {
        batches.push(channel.initiate_copy(&[]).map_err(|_| Error::Clipboard)?);
    }
    while let Some(request) = backend(channel).file_requests.pop_front() {
        let state = backend(channel);
        let files = request.data_id.and_then(|id| state.locked.get(&id)).unwrap_or(&state.local_files).clone();
        batches.push(channel.submit_file_contents(serve(&request, &files)).map_err(|_| Error::Clipboard)?);
    }
    let state = backend(channel);
    if matches!(state.read, ReadState::Idle) {
        if let Some(format) = state.files_format.take() {
            batches.push(channel.initiate_paste(format).map_err(|_| Error::Clipboard)?);
            backend(channel).read = ReadState::Files(Instant::now() + READ_TIMEOUT);
        }
    }
    Ok(batches)
}

/// 서버가 받은 원격 파일 목록이다. 이름 검사를 통과한 항목과 잠금 ID다.
pub(super) fn remote_files(stage: &mut ActiveStage) -> Option<RemoteList> {
    backend(stage.get_svc_processor_mut::<CliprdrClient>()?).remote_files.take()
}

/// 원격 파일 내용 요청을 보낼 PDU로 만든다. 실패하면 요청자에게 바로 알리고 빈 값을 돌려준다.
pub(super) fn request_file(stage: &mut ActiveStage, read: FileRead) -> Vec<u8> {
    let FileRead { index, range, clip, reply } = read;
    let result = (|| {
        let channel = stage.get_svc_processor_mut::<CliprdrClient>().ok_or(Error::ChannelUnavailable)?;
        let state = backend(channel);
        let stream_id = state.next_stream;
        state.next_stream = state.next_stream.wrapping_add(1);
        let (flags, position, requested_size) = match range {
            Some((position, size)) => (FileContentsFlags::RANGE, position, size),
            None => (FileContentsFlags::SIZE, 0, 8),
        };
        let messages = channel
            .request_file_contents(FileContentsRequest { stream_id, index, flags, position, requested_size, data_id: clip })
            .map_err(|_| Error::Clipboard)?;
        let bytes = stage.process_svc_processor_messages(messages).map_err(|_| Error::Clipboard)?;
        Ok((stream_id, bytes))
    })();
    match result {
        Ok((stream_id, bytes)) => {
            if let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() {
                backend(channel).reads.insert(stream_id, reply);
            }
            bytes
        }
        Err(error) => {
            let _ = reply.try_send(Err(error));
            Vec::new()
        }
    }
}

/// 잠금 정리와 오래된 파일 내용 요청 정리를 진행한다. 주기적으로 부른다.
pub(super) fn drive(stage: &mut ActiveStage) -> Result<Vec<u8>, Error> {
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else { return Ok(Vec::new()) };
    if !backend(channel).ready {
        return Ok(Vec::new());
    }
    let messages = channel.drive_timeouts().map_err(|_| Error::Clipboard)?;
    stage.process_svc_processor_messages(messages).map_err(|_| Error::Clipboard)
}

/// 로컬 항목을 설명자로 바꾼다. 라이브러리가 걸러 낼 항목은 미리 빼서 서버가 쓰는 번호와 항목 순서를 맞춘다.
fn descriptors(items: &[LocalItem]) -> (Vec<FileDescriptor>, Vec<LocalItem>) {
    items
        .iter()
        .filter_map(|item| {
            let (parent, name) = item.relative.rsplit_once('/').unwrap_or(("", &item.relative));
            if name.is_empty() || item.relative.encode_utf16().count() > MAX_NAME {
                return None;
            }
            let attributes = if item.is_dir { ClipboardFileAttributes::DIRECTORY } else { ClipboardFileAttributes::ARCHIVE };
            let mut file = FileDescriptor::new(name).with_attributes(attributes);
            if !item.is_dir {
                file = file.with_file_size(item.size);
            }
            if !parent.is_empty() {
                file = file.with_relative_path(parent.replace('/', "\\"));
            }
            Some((file, item.clone()))
        })
        .unzip()
}

/// 유니코드 DROPFILES 구조체다. 20바이트 머리 뒤에 NUL로 끝나는 경로들과 마지막 NUL이 온다.
fn dropfiles(paths: &[String]) -> Vec<u8> {
    let mut data = Vec::new();
    for field in [20_u32, 0, 0, 0, 1] {
        data.extend_from_slice(&field.to_le_bytes());
    }
    for unit in paths.iter().flat_map(|path| path.encode_utf16().chain([0])).chain([0]) {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    data
}

/// 서버의 파일 내용 요청 한 건에 답한다.
fn serve(request: &FileContentsRequest, files: &[LocalItem]) -> FileContentsResponse<'static> {
    let id = request.stream_id;
    let Some(item) = usize::try_from(request.index).ok().and_then(|index| files.get(index)).filter(|item| !item.is_dir) else {
        return FileContentsResponse::new_error(id);
    };
    let result = (|| -> io::Result<FileContentsResponse<'static>> {
        let mut file = std::fs::File::open(&item.absolute)?;
        if request.flags.contains(FileContentsFlags::SIZE) {
            return Ok(FileContentsResponse::new_size_response(id, file.metadata()?.len()));
        }
        file.seek(SeekFrom::Start(request.position))?;
        let mut data = Vec::new();
        file.take(u64::from(request.requested_size.min(MAX_SERVE))).read_to_end(&mut data)?;
        Ok(FileContentsResponse::new_data_response(id, data))
    })();
    result.unwrap_or_else(|_| FileContentsResponse::new_error(id))
}

/// 원격 이름은 믿지 않는다. 빈 이름, `.`, `..`, 드라이브·경로 문자, 장치 이름이 든 항목은 뺀다. 폴더를 먼저 둔다.
fn remote_entries(files: &[FileDescriptor]) -> Vec<(VirtualEntry, i32)> {
    let safe = |part: &&str| {
        !part.is_empty() && *part != "." && *part != ".." && !is_windows_device_name(part)
            && !part.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    };
    let mut entries: Vec<_> = files
        .iter()
        .enumerate()
        .filter_map(|(index, file)| {
            let parts: Vec<&str> = file.relative_path.iter().flat_map(|path| path.split('\\')).chain([file.name.as_str()]).collect();
            if !parts.iter().all(|part| safe(part)) {
                return None;
            }
            let is_dir = file.attributes.is_some_and(|attributes| attributes.contains(ClipboardFileAttributes::DIRECTORY));
            let entry = VirtualEntry { path: parts.join("\\"), is_dir, size: if is_dir { None } else { file.file_size } };
            Some((entry, i32::try_from(index).ok()?))
        })
        .collect();
    entries.sort_by_key(|(entry, _)| !entry.is_dir);
    entries
}

/// 원격 클립보드의 파일이다. 탐색기가 읽을 때 세션에 파일 내용을 요청하고 응답을 기다린다.
pub(crate) struct RemoteFiles {
    entries: Vec<(VirtualEntry, i32)>,
    clip: Option<u32>,
    reads: mpsc::UnboundedSender<FileRead>,
    sizes: Mutex<HashMap<usize, u64>>,
    ahead: Mutex<Ahead>,
    wait: Duration,
}

/// 한 항목에 동시에 걸어 두는 범위 요청 수의 상한이다.
const MAX_AHEAD: usize = 8;
/// 항목 하나에 미리 받아 두는 데이터의 상한이다.
const MAX_AHEAD_BYTES: usize = 4 << 20;
const _: () = assert!(MAX_AHEAD * REMOTE_CHUNK as usize <= MAX_AHEAD_BYTES);

type Reply = sync_mpsc::Receiver<Result<Vec<u8>, Error>>;

/// 순차 읽기를 위한 선읽기 창이다. 요청 순서대로 `chunks`에 두고 앞에서부터 소비한다.
struct Ahead {
    index: usize,
    chunks: VecDeque<Chunk>,
    /// 마지막으로 요청한 조각의 끝 위치다.
    next: u64,
    /// 동시 요청 수다. 서버가 오류로 답하면 1로 줄여 순차 요청한다.
    parallel: usize,
}

struct Chunk {
    offset: u64,
    reply: Reply,
    data: Option<Vec<u8>>,
}

impl Default for Ahead {
    fn default() -> Self {
        Self { index: usize::MAX, chunks: VecDeque::new(), next: 0, parallel: MAX_AHEAD }
    }
}

impl RemoteFiles {
    pub(super) fn new((entries, clip): RemoteList, reads: mpsc::UnboundedSender<FileRead>) -> Self {
        Self { entries, clip, reads, sizes: Mutex::default(), ahead: Mutex::default(), wait: FILE_WAIT }
    }

    fn closed() -> io::Error {
        io::Error::other(super::ipc::message(Error::Closed))
    }

    fn request(&self, index: i32, range: Option<(u64, u32)>) -> io::Result<Reply> {
        let (reply, result) = sync_mpsc::sync_channel(1);
        self.reads.send(FileRead { index, range, clip: self.clip, reply }).map_err(|_| Self::closed())?;
        Ok(result)
    }

    /// 응답을 기다린다. 서버 오류는 `Ok(Err)`로, 시간 초과와 세션 종료는 입출력 오류로 돌려준다.
    fn wait(&self, result: &Reply) -> io::Result<Result<Vec<u8>, Error>> {
        match result.recv_timeout(self.wait) {
            Ok(reply) => Ok(reply),
            Err(sync_mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(io::ErrorKind::TimedOut, super::ipc::message(Error::Timeout))),
            Err(sync_mpsc::RecvTimeoutError::Disconnected) => Err(Self::closed()),
        }
    }

    fn fetch(&self, index: i32, range: Option<(u64, u32)>) -> io::Result<Vec<u8>> {
        let reply = self.request(index, range)?;
        self.wait(&reply)?.map_err(|error| io::Error::other(super::ipc::message(error)))
    }

    fn entry(&self, index: usize) -> io::Result<&(VirtualEntry, i32)> {
        self.entries.get(index).ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    /// 설명자 크기를 쓰고, 없으면 SIZE 요청으로 한 번 받아 둔다.
    fn size(&self, index: usize) -> io::Result<u64> {
        let (entry, remote) = self.entry(index)?;
        if let Some(size) = entry.size.or_else(|| self.sizes.lock().unwrap().get(&index).copied()) {
            return Ok(size);
        }
        let data: [u8; 8] = self.fetch(*remote, None)?.try_into().map_err(|_| io::Error::other(super::ipc::message(Error::Protocol)))?;
        let size = u64::from_le_bytes(data);
        self.sizes.lock().unwrap().insert(index, size);
        Ok(size)
    }

    /// 창이 `size`까지 `parallel`개 조각을 요청해 두도록 채운다.
    fn fill(&self, ahead: &mut Ahead, remote: i32, size: u64) -> io::Result<()> {
        while ahead.chunks.len() < ahead.parallel && ahead.next < size {
            let length = (size - ahead.next).min(u64::from(REMOTE_CHUNK)) as u32;
            let reply = self.request(remote, Some((ahead.next, length)))?;
            ahead.chunks.push_back(Chunk { offset: ahead.next, reply, data: None });
            ahead.next += u64::from(length);
        }
        Ok(())
    }
}

impl VirtualSource for RemoteFiles {
    fn entries(&self) -> io::Result<Vec<VirtualEntry>> {
        (0..self.entries.len())
            .map(|index| {
                let entry = &self.entries[index].0;
                Ok(VirtualEntry { size: if entry.is_dir { None } else { Some(self.size(index)?) }, ..entry.clone() })
            })
            .collect()
    }

    fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let (entry, remote) = self.entry(index)?;
        if entry.is_dir {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let size = self.size(index)?;
        if buf.is_empty() || offset >= size {
            return Ok(0);
        }
        let mut ahead = self.ahead.lock().unwrap();
        loop {
            // 다른 항목이나 다른 위치를 읽으면 맞지 않는 선읽기를 버리고 그 위치부터 다시 요청한다.
            if ahead.index != index || ahead.chunks.front().is_none_or(|chunk| chunk.offset != offset) {
                ahead.index = index;
                ahead.chunks.clear();
                ahead.next = offset;
            }
            self.fill(&mut ahead, *remote, size)?;
            let parallel = ahead.parallel;
            let chunk = ahead.chunks.front_mut().expect("offset is before the end of the file");
            if chunk.data.is_none() {
                match self.wait(&chunk.reply) {
                    Ok(Ok(data)) => chunk.data = Some(data),
                    Err(error) => {
                        ahead.chunks.clear();
                        return Err(error);
                    }
                    // 서버가 동시 요청을 거부하면 순차 요청으로 물러나 같은 위치를 다시 읽는다.
                    Ok(Err(_)) if parallel > 1 => {
                        ahead.parallel = 1;
                        ahead.chunks.clear();
                        continue;
                    }
                    Ok(Err(error)) => {
                        ahead.chunks.clear();
                        return Err(io::Error::other(super::ipc::message(error)));
                    }
                }
            }
            let data = chunk.data.as_mut().expect("chunk data");
            if data.len() as u64 > (size - offset).min(u64::from(REMOTE_CHUNK)) {
                ahead.chunks.clear();
                return Err(io::Error::other(super::ipc::message(Error::Bounds)));
            }
            let count = data.len().min(buf.len());
            buf[..count].copy_from_slice(&data[..count]);
            data.drain(..count);
            chunk.offset += count as u64;
            if data.is_empty() {
                ahead.chunks.pop_front();
            }
            return Ok(count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_drains_old_response_before_accepting_a_new_request() {
        let mut state = TextClipboard {
            read: ReadState::Waiting(Instant::now()),
            ..Default::default()
        };
        let ReadState::Waiting(at) = state.read else {
            unreachable!()
        };
        super::super::wait_deadline(Some(at)).await;
        state.expire(Instant::now());
        assert_eq!(state.incoming.take(), Some(Err(Error::Timeout)));
        state.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
        assert!(matches!(state.read, ReadState::Draining));
        state.on_format_data_response(FormatDataResponse::new_unicode_string("late"));
        assert!(state.incoming.is_none());
        assert!(matches!(state.read, ReadState::Idle));
        state.read = ReadState::Waiting(Instant::now() + READ_TIMEOUT);
        state.on_format_data_response(FormatDataResponse::new_unicode_string("current"));
        assert_eq!(state.incoming.take(), Some(Ok("current".into())));
    }

    #[test]
    fn arrival_at_deadline_never_becomes_clipboard_text() {
        let mut state = TextClipboard {
            read: ReadState::Waiting(Instant::now()),
            ..Default::default()
        };
        state.on_format_data_response(FormatDataResponse::new_unicode_string("late"));
        assert_eq!(state.incoming.take(), Some(Err(Error::Timeout)));
        assert!(matches!(state.read, ReadState::Idle));
    }

    #[test]
    fn oversized_unicode_response_never_reaches_the_local_clipboard() {
        let mut state = TextClipboard {
            read: ReadState::Waiting(Instant::now() + READ_TIMEOUT),
            ..Default::default()
        };
        let text = "한".repeat(MAX_TEXT / 3 + 1);
        state.on_format_data_response(FormatDataResponse::new_unicode_string(&text));
        assert_eq!(state.incoming.take(), Some(Err(Error::Bounds)));
    }

    use ironrdp::{
        cliprdr::pdu::{Capabilities, ClipboardProtocolVersion, FormatListResponse, OwnedFormatDataResponse, PackedFileList},
        svc::SvcProcessor as _,
    };

    fn item(absolute: std::path::PathBuf, relative: &str, is_dir: bool, size: u64) -> LocalItem {
        LocalItem { absolute, relative: relative.into(), is_dir, size }
    }

    /// 서버가 파일 전송 능력을 모두 알리고 첫 형식 목록을 받아들인 클라이언트 채널이다.
    fn ready_channel() -> CliprdrClient {
        let mut channel = CliprdrClient::new(Box::<TextClipboard>::default());
        let all = TextClipboard::default().client_capabilities();
        let server = |pdu: ClipboardPdu<'_>| ironrdp::core::encode_vec(&pdu).unwrap();
        channel.process(&server(ClipboardPdu::Capabilities(Capabilities::new(ClipboardProtocolVersion::V2, all)))).unwrap();
        channel.process(&server(ClipboardPdu::MonitorReady)).unwrap();
        assert!(std::mem::take(&mut backend(&mut channel).announced));
        channel.initiate_copy(&[]).unwrap();
        channel.process(&server(ClipboardPdu::FormatListResponse(FormatListResponse::Ok))).unwrap();
        assert!(backend(&mut channel).ready);
        channel
    }

    fn send(channel: &mut CliprdrClient, pdu: ClipboardPdu<'_>) {
        channel.process(&ironrdp::core::encode_vec(&pdu).unwrap()).unwrap();
    }

    #[test]
    fn local_files_are_offered_once_and_file_contents_requests_read_the_local_file() {
        let directory = std::env::temp_dir().join(format!("zxt-rdp-offer-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("a.txt");
        std::fs::write(&path, b"hello world").unwrap();
        let items = vec![
            item(directory.clone(), "folder", true, 0),
            item(path.clone(), "folder/a.txt", false, 11),
            item(path.clone(), &format!("folder/{}", "x".repeat(MAX_NAME)), false, 11),
        ];
        let mut channel = ready_channel();
        let offer = Offer::Files(items.clone());
        assert!(offer_channel(&mut channel, offer.clone(), drive::Shared::Unavailable).unwrap().is_some());
        // 이름이 너무 긴 항목은 빼서 서버가 쓰는 번호와 로컬 항목 순서가 같다.
        assert_eq!(*backend(&mut channel).local_files, items[..2]);
        let (tx, ack) = oneshot::channel();
        backend(&mut channel).offer.as_mut().unwrap().1 = Some(tx);
        send(&mut channel, ClipboardPdu::FormatListResponse(FormatListResponse::Ok));
        assert_eq!(ack.blocking_recv(), Ok(Ok(())));
        assert!(offer_channel(&mut channel, offer.clone(), drive::Shared::Unavailable).unwrap().is_none(), "같은 내용은 다시 알리지 않는다");

        let request = |stream_id, index, flags, position, requested_size| ClipboardPdu::FileContentsRequest(FileContentsRequest {
            stream_id, index, flags, position, requested_size, data_id: None,
        });
        send(&mut channel, request(1, 1, FileContentsFlags::SIZE, 0, 8));
        send(&mut channel, request(2, 1, FileContentsFlags::RANGE, 6, 100));
        send(&mut channel, request(3, 0, FileContentsFlags::RANGE, 0, 4));
        let state = backend(&mut channel);
        let responses: Vec<_> = state.file_requests.iter().map(|request| serve(request, &state.local_files)).collect();
        assert_eq!(responses[0].data_as_size().unwrap(), 11);
        assert_eq!(responses[1].data(), b"world");
        assert!(responses[2].is_error(), "폴더 내용은 읽지 않는다");
        assert_eq!(replies(&mut channel).unwrap().len(), 3);
        assert!(backend(&mut channel).file_requests.is_empty());

        // 잠근 목록은 새 알림 뒤에도 잠글 때의 항목으로 답한다.
        send(&mut channel, ClipboardPdu::LockData(LockDataId(7)));
        let other = directory.join("b.txt");
        std::fs::write(&other, b"other").unwrap();
        assert!(offer_channel(&mut channel, Offer::Files(vec![item(other, "b.txt", false, 5)]), drive::Shared::Unavailable).unwrap().is_some());
        let state = backend(&mut channel);
        let locked = FileContentsRequest { stream_id: 4, index: 1, flags: FileContentsFlags::RANGE, position: 0, requested_size: 5, data_id: Some(7) };
        assert_eq!(serve(&locked, state.locked.get(&7).unwrap()).data(), b"hello");
        assert!(serve(&locked, &state.local_files).is_error());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    fn sent_pdus(messages: CliprdrSvcMessages<Client>) -> Vec<Vec<u8>> {
        Vec::<SvcMessage>::from(messages).iter().map(|message| message.encode_unframed_pdu().unwrap()).collect()
    }

    fn pdu(bytes: &[u8]) -> ClipboardPdu<'_> {
        ironrdp::core::decode::<ClipboardPdu<'_>>(bytes).unwrap()
    }

    fn announced_formats(bytes: &[u8]) -> Vec<(u32, Option<String>)> {
        let ClipboardPdu::FormatList(list) = pdu(bytes) else { panic!("형식 목록이어야 한다") };
        list.get_formats(true).unwrap().iter().map(|format| (format.id().value(), format.name.as_ref().map(|name| name.value().to_owned()))).collect()
    }

    #[test]
    fn drive_paths_are_offered_as_hdrop_beside_the_file_stream_and_answered_by_format() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.txt");
        std::fs::write(&path, b"abc").unwrap();
        let items = vec![item(path, "a.txt", false, 3)];
        let (files, filtered) = descriptors(&items);
        let mut channel = ready_channel();
        let paths = vec![r"\\tsclient\ZXT\a.txt".to_owned()];
        let pdus = sent_pdus(send_files(&mut channel, files.clone(), filtered.clone(), Some(paths.clone())).unwrap());
        let file_list = Some(ClipboardFormatName::FILE_LIST.value().to_owned());
        let drop_effect = Some(ClipboardFormatName::PREFERRED_DROP_EFFECT.value().to_owned());
        assert_eq!(announced_formats(pdus.last().unwrap()), [(15, None), (LIBRARY_FILE_LIST, file_list.clone()), (LIBRARY_DROP_EFFECT, drop_effect)]);

        // 서버가 CF_HDROP을 고르면 드라이브 경로를 준다.
        send(&mut channel, ClipboardPdu::FormatDataRequest(FormatDataRequest { format: ClipboardFormatId::CF_HDROP }));
        let batches = replies(&mut channel).unwrap();
        let responses = sent_pdus(batches.into_iter().next().unwrap());
        let ClipboardPdu::FormatDataResponse(response) = pdu(&responses[0]) else { panic!() };
        let mut expected = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        expected.extend(paths[0].encode_utf16().chain([0, 0]).flat_map(u16::to_le_bytes));
        assert_eq!(response.data(), expected);
        assert_eq!(dropfiles(&paths), expected);

        // FileGroupDescriptorW를 고르면 라이브러리가 파일 목록으로, 파일 내용 요청은 기존 스트림으로 답한다.
        let replies_now = channel.process(&ironrdp::core::encode_vec(&ClipboardPdu::FormatDataRequest(FormatDataRequest { format: ClipboardFormatId::new(LIBRARY_FILE_LIST) })).unwrap()).unwrap();
        let bytes = replies_now[0].encode_unframed_pdu().unwrap();
        let ClipboardPdu::FormatDataResponse(list) = pdu(&bytes) else { panic!() };
        assert!(!list.is_error() && !list.data().is_empty());
        send(&mut channel, ClipboardPdu::FileContentsRequest(FileContentsRequest {
            stream_id: 5, index: 0, flags: FileContentsFlags::RANGE, position: 0, requested_size: 3, data_id: None,
        }));
        let state = backend(&mut channel);
        assert_eq!(serve(state.file_requests.front().unwrap(), &state.local_files).data(), b"abc");

        // 드라이브가 없으면 CF_HDROP을 알리지 않고 요청에도 오류로 답한다.
        let pdus = sent_pdus(send_files(&mut channel, files, filtered, None).unwrap());
        assert_eq!(announced_formats(pdus.last().unwrap()).len(), 2);
        assert!(!announced_formats(pdus.last().unwrap()).iter().any(|(id, _)| *id == 15));
        backend(&mut channel).file_requests.clear();
        send(&mut channel, ClipboardPdu::FormatDataRequest(FormatDataRequest { format: ClipboardFormatId::CF_HDROP }));
        let responses = sent_pdus(replies(&mut channel).unwrap().into_iter().next().unwrap());
        let ClipboardPdu::FormatDataResponse(response) = pdu(&responses[0]) else { panic!() };
        assert!(response.is_error());
    }

    #[test]
    fn rejected_offer_reports_failure_and_is_offered_again() {
        let mut channel = ready_channel();
        let offer = Offer::Text("abc".into());
        assert!(offer_channel(&mut channel, offer.clone(), drive::Shared::Unavailable).unwrap().is_some());
        let (tx, ack) = oneshot::channel();
        backend(&mut channel).offer.as_mut().unwrap().1 = Some(tx);
        send(&mut channel, ClipboardPdu::FormatListResponse(FormatListResponse::Fail));
        assert_eq!(ack.blocking_recv(), Ok(Err(Error::Clipboard)));
        assert!(offer_channel(&mut channel, offer, drive::Shared::Unavailable).unwrap().is_some());
        // 응답이 없으면 기한에 성공으로 끝내 붙여넣기 키를 보낸다.
        let (tx, ack) = oneshot::channel();
        let state = backend(&mut channel);
        state.offer.as_mut().unwrap().1 = Some(tx);
        state.expire(Instant::now() + OFFER_WAIT);
        assert_eq!(ack.blocking_recv(), Ok(Ok(())));
        assert!(state.offer.is_none());
    }

    #[test]
    fn remote_file_list_is_requested_automatically_and_unsafe_names_are_dropped() {
        let mut channel = ready_channel();
        let format = ClipboardFormat::new(ClipboardFormatId::new(0xC123)).with_name(ClipboardFormatName::FILE_LIST);
        send(&mut channel, ClipboardPdu::FormatList(FormatList::new_unicode(&[format], true).unwrap()));
        assert_eq!(replies(&mut channel).unwrap().len(), 1, "파일 목록을 요청한다");
        assert!(matches!(backend(&mut channel).read, ReadState::Files(_)));
        let directory = FileDescriptor::new("docs").with_attributes(ClipboardFileAttributes::DIRECTORY);
        let files = vec![
            FileDescriptor::new("report.txt").with_file_size(3).with_relative_path("docs"),
            directory,
            FileDescriptor::new("con.txt").with_file_size(1),
            FileDescriptor::new("bad:name").with_file_size(1),
            FileDescriptor::new("plain").with_file_size(9),
        ];
        let list = OwnedFormatDataResponse::new_file_list(&PackedFileList { files }).unwrap();
        send(&mut channel, ClipboardPdu::FormatDataResponse(list));
        let state = backend(&mut channel);
        assert!(matches!(state.read, ReadState::Idle));
        let (entries, clip) = state.remote_files.take().unwrap();
        assert!(clip.is_some(), "파일 목록을 받으면 원격 클립보드를 잠근다");
        let entry = |path: &str, is_dir, size| VirtualEntry { path: path.into(), is_dir, size };
        assert_eq!(entries, vec![
            (entry("docs", true, None), 1),
            (entry("docs\\report.txt", false, Some(3)), 0),
            (entry("plain", false, Some(9)), 4),
        ]);
        let absolute = [FileDescriptor::new("x").with_relative_path("C:\\Users"), FileDescriptor::new("y").with_relative_path("\\share")];
        assert!(remote_entries(&absolute).is_empty());
    }

    #[test]
    fn remote_reads_pair_responses_by_stream_and_time_out() {
        let (reads, mut requests) = mpsc::unbounded_channel();
        let entries = vec![(VirtualEntry { path: "a.bin".into(), is_dir: false, size: None }, 4)];
        let files = Arc::new(RemoteFiles::new((entries.clone(), Some(9)), reads.clone()));
        let mut state = TextClipboard::default();
        let reader = std::thread::spawn({
            let files = files.clone();
            move || {
                let mut buf = vec![0; 1 << 20];
                let first = files.read(0, 0, &mut buf).map(|n| buf[..n].to_vec());
                let end = files.read(0, 10, &mut buf);
                (first, end)
            }
        });
        // SIZE 요청에 10바이트로 답한 뒤 범위 요청은 파일 크기까지만 온다.
        for (stream_id, answer) in [(1_u32, 10_u64.to_le_bytes().to_vec()), (2, b"0123456789".to_vec())] {
            let request = requests.blocking_recv().unwrap();
            assert_eq!((request.index, request.clip), (4, Some(9)));
            if stream_id == 2 {
                assert_eq!(request.range, Some((0, 10)));
            }
            state.reads.insert(stream_id, request.reply);
            state.on_file_contents_response(FileContentsResponse::new_data_response(99, vec![1]));
            state.on_file_contents_response(FileContentsResponse::new_data_response(stream_id, answer));
        }
        let (first, end) = reader.join().unwrap();
        assert_eq!(first.unwrap(), b"0123456789");
        assert_eq!(end.unwrap(), 0, "파일 끝");

        let mut quick = RemoteFiles::new((entries, None), reads);
        quick.wait = Duration::from_millis(20);
        let quick = Arc::new(quick);
        let pending = std::thread::spawn({
            let quick = quick.clone();
            move || quick.read(0, 0, &mut [0; 4]).unwrap_err().kind()
        });
        let request = requests.blocking_recv().unwrap();
        assert_eq!(pending.join().unwrap(), io::ErrorKind::TimedOut);
        drop(request);
        // 세션이 끝나 요청 채널이 닫히면 바로 오류다.
        drop(requests);
        assert!(quick.read(0, 0, &mut [0; 4]).is_err());
    }

    /// 탐색기 쪽 읽기 요청을 기다린다. 오지 않으면 실패한다.
    fn next_read(requests: &mut mpsc::UnboundedReceiver<FileRead>) -> FileRead {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match requests.try_recv() {
                Ok(read) => return read,
                Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(error) => panic!("읽기 요청이 오지 않았다: {error:?}"),
            }
        }
    }

    fn content(size: usize) -> Arc<Vec<u8>> {
        Arc::new((0..size).map(|i| (i * 7 % 251) as u8).collect())
    }

    fn answer(read: FileRead, content: &[u8]) {
        let (position, length) = read.range.unwrap();
        let start = position as usize;
        read.reply.try_send(Ok(content[start..start + length as usize].to_vec())).unwrap();
    }

    /// 한 항목을 처음부터 끝까지 순차로 읽는 탐색기 흉내다.
    fn read_all(files: Arc<RemoteFiles>) -> std::thread::JoinHandle<io::Result<Vec<u8>>> {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let mut buf = vec![0; 64 * 1024];
            loop {
                let count = files.read(0, out.len() as u64, &mut buf)?;
                if count == 0 {
                    return Ok(out);
                }
                out.extend_from_slice(&buf[..count]);
            }
        })
    }

    fn sized(size: usize, reads: mpsc::UnboundedSender<FileRead>) -> Arc<RemoteFiles> {
        let entry = VirtualEntry { path: "a.bin".into(), is_dir: false, size: Some(size as u64) };
        Arc::new(RemoteFiles::new((vec![(entry, 3)], None), reads))
    }

    #[test]
    fn sequential_reads_keep_eight_ranges_in_flight_and_match_the_file() {
        let chunk = REMOTE_CHUNK as usize;
        let size = 20 * chunk + 123;
        let data = content(size);
        let (reads, mut requests) = mpsc::unbounded_channel();
        let reader = read_all(sized(size, reads));
        // 응답 전에 8개 범위가 이어서 요청되고, 미리 받을 양은 상한 안이다.
        let first: Vec<_> = (0..MAX_AHEAD).map(|_| next_read(&mut requests)).collect();
        let ranges: Vec<_> = first.iter().map(|read| read.range.unwrap()).collect();
        assert_eq!(ranges, (0..MAX_AHEAD).map(|i| ((i * chunk) as u64, REMOTE_CHUNK)).collect::<Vec<_>>());
        assert!(ranges.iter().map(|(_, length)| *length as usize).sum::<usize>() <= MAX_AHEAD_BYTES);
        std::thread::sleep(Duration::from_millis(30));
        assert!(requests.try_recv().is_err(), "응답 전에는 9번째 요청을 보내지 않는다");
        let mut expected = 0_u64;
        for read in first {
            assert_eq!(read.range.unwrap().0, expected);
            expected += u64::from(read.range.unwrap().1);
            answer(read, &data);
        }
        while expected < size as u64 {
            let read = next_read(&mut requests);
            assert_eq!(read.range.unwrap().0, expected, "같은 구간을 두 번 요청하지 않는다");
            expected += u64::from(read.range.unwrap().1);
            answer(read, &data);
        }
        assert_eq!(reader.join().unwrap().unwrap(), *data);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn seek_discards_prefetched_ranges_and_restarts_at_the_new_offset() {
        let chunk = REMOTE_CHUNK as usize;
        let size = 20 * chunk;
        let data = content(size);
        let (reads, mut requests) = mpsc::unbounded_channel();
        let files = sized(size, reads);
        let reader = std::thread::spawn({
            let files = files.clone();
            move || {
                let mut buf = [0; 100];
                let head = files.read(0, 0, &mut buf).map(|n| buf[..n].to_vec());
                let far = files.read(0, 10 * chunk as u64 + 5, &mut buf).map(|n| buf[..n].to_vec());
                (head, far)
            }
        });
        let mut first: VecDeque<_> = (0..MAX_AHEAD).map(|_| next_read(&mut requests)).collect();
        answer(first.pop_front().unwrap(), &data);
        let restart = next_read(&mut requests);
        assert_eq!(restart.range, Some((10 * chunk as u64 + 5, REMOTE_CHUNK)));
        // 버린 선읽기의 응답은 받는 쪽이 없다.
        for stale in first {
            assert!(stale.reply.try_send(Ok(Vec::new())).is_err());
        }
        answer(restart, &data);
        let (head, far) = reader.join().unwrap();
        assert_eq!(head.unwrap(), data[..100]);
        assert_eq!(far.unwrap(), data[10 * chunk + 5..10 * chunk + 105]);
    }

    #[test]
    fn rejected_parallel_range_falls_back_to_one_request_at_a_time() {
        let chunk = REMOTE_CHUNK as usize;
        let size = 3 * chunk;
        let data = content(size);
        let (reads, mut requests) = mpsc::unbounded_channel();
        let reader = read_all(sized(size, reads));
        let first: Vec<_> = (0..3).map(|_| next_read(&mut requests)).collect();
        first[0].reply.try_send(Err(Error::Clipboard)).unwrap();
        let mut expected = 0_u64;
        while expected < size as u64 {
            let read = next_read(&mut requests);
            assert_eq!(read.range, Some((expected, REMOTE_CHUNK)));
            std::thread::sleep(Duration::from_millis(20));
            assert!(requests.try_recv().is_err(), "순차 모드에서는 응답 전에 다음 구간을 요청하지 않는다");
            expected += u64::from(REMOTE_CHUNK);
            answer(read, &data);
        }
        assert_eq!(reader.join().unwrap().unwrap(), *data);
        drop(first);

        // 순차 모드에서도 오류가 나면 탐색기에 오류를 돌려준다.
        let (reads, mut requests) = mpsc::unbounded_channel();
        let files = sized(size, reads);
        let reader = std::thread::spawn({
            let files = files.clone();
            move || files.read(0, 0, &mut [0; 16]).is_err()
        });
        for read in (0..3).map(|_| next_read(&mut requests)).collect::<Vec<_>>() {
            let _ = read.reply.try_send(Err(Error::Clipboard));
        }
        next_read(&mut requests).reply.try_send(Err(Error::Clipboard)).unwrap();
        assert!(reader.join().unwrap());
    }
}
