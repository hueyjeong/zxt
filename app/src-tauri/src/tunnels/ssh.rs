use std::{
    io,
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
    sync::Arc,
};

use crate::{
    connections::{profile::{Ssh, SshAuth, SshTransport}, with_saved_ssh},
    ssh::{Client, ConnectionPlan, terminal},
};

use super::{Observation, Owner, Route, Transport, TunnelId, Tunnels, transport::{Event, Failure, Listener, SshPlan, SshServerPolicy}};

#[cfg(unix)]
pub(super) mod unix;
#[cfg(windows)]
pub(super) mod windows;
#[cfg(unix)]
use unix::Readiness;
#[cfg(windows)]
use windows::Readiness;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) static TEST_PROGRAM: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

pub(super) type SavedSsh = (std::num::NonZeroU64, Ssh);
pub(super) const AUTH_REQUIRED: &str = "SSH 전달에는 Agent, 키 파일 또는 저장된 비밀번호 인증이 필요합니다";

/// `connection`이 없으면 SSH-over-SSM 전달 준비가 남은 시작 기록이다.
pub(crate) struct Start {
    pub(super) id: TunnelId,
    pub(super) connection: Option<Arc<ConnectionPlan>>,
    pub(super) plan: SshPlan,
}

impl<T: Transport> Tunnels<T> {
    /// 호출자가 같은 창·탭의 승인 레코드와 서버 정책을 확정한 후 전달한다.
    /// `approved.server`는 저장 대상 ID이고 `approved_ssh`는 승인 당시의 리비전과 SSH 설정이다.
    /// SSH-over-SSM은 연결 파일 잠금 안에서 전달을 열지 않는다. `prepared`는 첫 연결 확인 때 연 접속 계획이다.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_ssh(
        &mut self,
        owner: Owner,
        directory: &Path,
        route: Route,
        approved: &Route,
        approved_ssh: &SavedSsh,
        policy: SshServerPolicy,
        prepared: Option<Arc<ConnectionPlan>>,
    ) -> Result<Start, String> {
        if !self.is_open(&owner) {
            return Err("터널 탭이 닫혔습니다".into());
        }
        let plan = SshPlan::new(&route, approved, policy).map_err(|error| format!("SSH 전달 승인: {error:?}"))?;
        require_supported_listener(plan.listener())?;
        let server = match approved {
            Route::SshLocal { server, .. } | Route::SshRemote { server, .. } | Route::SshDynamic { server, .. } => server,
            Route::Ssm { .. } => unreachable!("SSH 전달 계획 필요"),
        };
        let connection = with_saved_ssh(directory, server, |current| -> Result<_, String> {
            let (revision, ssh) = current.ok_or("저장된 SSH 대상이 필요합니다")?;
            if revision != approved_ssh.0 || ssh != approved_ssh.1 {
                return Err("승인된 SSH 접속 설정이 변경되었습니다".into());
            }
            if !matches!(ssh.auth, SshAuth::Agent { .. } | SshAuth::KeyFile { .. } | SshAuth::SavedPassword {}) {
                return Err(AUTH_REQUIRED.into());
            }
            if matches!(ssh.transport, SshTransport::Ssm(_)) {
                return Ok(prepared);
            }
            let (_, connection) = terminal::saved(directory, server, &ssh, &tokio_util::sync::CancellationToken::new())?.into_parts();
            Ok(Some(connection))
        })??;
        let id = self.begin(owner, route).ok_or("터널 탭이 닫혔습니다")?;
        Ok(Start { id, connection, plan })
    }
}

pub(super) fn require_supported_listener(listener: Listener) -> Result<(), String> {
    if !cfg!(target_os = "linux") && let Listener::Remote(address) = listener {
        let platform = if cfg!(windows) { "Windows" } else { std::env::consts::OS };
        return Err(format!("{platform} OpenSSH에서 원격 수신 확인을 사용할 수 없습니다: {address}"));
    }
    Ok(())
}

impl Start {
    /// 호출자는 상태 등록 또는 늦은 결과의 회수까지 책임진다.
    pub(crate) fn spawn(self) -> (TunnelId, Result<SshChild, String>) {
        let result = match self.connection {
            Some(connection) => SshChild::spawn(connection, self.plan),
            None => Err("SSM 전달이 준비되지 않았습니다".into()),
        };
        (self.id, result)
    }
}

pub(crate) struct SshChild {
    child: Child,
    readiness: Readiness,
    plan: SshPlan,
    deadline: Instant,
    ready: bool,
    #[cfg(any(windows, target_os = "linux"))]
    _exchange: Option<crate::local_auth::Exchange>,
    _connection: Arc<ConnectionPlan>,
}

