use super::remote;
use crate::ssm::CancellationToken;
use crate::ssh::{ConnectionPlan, nano::Startup, terminal::{DirectLaunch, ForwardLaunch, SavedLaunch}};
use super::{CHUNK, CLOSED, CloseResult, ControlBinding, Event, LocalClose, WINDOW, stage};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{self, Read, Write},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

const POLL: Duration = Duration::from_millis(10);
const START_TIMEOUT: Duration = Duration::from_secs(5);
const ACK_TIMEOUT: Duration = Duration::from_secs(15);
const ACK_STALLED: &str = "ack: 출력 처리 확인 시간이 초과되었습니다";
const WRITE_TIMED_OUT: &str = "제어 세션 쓰기 시간이 초과되었습니다";

pub(crate) enum Stop {
    Closed,
    Disconnected(String),
}

#[derive(Default)]
struct Flow {
    connected: bool,
    started: bool,
    attached: bool,
    attach_error: Option<String>,
    start_deadline: Option<std::time::Instant>,
    child_exited: bool,
    finished: bool,
    stop: Option<Stop>,
    ssm_identity: Option<remote::SsmIdentity>,
    sftp: Option<SftpOwner>,
    editor_cancel: Option<CancellationToken>,
    editor_start: Option<tokio::sync::oneshot::Sender<()>>,
    editor_startup: Option<Startup>,
    #[cfg(any(windows, target_os = "linux"))]
    stored: Option<CancellationToken>,
    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
    elevation: Option<CancellationToken>,
    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
    remote_elevation: Option<Arc<crate::elevation::remote::State>>,
    sent: u64,
    acked: u64,
    ack_deadline: Option<std::time::Instant>,
    write_deadline: Option<Instant>,
    // 마지막 Enter·Ctrl-C·Ctrl-U 이후 사용자 입력이 있다. AI 입력은 이 값과 시각을 바꾸지 않는다.
    typed: bool,
    typed_at: Option<Instant>,
    // 종료를 확인하지 못한 AI 명령의 nonce다. 사용자 CR·Ctrl-C나 같은 nonce의 늦은 표지까지 다음 AI 입력을 막는다.
    ai_unfinished: Option<String>,
}

struct SftpOwner {
    plan: Arc<ConnectionPlan>,
    cancel: CancellationToken,
    workers: Option<TaskTracker>,
}

impl Flow {
    fn expire_start(&mut self) {
        if self.stop.is_none() && self.start_deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            self.stop = Some(Stop::Disconnected("start: 시작 요청 시간이 초과되었습니다".into()));
        }
    }

    fn expire_ack(&mut self) {
        if self.stop.is_none() && self.ack_deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            self.stop = Some(Stop::Disconnected(ACK_STALLED.into()));
        }
    }

    fn expire_write(&mut self) {
        if self.stop.is_none() && self.write_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            self.stop = Some(Stop::Disconnected(WRITE_TIMED_OUT.into()));
        }
    }

    fn live(&self) -> Result<(), String> {
        if !self.started || self.child_exited || self.stop.is_some() {
            return Err(CLOSED.into());
        }
        Ok(())
    }
}

pub(crate) enum Launch {
    Local(CommandBuilder),
    Ssm(remote::Target),
    AiControl(remote::Target, Arc<ControlBinding>),
    Ssh(DirectLaunch),
    /// SSH-over-SSM은 탭을 연 뒤 작업자가 전달을 준비한다.
    Forward(ForwardLaunch),
    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
    Elevated(crate::elevation::Launch),
    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
    RemoteElevated(crate::elevation::remote::Launch),
}

impl Launch {
    pub(super) fn is_ssm(&self) -> bool {
        matches!(self, Self::Ssm(_) | Self::AiControl(..))
    }

    /// 열기 응답을 먼저 보내고 시작 요청 뒤에 취소 토큰으로 원격 준비를 진행한다.
    pub(super) fn defers_start(&self) -> bool {
        self.is_ssm() || matches!(self, Self::Forward(_))
    }
}

impl From<SavedLaunch> for Launch {
    fn from(launch: SavedLaunch) -> Self {
        match launch {
            SavedLaunch::Ready(launch) => Self::Ssh(launch),
            SavedLaunch::Forward(launch) => Self::Forward(launch),
        }
    }
}

pub(crate) struct Session {
    pub(super) owner: String,
    pub(super) document: Option<u64>,
    control: bool,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    pub(super) control_submit: Mutex<()>,
    // 열기 응답 뒤 원격 준비를 진행하는 탭(SSM 셸, SSH-over-SSM)만 취소 토큰을 갖는다.
    cancel: Option<CancellationToken>,
    // SSM 셸(제어 세션 포함)이다. SSH-over-SSM은 SSH 세션으로 본다.
    ssm: bool,
    close_result: Mutex<CloseResult>,
    unconfirmed: Mutex<Option<remote::Remote>>,
    ssh_pending: Mutex<Option<OwnedSsh>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    flow: Mutex<Flow>,
    wake: Condvar,
    pub(super) ai_run: Mutex<Option<super::ai_run::Pending>>,
    /// 탭을 연 실행 종류(`local`·`ssh`·`ssm`·`elevated`)다. 탭 실행이 아니면 없다.
    pub(super) launch: Option<&'static str>,
    // 사용자 입력과 AI 입력의 "마지막 확인 + 쓰기"를 한 순서로 묶는다.
    input_gate: Mutex<()>,
}

struct OwnedSsh {
    child: Box<dyn Child + Send + Sync>,
    _plan: Arc<ConnectionPlan>,
}

impl Session {
    pub(super) fn new(owner: &str, ssm: bool) -> Self {
        Self::with_cancel(owner, ssm.then(CancellationToken::new), ssm, false)
    }

    /// 탭 실행의 종류에 맞춰 취소 토큰과 SSM 셸 여부를 따로 정한다.
    pub(super) fn for_launch(owner: &str, command: &Launch) -> Self {
        let mut session = Self::with_cancel(owner, command.defers_start().then(CancellationToken::new), command.is_ssm(), false);
        session.launch = Some(match command {
            Launch::Local(_) => "local",
            Launch::Ssm(_) | Launch::AiControl(..) => "ssm",
            Launch::Ssh(_) | Launch::Forward(_) => "ssh",
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            Launch::Elevated(_) | Launch::RemoteElevated(_) => "elevated",
        });
        session
    }

    pub(crate) fn dedicated(binding: &ControlBinding) -> Self {
        Self::with_cancel("", Some(binding.cancel_token().clone()), true, true)
    }

    fn with_cancel(owner: &str, cancel: Option<CancellationToken>, ssm: bool, control: bool) -> Self {
        Self {
            owner: owner.into(),
            document: None,
            control,
            cancel,
            ssm,
            control_submit: Mutex::new(()),
            close_result: Mutex::new(CloseResult::default()),
            unconfirmed: Mutex::new(None),
            ssh_pending: Mutex::new(None),
            master: Mutex::new(None),
            writer: Mutex::new(None),
            flow: Mutex::new(Flow::default()),
            wake: Condvar::new(),
            ai_run: Mutex::new(None),
            launch: None,
            input_gate: Mutex::new(()),
        }
    }

    /// 사용자가 지금 줄을 입력하는 중이다.
    pub(super) fn typed_line(&self) -> bool { self.flow.lock().unwrap().typed }

    /// `at` 뒤에 사용자 입력이 있었다.
    pub(super) fn typed_since(&self, at: Instant) -> bool { self.flow.lock().unwrap().typed_at.is_some_and(|typed| typed > at) }

    pub(super) fn is_ssm(&self) -> bool {
        self.ssm
    }

    /// 열기 응답 뒤 원격 준비를 진행하는 탭이다. 닫을 때 결과를 보존한다.
    pub(super) fn defers_start(&self) -> bool {
        self.cancel.is_some()
    }

    pub(super) fn with_ssm_identity<T>(&self, check: impl FnOnce(&remote::SsmIdentity, &CancellationToken) -> T) -> Option<T> {
        let flow = self.flow.lock().unwrap();
        flow.live().ok()?;
        let cancel = self.cancel.as_ref()?;
        if flow.finished || cancel.is_cancelled() { return None; }
        Some(check(flow.ssm_identity.as_ref()?, cancel))
    }

