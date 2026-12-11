//! 에이전트 명령 하나를 비대화형 자식으로 실행한다. 입력은 닫고, 120초가 지나거나 취소되면 프로세스 트리를 끝낸다.

use std::{collections::VecDeque, path::{Path, PathBuf}, process::Stdio, sync::{Arc, Mutex}, time::Duration};

use tokio::{io::{AsyncRead, AsyncReadExt}, process::{Child, Command}};
use tokio_util::sync::CancellationToken;

use crate::connections::profile::Ssh;

const TIMEOUT: Duration = Duration::from_secs(120);
const DRAIN: Duration = Duration::from_secs(2);
/// 출력의 앞과 뒤를 이만큼씩 보관한다. 모델에 보내는 양은 호출자가 예산 안으로 다시 줄인다.
const KEEP: usize = 256 * 1024;

#[derive(Debug, PartialEq)]
pub(super) enum End {
    Exited(i32),
    /// 종료 코드를 알 수 없는 정상 종료다(메인 터미널의 셸 `기타`).
    NoCode,
    Failed(String),
}

#[derive(Debug)]
pub(super) struct Outcome {
    pub(super) end: End,
    pub(super) output: String,
}

impl Outcome {
    pub(super) fn ok(&self) -> bool { matches!(self.end, End::Exited(0) | End::NoCode) }
}

fn failed(message: impl Into<String>) -> Outcome {
    Outcome { end: End::Failed(message.into()), output: String::new() }
}

#[derive(Default)]
struct Capture { head: Vec<u8>, tail: VecDeque<u8>, skipped: usize }

impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        let take = (KEEP - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..take]);
        self.tail.extend(&bytes[take..]);
        let excess = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..excess);
        self.skipped += excess;
    }

    fn text(&self) -> String {
        let mut text = String::from_utf8_lossy(&self.head).into_owned();
        if self.skipped > 0 { text.push_str(&format!("\n[… {}바이트 생략]\n", self.skipped)); }
        let (front, back) = self.tail.as_slices();
        text.push_str(&String::from_utf8_lossy(&[front, back].concat()));
        text
    }
}

#[cfg(windows)]
pub(crate) mod tree {
    use std::{io, mem::size_of, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, ptr};
    use windows_sys::Win32::System::{
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject},
        Threading::CREATE_NO_WINDOW,
    };

    /// 자식과 그 자손을 묶은 작업 개체다. 핸들을 닫으면 남은 프로세스도 끝난다.
    pub(crate) struct Tree(OwnedHandle);

    pub(crate) fn configure(command: &mut tokio::process::Command) {
        command.creation_flags(CREATE_NO_WINDOW);
    }

    impl Tree {
        pub(crate) fn adopt(child: &tokio::process::Child) -> io::Result<Self> {
            // SAFETY: 이름 없는 작업 개체를 만들고 성공한 핸들만 소유한다.
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() { return Err(io::Error::last_os_error()); }
            // SAFETY: 위에서 받은 유효한 핸들을 한 번만 소유로 옮긴다.
            let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let process = child.raw_handle().ok_or(io::ErrorKind::NotFound)?;
            // SAFETY: 구조체 포인터와 크기가 정보 클래스와 일치하고, 두 핸들은 이 호출 동안 유효하다.
            unsafe {
                if SetInformationJobObject(job.0.as_raw_handle(), JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) == 0
                    || AssignProcessToJobObject(job.0.as_raw_handle(), process) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(job)
        }

        pub(crate) fn kill(&self) {
            // SAFETY: 소유한 작업 개체 핸들이다. 빈 작업 개체에도 성공한다.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1); }
        }

        /// 자손을 남긴 채 놓는다. "핸들을 닫으면 끝내기"를 먼저 지운다. 지우지 못하면 닫지 않고 남긴다.
        pub(crate) fn release(self) {
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // SAFETY: 구조체 포인터와 크기가 정보 클래스와 일치하고, 핸들은 이 호출 동안 유효하다.
            let cleared = unsafe {
                SetInformationJobObject(self.0.as_raw_handle(), JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) != 0
            };
            if !cleared { std::mem::forget(self); }
        }
    }
}

