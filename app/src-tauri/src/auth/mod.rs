pub(crate) mod peer;
#[cfg(feature = "stored-auth")]
pub(crate) mod sudo;
mod transport;
// 금고에서 가져와 저장하는 경로는 배포 빌드에도 들어간다. 접속마다 조회하는 경로만 stored-auth에 있다.
pub(crate) mod onepassword;
pub(crate) mod vault;
pub(crate) mod vault_ipc;

#[cfg(all(test, feature = "stored-auth"))]
mod tests;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(feature = "stored-auth")]
use portable_pty::{Child, CommandBuilder, SlavePty};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub(crate) use peer::{HelperTrust, Process};
#[cfg(feature = "stored-auth")]
pub(crate) use peer::{TrustedFile, installed_helper};
#[cfg(feature = "stored-auth")]
pub use vault::Bitwarden;

use crate::ssh::ConnectionPlan;

#[cfg(feature = "stored-auth")]
const TTL: Duration = Duration::from_secs(30);
// 승인 뒤 실제 askpass 교환은 금고 조회·OpenSSH 시작을 포함하므로 승인 창과 분리해 잰다.
const EXCHANGE_TTL: Duration = Duration::from_secs(60);
const ACK: u8 = 1;
pub(crate) const MAX_PASSWORD: usize = 1022; // OpenSSH의 1024바이트 askpass 버퍼에서 개행과 NUL을 제외한다.
const HELPER: &str = if cfg!(windows) {
    "zxt-askpass.exe"
} else {
    "zxt-askpass"
};
const ENDPOINT_ENV: &str = "ZXT_ASKPASS_ENDPOINT";
const BROKER_ENV: &str = "ZXT_ASKPASS_BROKER_PID";
// helper는 기능 조건 없이 빌드되므로 sudo 모드 판별 값을 코어에 둔다.
pub(crate) const MODE_ENV: &str = "ZXT_ASKPASS_MODE";
pub(crate) const SUDO_MODE: &str = "sudo";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Document {
    pub(crate) owner: String,
    pub(crate) document: u64,
    pub(crate) tab: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidRequest,
    InvalidApproval,
    Cancelled,
    Expired,
    UntrustedExecutable,
    ChildUnavailable,
    ChannelUnavailable,
    ResponseUnknown,
    VaultUnavailable,
    VaultLocked,
    VaultUnauthenticated,
    ItemMissing,
    VaultFailed,
    InvalidPassword,
    SecretMissing,
    SecretUnavailable,
}

/// askpass 응답에 넣을 비밀번호의 출처다.
pub(crate) enum Source {
    #[cfg(feature = "stored-auth")]
    Bitwarden { vault: Bitwarden, item: String },
    /// OS 자격 증명 저장소의 SSH 비밀번호 항목 이름이다.
    Keyring { name: String },
}

impl Source {
    async fn password(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        match *self {
            #[cfg(feature = "stored-auth")]
            Self::Bitwarden {
                ref vault,
                ref item,
            } => vault.password(item).await,
            Self::Keyring { ref name } => {
                let name = name.clone();
                tokio::task::spawn_blocking(move || crate::secrets::read(&name))
                    .await
                    .map_err(|_| Error::SecretUnavailable)?
                    .map_err(|error| match error {
                        crate::storage::compatible::KeyAccessError::Missing => Error::SecretMissing,
                        _ => Error::SecretUnavailable,
                    })
            }
        }
    }
}

/// SSH askpass 자식이 상속 환경에서 받지 않는 변수다.
const INHERITED: [&str; 9] = [
    "BW_SESSION",
    "SSH_ASKPASS_PROMPT",
    "SSH_AUTH_SOCK",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "PATHEXT",
    "SUDO_ASKPASS",
    MODE_ENV,
];

/// OS 저장소 비밀번호를 askpass로 넘기는 ssh 자식 실행 준비다. 사용자가 이 대상에 저장한 값이라 확인 창 없이 쓴다.
/// 응답은 Bitwarden 교환과 같이 호스트 키 고정 검사를 통과한 ssh 자식의 askpass에게만 간다.
#[must_use]
pub(crate) struct Askpass {
    plan: Arc<ConnectionPlan>,
    listener: transport::Listener,
    program: peer::TrustedFile,
    helper: peer::TrustedFile,
}