    pub(super) fn sftp_context(&self) -> Option<(Arc<ConnectionPlan>, CancellationToken, TaskTrackerToken)> {
        let mut flow = self.flow.lock().unwrap();
        flow.live().ok()?;
        let sftp = flow.sftp.as_mut()?;
        let worker = sftp.workers.get_or_insert_with(TaskTracker::new).token();
        Some((Arc::clone(&sftp.plan), sftp.cancel.child_token(), worker))
    }

    pub(super) fn launch(
        self: &Arc<Self>,
        size: PtySize,
        command: Launch,
        send: impl Fn(Event) -> Result<(), String> + Send + 'static,
        retired: impl FnOnce(&Arc<Session>) + Send + 'static,
    ) -> Result<(), String> {
        self.begin_launch(size, command, send, retired)?.recv()
            .map_err(|error| stage("open handshake", error))?
    }

    pub(super) fn begin_launch(
        self: &Arc<Self>,
        size: PtySize,
        command: Launch,
        send: impl Fn(Event) -> Result<(), String> + Send + 'static,
        retired: impl FnOnce(&Arc<Session>) + Send + 'static,
    ) -> Result<mpsc::Receiver<Result<(), String>>, String> {
        if self.control != matches!(command, Launch::AiControl(..)) || self.control && self.document.is_some() {
            if !self.control { self.finish(); }
            return Err(stage("open", "제어 세션에는 전용 PTY가 필요합니다"));
        }
        let this = Arc::clone(self);
        let (ready, opened) = mpsc::sync_channel(1);
        let deferred = command.defers_start();
        if self.control && self.flow.lock().unwrap().stop.is_some() { return Err(CLOSED.into()); }
        if let Err(error) = thread::Builder::new().name("terminal-pty".into()).spawn(move || {
            let mut retired = Some(retired);
            let mut complete = || {
                if let Some(retired) = retired.take() {
                    retired(&this);
                    if !this.control { this.finish(); }
                }
            };
            let result = this.run(size, command, send, &ready, &mut complete);
            if let Err(error) = result {
                if deferred {
                    this.flow.lock().unwrap().attach_error = Some(error);
                } else {
                    let _ = ready.send(Err(error));
                }
            }
            complete();
            // 문서나 탭이 사라져도 자식과 계획은 실제 종료 확인까지 감독자가 소유한다.
            while this.observe_ssh() {
                thread::sleep(Duration::from_millis(250));
            }
        }) {
            if !self.control { self.finish(); }
            return Err(stage("PTY worker", error));
        }
        Ok(opened)
    }