#[cfg(unix)]
pub(crate) mod tree {
    use std::io;

    /// `setsid`로 만든 새 세션의 프로세스 그룹이다.
    pub(crate) struct Tree(libc::pid_t);

    pub(crate) fn configure(command: &mut tokio::process::Command) {
        // SAFETY: fork와 exec 사이에는 async-signal-safe인 setsid만 부른다.
        unsafe {
            command.pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) });
        }
    }

    impl Tree {
        pub(crate) fn adopt(child: &tokio::process::Child) -> io::Result<Self> {
            let pid = child.id().ok_or(io::ErrorKind::NotFound)?;
            Ok(Self(libc::pid_t::try_from(pid).map_err(|_| io::ErrorKind::InvalidData)?))
        }

        pub(crate) fn kill(&self) {
            // SAFETY: 자식이 만든 그룹 번호로 신호만 보낸다. 그룹이 이미 없으면 ESRCH로 끝난다.
            unsafe { libc::killpg(self.0, libc::SIGKILL); }
        }

        /// 자손을 남긴 채 놓는다. 그룹에는 신호를 보내지 않는다.
        pub(crate) fn release(self) {}
    }
}

async fn pump(mut reader: impl AsyncRead + Unpin, capture: Arc<Mutex<Capture>>) {
    let mut buffer = [0; 8192];
    while let Ok(read @ 1..) = reader.read(&mut buffer).await {
        capture.lock().unwrap().push(&buffer[..read]);
    }
}

struct KillOnDrop<'a>(Option<&'a tree::Tree>);

impl Drop for KillOnDrop<'_> {
    fn drop(&mut self) { if let Some(tree) = self.0 { tree.kill(); } }
}

/// `started`는 자식이 뜬 직후 부른다. 돌려준 값은 자식이 끝날 때까지 보관한다.
async fn execute<T>(mut command: Command, token: &CancellationToken, started: impl FnOnce(&Child) -> Result<T, String>) -> Outcome {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    tree::configure(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("시작 실패: {error}")),
    };
    let tree = match tree::Tree::adopt(&child) {
        Ok(tree) => tree,
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return failed(format!("시작 실패: {error}"));
        }
    };
    let _guard = match started(&child) {
        Ok(guard) => guard,
        Err(error) => {
            tree.kill();
            let _ = child.wait().await;
            return failed(error);
        }
    };
    let capture = Arc::new(Mutex::new(Capture::default()));
    let mut pumps = Vec::new();
    if let Some(out) = child.stdout.take() { pumps.push(tokio::spawn(pump(out, capture.clone()))); }
    if let Some(err) = child.stderr.take() { pumps.push(tokio::spawn(pump(err, capture.clone()))); }
    // 턴 취소로 이 future가 버려지면 자손까지 끝낸다. 출력을 마저 읽는 동안에도 유지한다.
    // 그때는 자식을 거둔 뒤지만 출력 파이프를 쥔 자손이 그룹에 남아 있어 그룹 ID가 살아 있다.
    let mut armed = KillOnDrop(Some(&tree));
    let end = tokio::select! {
        status = child.wait() => match status {
            Ok(status) => status.code().map_or_else(|| End::Failed("신호로 종료".into()), End::Exited),
            Err(error) => End::Failed(format!("대기 실패: {error}")),
        },
        () = tokio::time::sleep(TIMEOUT) => End::Failed("시간 초과(120초)".into()),
        () = token.cancelled() => End::Failed("취소됨".into()),
    };
    if !matches!(end, End::Exited(_)) {
        tree.kill();
        let _ = child.wait().await;
    }
    // 백그라운드 자손이 출력 파이프를 쥐고 있으면 잠시 기다린 뒤 트리를 끝낸다.
    let drained = tokio::time::timeout(DRAIN, async { for pump in &mut pumps { let _ = pump.await; } }).await;
    if drained.is_err() {
        tree.kill();
        let _ = tokio::time::timeout(DRAIN, async { for pump in &mut pumps { let _ = pump.await; } }).await;
    }
    armed.0 = None;
    let output = capture.lock().unwrap().text();
    Outcome { end, output }
}