impl Askpass {
    /// `program`은 계획이 돌려준 ssh 경로다. tokio 런타임 문맥에서 부른다.
    pub(crate) fn prepare(plan: Arc<ConnectionPlan>, program: &std::path::Path) -> Result<Self, Error> {
        let helper = peer::installed_helper(HelperTrust::CurrentUser)?;
        Self::with_helper(plan, program, helper)
    }

    fn with_helper(plan: Arc<ConnectionPlan>, program: &std::path::Path, helper: peer::TrustedFile) -> Result<Self, Error> {
        if !plan.stored().is_some_and(|stored| stored.keyring) {
            return Err(Error::InvalidApproval);
        }
        let program = peer::TrustedFile::check(program, peer::SSH)?;
        tokio::runtime::Handle::try_current().map_err(|_| Error::ChannelUnavailable)?;
        let listener = transport::Listener::bind().map_err(|_| Error::ChannelUnavailable)?;
        Ok(Self { plan, listener, program, helper })
    }

    /// 설치 위치 검사 없이 시험용 helper 경로를 쓴다.
    #[cfg(test)]
    pub(crate) fn fixture(plan: Arc<ConnectionPlan>, program: &std::path::Path, helper: &std::path::Path) -> Result<Self, Error> {
        Self::with_helper(plan, program, peer::TrustedFile::fixture(helper))
    }

    /// 자식 명령에 적용할 환경이다. 값이 `None`이면 지울 변수다.
    pub(crate) fn environment(&self) -> Vec<(&'static str, Option<std::ffi::OsString>)> {
        let mut environment: Vec<_> = INHERITED.iter().map(|&key| (key, None)).collect();
        environment.extend([
            ("SSH_ASKPASS", Some(self.helper.path().as_os_str().to_owned())),
            ("SSH_ASKPASS_REQUIRE", Some("force".into())),
            (ENDPOINT_ENV, Some(self.listener.address().to_owned())),
            (BROKER_ENV, Some(std::process::id().to_string().into())),
        ]);
        environment
    }

    /// 실행한 ssh 자식이 확인한 실행 파일일 때만 교환을 시작한다. 실패하면 호출자가 자식을 끝낸다.
    pub(crate) fn start(self, root: io::Result<peer::Process>) -> Result<Exchange, Error> {
        let Self { plan, listener, program, helper } = self;
        let root = root.ok().filter(|root| root.matches(&program)).ok_or(Error::ChildUnavailable)?;
        let name = plan.stored().map(|stored| stored.item.clone()).ok_or(Error::InvalidApproval)?;
        let source = Source::Keyring { name };
        Ok(Exchange::start(Instant::now() + EXCHANGE_TTL, plan, move |_, sent| async move {
            exchange(listener, root, program, helper, &source, &sent).await
        }))
    }
}

/// 로컬 확인 창에는 이 값만 표시한다. 엔드포인트와 금고 세션은 백엔드에 남는다.
#[cfg(feature = "stored-auth")]
#[must_use]
pub(crate) struct Pending {
    document: Document,
    plan: Arc<ConnectionPlan>,
    expires: Instant,
}

/// 승인에서 실행까지 복제하거나 다시 결합할 수 없는 소유권이다.
#[cfg(feature = "stored-auth")]
#[must_use]
pub(crate) struct Approval(Pending);

#[cfg(feature = "stored-auth")]
impl Pending {
    pub(crate) fn request(document: Document, plan: Arc<ConnectionPlan>) -> Result<Self, Error> {
        let stored = plan.stored().ok_or(Error::InvalidApproval)?;
        if [&document.owner, &document.tab]
            .into_iter()
            .any(|s| s.trim().is_empty() || s.chars().any(char::is_control))
            || stored.keyring
            || !vault::valid_item(&stored.item)
        {
            return Err(Error::InvalidApproval);
        }
        Ok(Self {
            document,
            plan,
            expires: Instant::now() + TTL,
        })
    }

    /// 로컬 확인 창은 별도 입력값 대신 이 계획의 직접 SSH 대상, 계정, 지문, 금고 항목을 표시한다.
    #[cfg(test)]
    pub(crate) fn details(&self) -> &crate::ssh::Stored {
        self.plan.stored().expect("stored SSH plan required")
    }