    fn run(
        &self,
        size: PtySize,
        command: Launch,
        send: impl Fn(Event) -> Result<(), String> + Send + 'static,
        ready: &mpsc::SyncSender<Result<(), String>>,
        complete: &mut impl FnMut(),
    ) -> Result<(), String> {
        let ssm = command.is_ssm();
        let deferred = command.defers_start();
        if deferred {
            let mut flow = self.flow.lock().unwrap();
            if self.control && flow.stop.is_some() { return Err(CLOSED.into()); }
            flow.start_deadline = Some(std::time::Instant::now() + START_TIMEOUT);
            let _ = ready.send(Ok(()));
            while let Some(deadline) = flow.start_deadline {
                flow.expire_start();
                if flow.stop.is_some() { return Err(CLOSED.into()); }
                flow = self.wake.wait_timeout(flow, deadline.saturating_duration_since(std::time::Instant::now())).unwrap().0;
            }
            if flow.stop.is_some() { return Err(CLOSED.into()); }
        }
        let command = match command {
            Launch::Forward(forward) => {
                send(Event::Connecting)?;
                // 탭 닫기·문서 전환·창과 앱 종료가 이 토큰을 취소해 전달 준비를 멈춘다.
                Launch::Ssh(forward.prepare(self.cancel.as_ref().unwrap())?)
            }
            command => command,
        };
        let control = match &command {
            Launch::AiControl(_, binding) => Some(binding.as_ref()),
            _ => None,
        };
        let _cancel_control = control.map(|binding| {
            let guard = binding.cancel_token().clone().drop_guard();
            binding.admit(|| Ok(()))?;
            binding.forward_request_cancel();
            Ok::<_, String>(guard)
        }).transpose()?;
        let mut remote = match &command {
            Launch::Ssm(target) => Some(tauri::async_runtime::block_on(target.prepare(None, self.cancel.as_ref().unwrap()))?),
            Launch::AiControl(target, binding) => Some(tauri::async_runtime::block_on(target.prepare_control(binding))?),
            Launch::Local(_) | Launch::Ssh(_) | Launch::Forward(_) => None,
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            Launch::Elevated(_) => None,
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            Launch::RemoteElevated(_) => None,
        };
        // 취소된 준비가 늦게 끝나도 여기서 계획을 버려 PTY와 ssh를 시작하지 않는다.
        if self.flow.lock().unwrap().stop.is_some() {
            return Err(stage("open", CLOSED));
        }
        if ssm { send(Event::Connecting)?; }
        let mut ssh_plan = None;
        #[cfg(windows)]
        let job = remote.as_ref().map(|_| process_job::Job::new()).transpose()
            .map_err(|error| stage("SSM Job", error))?;
        let (pair, mut remote_child) = if let Some(request) = remote.as_mut() {
            match request.spawn(size, self.cancel.as_ref().unwrap()) {
                Ok((pair, child)) => (pair, Some(child)),
                Err(error) => return Err(self.after_failed_spawn(error, remote.take())),
            }
        } else {
            (native_pty_system().openpty(size).map_err(|e| stage("openpty", e))?, None)
        };
        let setup = || {
            // portable-pty 0.9는 프로세스 생성 시 Job 목록을 받지 않는다.
            #[cfg(windows)]
            if let (Some(job), Some(child)) = (&job, &remote_child) {
                job.assign(child.as_ref()).map_err(|error| stage("SSM Job", error))?;
            }
            #[cfg(unix)]
            set_nonblocking(pair.master.as_ref()).map_err(|e| stage("nonblocking", e))?;
            let reader = pair.master.try_clone_reader().map_err(|e| stage("clone reader", e))?;
            let writer = pair.master.take_writer().map_err(|e| stage("take writer", e))?;
            Ok((reader, writer))
        };
        let (reader, writer) = match setup() {
            Ok(io) => io,
            Err(error) => {
                if let Some(child) = remote_child.as_mut() { self.terminate(child.as_mut(), Some(pair.master.as_ref())); }
                #[cfg(windows)]
                drop(job);
                drop(pair);
                return Err(self.after_failed_spawn(error, remote.take()));
            }
        };
        let send = Arc::new(Mutex::new(send));
        // askpass가 저장 비밀번호를 건넸는지다. 종료 코드와 함께 인증 실패를 판정한다.
        let delivered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let send_event = |event| (send.lock().unwrap())(event);
        thread::scope(|scope| {
            let (event_tx, event_rx) = mpsc::sync_channel(1);
            let (diagnostic_tx, diagnostic_rx) = mpsc::sync_channel(1);
            let drain = thread::Builder::new().name("terminal-output".into()).spawn_scoped(scope, move || {
                if deferred {
                    drop(self.wake.wait_while(self.flow.lock().unwrap(), |flow| {
                        !flow.attached && flow.stop.is_none()
                    }).unwrap());
                }
                let mut diagnostic = ssm.then(remote::StartDiagnostic::new);
                let mut tail = crate::ssh::terminal::AuthTail::default();
                let end = self.drain(reader, &send_event, diagnostic.as_mut(), &mut tail);
                let _ = diagnostic_tx.send(if end.is_ok() { (diagnostic, Some(tail)) } else { (None, None) });
                if let Err(error) = end {
                    self.stop(Stop::Disconnected(error));
                }
                // Only this worker sends, including the final status, so channel order is stable.
                if let Ok(event) = event_rx.recv() {
                    let mut event = match self.flow.lock().unwrap().stop.as_ref() {
                        Some(Stop::Closed) => None,
                        Some(Stop::Disconnected(error)) => Some(Event::Disconnected(error.clone())),
                        None => event,
                    };
                    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                    if let Some(state) = &self.flow.lock().unwrap().remote_elevation {
                        event = remote_final(event, state);
                    }
                    if let Some(error) = self.close_result().warning() {
                        event = Some(Event::Disconnected(match event {
                            Some(Event::Disconnected(reason)) => format!("{reason}; {error}"),
                            _ => error,
                        }));
                    }
                    if let Some(event) = event {
                        let _ = send_event(event);
                    }
                }
            });
            let drain = match drain {
                Ok(drain) => drain,
                Err(error) => {
                    if let Some(child) = remote_child.as_mut() { self.terminate(child.as_mut(), Some(pair.master.as_ref())); }
                    #[cfg(windows)]
                    drop(job);
                    drop(writer);
                    drop(pair);
                    return Err(self.after_failed_spawn(stage("reader worker", error), remote.take()));
                }
            };
            enum Prepared {
                Remote,
                Command(CommandBuilder),
                Saved(crate::ssh::terminal::DirectLaunch),
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                Elevated(crate::elevation::Launch),
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                RemoteElevated(crate::elevation::remote::Launch),
            }
            #[cfg(any(windows, target_os = "linux"))]
            let mut stored_exchange = None;
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            let mut elevation_exchange = None;
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            let mut remote_state = None;
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            let mut remote_frame = None;
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            let mut remote_bridge = None;
            let mut notice = None;
            let mut editor = None;
            let prepared = match command {
                Launch::Ssm(_) | Launch::AiControl(..) => Prepared::Remote,
                Launch::Forward(_) => unreachable!("전달 준비 뒤에는 SSH 실행으로 바뀐다"),
                Launch::Local(command) => Prepared::Command(command),
                Launch::Ssh(mut launch) => {
                    if launch.editor_requested() {
                        let cancel = CancellationToken::new();
                        {
                            let mut flow = self.flow.lock().unwrap();
                            if flow.stop.is_some() { cancel.cancel(); }
                            flow.editor_cancel = Some(cancel.clone());
                        }
                        if let Some((mut running, started)) = launch.prepare_editor(cancel) {
                            let startup = running.take_startup();
                            let mut flow = self.flow.lock().unwrap();
                            flow.editor_start = Some(started);
                            flow.editor_startup = startup;
                            editor = Some(running);
                        }
                    }
                    notice = launch.notice().map(str::to_owned);
                    Prepared::Saved(launch)
                }
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                Launch::Elevated(launch) => Prepared::Elevated(launch),
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                Launch::RemoteElevated(launch) => Prepared::RemoteElevated(launch),
            };
            let mut child = match prepared {
                Prepared::Remote => remote_child.take().unwrap(),
                Prepared::Command(command) => {
                    if self.flow.lock().unwrap().stop.is_some() {
                        self.teardown(pair, writer, event_tx, drain);
                        return Err(stage("open", CLOSED));
                    }
                    match pair.slave.spawn_command(command) {
                        Ok(child) => child,
                        Err(error) => {
                            self.teardown(pair, writer, event_tx, drain);
                            return Err(stage("spawn", format_args!("{error:#}")));
                        }
                    }
                }
                Prepared::Saved(launch) => {
                    if self.flow.lock().unwrap().stop.is_some() {
                        self.teardown(pair, writer, event_tx, drain);
                        return Err(stage("open", CLOSED));
                    }
                    match launch.spawn(&*pair.slave) {
                        Ok(spawn) => {
                            ssh_plan = Some(spawn.plan);
                            #[cfg(any(windows, target_os = "linux"))]
                            {
                                stored_exchange = spawn.stored;
                            }
                            spawn.child
                        }
                        Err(error) => {
                            self.teardown(pair, writer, event_tx, drain);
                            return Err(stage("SSH", error));
                        }
                    }
                }
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                Prepared::Elevated(launch) => {
                    if self.flow.lock().unwrap().stop.is_some() {
                        self.teardown(pair, writer, event_tx, drain);
                        return Err(stage("open", CLOSED));
                    }
                    match launch.spawn(&*pair.slave) {
                        Ok((child, exchange)) => {
                            elevation_exchange = Some(exchange);
                            child
                        }
                        Err(error) => {
                            self.teardown(pair, writer, event_tx, drain);
                            return Err(stage("sudo", crate::elevation::failure(error)
                                .unwrap_or("sudo 승격 실행을 시작할 수 없습니다")));
                        }
                    }
                }
                #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                Prepared::RemoteElevated(launch) => {
                    if self.flow.lock().unwrap().stop.is_some() {
                        self.teardown(pair, writer, event_tx, drain);
                        return Err(stage("open", CLOSED));
                    }
                    let crate::elevation::remote::Launch { command, frame, bridge, state } = launch;
                    match pair.slave.spawn_command(command) {
                        Ok(child) => {
                            remote_state = Some(Arc::clone(&state));
                            remote_frame = Some(frame);
                            remote_bridge = Some((bridge, state));
                            child
                        }
                        Err(error) => {
                            self.teardown(pair, writer, event_tx, drain);
                            return Err(stage("원격 sudo", format_args!("{error:#}")));
                        }
                    }
                }
            };
            self.close_result.lock().unwrap().local = LocalClose::Unconfirmed;
            drop(pair.slave);
            *self.writer.lock().unwrap() = Some(writer);
            *self.master.lock().unwrap() = Some(pair.master);
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            if let Some(frame) = remote_frame.take() {
                let mut writer = self.writer.lock().unwrap();
                if let Some(writer) = writer.as_mut()
                    && let Err(error) = writer.write_all(&frame).and_then(|_| writer.flush())
                {
                    self.stop(Stop::Disconnected(stage("원격 승격 요청", error)));
                }
            }
            {
                let mut flow = self.flow.lock().unwrap();
                flow.attached = true;
                // 시작 요청을 먼저 받은 탭은 연결된 뒤 편집기 시작을 알린다.
                if flow.started && let Some(editor) = flow.editor_start.take() { let _ = editor.send(()); }
                if flow.stop.is_none() {
                    flow.sftp = ssh_plan.as_ref().map(|plan| SftpOwner {
                        plan: Arc::clone(plan),
                        cancel: CancellationToken::new(),
                        workers: None,
                    });
                    #[cfg(any(windows, target_os = "linux"))]
                    if let Some(exchange) = stored_exchange.take() {
                        let cancel = CancellationToken::new();
                        flow.stored = Some(cancel.clone());
                        let events = Arc::clone(&send);
                        let delivered = Arc::clone(&delivered);
                        // 교환 결과를 관찰해 승인 뒤 금고 오류를 사용자 상태로 전달한다.
                        let _ = thread::Builder::new().name("stored-auth".into())
                            .spawn(move || watch_stored(exchange, cancel, events, delivered));
                    }
                    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                    if let Some(exchange) = elevation_exchange.take() {
                        let cancel = CancellationToken::new();
                        flow.elevation = Some(cancel.clone());
                        let events = Arc::clone(&send);
                        let _ = thread::Builder::new().name("elevation-auth".into())
                            .spawn(move || watch_elevation(exchange, cancel, events));
                    }
                    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                    if let Some(state) = remote_state.take() {
                        flow.remote_elevation = Some(state);
                    }
                }
                if !deferred { flow.start_deadline = Some(std::time::Instant::now() + START_TIMEOUT); }
                self.wake.notify_all();
            }
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            if let Some((bridge, state)) = remote_bridge.take() {
                let events = Arc::clone(&send);
                let _ = thread::Builder::new().name("remote-elevation".into()).spawn(move || {
                    crate::elevation::remote::watch(bridge, state, |message| {
                        let _ = (events.lock().unwrap())(Event::Notice(message.into()));
                    });
                });
            }
            if !deferred { let _ = ready.send(Ok(())); }
            if let Some(notice) = notice
                && let Err(error) = send_event(Event::Notice(notice))
            {
                self.stop(Stop::Disconnected(stage("channel", error)));
            }

            let mut connected = false;
            let event = thread::scope(|scope| {
                if let Some(remote) = remote.as_ref() {
                    let connected = &mut connected;
                    scope.spawn(move || {
                        let cancel = self.cancel.as_ref().unwrap();
                        let result = remote.wait_connected(cancel, self.document.is_some()).and_then(|identity| {
                            *connected = true;
                            if !cancel.is_cancelled() {
                                {
                                    let mut flow = self.flow.lock().unwrap();
                                    if flow.live().is_ok() {
                                        flow.connected = self.control;
                                        flow.ssm_identity = identity;
                                    }
                                }
                                send_event(Event::Ready { account_id: remote.account_id().into() })?;
                            }
                            Ok(())
                        });
                        if let Err(error) = result && !cancel.is_cancelled() {
                            self.stop(Stop::Disconnected(error));
                        }
                    });
                }
                let event = self.reap(child.as_mut(), ssh_plan.as_deref());
                if let Some(cancel) = &self.cancel { cancel.cancel(); }
                // 레지스트리에서 세션을 빼기 전에 승인된 로컬 생성 호출을 회수한다.
                if self.document.is_some() && ssm { self.wait_control_submit(); }
                event
            });
            let sftp = self.flow.lock().unwrap().sftp.take();
            if let Some(owner) = &sftp { owner.cancel.cancel(); }
            drop(editor);
            if let Some(SftpOwner { workers, .. }) = sftp {
                if let Some(workers) = workers {
                    workers.close();
                    if !workers.is_empty() {
                        tauri::async_runtime::block_on(workers.wait());
                    }
                }
            }
            if let Some(plan) = ssh_plan
                && self.close_result().local == LocalClose::Unconfirmed
            {
                *self.ssh_pending.lock().unwrap() = Some(OwnedSsh { child, _plan: plan });
                // ConPTY 해제와 출력 스레드 대기는 회수 오류 응답을 지연시키지 않는다.
                complete();
            }
            #[cfg(windows)]
            drop(job);
            let master = self.master.lock().unwrap().take();
            #[cfg(windows)]
            if let Ok(mut writer) = self.writer.try_lock() {
                writer.take();
            }
            // ConPTY closes with the drain worker still available. A stop bypasses ACK credit
            // and drains/discards until the console releases its output pipe.
            drop(master);
            self.writer.lock().unwrap().take();
            let event = match event {
                Some(Event::Exited(254)) if ssm && !connected => {
                    if let Some(error) = diagnostic_rx.recv().ok().and_then(|(output, _)| output).and_then(|output| output.rejection(254)) {
                        drop(remote.take());
                        Some(Event::Disconnected(error))
                    } else {
                        Some(Event::Exited(254))
                    }
                }
                // 저장 비밀번호를 건넨 뒤 인증 거부로 끝났으면 구조화된 코드로 알린다.
                Some(Event::Exited(255)) if delivered.load(std::sync::atomic::Ordering::Relaxed) => {
                    let rejected = diagnostic_rx.recv().ok().and_then(|(_, tail)| tail).is_some_and(|tail| tail.rejected(true, 255));
                    Some(if rejected { Event::AuthRejected } else { Event::Exited(255) })
                }
                event => event,
            };
            self.cleanup(remote.take());
            let _ = event_tx.send(event);
            let _ = drain.join();
            Ok(())
        })
    }

    pub(super) fn cleanup(&self, remote: Option<remote::Remote>) {
        if let Some(mut remote) = remote {
            let (status, target) = remote.close();
            let mut result = self.close_result.lock().unwrap();
            result.remote = status;
            result.target = target;
            if status == remote::RemoteClose::Unconfirmed {
                *self.unconfirmed.lock().unwrap() = Some(remote);
            }
        }
    }

    fn after_failed_spawn(&self, error: String, remote: Option<remote::Remote>) -> String {
        self.cleanup(remote);
        match self.close_result().warning() {
            None => error,
            Some(cleanup) => format!("{error}; {cleanup}"),
        }
    }

    pub(crate) fn close_result(&self) -> CloseResult {
        self.close_result.lock().unwrap().clone()
    }

    pub(super) fn cleanup_result(&self) -> Result<(), String> {
        self.close_result().warning().map_or(Ok(()), Err)
    }

    pub(super) fn recheck_cleanup(&self) -> CloseResult {
        {
            let mut pending = self.ssh_pending.lock().unwrap();
            if let Some(ssh) = pending.as_mut() {
                match terminate_ssh(ssh.child.as_mut()) {
                    Ok(_) => self.confirm_ssh(&mut pending),
                    Err(error) => self.set_ssh_error(error),
                }
            }
        }
        // 다시 확인은 자격 재발급까지 수십 초 걸릴 수 있으므로 잠금 밖에서 한다.
        let pending = self.unconfirmed.lock().unwrap().take();
        if let Some(mut request) = pending {
            if request.recheck_closed() {
                self.close_result.lock().unwrap().remote = remote::RemoteClose::Confirmed;
            } else {
                self.unconfirmed.lock().unwrap().get_or_insert(request);
            }
        }
        self.close_result()
    }

    fn confirm_ssh(&self, pending: &mut Option<OwnedSsh>) {
        pending.take();
        let mut result = self.close_result.lock().unwrap();
        result.local = LocalClose::CliReaped;
        result.local_error = None;
    }

    fn observe_ssh(&self) -> bool {
        let mut pending = self.ssh_pending.lock().unwrap();
        if let Some(ssh) = pending.as_mut()
            && matches!(poll_ssh(ssh.child.as_mut()), Ok(Some(_)))
        {
            self.confirm_ssh(&mut pending);
        }
        pending.is_some()
    }

    fn set_ssh_error(&self, error: String) {
        self.close_result.lock().unwrap().local_error = Some(stage("SSH 자식 종료 확인 불가", error));
    }

    fn teardown(
        &self,
        pair: portable_pty::PtyPair,
        writer: Box<dyn Write + Send>,
        event: mpsc::SyncSender<Option<Event>>,
        drain: thread::ScopedJoinHandle<'_, ()>,
    ) {
        self.stop(Stop::Closed);
        drop(writer);
        drop(pair);
        drop(event);
        let _ = drain.join();
    }

    fn reap(&self, child: &mut dyn Child, plan: Option<&ConnectionPlan>) -> Option<Event> {
        let ssh = plan.is_some();
        loop {
            let mut flow = self.flow.lock().unwrap();
            // SSH-over-SSM 전달이 먼저 끝나면 SSH 자식을 정리하고 종료 사유를 탭에 표시한다.
            if flow.stop.is_none() && let Some(reason) = plan.and_then(ConnectionPlan::forward_ended) {
                flow.stop = Some(Stop::Disconnected(reason));
            }
            flow.expire_start();
            flow.expire_ack();
            if self.control {
                flow.expire_write();
                if flow.stop.is_none() && self.cancel.as_ref().unwrap().is_cancelled() {
                    flow.stop = Some(Stop::Closed);
                }
            }
            #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
            if flow.stop.is_none()
                && flow
                    .remote_elevation
                    .as_ref()
                    .is_some_and(|state| state.abort())
            {
                flow.stop = Some(Stop::Disconnected("원격 승격 채널이 단절되었습니다".into()));
            }
            if flow.stop.is_some() {
                self.wake.notify_all();
                drop(flow);
                if ssh {
                    return self.ssh_exit(terminate_ssh(child).map(|_| None));
                }
                self.terminate(child, self.master.lock().unwrap().as_deref().map(|master| master as &dyn MasterPty));
                return None;
            }
            if let Some(deadline) = flow.start_deadline {
                // Keep the ConPTY reader ready to drain on start or timeout.
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                drop(self.wake.wait_timeout(flow, remaining).unwrap());
                continue;
            }
            if ssh {
                match poll_ssh(child) {
                    Ok(None) => drop(self.wake.wait_timeout(flow, POLL).unwrap()),
                    result => {
                        flow.child_exited = true;
                        self.wake.notify_all();
                        drop(flow);
                        return self.ssh_exit(result.map_err(|error| stage("wait", error)));
                    }
                }
                continue;
            }
            match child_ready(child) {
                Ok(true) => {
                    flow.child_exited = true;
                    #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
                    if let Some(state) = &flow.remote_elevation {
                        state.run_done.cancel();
                    }
                    self.wake.notify_all();
                    drop(flow);
                    return Some(match child.wait() {
                        Ok(status) => {
                            self.close_result.lock().unwrap().local = LocalClose::CliReaped;
                            Event::Exited(status.exit_code())
                        }
                        Err(error) => Event::Disconnected(stage("wait", error)),
                    });
                }
                Ok(false) => drop(self.wake.wait_timeout(flow, POLL).unwrap()),
                Err(error) => {
                    flow.child_exited = true;
                    drop(flow);
                    self.stop(Stop::Disconnected(stage("wait", error)));
                    self.terminate(child, self.master.lock().unwrap().as_deref().map(|master| master as &dyn MasterPty));
                    return None;
                }
            }
        }
    }

    fn ssh_exit(&self, result: Result<Option<portable_pty::ExitStatus>, String>) -> Option<Event> {
        match result {
            Ok(status) => {
                self.close_result.lock().unwrap().local = LocalClose::CliReaped;
                status.map(|status| Event::Exited(status.exit_code()))
            }
            Err(error) => {
                self.set_ssh_error(error);
                // 종료 상태 조회 실패 후에도 입출력을 깨우고 출력 크레딧 대기를 푼다.
                let mut flow = self.flow.lock().unwrap();
                if flow.stop.is_none() {
                    flow.stop = Some(Stop::Closed);
                }
                self.wake.notify_all();
                None
            }
        }
    }

    fn terminate(&self, child: &mut dyn Child, _master: Option<&dyn MasterPty>) {
        self.close_result.lock().unwrap().local = LocalClose::Unconfirmed;
        #[cfg(unix)]
        if let Some(pid) = child.process_id() {
            if let Some(master) = _master {
                kill_foreground(master, pid as libc::pid_t);
            }
            // Only the supervisor reaps the child, so its PID cannot yet be recycled.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            let _ = child.kill();
        }
        if child.wait().is_ok() {
            self.close_result.lock().unwrap().local = LocalClose::CliReaped;
        }
    }

    #[cfg(all(test, any(windows, unix)))]
    pub(super) fn terminate_fixture(&self, child: &mut dyn Child, master: &dyn MasterPty) {
        self.terminate(child, Some(master));
    }

    fn drain(&self, mut reader: Box<dyn Read + Send>, send: &impl Fn(Event) -> Result<(), String>, mut diagnostic: Option<&mut remote::StartDiagnostic>,
        tail: &mut crate::ssh::terminal::AuthTail) -> Result<(), String> {
        let mut buffer = [0; CHUNK];
        let mut startup: Option<Startup> = None;
        loop {
            let mut flow = self.flow.lock().unwrap();
            while flow.stop.is_none() && (!flow.started || flow.sent - flow.acked == WINDOW as u64) {
                flow = self.wait_for_ack(flow);
            }
            if let Some(editor) = flow.editor_startup.take() { startup = Some(editor); }
            let limit = if flow.stop.is_some() {
                #[cfg(unix)]
                return Ok(());
                #[cfg(windows)]
                CHUNK
            } else {
                CHUNK.min(WINDOW - (flow.sent - flow.acked) as usize)
            };
            drop(flow);

            let count = match reader.read(&mut buffer[..limit]) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                #[cfg(unix)]
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let flow = self.flow.lock().unwrap();
                    if flow.stop.is_some() { break; }
                    if flow.child_exited {
                        drop(flow);
                        // The child could have written after the first EAGAIN but before reaping.
                        match reader.read(&mut buffer[..limit]) {
                            Ok(0) => break,
                            Ok(count) => count,
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            Err(error) => return Err(stage("read", error)),
                        }
                    } else {
                        drop(self.wake.wait_timeout(flow, POLL).unwrap());
                        continue;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
                Err(error) => {
                    // The reader must keep draining on ConPTY shutdown after an IPC error;
                    // a failed native read itself has already released the pending read.
                    return Err(stage("read", error));
                }
            };
            let bytes = &buffer[..count];
            if let Some(output) = &mut diagnostic { output.record(bytes); }
            tail.record(bytes);
            if let Some(filter) = &mut startup {
                filter.filter(bytes, |part| self.send_output(part, send));
                // 시작 서명이 다시 보이면 다른 세션이 로그인을 가로챈 것으로 보고 세션을 끝낸다.
                if filter.hijacked() { return Err("원격 편집 시작 서명이 다시 관측되었습니다".into()); }
            } else {
                self.send_output(bytes, send);
            }
        }
        drop(reader);
        if let Some(mut filter) = startup {
            filter.finish(|bytes| self.send_output(bytes, send));
        }
        let mut flow = self.flow.lock().unwrap();
        while flow.stop.is_none() && flow.sent != flow.acked {
            flow = self.wait_for_ack(flow);
        }
        Ok(())
    }

    fn send_output(&self, mut bytes: &[u8], send: &impl Fn(Event) -> Result<(), String>) {
        while !bytes.is_empty() {
            let mut flow = self.flow.lock().unwrap();
            while flow.stop.is_none() && flow.sent - flow.acked == WINDOW as u64 {
                flow = self.wait_for_ack(flow);
            }
            if flow.stop.is_some() { return; }
            if flow.sent == flow.acked {
                flow.ack_deadline = Some(Instant::now() + ACK_TIMEOUT);
            }
            let count = bytes.len().min(WINDOW - (flow.sent - flow.acked) as usize);
            flow.sent += count as u64;
            drop(flow);
            if let Err(error) = send(Event::Bytes(bytes[..count].to_vec())) {
                self.stop(Stop::Disconnected(stage("channel", error)));
                return;
            }
            bytes = &bytes[count..];
        }
    }

    fn wait_for_ack<'a>(&'a self, flow: std::sync::MutexGuard<'a, Flow>) -> std::sync::MutexGuard<'a, Flow> {
        let Some(deadline) = flow.ack_deadline else { return self.wake.wait(flow).unwrap(); };
        let (mut flow, _) = self.wake.wait_timeout(flow, deadline.saturating_duration_since(std::time::Instant::now())).unwrap();
        flow.expire_ack();
        if flow.stop.is_some() { self.wake.notify_all(); }
        flow
    }

    pub(super) fn start(&self) -> Result<(), String> {
        self.start_until(None)
    }

    pub(crate) fn start_until(&self, deadline: Option<Instant>) -> Result<(), String> {
        let mut flow = self.flow.lock().unwrap();
        flow.expire_start();
        if flow.stop.is_some() || flow.finished || (!flow.started && flow.start_deadline.is_none()) {
            self.wake.notify_all();
            return Err(CLOSED.into());
        }
        flow.started = true;
        flow.start_deadline = None;
        if let Some(editor) = flow.editor_start.take() { let _ = editor.send(()); }
        self.wake.notify_all();
        if self.cancel.is_some() {
            let pending = |flow: &mut Flow| !flow.attached && !flow.finished && flow.stop.is_none();
            flow = match deadline {
                Some(deadline) => {
                    let (state, timeout) = self.wake.wait_timeout_while(flow, deadline.saturating_duration_since(std::time::Instant::now()), pending).unwrap();
                    if timeout.timed_out() { return Err(super::probe::TIMED_OUT.into()); }
                    state
                }
                None => self.wake.wait_while(flow, pending).unwrap(),
            };
            if let Some(error) = flow.attach_error.as_ref() { return Err(error.clone()); }
            if !flow.attached || flow.stop.is_some() { return Err(CLOSED.into()); }
        }
        Ok(())
    }

    pub(crate) fn ack(&self, position: u64) -> Result<(), String> {
        let mut flow = self.flow.lock().unwrap();
        if flow.stop.is_some() { return Err(CLOSED.into()); }
        if position > flow.sent { return Err("ack: 전송 범위를 넘었습니다".into()); }
        if position > flow.acked {
            flow.acked = position;
            flow.ack_deadline = (flow.acked < flow.sent).then(|| std::time::Instant::now() + ACK_TIMEOUT);
            self.wake.notify_all();
        }
        Ok(())
    }

    pub(super) fn resize(&self, size: PtySize) -> Result<(), String> {
        self.flow.lock().unwrap().live()?;
        self.master.lock().unwrap().as_ref().ok_or(CLOSED)?.resize(size)
            .map_err(|error| stage("resize", error))
    }

    pub(crate) fn connected(&self) -> bool {
        let flow = self.flow.lock().unwrap();
        flow.connected && !flow.finished && flow.live().is_ok()
            && self.cancel.as_ref().is_some_and(|cancel| !cancel.is_cancelled())
    }

    pub(crate) fn control_input(&self, binding: &ControlBinding, bytes: &[u8], deadline: Instant, frame: bool) -> Result<(), String> {
        if !self.control { return Err(CLOSED.into()); }
        let cancel = self.cancel.as_ref().unwrap();
        binding.admit(|| {
            let mut flow = self.flow.lock().unwrap();
            if frame && !flow.connected { return Err("공식 SSM 연결을 확인할 수 없습니다".into()); }
            flow.live()?;
            if cancel.is_cancelled() || flow.write_deadline.is_some() { return Err(CLOSED.into()); }
            flow.write_deadline = Some(deadline);
            self.wake.notify_all();
            Ok(())
        })?;
        let result = self.write_input(bytes, Some(binding));
        let mut flow = self.flow.lock().unwrap();
        flow.expire_write();
        flow.write_deadline = None;
        self.wake.notify_all();
        match &flow.stop {
            Some(Stop::Disconnected(error)) => Err(error.clone()),
            _ if cancel.is_cancelled() => Err(CLOSED.into()),
            _ => result.and_then(|()| flow.live()),
        }
    }

    pub(super) fn input(&self, bytes: &[u8]) -> Result<(), String> {
        if self.control { return Err(CLOSED.into()); }
        let _gate = self.input_gate.lock().unwrap();
        if let Some(typed) = typing(bytes) {
            let mut flow = self.flow.lock().unwrap();
            flow.typed = typed;
            flow.typed_at = Some(Instant::now());
            if !typed { flow.ai_unfinished = None; }
        }
        self.write_input(bytes, None)
    }

    pub(super) fn live(&self) -> Result<(), String> {
        self.flow.lock().unwrap().live()
    }

    /// AI 명령 입력이다. 사용자 입력 플래그와 시각을 바꾸지 않는다.
    pub(super) fn ai_input(&self, bytes: &[u8]) -> Result<(), String> {
        if self.control { return Err(CLOSED.into()); }
        self.write_input(bytes, None)
    }

    /// 입력 중인 줄과 미종료 AI 명령이 없고 마지막 사용자 입력 뒤 `settle`이 지나면 `before_write` 뒤 AI 입력을 쓴다.
    /// 대기는 잠금 밖에서 하고, 마지막 확인과 쓰기만 사용자 입력과 같은 잠금 안에서 한다. `limit` 안에 조용해지지 않으면 실패한다.
    pub(super) fn ai_input_when_idle(&self, bytes: &[u8], settle: Duration, limit: Duration, before_write: impl FnOnce()) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        loop {
            let quiet = {
                let _gate = self.input_gate.lock().unwrap();
                let quiet = {
                    let flow = self.flow.lock().unwrap();
                    flow.live()?;
                    if flow.ai_unfinished.is_some() { return Err(AI_UNFINISHED.into()); }
                    if flow.typed { return Err(TYPED_LINE.into()); }
                    flow.typed_at.map(|at| at + settle).filter(|quiet| *quiet > Instant::now())
                };
                let Some(quiet) = quiet else {
                    before_write();
                    return self.ai_input(bytes);
                };
                quiet
            };
            let now = Instant::now();
            if now >= deadline { return Err(TYPING.into()); }
            drop(self.wake.wait_timeout(self.flow.lock().unwrap(), quiet.min(deadline) - now).unwrap());
        }
    }

    pub(super) fn set_ai_unfinished(&self, nonce: &str) {
        self.flow.lock().unwrap().ai_unfinished = Some(nonce.into());
    }

    /// 미종료로 남긴 AI 명령의 늦은 종료 표지면 미종료 상태를 지운다.
    pub(super) fn finish_ai_unfinished(&self, nonce: &str) -> bool {
        let mut flow = self.flow.lock().unwrap();
        let matched = flow.ai_unfinished.as_deref() == Some(nonce);
        if matched { flow.ai_unfinished = None; }
        matched
    }

    fn write_input(&self, mut bytes: &[u8], control: Option<&ControlBinding>) -> Result<(), String> {
        self.flow.lock().unwrap().live()?;
        let mut writer = self.writer.lock().unwrap();
        let writer = writer.as_mut().ok_or(CLOSED)?;
        while !bytes.is_empty() {
            {
                let mut flow = self.flow.lock().unwrap();
                if let Some(binding) = control {
                    binding.check_request()?;
                    flow.expire_write();
                    if self.cancel.as_ref().unwrap().is_cancelled() { return Err(CLOSED.into()); }
                }
                flow.live()?;
            }
            let error: io::Error = match writer.write(bytes) {
                Ok(0) => io::ErrorKind::WriteZero.into(),
                Ok(count) => { bytes = &bytes[count..]; continue; }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                #[cfg(unix)]
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let flow = self.flow.lock().unwrap();
                    flow.live()?;
                    drop(self.wake.wait_timeout(flow, POLL).unwrap());
                    continue;
                }
                Err(error) => error,
            };
            let error = stage("write", error);
            self.stop(Stop::Disconnected(error.clone()));
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn stop(&self, reason: Stop) {
        // 중앙 세션 확인과 수동 종료는 같은 흐름 잠금에서 순서를 정한다.
        let mut flow = self.flow.lock().unwrap();
        if let Some(cancel) = &self.cancel { cancel.cancel(); }
        if let Some(sftp) = &flow.sftp { sftp.cancel.cancel(); }
        if let Some(cancel) = &flow.editor_cancel { cancel.cancel(); }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(cancel) = flow.stored.take() { cancel.cancel(); }
        #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
        if let Some(cancel) = flow.elevation.take() { cancel.cancel(); }
        #[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
        if let Some(state) = &flow.remote_elevation { state.cancel.cancel(); }
        if flow.stop.is_none() || matches!(reason, Stop::Closed) {
            flow.stop = Some(reason);
        }
        self.wake.notify_all();
    }

    /// 시험에서 편집기 준비가 시작 신호 자리를 만든 상태를 흉내 낸다.
    #[cfg(test)]
    pub(super) fn arm_editor_start(&self, started: tokio::sync::oneshot::Sender<()>) {
        self.flow.lock().unwrap().editor_start = Some(started);
    }

    pub(super) fn wait_control_submit(&self) {
        debug_assert!(self.is_ssm());
        drop(self.control_submit.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    }

    pub(super) fn finish(&self) {
        self.flow.lock().unwrap().finished = true;
        self.wake.notify_all();
    }

    pub(crate) fn wait_finished(&self) {
        drop(self.wake.wait_while(self.flow.lock().unwrap(), |flow| !flow.finished).unwrap());
    }
}

pub(super) const TYPED_LINE: &str = "터미널에 입력 중인 줄이 있음";
pub(super) const TYPING: &str = "터미널 입력 중";
pub(super) const AI_UNFINISHED: &str = "이전 AI 명령의 종료를 확인하지 못함";

/// 사용자 입력이 미입력 줄 플래그를 켜면 `Some(true)`, 끄면 `Some(false)`, 상관없으면 `None`이다.
/// CR과 Ctrl-C만 끈다. 단말 응답(DSR·DA 응답, 포커스·마우스 보고, OSC·DCS 응답)은 무시하고, 그 밖의 키 입력은 모두 켠다.
/// Ctrl-U는 셸마다 동작이 달라(PSReadLine 기본은 묶이지 않음, bash는 커서 왼쪽만 지움) 줄 비움으로 보지 않는다.
pub(super) fn typing(mut bytes: &[u8]) -> Option<bool> {
    let mut typed = None;
    let mut paste = false;
    while let Some((&byte, rest)) = bytes.split_first() {
        bytes = rest;
        match byte {
            0x1b => {
                let (key, rest) = escape(bytes);
                bytes = rest;
                match key {
                    Escape::Key => typed = Some(true),
                    Escape::Paste(start) => { paste = start; typed = Some(true); }
                    Escape::Reply => {}
                }
            }
            // 괄호 붙여 넣기 안의 CR은 셸이 실행하지 않고 줄에 넣는다.
            _ if paste => typed = Some(true),
            b'\r' | 0x03 => typed = Some(false),
            _ => typed = Some(true),
        }
    }
    typed
}

enum Escape { Key, Paste(bool), Reply }

/// ESC 뒤의 열 하나를 읽고 나머지를 돌려준다.
fn escape(bytes: &[u8]) -> (Escape, &[u8]) {
    let Some((&kind, rest)) = bytes.split_first() else { return (Escape::Key, bytes) };
    match kind {
        b'[' => {
            let Some(end) = rest.iter().position(|byte| (0x40..=0x7e).contains(byte)) else { return (Escape::Key, rest) };
            let (params, final_byte, rest) = (&rest[..end], rest[end], &rest[end + 1..]);
            let reply = match final_byte {
                // CPR·DECXCPR(`ESC[12;40R`), DSR(`ESC[0n`), DA1·DA2(`ESC[?1;2c`, `ESC[>0;276;0c`), 창 보고(`ESC[8;24;80t`)
                b'R' => params.contains(&b';'),
                b'n' | b'c' | b't' => true,
                // DECRPM(`ESC[?2004;1$y`)
                b'y' => params.ends_with(b"$"),
                // 포커스 보고
                b'I' | b'O' => params.is_empty(),
                // SGR 마우스 보고
                b'M' | b'm' if params.starts_with(b"<") => true,
                // X10 마우스 보고는 최종 바이트 뒤에 좌표 바이트 3개가 온다.
                b'M' if params.is_empty() => return (Escape::Reply, rest.get(3..).unwrap_or_default()),
                b'~' if params == b"200" => return (Escape::Paste(true), rest),
                b'~' if params == b"201" => return (Escape::Paste(false), rest),
                _ => false,
            };
            (if reply { Escape::Reply } else { Escape::Key }, rest)
        }
        // OSC·DCS·APC·PM·SOS 응답은 BEL 또는 ST(ESC \)에서 끝난다. 끝이 없으면 Alt-키다.
        b']' | b'P' | b'_' | b'^' | b'X' => {
            let end = rest.iter().enumerate().find_map(|(index, byte)| match byte {
                0x07 => Some(index + 1),
                0x1b if rest.get(index + 1) == Some(&b'\\') => Some(index + 2),
                _ => None,
            });
            match end {
                Some(end) => (Escape::Reply, &rest[end..]),
                None => (Escape::Key, rest),
            }
        }
        // SS3 키(`ESC O A` 등)와 Alt-키
        b'O' => (Escape::Key, rest.get(1..).unwrap_or_default()),
        _ => (Escape::Key, rest),
    }
}

#[cfg(unix)]
fn child_ready(child: &mut dyn Child) -> io::Result<bool> {
    child.try_wait().map(|status| status.is_some())
}

#[cfg(windows)]
fn child_ready(child: &mut dyn Child) -> io::Result<bool> {
    ssh_child::ready(child)
}

#[cfg(unix)]
fn set_nonblocking(master: &dyn MasterPty) -> io::Result<()> {
    let fd = master.as_raw_fd().ok_or(io::ErrorKind::Unsupported)?;
    // dup shares these status flags, so both reader and writer can notice a stop.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn kill_foreground(master: &dyn MasterPty, pid: libc::pid_t) {
    if let (Some(fd), Some(group)) = (master.as_raw_fd(), master.process_group_leader()) {
        // The tty's session owns its foreground group, including a group whose leader exited.
        if group > 1 && unsafe { libc::tcgetsid(fd) } == pid && unsafe { libc::tcgetpgrp(fd) } == group {
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    }
}

#[cfg(windows)]
mod process_job;

mod ssh_child;
#[cfg(test)]
mod probe_cleanup_tests;
use ssh_child::{poll as poll_ssh, terminate as terminate_ssh};

#[cfg(test)]
pub(crate) struct LiveSsmFixture<'a> {
    sessions: &'a super::Sessions,
    id: String,
    pub(crate) identity: super::LiveSsmIdentity,
}

#[cfg(test)]
impl LiveSsmFixture<'_> {
    pub(crate) fn without_role(mut self) -> Self {
        self.identity.role = None;
        let registry = self.sessions.registry.lock().unwrap();
        registry.sessions[&self.id].flow.lock().unwrap().ssm_identity.as_mut().unwrap().role = None;
        drop(registry);
        self
    }

    pub(crate) fn stop(&self) {
        let session = self.sessions.registry.lock().unwrap().sessions[&self.id].clone();
        session.stop(Stop::Closed);
        session.wait_control_submit();
    }
}

