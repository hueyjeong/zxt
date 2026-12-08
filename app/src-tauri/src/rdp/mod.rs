#[cfg(windows)]
mod account_dialog;
pub(crate) mod accounts;
mod clipboard;
mod connect;
mod display;
mod drive;
mod frame;
pub(crate) mod ipc;
mod native;
pub(crate) mod route;
mod trust;

use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use ironrdp::{
    cliprdr::CliprdrClient,
    connector::{
        DesktopSize,
        connection_activation::{ConnectionActivationFactory, ConnectionActivationState},
    },
    dvc::DrdynvcClient,
    graphics::image_processing::PixelFormat,
    pdu::input::{
        fast_path::{FastPathInputEvent, KeyboardFlags},
        mouse::{MousePdu, PointerFlags},
    },
    session::{
        ActiveStage, ActiveStageBuilder, ActiveStageOutput, fast_path::ProcessorBuilder,
        image::DecodedImage,
    },
    pdu::geometry::InclusiveRectangle,
};
use ironrdp_tokio::FramedWrite as _;
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinHandle,
    time::{sleep_until, timeout},
};
use tokio_rustls::rustls::{self, pki_types::ServerName};

pub use frame::{Frame, Rect};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const INPUT_WAIT: Duration = Duration::from_millis(500);
/// 클립보드 잠금과 오래된 파일 내용 요청을 정리하는 주기다.
const CLIPBOARD_TICK: Duration = Duration::from_secs(5);
static SLOTS: Semaphore = Semaphore::const_new(4);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionId(u64);

/// The remote DNS identity does not change when the TCP stream comes from a tunnel.
struct Target {
    endpoint: route::Endpoint,
    server_name: String,
    size: DesktopSize,
    /// 데스크톱 배율(%)이다. 100~500만 서버에 알리고 0은 알리지 않는다.
    scale: u32,
    /// 사용자가 승인한 경우에만 NLA 없는 서버에 TLS 전용으로 한 번 재연결한다.
    tls_only: bool,
}

/// Local authentication data; never serialized or sent to the renderer.
struct Account {
    username: String,
    domain: Option<String>,
    password: zeroize::Zeroizing<String>,
}