    pub(crate) fn approve(
        self,
        current: &Document,
        plan: &Arc<ConnectionPlan>,
    ) -> Result<Approval, Error> {
        self.check(current, plan)?;
        Ok(Approval(self))
    }

    fn check(&self, current: &Document, plan: &Arc<ConnectionPlan>) -> Result<(), Error> {
        if &self.document != current || !Arc::ptr_eq(&self.plan, plan) {
            return Err(Error::InvalidApproval);
        }
        if Instant::now() >= self.expires {
            return Err(Error::Expired);
        }
        Ok(())
    }
}

#[cfg(feature = "stored-auth")]
impl Approval {
    /// 기존 PTY 수명 관리자가 자식을 회수하며 Exchange는 승인 계획을 함께 보관한다.
    pub(crate) fn spawn_ssh(
        self,
        current: &Document,
        plan: &Arc<ConnectionPlan>,
        slave: &dyn SlavePty,
        vault: Bitwarden,
    ) -> Result<(Box<dyn Child + Send + Sync>, Exchange), Error> {
        self.0.check(current, plan)?;
        let helper = peer::installed_helper(HelperTrust::Strict)?;
        self.spawn(
            current,
            plan,
            |command| {
                slave
                    .spawn_command(command)
                    .map_err(|_| Error::ChildUnavailable)
            },
            vault,
            helper,
        )
    }

    fn spawn(
        self,
        current: &Document,
        plan: &Arc<ConnectionPlan>,
        spawn: impl FnOnce(CommandBuilder) -> Result<Box<dyn Child + Send + Sync>, Error>,
        vault: Bitwarden,
        helper: peer::TrustedFile,
    ) -> Result<(Box<dyn Child + Send + Sync>, Exchange), Error> {
        self.0.check(current, plan)?;
        let Pending { plan, .. } = self.0;
        let invocation = plan.stored_ssh_invocation().map_err(|_| Error::InvalidApproval)?;
        let program = peer::TrustedFile::check(invocation.program, peer::SSH)?;
        let mut command = crate::ssh::terminal::command(invocation);
        tokio::runtime::Handle::try_current().map_err(|_| Error::ChannelUnavailable)?;
        let listener = transport::Listener::bind().map_err(|_| Error::ChannelUnavailable)?;

        command.get_argv_mut()[0] = program.path().as_os_str().to_owned();
        remove_ssh_inherited(&mut command);
        command.env("SSH_ASKPASS", helper.path());
        command.env("SSH_ASKPASS_REQUIRE", "force");
        command.env(ENDPOINT_ENV, listener.address());
        command.env(BROKER_ENV, std::process::id().to_string());

        let mut child = spawn(command)?;
        let root = peer::Process::from_child(&*child)
            .ok()
            .filter(|p| p.matches(&program));
        let Some(root) = root else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::ChildUnavailable);
        };
        let source = Source::Bitwarden {
            vault,
            item: plan
                .stored()
                .expect("stored SSH plan required")
                .item
                .clone(),
        };
        let exchange = Exchange::start(Instant::now() + EXCHANGE_TTL, plan, move |_, sent| async move {
            exchange(listener, root, program, helper, &source, &sent).await
        });
        Ok((child, exchange))
    }
}

/// SSH askpass 자식은 상속 환경의 sudo 승격·금고 변수를 받지 않는다.
#[cfg(feature = "stored-auth")]
fn remove_ssh_inherited(command: &mut CommandBuilder) {
    for key in INHERITED {
        command.env_remove(key);
    }
}

/// 탭/문서 수명에 보관한다. 취소 또는 drop은 미사용 응답과 실행 중인 bw를 폐기한다.
#[must_use]
pub struct Exchange {
    cancel: CancellationToken,
    task: JoinHandle<Result<(), Error>>,
    _plan: Option<Arc<ConnectionPlan>>,
}