#[cfg(test)]
impl Drop for LiveSsmFixture<'_> {
    fn drop(&mut self) {
        let session = self.sessions.registry.lock().unwrap().sessions.remove(&self.id);
        if let Some(session) = session {
            session.stop(Stop::Closed);
            session.wait_control_submit();
        }
    }
}

#[cfg(test)]
impl super::Sessions {
    pub(crate) fn insert_live_ssm_fixture(&self, owner: &str, document: u64, account_id: &str, region: &str, instance_id: &str) -> super::LiveSsmFixture<'_> {
        let mut session = Session::new(owner, true);
        session.document = Some(document);
        let role = Some(crate::ssm::AssumedRole::fixture(account_id));
        *session.flow.get_mut().unwrap() = Flow {
            started: true,
            ssm_identity: Some(remote::SsmIdentity {
                account_id: account_id.into(), profile: "fixture".into(), region: region.into(), instance_id: instance_id.into(),
                role: role.clone(),
            }),
            ..Flow::default()
        };
        let id = self.next_id();
        self.registry.lock().unwrap().sessions.insert(id.clone(), Arc::new(session));
        let identity = super::LiveSsmIdentity {
            id: id.clone(), document, account_id: account_id.into(), profile: "fixture".into(), region: region.into(), instance_id: instance_id.into(),
            role,
        };
        LiveSsmFixture { sessions: self, id, identity }
    }

    /// 출력 없이 입력 바이트만 기록하는 열린 탭 세션이다.
    pub(crate) fn insert_writer_fixture(&self, owner: &str, writer: impl Write + Send + 'static) -> String {
        let mut session = Session::new(owner, false);
        session.document = Some(self.document(owner));
        *session.writer.get_mut().unwrap() = Some(Box::new(writer));
        *session.flow.get_mut().unwrap() = Flow { started: true, finished: true, ..Flow::default() };
        let id = self.next_id();
        self.registry.lock().unwrap().sessions.insert(id.clone(), Arc::new(session));
        id
    }
}