impl Account {
    /// 계정 창에 다시 채울 `도메인\계정` 형식이다.
    fn login(&self) -> String {
        match &self.domain {
            Some(domain) => format!("{domain}\\{}", self.username),
            None => self.username.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Bounds,
    /// 형식은 맞지만 현재 화면 밖을 가리키는 화면 갱신이다. 끝 좌표(포함)를 담는다.
    OutOfImage { right: u16, bottom: u16 },
    Busy,
    /// 요청한 크기가 서버가 Display Control 능력으로 알린 최대 면적을 넘는다.
    DisplayLimit,
    /// 앞선 복사 응답을 기다리는 중이다. 다시 보내도 풀리지 않으므로 busy와 나눠 알린다.
    CopyPending,
    ChannelUnavailable,
    Clipboard,
    Closed,
    Credentials,
    InvalidServerName,
    InvalidForwardDestination,
    Tcp,
    Negotiation,
    TlsOnlyRequired,
    TrustStore,
    TlsIdentity,
    Authentication,
    Activation,
    Protocol,
    StaleDisplay,
    Transport,
    Timeout,
    /// 놓거나 복사한 로컬 파일을 읽지 못했다.
    LocalFiles,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Channels {
    /// MCS assignment, then the server's CLIPRDR initialization and current text advertisement.
    pub cliprdr_mcs_id: Option<u16>,
    pub cliprdr_ready: bool,
    pub remote_clipboard_text: bool,
    /// Server-opened DVC and the area announced in Display Control capabilities.
    pub display_dvc_id: Option<u32>,
    pub display_max_area: Option<u64>,
}

pub enum Event {
    Frame(Frame),
    Channels(Channels),
    ClipboardText(Result<String, Error>),
    /// 원격에서 복사한 파일이다. 로컬 클립보드에 가상 파일로 올린다.
    RemoteFiles(clipboard::RemoteFiles),
}

pub enum Input {
    ScanCode {
        code: u8,
        extended: bool,
        released: bool,
    },
    Pointer {
        x: u16,
        y: u16,
        action: Pointer,
    },
    /// IME 조합이 끝난 글자 하나다. UTF-16 단위로 나눠 누름과 뗌을 한 PDU에 보낸다.
    Unicode(char),
    OfferClipboardText(String),
    ReadClipboardText,
    /// 로컬 클립보드나 놓은 파일을 원격 클립보드에 알린다. 서버 응답이나 기한까지 ACK를 미룬다.
    OfferLocal(clipboard::Offer),
    Resize {
        width: u16,
        height: u16,
        /// 데스크톱 배율(%)이다. 100~500 밖이면 보내지 않는다.
        scale: u32,
    },
}

#[derive(Clone, Copy)]
pub enum Pointer {
    Move,
    Button { button: MouseButton, pressed: bool },
    Wheel { units: i16, horizontal: bool },
}

#[derive(Clone, Copy)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

type Command = (Option<u64>, Input, oneshot::Sender<Result<(), Error>>);

/// The owning tab must close this session before dropping its tunnel or reconnecting.
/// Send input only from the focused tab. A fresh session owns a fresh command queue.
pub struct Session {
    id: SessionId,
    input: mpsc::Sender<Command>,
    events: mpsc::Receiver<(u64, Event)>,
    task: JoinHandle<Result<(), Error>>,
    display_generation: u64,
}

/// Clone for focused input while the session owner awaits events.
#[derive(Clone)]
pub struct InputHandle {
    id: SessionId,
    input: mpsc::Sender<Command>,
}

impl Session {
    /// Resolve the NLA account only after TLS verifies the remote DNS identity.
    /// A successful return starts event delivery; the first Frame is the display-ready signal.
    /// `approved_roots` adds Rust-approved DER CAs to the platform roots, never WebView input.
    async fn open<F, Fut, A, AFut>(
        target: Target,
        approved_roots: rustls::RootCertStore,
        trust: trust::Trust<A>,
        resolve: F,
        auth: ipc::AuthIo<'_>,
    ) -> Result<Self, Error>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Account, Error>>,
        A: FnOnce(trust::Request) -> AFut,
        AFut: Future<Output = Result<bool, Error>>,
    {
        frame::frame_len(target.size.width, target.size.height)?;
        let name = route::server_name(&target.server_name).ok_or(Error::InvalidServerName)?;
        let permit = SLOTS.try_acquire().map_err(|_| Error::Busy)?;
        let roots = connect::trusted_roots(approved_roots)?;
        Self::open_with_tls(target, name, connect::tls_config(roots), trust, resolve, permit, auth).await
    }

    async fn open_with_tls<F, Fut, A, AFut>(
        target: Target,
        name: ServerName<'static>,
        tls: connect::Tls,
        trust: trust::Trust<A>,
        resolve: F,
        permit: tokio::sync::SemaphorePermit<'static>,
        auth: ipc::AuthIo<'_>,
    ) -> Result<Self, Error>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Account, Error>>,
        A: FnOnce(trust::Request) -> AFut,
        AFut: Future<Output = Result<bool, Error>>,
    {
        let (result, mut transport) = connect::connect(target, name, tls, trust, resolve, auth).await?;
        let id = SessionId(
            NEXT_ID
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| Error::Busy)?,
        );
        let mut inbound = frame::Inbound::default();
        inbound.io_id = result.io_channel_id;
        inbound.clipboard_id = result
            .static_channels
            .get_channel_id_by_type::<CliprdrClient>();
        inbound.display_carrier_id = result
            .static_channels
            .get_channel_id_by_type::<DrdynvcClient>();
        let mut graphics = Graphics::new(result.desktop_size)?;
        let mut active = ActiveStageBuilder {
            static_channels: result.static_channels,
            user_channel_id: result.user_channel_id,
            io_channel_id: result.io_channel_id,
            message_channel_id: result.message_channel_id,
            share_id: result.share_id,
            compression_type: result.compression_type,
            enable_server_pointer: result.enable_server_pointer,
            pointer_software_rendering: result.pointer_software_rendering,
        }
        .build();
        let (tx, mut rx) = mpsc::channel::<Command>(1);
        let (event_tx, events) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            // 원격 파일을 읽는 쪽(탐색기)이 보내는 파일 내용 요청이다. 세션이 끝나면 받는 쪽이 닫혀 요청이 실패한다.
            let (file_tx, mut file_rx) = mpsc::unbounded_channel();
            let mut clipboard_timer = tokio::time::interval(CLIPBOARD_TICK);
            clipboard_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let _permit = permit;
            timeout(MAX_LIFETIME, async {
                let mut channels = Channels::default();
                // 화면 외 이벤트만 쌓는다. 화면은 바뀐 영역을 합쳐 두었다가 이벤트를 보낼 수 있을 때 한 번에 만든다.
                let mut pending = VecDeque::new();
                let mut dirty: Option<InclusiveRectangle> = None;
                let mut display_generation = 1_u64;
                let mut normalizer = frame::Normalizer::new(inbound.io_id);
                // 서버 연결이 끊기거나 서버가 세션을 끝내도 이미 받은 화면을 탭에 넘긴 뒤 끝낸다.
                let mut ended: Option<Result<(), Error>> = None;
                let mut resizing = display::Resizing::default();
                'session: loop {
                    if let Some(result) = ended.filter(|_| pending.is_empty() && dirty.is_none()) {
                        return result;
                    }
                    let clipboard_deadline = clipboard::deadline(&mut active);
                    // 탭이 이벤트를 받을 수 있으면 먼저 보낸다. 탭이 앞 화면을 처리하는 동안에는 서버를 계속 읽어 바뀐 영역을 합친다.
                    tokio::select! { biased;
                        permit = event_tx.reserve(), if !pending.is_empty() || dirty.is_some() => {
                            let permit = permit.map_err(|_| Error::Closed)?;
                            let event = match pending.pop_front() {
                                Some(event) => event,
                                None => {
                                    // 탭이 앞 화면을 받는 동안 도착한 갱신은 모두 이 한 프레임에 들어간다.
                                    let Some(frame) = graphics.update(id, &dirty.take().expect("dirty rect"))? else { continue };
                                    graphics.ready = true;
                                    Event::Frame(frame)
                                }
                            };
                            permit.send((display_generation, event));
                        }
                        command = rx.recv() => {
                            let Some((generation, command, ack)) = command else {
                                // 탭이 입력을 모두 놓으면 붙여 둔 드라이브를 떼고 끝낸다.
                                if ended.is_none() {
                                    let messages = drive::redirect(&mut active).map(drive::detach).unwrap_or_default();
                                    let _ = write(&mut transport, &drive::encode(&mut active, messages).unwrap_or_default()).await;
                                }
                                return Ok(());
                            };
                            if ack.is_closed() { continue; }
                            // 서버가 끝낸 세션에는 입력을 쓰지 않는다. 쓰기 실패가 정상 종료 결과(`Ok`)를 덮는다.
                            if ended.is_some() {
                                let _ = ack.send(Err(Error::Closed));
                                continue;
                            }
                            if generation.is_some_and(|generation| generation != display_generation) {
                                let _ = ack.send(Err(Error::StaleDisplay));
                                continue;
                            }
                            // 탭에 보낼 채널·클립보드 이벤트가 밀린 상태는 복사 진행 중이 아니다. busy로 답하고 탭은 알림만 띄운다.
                            if matches!(command, Input::ReadClipboardText) && !pending.is_empty() {
                                let _ = ack.send(Err(Error::Busy));
                                continue;
                            }
                            let resize = match command { Input::Resize { width, height, .. } => Some((width, height)), _ => None };
                            let offer = matches!(command, Input::OfferLocal(_));
                            let data = encode(&mut active, &graphics, channels, command);
                            let outcome = match data {
                                Ok(data) => write(&mut transport, &data).await,
                                Err(error) => Err(error),
                            };
                            if let (Some((width, height)), Ok(())) = (resize, outcome) { resizing.requested(width, height); }
                            if offer && outcome.is_ok() { clipboard::hold(&mut active, ack); } else { let _ = ack.send(outcome); }
                            if matches!(outcome, Err(Error::Transport | Error::Timeout)) { outcome?; }
                        }
                        () = wait_deadline(clipboard_deadline) => {
                            let (data, event) = clipboard::expire(&mut active)?;
                            write(&mut transport, &data).await?;
                            if let Some(event) = event { pending.push_back(event); }
                        }
                        Some(read) = file_rx.recv() => {
                            if ended.is_some() { continue; }
                            let data = clipboard::request_file(&mut active, read);
                            write(&mut transport, &data).await?;
                        }
                        _ = clipboard_timer.tick(), if ended.is_none() => {
                            let data = clipboard::drive(&mut active)?;
                            write(&mut transport, &data).await?;
                        }
                        next = connect::read_bounded(&mut transport, &ironrdp::pdu::RDP_HINT, Error::Transport, None), if pending.is_empty() && ended.is_none() => {
                            let pdu = match next {
                                Ok(pdu) => pdu,
                                Err(error) => { ended = Some(Err(error)); continue; }
                            };
                            let action = ironrdp::pdu::find_size(&pdu).map_err(|_| Error::Protocol)?.ok_or(Error::Protocol)?.action;
                            let pdus = match resizing.skip(normalizer.normalize(action, &pdu, &graphics.image))? {
                                Some(frame::Normalized::Pass) => vec![(action, pdu)],
                                Some(frame::Normalized::Drop) | None => Vec::new(),
                                Some(frame::Normalized::Replace(pdus)) => pdus,
                            };
                            for (action, pdu) in pdus {
                                let Some(pixels) = resizing.skip(inbound.check(action, &pdu, &graphics.image))? else { continue };
                                let outputs = active.process(&mut graphics.image, action, &pdu).map_err(|_| Error::Protocol)?;
                                for output in outputs {
                                    match output {
                                        ActiveStageOutput::ResponseFrame(data) => write(&mut transport, &data).await?,
                                        ActiveStageOutput::GraphicsUpdate(rect) if pixels => {
                                            use ironrdp::pdu::geometry::Rectangle as _;
                                            dirty = Some(dirty.take().map_or_else(|| rect.clone(), |previous| previous.union(&rect)));
                                        }
                                        ActiveStageOutput::DeactivateAll => {
                                            graphics = timeout(IO_TIMEOUT, reactivate(&mut transport, &mut active, &result.activation_factory, inbound.io_id))
                                                .await.map_err(|_| Error::Timeout)??;
                                            display_generation += 1;
                                            inbound.reset_graphics();
                                            normalizer = frame::Normalizer::new(inbound.io_id);
                                            resizing.reactivated();
                                            dirty = None;
                                        }
                                        ActiveStageOutput::Terminate(_) => {
                                            ended = Some(Ok(()));
                                            continue 'session;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            let next_channels = channel_state(&mut active, inbound.clipboard_id);
                            if next_channels != channels {
                                channels = next_channels;
                                pending.push_back(Event::Channels(channels));
                            }
                            let (reply, event) = clipboard::received(&mut active)?;
                            write(&mut transport, &reply).await?;
                            if let Some(event) = event { pending.push_back(event); }
                            if let Some(list) = clipboard::remote_files(&mut active) {
                                pending.push_back(Event::RemoteFiles(clipboard::RemoteFiles::new(list, file_tx.clone())));
                            }
                        }
                    }
                }
            }).await.map_err(|_| Error::Timeout)?
        });
        Ok(Self {
            id,
            input: tx,
            events,
            task,
            display_generation: 0,
        })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn input_handle(&self) -> InputHandle {
        InputHandle {
            id: self.id,
            input: self.input.clone(),
        }
    }

    pub async fn input(&self, id: SessionId, input: Input) -> Result<(), Error> {
        self.input_handle().input(id, input).await
    }

    /// Drain events to resume server reads; a full queue never blocks local input or timers.
    pub async fn next(&mut self) -> Option<Event> {
        let (generation, event) = self.events.recv().await?;
        self.display_generation = generation;
        Some(event)
    }

    /// Cancels the task and waits for the socket and queued input to be dropped.
    pub async fn close(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    /// Call once after `next` returns `None`. Reports the terminal stage without secret data.
    pub async fn finish(mut self) -> Result<(), Error> {
        self.events.close();
        (&mut self.task).await.map_err(|_| Error::Closed)?
    }
}

impl InputHandle {
    /// Takes one bounded command; rejects mismatched IDs and reports `Busy` when the queue stays full.
    pub async fn input(&self, id: SessionId, input: Input) -> Result<(), Error> {
        self.send(id, None, input).await
    }

    async fn send(&self, id: SessionId, generation: Option<u64>, input: Input) -> Result<(), Error> {
        if id != self.id {
            return Err(Error::Closed);
        }
        if let Input::OfferClipboardText(text) | Input::OfferLocal(clipboard::Offer::Text(text)) = &input {
            if text.len() > clipboard::MAX_TEXT || text.contains('\0') {
                return Err(Error::Bounds);
            }
        }
        let (tx, rx) = oneshot::channel();
        // 세션 작업이 잠시 쓰기 중이어도 입력을 버리지 않도록 정해진 시간만 기다린다.
        self.input
            .send_timeout((generation, input, tx), INPUT_WAIT)
            .await
            .map_err(|error| match error {
                mpsc::error::SendTimeoutError::Timeout(_) => Error::Busy,
                mpsc::error::SendTimeoutError::Closed(_) => Error::Closed,
            })?;
        rx.await.map_err(|_| Error::Closed)?
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Graphics {
    image: DecodedImage,
    ready: bool,
}

impl Graphics {
    fn new(size: DesktopSize) -> Result<Self, Error> {
        frame::frame_len(size.width, size.height)?;
        Ok(Self {
            image: DecodedImage::new(PixelFormat::RgbA32, size.width, size.height),
            ready: false,
        })
    }

    fn update(
        &self,
        id: SessionId,
        dirty: &ironrdp::pdu::geometry::InclusiveRectangle,
    ) -> Result<Option<Frame>, Error> {
        // IronRDP can report a rectangle after ignoring a compressed bitmap it could not decode.
        // RGBA starts transparent and every supported successful bitmap write sets alpha opaque.
        if !self.ready && !frame::has_pixels(&self.image, dirty)? {
            return Ok(None);
        }
        let event = frame::patch(id, &self.image, dirty, !self.ready)?;
        Ok(Some(event))
    }
}

async fn write(transport: &mut connect::Transport, data: &[u8]) -> Result<(), Error> {
    if !data.is_empty() {
        timeout(IO_TIMEOUT, transport.write_all(data))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Transport)?;
    }
    Ok(())
}

async fn wait_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn reactivate(
    transport: &mut connect::Transport,
    stage: &mut ActiveStage,
    factory: &ConnectionActivationFactory,
    io_id: u16,
) -> Result<Graphics, Error> {
    let mut sequence = factory.create();
    loop {
        connect::reactivation_step(transport, &mut sequence, io_id).await?;
        if let ConnectionActivationState::Finalized {
            desktop_size,
            share_id,
            enable_server_pointer,
            pointer_software_rendering,
        } = sequence.connection_activation_state()
        {
            let graphics = Graphics::new(desktop_size)?;
            stage.set_fastpath_processor(
                ProcessorBuilder {
                    io_channel_id: sequence.io_channel_id(),
                    user_channel_id: sequence.user_channel_id(),
                    share_id,
                    enable_server_pointer,
                    pointer_software_rendering,
                    bulk_decompressor: None,
                }
                .build(),
            );
            stage.set_share_id(share_id);
            stage.set_enable_server_pointer(enable_server_pointer);
            return Ok(graphics);
        }
    }
}

fn channel_state(stage: &mut ActiveStage, cliprdr_mcs_id: Option<u16>) -> Channels {
    let mut state = Channels {
        cliprdr_mcs_id,
        ..Default::default()
    };
    if let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() {
        let clip = clipboard::backend(channel);
        state.cliprdr_ready = clip.ready;
        state.remote_clipboard_text = clip.remote_text;
    }
    if let Some(channel) = stage.get_dvc::<display::DisplayControl>() {
        state.display_dvc_id = channel.channel_id();
        if state.display_dvc_id.is_some() {
            state.display_max_area = channel
                .channel_processor_downcast_ref::<display::DisplayControl>()
                .and_then(display::DisplayControl::max_area);
        }
    }
    state
}

fn encode(
    active: &mut ActiveStage,
    graphics: &Graphics,
    channels: Channels,
    command: Input,
) -> Result<Vec<u8>, Error> {
    use ironrdp::core::encode_vec;
    use ironrdp::pdu::input::fast_path::FastPathInput;

    if !graphics.ready {
        return Err(Error::Busy);
    }
    let input = match command {
        Input::ScanCode {
            code,
            extended,
            released,
        } => {
            if code == 0 || code > 0x7f {
                return Err(Error::Bounds);
            }
            let mut flags = KeyboardFlags::empty();
            flags.set(KeyboardFlags::EXTENDED, extended);
            flags.set(KeyboardFlags::RELEASE, released);
            FastPathInputEvent::KeyboardEvent(flags, code)
        }
        Input::Pointer { x, y, action } => {
            if x >= graphics.image.width() || y >= graphics.image.height() {
                return Err(Error::Bounds);
            }
            let (flags, units) = match action {
                Pointer::Move => (PointerFlags::MOVE, 0),
                Pointer::Button { button, pressed } => {
                    let mut flags = match button {
                        MouseButton::Left => PointerFlags::LEFT_BUTTON,
                        MouseButton::Middle => PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                        MouseButton::Right => PointerFlags::RIGHT_BUTTON,
                    };
                    flags.set(PointerFlags::DOWN, pressed);
                    (flags, 0)
                }
                Pointer::Wheel { units, horizontal } => {
                    if units == 0 || !(-256..=255).contains(&units) {
                        return Err(Error::Bounds);
                    }
                    let flag = if horizontal {
                        PointerFlags::HORIZONTAL_WHEEL
                    } else {
                        PointerFlags::VERTICAL_WHEEL
                    };
                    (flag, units)
                }
            };
            FastPathInputEvent::MouseEvent(MousePdu {
                flags,
                number_of_wheel_rotation_units: units,
                x_position: x,
                y_position: y,
            })
        }
        Input::Unicode(character) => {
            return encode_vec(&unicode_input(character)?).map_err(|_| Error::Protocol);
        }
        Input::Resize { width, height, scale } => {
            let area = channels.display_max_area.ok_or(Error::ChannelUnavailable)?;
            display::check(width, height, area)?;
            return display::encode_resize(active, width, height, scale);
        }
        command @ (Input::OfferClipboardText(_) | Input::ReadClipboardText | Input::OfferLocal(_)) => {
            return clipboard::command(active, command);
        }
    };
    encode_vec(&FastPathInput::single(input)).map_err(|_| Error::Protocol)
}

/// TS_UNICODE_KEYBOARD_EVENT 묶음이다. BMP 밖 글자는 상위·하위 서러게이트를 차례로 누르고 같은 순서로 뗀다.
fn unicode_input(character: char) -> Result<ironrdp::pdu::input::fast_path::FastPathInput, Error> {
    use ironrdp::pdu::input::fast_path::FastPathInput;
    if character.is_control() {
        return Err(Error::Bounds);
    }
    let mut buffer = [0_u16; 2];
    let units = character.encode_utf16(&mut buffer);
    let events = [KeyboardFlags::empty(), KeyboardFlags::RELEASE]
        .into_iter()
        .flat_map(|flags| units.iter().map(move |unit| FastPathInputEvent::UnicodeKeyboardEvent(flags, *unit)))
        .collect();
    FastPathInput::new(events).map_err(|_| Error::Protocol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_input_presses_then_releases_each_utf16_unit() {
        let events = |character| unicode_input(character).unwrap().input_events().to_vec();
        let press = |unit| FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::empty(), unit);
        let release = |unit| FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::RELEASE, unit);
        assert_eq!(events('한'), [press(0xD55C), release(0xD55C)]);
        assert_eq!(events('😀'), [press(0xD83D), press(0xDE00), release(0xD83D), release(0xDE00)]);
        assert_eq!(unicode_input('\n').err(), Some(Error::Bounds));
        assert_eq!(unicode_input('\u{85}').err(), Some(Error::Bounds));
    }
}