/// PowerShell 스크립트를 UTF-16LE base64로 만든다. 출력은 UTF-8로 받고, 마지막 문장의 실패를 종료 코드로 남긴다.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn encoded(command: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let script = format!("$ProgressPreference='SilentlyContinue'\n[Console]::OutputEncoding=[Text.Encoding]::UTF8\n{command}\nif (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}\n");
    STANDARD.encode(script.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>())
}

pub(super) async fn local(command: &str, cwd: Option<&Path>, token: &CancellationToken) -> Outcome {
    #[cfg(windows)]
    let mut process = {
        let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let mut process = Command::new(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
        process.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded(command)]);
        process
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut process = Command::new("/bin/sh");
        process.arg("-c").arg(command);
        process
    };
    if let Some(dir) = cwd {
        if !dir.is_absolute() || !dir.is_dir() { return failed("작업 위치를 찾을 수 없습니다"); }
        process.current_dir(dir);
    }
    execute(process, token, |_| Ok(())).await
}

/// 원격 셸에 넘길 작은따옴표 문자열이다.
pub(super) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// 저장 SSH 대상(직접·SSM 경유)에서 명령을 실행한다. 호스트 키는 등록된 핀으로만 확인한다.
pub(super) async fn ssh(config: PathBuf, id: String, ssh: Ssh, command: &str, cwd: Option<&str>, token: &CancellationToken) -> Outcome {
    use crate::ssh::Client;
    let cancel = token.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        crate::ssh::terminal::saved(&config, &id, &ssh, &cancel).map(|launch| launch.into_parts().1)
    }).await;
    let plan = match prepared {
        Ok(Ok(plan)) => plan,
        Ok(Err(error)) => return failed(format!("SSH 준비 실패: {error}")),
        Err(_) => return failed("SSH 준비 실패"),
    };
    let saved = plan.saved_password();
    let call = match if saved { plan.saved_invocation(Client::Ssh) } else { plan.invocation(Client::Ssh) } {
        Ok(call) => call,
        Err(error) => return failed(format!("SSH 준비 실패: {error:?}")),
    };
    let remote = match cwd {
        Some(dir) => format!("cd -- {} && {command}", quoted(dir)),
        None => command.to_owned(),
    };
    let mut process = Command::new(call.program);
    process.args(&call.args[..2])
        .args(["-T", "-o", "ConnectTimeout=10", "-o", if saved { "NumberOfPasswordPrompts=1" } else { "BatchMode=yes" }])
        .args(&call.args[2..])
        .arg(remote);
    for &(name, value) in call.environment {
        match value {
            Some(value) => process.env(name, value),
            None => process.env_remove(name),
        };
    }
    for name in ["BW_SESSION", "ZXT_ASKPASS_ENDPOINT", "ZXT_ASKPASS_BROKER_PID", "ZXT_ASKPASS_MODE"] {
        process.env_remove(name);
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        use crate::local_auth::{Askpass, Process};
        let askpass = if saved {
            match Askpass::prepare(Arc::clone(&plan), call.program) {
                Ok(askpass) => Some(askpass),
                Err(error) => return failed(format!("SSH 인증 준비 실패: {}", crate::ssh::terminal::stored_error(&error))),
            }
        } else { None };
        for (name, value) in askpass.as_ref().map(Askpass::environment).unwrap_or_default() {
            match value {
                Some(value) => process.env(name, value),
                None => process.env_remove(name),
            };
        }
        execute(process, token, move |child| askpass.map(|askpass| askpass.start(Process::from_tokio_child(child))).transpose()
            .map_err(|error| format!("SSH 인증 준비 실패: {}", crate::ssh::terminal::stored_error(&error)))).await
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        if saved { return failed("저장된 비밀번호를 사용할 수 없습니다"); }
        execute(process, token, |_| Ok(())).await
    }
}