#[cfg(test)]
impl Session {
    pub(crate) fn attach_control_writer_fixture(&self, writer: impl Write + Send + 'static) {
        assert!(self.control);
        *self.writer.lock().unwrap() = Some(Box::new(writer));
        let mut flow = self.flow.lock().unwrap();
        flow.started = true;
        flow.connected = true;
    }
}

#[cfg(test)]
#[test]
fn live_ssm_identity_is_checked_under_registry_and_flow_locks() {
    use super::{LiveSsmIdentity, Sessions};

    let sessions = Sessions::default();
    let document = sessions.document("main");
    let fixture = sessions.insert_live_ssm_fixture("main", document, "123456789012", "us-west-2", "i-01234567");
    let expected = fixture.identity.clone();
    let id = &expected.id;
    let session = sessions.get("main", id).unwrap();
    let lookup = |document| sessions.live_ssm_identity("main", document, id);
    let identity = session.flow.lock().unwrap().ssm_identity.take();
    let before_ready = lookup(document);
    session.flow.lock().unwrap().ssm_identity = identity;
    let live = lookup(document);
    let other_owner = sessions.live_ssm_identity("other", document, id);
    let other_document = sessions.live_ssm_identity("main", document + 1, id);
    let check = || sessions.with_live_ssm_session("main", &expected, || 7);
    let locked = sessions.with_live_ssm_session("main", &expected, || {
        (sessions.registry.try_lock().is_err(), session.flow.try_lock().is_err())
    });
    let wrong_node = sessions.with_live_ssm_session("main", &LiveSsmIdentity {
        instance_id: "i-76543210".into(), ..expected.clone()
    }, || 7);
    let wrong_profile = sessions.with_live_ssm_session("main", &LiveSsmIdentity {
        profile: "another-profile".into(), ..expected.clone()
    }, || 7);
    let wrong_role = sessions.with_live_ssm_session("main", &LiveSsmIdentity {
        role: None, ..expected.clone()
    }, || 7);
    session.flow.lock().unwrap().child_exited = true;
    let exited = check();
    session.flow.lock().unwrap().child_exited = false;
    sessions.registry.lock().unwrap().documents.insert("main".into(), document + 1);
    let old_document = lookup(document);
    let current_document = lookup(document + 1);
    sessions.registry.lock().unwrap().documents.remove("main");
    session.cancel.as_ref().unwrap().cancel();
    let cancelled = check();
    session.stop(Stop::Closed);
    let stopped = check();
    drop(fixture);
    let removed = lookup(document);

    assert_eq!(before_ready, None);
    assert_eq!(live, Some(expected));
    assert_eq!(other_owner, None);
    assert_eq!(other_document, None);
    assert_eq!(locked, Some((true, true)));
    assert_eq!(wrong_node, None);
    assert_eq!(wrong_profile, None);
    assert_eq!(wrong_role, None);
    assert_eq!(exited, None);
    assert_eq!(cancelled, None);
    assert_eq!(stopped, None);
    assert_eq!(old_document, None);
    assert_eq!(current_document, None);
    assert_eq!(removed, None);
}