impl SshChild {
    fn spawn(connection: Arc<ConnectionPlan>, plan: SshPlan) -> Result<Self, String> {
        let (mut command, call) = base_command(&connection)?;
        // OS 저장소 비밀번호는 askpass로 한 번만 묻는다. 그 밖의 인증은 입력을 기다리지 않는다.
        #[cfg(any(windows, target_os = "linux"))]
        let askpass = connection.saved_password().then(|| {
            let askpass = crate::local_auth::Askpass::prepare(Arc::clone(&connection), call.program)
                .map_err(|error| format!("SSH 전달 준비: {}", crate::ssh::terminal::stored_error(&error)))?;
            for (key, value) in askpass.environment() {
                match value {
                    Some(value) => command.env(key, value),
                    None => command.env_remove(key),
                };
            }
            Ok::<_, String>(askpass)
        }).transpose()?;
        let readiness = Readiness::configure(&mut command, call.program, &plan)?;
        if local_conflict(plan.listener()) {
            return Err(end(plan.observe(Event::Ended(Failure::BindConflict))));
        }
        let mut child = command.args(&call.args[2..]).spawn().map_err(|error| format!("SSH 전달 시작: {error}"))?;
        #[cfg(any(windows, target_os = "linux"))]
        let exchange = match askpass.map(|askpass| askpass.start(crate::local_auth::Process::from_std_child(&child))).transpose() {
            Ok(exchange) => exchange,
            Err(error) => {
                let _ = stop(&mut child);
                return Err(format!("SSH 전달 시작: {}", crate::ssh::terminal::stored_error(&error)));
            }
        };
        Ok(Self {
            child, readiness, plan, deadline: Instant::now() + Duration::from_secs(15), ready: false,
            #[cfg(any(windows, target_os = "linux"))]
            _exchange: exchange,
            _connection: connection,
        })
    }

    fn poll(&mut self) -> Result<bool, String> {
        if let Some(status) = self.child.try_wait().map_err(|error| format!("SSH 자식 상태: {error}"))? {
            if self.ready {
                return Err(end(self.plan.observe(Event::Ended(Failure::OwnedProcessExited))));
            }
            return Err(if local_conflict(self.plan.listener()) {
                end(self.plan.observe(Event::Ended(Failure::BindConflict)))
            } else {
                format!("SSH 전달 시작 실패: {status}")
            });
        }
        if self.ready {
            return Ok(true);
        }
        // 상태 조회가 늦게 와도 이미 수신 중이면 준비다. 기한은 아직 준비되지 않았을 때만 적용한다.
        if !self.readiness.poll(&self.child, &self.plan)? {
            if Instant::now() >= self.deadline {
                return Err("SSH 전달 확인 시간 초과".into());
            }
            return Ok(false);
        }
        self.ready = self.child.try_wait().map_err(|error| format!("SSH 자식 상태: {error}"))?.is_none();
        Ok(self.ready)
    }

    pub(super) fn open_stream(&mut self, address: SocketAddr) -> Result<TcpStream, String> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))
            .map_err(|error| format!("SSH 터널 스트림 연결: {error}"))?;
        let client = stream.local_addr().map_err(|error| error.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if self.child.try_wait().map_err(|error| error.to_string())?.is_some() { break; }
            if self.readiness.owns_stream(&self.child, address, client).map_err(|error| format!("SSH 스트림 소유권: {error}"))?
                && self.child.try_wait().map_err(|error| error.to_string())?.is_none()
            {
                return Ok(stream);
            }
            if Instant::now() >= deadline { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err("SSH 자식이 승인된 터널 스트림을 소유하지 않습니다".into())
    }
}

impl Transport for SshChild {
    fn observe(&mut self) -> Observation {
        match self.poll() {
            Ok(true) => self.plan.observe(match self.plan.listener() {
                Listener::Local(address) => Event::SshLocalBound(address),
                Listener::Remote(address) => Event::SshRemoteAccepted(address),
            }),
            Ok(false) => Observation::Pending,
            Err(error) => Observation::Ended(error),
        }
    }

    fn close(&mut self) -> io::Result<()> {
        let child = stop(&mut self.child);
        child.and(self.readiness.close())
    }
}

impl Drop for SshChild {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// 전달 자식의 실행 파일·설정 인자·환경이다. 목적지 인자는 수신 설정 뒤에 붙인다.
fn base_command(connection: &ConnectionPlan) -> Result<(Command, crate::ssh::Invocation<'_>), String> {
    let saved = connection.saved_password();
    let call = if saved { connection.saved_invocation(Client::Ssh) } else { connection.invocation(Client::Ssh) }
        .map_err(|error| format!("SSH 전달 준비: {error:?}"))?;
    let mut command = Command::new(call.program);
    // 시험은 OpenSSH 대신 가짜 ssh 실행 파일을 넣는다.
    #[cfg(test)]
    if let Some(program) = TEST_PROGRAM.lock().unwrap().clone() { command = Command::new(program); }
    command.args(&call.args[..2]);
    command.args(["-o", if saved { "NumberOfPasswordPrompts=1" } else { "BatchMode=yes" }, "-o", "ConnectTimeout=10"]);
    for &(key, value) in call.environment {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    command.env_remove("BW_SESSION");
    silent(&mut command);
    Ok((command, call))
}

pub(super) fn silent(command: &mut Command) {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
}

fn stop(child: &mut Child) -> io::Result<()> {
    if child.try_wait()?.is_some() { return Ok(()); }
    if let Err(error) = child.kill() {
        if child.try_wait()?.is_some() { return Ok(()); }
        return Err(error);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

pub(super) fn local_conflict(listener: Listener) -> bool {
    let Listener::Local(address) = listener else { return false };
    TcpListener::bind(address).is_err_and(|error| error.kind() == io::ErrorKind::AddrInUse)
}

fn end(observation: Observation) -> String {
    let Observation::Ended(reason) = observation else { unreachable!("종료 사유 필요") };
    reason
}