impl Exchange {
    fn start<F>(
        expires: Instant,
        plan: Arc<ConnectionPlan>,
        run: impl FnOnce(Arc<ConnectionPlan>, Arc<AtomicBool>) -> F,
    ) -> Self
    where
        F: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let cancelled = cancel.clone();
        let sent = Arc::new(AtomicBool::new(false));
        let run = run(plan.clone(), sent.clone());
        let task = tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                _ = cancelled.cancelled() => Err(Error::Cancelled),
                _ = tokio::time::sleep_until(expires) => Err(Error::Expired),
                result = run => return result,
            };
            if sent.load(Ordering::Relaxed) {
                Err(Error::ResponseUnknown)
            } else {
                outcome
            }
        });
        Self {
            cancel,
            task,
            _plan: Some(plan),
        }
    }

    /// 연결 계획 없이 승인 한 건만 감시한다. sudo 교환은 plan 대신 탭 수명 토큰으로 취소한다.
    pub(crate) fn start_detached<F>(expires: Instant, run: impl FnOnce(Arc<AtomicBool>) -> F) -> Self
    where
        F: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let cancelled = cancel.clone();
        let sent = Arc::new(AtomicBool::new(false));
        let run = run(sent.clone());
        let task = tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                _ = cancelled.cancelled() => Err(Error::Cancelled),
                _ = tokio::time::sleep_until(expires) => Err(Error::Expired),
                result = run => return result,
            };
            if sent.load(Ordering::Relaxed) {
                Err(Error::ResponseUnknown)
            } else {
                outcome
            }
        });
        Self {
            cancel,
            task,
            _plan: None,
        }
    }

    /// 교환 결과 관찰을 시험할 때 고정 결과를 돌려준다.
    #[cfg(test)]
    pub(crate) fn fixture_result(result: Result<(), Error>) -> Self {
        let cancel = CancellationToken::new();
        let task = tauri::async_runtime::block_on(async move {
            tokio::spawn(async move { result })
        });
        Self {
            cancel,
            task,
            _plan: None,
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub async fn result(&mut self) -> Result<(), Error> {
        (&mut self.task)
            .await
            .unwrap_or(Err(Error::ChannelUnavailable))
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.cancel();
    }
}

async fn exchange(
    mut listener: transport::Listener,
    root: peer::Process,
    program: peer::TrustedFile,
    helper: peer::TrustedFile,
    source: &Source,
    sent: &AtomicBool,
) -> Result<(), Error> {
    let (mut stream, candidate) = loop {
        let stream = tokio::select! {
            biased;
            _ = root.exited() => return Err(Error::ChildUnavailable),
            stream = listener.accept() => stream.map_err(channel)?,
        };
        if let Ok(candidate) = stream.peer() {
            if candidate.is_child_of(&root, &program, &helper) {
                break (stream, candidate);
            }
        }
        listener
            .reject(stream)
            .map_err(|_| Error::ChannelUnavailable)?;
    };
    let proof = stream.read_u64().await.map_err(channel)?;
    let output = candidate.verified_output(&root, proof).map_err(channel)?;
    if !candidate.is_child_of(&root, &program, &helper) {
        return Err(Error::ChildUnavailable);
    }
    // 검증한 연결 하나로만 소비한다. 조회 실패나 연결 종료에도 다시 받지 않는다.
    let password = tokio::select! {
        biased;
        _ = stream.read_u8() => return Err(Error::ChannelUnavailable),
        result = source.password() => result?,
    };
    if !candidate.is_child_of(&root, &program, &helper) || !output.matches(&root) {
        return Err(Error::ChildUnavailable);
    }
    stream
        .write_u16(password.len() as u16)
        .await
        .map_err(channel)?;
    // 이 시점 뒤 연결이 닫히면 응답이 없었던 취소와 구별한다.
    sent.store(true, Ordering::Relaxed);
    stream
        .write_all(&password)
        .await
        .map_err(|_| Error::ResponseUnknown)?;
    drop(password);
    match stream.read_u8().await {
        Ok(ACK) => Ok(()),
        _ => Err(Error::ResponseUnknown),
    }
}

fn channel(_: io::Error) -> Error {
    Error::ChannelUnavailable
}

/// 전용 바이너리 진입점이다. 실패 시 stdout/stderr에 내용을 쓰지 않는다.
#[doc(hidden)]
pub fn run_askpass() -> bool {
    transport::run_helper().is_ok()
}