#[cfg(test)]
#[test]
fn control_input_is_dedicated_and_checks_deadline_before_writing() {
    let sessions = super::Sessions::default();
    let fixture = sessions.insert_live_ssm_fixture("main", 0, "123456789012", "us-west-2", "i-01234567");
    let binding = sessions.bind_ssm_control("main", &fixture.identity, &CancellationToken::new()).unwrap();
    let central = sessions.get("main", &fixture.identity.id).unwrap();
    assert_eq!(central.control_input(&binding, b"frame", Instant::now(), true), Err(CLOSED.into()));

    let control = Session::dedicated(&binding);
    assert_eq!(control.document, None);
    assert!(!control.connected());
    control.flow.lock().unwrap().started = true;
    control.flow.lock().unwrap().connected = true;
    assert!(control.connected());
    assert_eq!(control.control_input(&binding, b"frame", Instant::now(), true), Err(WRITE_TIMED_OUT.into()));
    assert!(!control.connected());
}

#[cfg(any(windows, target_os = "linux"))]
fn watch_stored(
    mut exchange: crate::local_auth::Exchange,
    cancel: CancellationToken,
    events: Arc<Mutex<impl Fn(Event) -> Result<(), String> + Send + 'static>>,
    delivered: Arc<std::sync::atomic::AtomicBool>,
) {
    let outcome = tauri::async_runtime::block_on(async {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                exchange.cancel();
                None
            }
            result = exchange.result() => Some(result),
        }
    });
    if let Some(Ok(())) = outcome {
        delivered.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(Err(error)) = outcome
        && let Some(message) = crate::ssh::terminal::stored_failure(&error)
    {
        let _ = (events.lock().unwrap())(Event::Notice(message));
    }
}

/// bridge가 끊겨도 자식이 정상 종료했으면 실제 종료 코드를 유지한다.
#[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
fn remote_final(
    event: Option<Event>,
    state: &crate::elevation::remote::State,
) -> Option<Event> {
    if state.unconfirmed() && !matches!(event, Some(Event::Exited(_))) {
        Some(Event::Disconnected(
            "결과 미확인: 원격 승격 채널이 단절되었습니다".into(),
        ))
    } else {
        event
    }
}

#[cfg(all(feature = "stored-auth", any(windows, target_os = "linux")))]
fn watch_elevation(
    mut exchange: crate::local_auth::Exchange,
    cancel: CancellationToken,
    events: Arc<Mutex<impl Fn(Event) -> Result<(), String> + Send + 'static>>,
) {
    let outcome = tauri::async_runtime::block_on(async {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                exchange.cancel();
                None
            }
            result = exchange.result() => Some(result),
        }
    });
    if let Some(Err(error)) = outcome
        && let Some(message) = crate::elevation::failure(error)
    {
        let _ = (events.lock().unwrap())(Event::Notice(message.into()));
    }
}

#[cfg(all(test, feature = "stored-auth", any(windows, target_os = "linux")))]
#[test]
fn remote_bridge_loss_keeps_a_normal_exit_code() {
    let unconfirmed = crate::elevation::remote::State::fixture(true, true);
    assert!(matches!(remote_final(Some(Event::Exited(7)), &unconfirmed), Some(Event::Exited(7))));
    assert!(matches!(remote_final(None, &unconfirmed), Some(Event::Disconnected(_))));
    assert!(matches!(
        remote_final(Some(Event::Disconnected("lost".into())), &unconfirmed),
        Some(Event::Disconnected(reason)) if reason.contains("결과 미확인")
    ));
    let known = crate::elevation::remote::State::fixture(false, true);
    assert!(matches!(remote_final(Some(Event::Exited(0)), &known), Some(Event::Exited(0))));
}

#[cfg(all(test, any(windows, target_os = "linux")))]
#[test]
fn closing_tab_cancels_stored_auth() {
    let cancel = CancellationToken::new();
    let session = Session::new("main", false);
    session.flow.lock().unwrap().stored = Some(cancel.clone());
    session.stop(Stop::Closed);
    assert!(cancel.is_cancelled());
    assert!(session.flow.lock().unwrap().stored.is_none());
}

#[cfg(test)]
#[test]
fn ssh_over_ssm_tab_keeps_a_cancel_token_without_becoming_an_ssm_shell() {
    let forward = Session::for_launch("main", &Launch::Forward(ForwardLaunch::fixture(|_| Err("시험".into()))));
    assert!(forward.defers_start() && !forward.is_ssm());
    let target = remote::Target::new("fixture", "ap-northeast-2", "i-0123456789abcdef0").unwrap();
    let ssm = Session::for_launch("main", &Launch::Ssm(target));
    assert!(ssm.defers_start() && ssm.is_ssm());
    let local = Session::for_launch("main", &Launch::Local(CommandBuilder::new("local")));
    assert!(!local.defers_start() && !local.is_ssm());
}

#[cfg(all(test, any(windows, target_os = "linux")))]
#[test]
fn stored_exchange_failure_is_reported_as_notice() {
    let delivered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reported = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let events = Arc::new(Mutex::new(move |event: Event| {
        sink.lock().unwrap().push(format!("{event:?}"));
        Ok(())
    }));
    watch_stored(
        crate::local_auth::Exchange::fixture_result(Err(crate::local_auth::Error::VaultLocked)),
        CancellationToken::new(),
        events,
        Arc::clone(&delivered),
    );
    assert!(!delivered.load(std::sync::atomic::Ordering::Relaxed));
    let failure = reported.lock().unwrap().join(" ");
    assert!(failure.contains("Notice") && failure.contains("Bitwarden 금고가 잠겨 있습니다"), "{failure}");

    let silent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&silent);
    let events = Arc::new(Mutex::new(move |event: Event| {
        sink.lock().unwrap().push(format!("{event:?}"));
        Ok(())
    }));
    watch_stored(
        crate::local_auth::Exchange::fixture_result(Ok(())),
        CancellationToken::new(),
        events,
        Arc::clone(&delivered),
    );
    assert!(silent.lock().unwrap().is_empty());
    // 비밀번호를 건넨 교환만 인증 실패 판정의 전제가 된다.
    assert!(delivered.load(std::sync::atomic::Ordering::Relaxed));
}
