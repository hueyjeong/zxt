//! 사용자가 지정한 터미널 탭에 AI 명령 한 줄을 입력하고 종료 표지로 결과를 받는다.
//! 입력은 Rust 내부 함수(`Sessions::run_in_terminal`)로만 한다. WebView는 표지 보고(`terminal_ai_report`)만 부른다.

use super::{CLOSED, Sessions};
use crate::ssm::CancellationToken;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

/// 프런트가 종료 표지를 감시하도록 알리는 이벤트 이름이다.
pub(crate) const AI_RUN_EVENT: &str = "terminal-ai-run";
pub(crate) const TIMED_OUT: &str = "시간 초과(터미널에서 계속 실행 중일 수 있음)";
const NOT_FOUND: &str = "대상 터미널 세션을 찾을 수 없음";
const BUSY: &str = "이 터미널에서 AI 명령 실행 중";
const NO_SCREEN: &str = "터미널 화면 응답 없음";
const ALTERNATE: &str = "전체 화면 프로그램 실행 중";
const CANCELLED: &str = "취소됨";
const CONTROL_CHAR: &str = "명령에 제어 문자가 있음";
const OUTPUT_LIMIT: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(100);

/// Windows 탭의 종료 표지 방식이다. 실앱에서 ConPTY가 OSC 7711(BEL·ST 종료)을 xterm.js까지 전달함을 확인했다.
/// 전달하지 않는 환경이 확인되면 `Text`로 바꾼다. 프런트는 두 방식을 모두 감시한다.
const WINDOWS_MARKER: Marker = Marker::Osc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TerminalShell {
    Posix,
    PowerShell,
    /// `$?`가 없는 셸이다. 접미사 없이 입력하고 출력이 멈추면 끝난 것으로 본다.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    Osc,
    /// ConPTY가 OSC를 전달하지 않는 환경의 대체 표지다. 기본 방식이 모두 OSC라 상수를 바꿀 때만 만들어진다.
    #[allow(dead_code, reason = "WINDOWS_MARKER를 Text로 바꿀 때 쓴다")]
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct AiStart {
    pub(crate) id: String,
    pub(crate) nonce: String,
    pub(crate) shell: TerminalShell,
    /// 시작 알림은 참, 끝 알림(결과·거부·시간 초과 모두)은 거짓이다.
    pub(crate) active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum AiReport {
    /// 프런트가 입력 지점에 표지를 걸었다. 대체 화면이면 입력하지 않는다.
    Armed { alternate: bool },
    /// 표지 구간의 출력과 종료 코드다. `code`가 없으면 알 수 없음이다.
    Exit { code: Option<i32>, output: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AiExit {
    pub(crate) code: Option<i32>,
    pub(crate) output: String,
}

pub(crate) struct Pending {
    nonce: String,
    deadline: Instant,
    report: mpsc::Sender<AiReport>,
}

#[derive(Clone, Copy)]
struct Timing {
    /// 프런트가 표지를 걸 때까지 기다리는 시간
    arm: Duration,
    /// 마지막 사용자 입력 뒤 조용해야 하는 시간
    settle: Duration,
    /// 사용자 입력이 멈추기를 기다리는 최대 시간
    typing: Duration,
    /// 알림부터 종료 표지까지의 한도
    limit: Duration,
}

const TIMING: Timing = Timing {
    arm: Duration::from_secs(5),
    settle: Duration::from_secs(1),
    typing: Duration::from_secs(5),
    limit: Duration::from_secs(120),
};

/// PTY에 쓸 바이트 전체(명령 + 종료 표지 접미사 + CR)다.
fn line(command: &str, shell: TerminalShell, nonce: &str, marker: Marker) -> String {
    // PowerShell은 `$?`를 다른 부분식보다 먼저 읽는다. 종료 오류(throw, -ErrorAction Stop)에도 표지가 나오도록 finally에 둔다.
    const STATUS: &str = "$(if($?){0}elseif($LASTEXITCODE){$LASTEXITCODE}else{1})";
    match (shell, marker) {
        (TerminalShell::Posix, Marker::Osc) => format!("{command}; command printf '\\033]7711;{nonce};%s\\007' \"$?\"\r"),
        (TerminalShell::Posix, Marker::Text) => format!("{command}; command printf '%s%s:%s\\n' __ZXT '{nonce}' \"$?\"\r"),
        (TerminalShell::PowerShell, Marker::Osc) => format!(
            "try {{ {command} }} finally {{ Microsoft.PowerShell.Utility\\Write-Host -NoNewline ('{{0}}]7711;{nonce};{{1}}{{2}}' -f [char]27,{STATUS},[char]7) }}\r"
        ),
        (TerminalShell::PowerShell, Marker::Text) => format!(
            "try {{ {command} }} finally {{ Microsoft.PowerShell.Utility\\Write-Host ('__ZXT'+'{nonce}:'+{STATUS}) }}\r"
        ),
        (TerminalShell::None, _) => format!("{command}\r"),
    }
}

/// 카드에 보일 원문이다. PTY에 쓰는 바이트에서 끝의 CR만 뺀다.
pub(crate) fn typed(command: &str, shell: TerminalShell, nonce: &str) -> String {
    line(command, shell, nonce, marker()).trim_end_matches('\r').to_owned()
}

fn marker() -> Marker {
    if cfg!(windows) { WINDOWS_MARKER } else { Marker::Osc }
}

/// 실행이 끝나면 세션의 대기 중 실행을 지운다.
struct Clear<'a>(&'a super::process::Session);

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        *self.0.ai_run.lock().unwrap() = None;
    }
}

impl Sessions {
    /// 에이전트 호스트가 부르는 AI 입력 진입점이다. `owner`·`document`는 대화를 연 창이다.
    /// `notify`는 프런트에 [`AI_RUN_EVENT`]로 [`AiStart`]를 보낸다. 시작과 끝에 한 번씩 부른다.
    /// 호출자는 이 함수를 블로킹 작업자에서 부른다.
    pub(crate) fn run_in_terminal(
        &self, owner: &str, document: u64, id: &str, command: &str, shell: TerminalShell, cancel: &CancellationToken,
        notify: impl Fn(&AiStart) -> Result<(), String>,
    ) -> Result<AiExit, String> {
        self.run_with(owner, document, id, command, shell, cancel, notify, TIMING)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_with(
        &self, owner: &str, document: u64, id: &str, command: &str, shell: TerminalShell, cancel: &CancellationToken,
        notify: impl Fn(&AiStart) -> Result<(), String>, timing: Timing,
    ) -> Result<AiExit, String> {
        // 제어 바이트(Ctrl-U·Ctrl-P 등)로 줄을 바꾸거나 히스토리 명령을 불러오는 입력을 쓰기 전에 막는다.
        if command.chars().any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}')) {
            return Err(CONTROL_CHAR.into());
        }
        let session = self.registry.lock().unwrap().main_session(owner, document, id).cloned().ok_or(NOT_FOUND)?;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let deadline = Instant::now() + timing.limit;
        let (sender, reports) = mpsc::channel();
        {
            let mut slot = session.ai_run.lock().unwrap();
            if slot.is_some() { return Err(BUSY.into()); }
            *slot = Some(Pending { nonce: nonce.clone(), deadline, report: sender });
        }
        let _clear = Clear(&session);
        let mut event = AiStart { id: id.into(), nonce: nonce.clone(), shell, active: true };
        notify(&event)?;
        let mut written = false;
        let result = (|| {
            let next = |until: Instant| -> Result<Option<AiReport>, String> {
                loop {
                    if cancel.is_cancelled() { return Err(CANCELLED.into()); }
                    let now = Instant::now();
                    if now >= until { return Ok(None); }
                    match reports.recv_timeout(POLL.min(until - now)) {
                        Ok(report) => return Ok(Some(report)),
                        Err(mpsc::RecvTimeoutError::Timeout) => session.live()?,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CLOSED.into()),
                    }
                }
            };
            match next((Instant::now() + timing.arm).min(deadline))? {
                Some(AiReport::Armed { alternate: false }) => {}
                Some(AiReport::Armed { alternate: true }) => return Err(ALTERNATE.into()),
                Some(AiReport::Exit { .. }) | None => return Err(NO_SCREEN.into()),
            }
            if cancel.is_cancelled() { return Err(CANCELLED.into()); }
            // 입력 전에 온 종료 보고는 이번 명령의 결과가 아니다.
            session.ai_input_when_idle(line(command, shell, &nonce, marker()).as_bytes(), timing.settle, timing.typing,
                || while reports.try_recv().is_ok() {})?;
            written = true;
            let written_at = Instant::now();
            loop {
                match next(deadline) {
                    Ok(Some(AiReport::Exit { code, mut output })) => {
                        let mut end = output.len().min(OUTPUT_LIMIT);
                        while !output.is_char_boundary(end) { end -= 1; }
                        output.truncate(end);
                        return Ok(AiExit { code: if shell == TerminalShell::None { None } else { code }, output });
                    }
                    Ok(Some(AiReport::Armed { .. })) => {}
                    Ok(None) => return Err(TIMED_OUT.into()),
                    Err(error) => {
                        // AI 입력 뒤 사용자가 그 탭에 입력했으면 사용자의 명령을 끊지 않도록 Ctrl-C를 보내지 않는다.
                        if error == CANCELLED && !session.typed_since(written_at) { let _ = session.ai_input(b"\x03"); }
                        return Err(error);
                    }
                }
            }
        })();
        // 종료 표지로 끝나지 않은 입력 뒤에는 셸 상태를 모른다.
        let unfinished = match &result {
            Ok(_) => shell == TerminalShell::None,
            Err(error) => written && (error == TIMED_OUT || error == CANCELLED),
        };
        if unfinished { session.set_ai_unfinished(&nonce); }
        event.active = false;
        let _ = notify(&event);
        result
    }

    /// 메인 모드 대상 탭의 실행 종류와 입력 중인 줄 여부다. 다른 창·제어 세션·없는 탭이면 `None`이다.
    pub(crate) fn main_facts(&self, owner: &str, id: &str) -> Option<(Option<&'static str>, bool)> {
        let registry = self.registry.lock().unwrap();
        let document = registry.documents.get(owner).copied().unwrap_or(0);
        registry.main_session(owner, document, id).map(|session| (session.launch, session.typed_line()))
    }

    /// 프런트의 표지 보고다. nonce와 시간 한도가 맞을 때만 대기 중 실행에 전달한다.
    pub(crate) fn ai_report(&self, owner: &str, id: &str, nonce: &str, report: AiReport) -> Result<(), String> {
        let session = self.get(owner, id)?;
        if matches!(report, AiReport::Exit { .. }) && session.finish_ai_unfinished(nonce) { return Ok(()); }
        let slot = session.ai_run.lock().unwrap();
        let pending = slot.as_ref().filter(|pending| pending.nonce == nonce && Instant::now() < pending.deadline)
            .ok_or("AI 실행 표지가 맞지 않음")?;
        pending.report.send(report).map_err(|_| CLOSED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::process::{AI_UNFINISHED, TYPED_LINE, TYPING, typing};
    use std::{sync::{Arc, Mutex}, thread};

    const OWNER: &str = "main";
    const FAST: Timing = Timing {
        arm: Duration::from_millis(500),
        settle: Duration::from_millis(150),
        typing: Duration::from_millis(600),
        limit: Duration::from_millis(1500),
    };

    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    impl Written {
        fn text(&self) -> String { String::from_utf8(self.0.lock().unwrap().clone()).unwrap() }
    }

    struct Fixture {
        sessions: Sessions,
        id: String,
        written: Written,
    }

    impl Fixture {
        fn new() -> Self {
            let sessions = Sessions::default();
            let written = Written::default();
            let id = sessions.insert_writer_fixture(OWNER, written.clone());
            Self { sessions, id, written }
        }

        /// 다른 스레드에서 실행하고, 알림을 받으면 프런트처럼 `respond`로 보고한다.
        fn run(&self, command: &str, shell: TerminalShell, timing: Timing, respond: impl FnOnce(&Sessions, &AiStart) + Send) -> (Result<AiExit, String>, Vec<AiStart>) {
            let events = Mutex::new(Vec::new());
            let result = thread::scope(|scope| {
                let (tx, rx) = mpsc::channel();
                let events = &events;
                let runner = scope.spawn(move || self.sessions.run_with(OWNER, 0, &self.id, command, shell, &CancellationToken::new(), |event| {
                    events.lock().unwrap().push(event.clone());
                    tx.send(event.clone()).map_err(|error| error.to_string())
                }, timing));
                if let Ok(start) = rx.recv_timeout(Duration::from_secs(2)) {
                    respond(&self.sessions, &start);
                }
                runner.join().unwrap()
            });
            (result, events.into_inner().unwrap())
        }

        fn input(&self, bytes: &[u8]) { self.sessions.input(OWNER, &self.id, bytes).unwrap(); }
        fn session(&self) -> Arc<super::super::process::Session> { self.sessions.get(OWNER, &self.id).unwrap() }
    }

    /// 쓰지 않고 AI 입력 가능 여부만 확인한다.
    fn idle(session: &super::super::process::Session, settle: Duration, limit: Duration) -> Result<(), String> {
        session.ai_input_when_idle(b"", settle, limit, || {})
    }

    fn armed(sessions: &Sessions, start: &AiStart) {
        sessions.ai_report(OWNER, &start.id, &start.nonce, AiReport::Armed { alternate: false }).unwrap();
    }

    /// 알림 뒤 입력이 써질 때까지 기다렸다가 종료를 보고한다.
    fn exits(written: &Written, code: Option<i32>) -> impl FnOnce(&Sessions, &AiStart) + Send + '_ {
        move |sessions, start| {
            let before = written.text().len();
            armed(sessions, start);
            let deadline = Instant::now() + Duration::from_secs(2);
            while written.text().len() == before && Instant::now() < deadline { thread::sleep(Duration::from_millis(5)); }
            sessions.ai_report(OWNER, &start.id, &start.nonce, AiReport::Exit { code, output: "12".into() }).unwrap();
        }
    }

    #[test]
    fn w11a_input_bytes_are_command_suffix_and_cr_and_exit_report_returns_the_result() {
        let fixture = Fixture::new();
        let (result, events) = fixture.run("echo 12", TerminalShell::Posix, FAST, exits(&fixture.written, Some(0)));
        let start = &events[0];
        assert_eq!(result, Ok(AiExit { code: Some(0), output: "12".into() }));
        assert_eq!(events, [start.clone(), AiStart { active: false, ..start.clone() }]);
        assert!(start.active);
        assert_eq!(marker(), Marker::Osc);
        assert_eq!(fixture.written.text(), line("echo 12", TerminalShell::Posix, &start.nonce, Marker::Osc));
        assert!(fixture.written.text().contains(&format!("'\\033]7711;{};%s\\007'", start.nonce)));
        assert!(fixture.written.text().starts_with("echo 12; command printf '"));
        assert!(fixture.written.text().ends_with("\"$?\"\r"));
        assert!(fixture.session().ai_run.lock().unwrap().is_none());
    }

    #[test]
    fn w11b_card_text_is_the_written_bytes_without_the_final_cr() {
        for shell in [TerminalShell::Posix, TerminalShell::PowerShell, TerminalShell::None] {
            let fixture = Fixture::new();
            let (_, events) = fixture.run("echo 12", shell, FAST, exits(&fixture.written, Some(0)));
            assert_eq!(format!("{}\r", typed("echo 12", shell, &events[0].nonce)), fixture.written.text(), "{shell:?}");
        }
    }

    #[test]
    fn w11a_rejects_other_session_ids_closed_sessions_and_other_windows() {
        let fixture = Fixture::new();
        let notify = |_: &AiStart| -> Result<(), String> { panic!("알림 없음") };
        let cancel = CancellationToken::new();
        assert_eq!(fixture.sessions.run_with(OWNER, 0, "999", "ls", TerminalShell::Posix, &cancel, notify, FAST), Err(NOT_FOUND.into()));
        assert_eq!(fixture.sessions.run_with("other", 0, &fixture.id, "ls", TerminalShell::Posix, &cancel, notify, FAST), Err(NOT_FOUND.into()));
        assert_eq!(fixture.sessions.run_with(OWNER, 1, &fixture.id, "ls", TerminalShell::Posix, &cancel, notify, FAST), Err(NOT_FOUND.into()));
        fixture.session().stop(super::super::process::Stop::Closed);
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, armed);
        assert_eq!(result, Err(CLOSED.into()));
        assert_eq!(fixture.written.text(), "");
    }

    #[test]
    fn w11a_control_sessions_reject_ai_input() {
        let sessions = Sessions::default();
        let fixture = sessions.insert_live_ssm_fixture(OWNER, 0, "123456789012", "ap-northeast-2", "i-0123456789abcdef0");
        let binding = sessions.bind_ssm_control(OWNER, &fixture.identity, &CancellationToken::new()).unwrap();
        let control = super::super::process::Session::dedicated(&binding);
        control.attach_control_writer_fixture(Written::default());
        assert_eq!(control.ai_input(b"ls\r"), Err(CLOSED.into()));
    }

    #[test]
    fn w11a_typed_line_rejects_until_enter_or_ctrl_c() {
        let fixture = Fixture::new();
        let session = fixture.session();
        fixture.input(b"ab");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Err(TYPED_LINE.into()));
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, armed);
        assert_eq!(result, Err(TYPED_LINE.into()));
        assert_eq!(fixture.written.text(), "ab");
        fixture.input(b"\r");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Ok(()));
        fixture.input(b"cd");
        fixture.input(b"\x03");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Ok(()));
        // Ctrl-U는 줄 비움으로 보지 않는다: Home 뒤 Ctrl-U는 커서 오른쪽을 남긴다.
        fixture.input(b"ef");
        fixture.input(b"\x1b[H");
        fixture.input(b"\x15");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Err(TYPED_LINE.into()));
        // Ctrl-U 뒤 Ctrl-Y는 지운 글자를 되살린다.
        fixture.input(b"\r");
        fixture.input(b"gh\x15");
        fixture.input(b"\x19");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Err(TYPED_LINE.into()));
        fixture.input(b"\x03");
        fixture.input(b"\x19");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Err(TYPED_LINE.into()));
    }

    #[test]
    fn w11a_terminal_replies_do_not_touch_the_flag_but_every_key_does() {
        let fixture = Fixture::new();
        let session = fixture.session();
        // xterm.js의 응답: CPR(DSR 6), DECXCPR, DSR 5, DA1, DA2, 포커스 보고, DECRQSS, OSC 색 응답, 창 크기 보고
        for reply in [&b"\x1b[12;40R"[..], b"\x1b[?12;40R", b"\x1b[0n", b"\x1b[?1;2c", b"\x1b[>0;276;0c", b"\x1b[I", b"\x1b[O",
            b"\x1bP1$r0m\x1b\\", b"\x1b]11;rgb:0f0f/1414/1717\x1b\\", b"\x1b[8;24;80t", b"\x1b[?2004;1$y",
            b"\x1b[M !!", b"\x1b[<0;10;5M", b"\x1b[<0;10;5m"]
        {
            fixture.input(reply);
            assert!(typing(reply).is_none(), "{reply:?}");
        }
        assert_eq!(idle(&session, Duration::from_secs(60), Duration::ZERO), Ok(()));
        // 방향키 전부, Home·End, F 키, Ctrl 조합, Tab, Alt-키, Esc, BS·DEL, 인쇄 문자, 붙여 넣기
        for key in [&b"\x1b[A"[..], b"\x1b[B", b"\x1b[C", b"\x1b[D", b"\x1bOA", b"\x1bOD", b"\x1b[H", b"\x1b[F", b"\x1b[1~",
            b"\x1b[1;5C", b"\x1bOP", b"\x01", b"\x05", b"\x15", b"\x19", b"\x10", b"\t", b"\x1b.", b"\x1b]", b"\x1b",
            b"\x7f", b"\x08", "가".as_bytes(), b"\x1b[200~ls\r\x1b[201~"]
        {
            assert_eq!(typing(key), Some(true), "{key:?}");
        }
        assert_eq!(typing(b"ls\r"), Some(false));
        assert_eq!(typing(b"ls\x03"), Some(false));
        fixture.input(b"\x1b[A");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Err(TYPED_LINE.into()));
    }

    #[test]
    fn w11a_ai_input_keeps_the_flag_and_time() {
        let fixture = Fixture::new();
        let session = fixture.session();
        session.ai_input(b"ls").unwrap();
        assert_eq!(idle(&session, Duration::from_secs(60), Duration::ZERO), Ok(()));
        fixture.input(b"\r");
        session.ai_input(b"ab").unwrap();
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Ok(()));
        assert_eq!(idle(&session, Duration::from_secs(60), Duration::ZERO), Err(TYPING.into()));
    }

    #[test]
    fn w11a_waits_after_user_input_and_gives_up_when_typing_continues() {
        let fixture = Fixture::new();
        fixture.input(b"\r");
        let begun = Instant::now();
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, exits(&fixture.written, Some(0)));
        assert!(result.is_ok(), "{result:?}");
        assert!(begun.elapsed() >= FAST.settle);

        let fixture = Fixture::new();
        let stop = std::sync::atomic::AtomicBool::new(false);
        fixture.input(b"\r");
        let begun = Instant::now();
        let result = thread::scope(|scope| {
            scope.spawn(|| while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                fixture.input(b"\r");
                thread::sleep(Duration::from_millis(30));
            });
            let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, armed);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            result
        });
        assert_eq!(result, Err(TYPING.into()));
        assert!(begun.elapsed() >= FAST.typing);
        assert!(!fixture.written.text().contains("ls;"));
    }

    #[test]
    fn w11a_ignores_other_nonces_and_reports_after_the_limit_then_times_out() {
        let fixture = Fixture::new();
        let (result, _) = fixture.run("sleep 9", TerminalShell::Posix, FAST, |sessions, start| {
            armed(sessions, start);
            assert!(sessions.ai_report(OWNER, &start.id, "0000", AiReport::Exit { code: Some(0), output: String::new() }).is_err());
            assert!(sessions.ai_report("other", &start.id, &start.nonce, AiReport::Exit { code: Some(0), output: String::new() }).is_err());
        });
        assert_eq!(result, Err(TIMED_OUT.into()));

        // 한도가 지난 뒤의 표지는 전달되지 않는다.
        let fixture = Fixture::new();
        let session = fixture.session();
        let (sender, reports) = mpsc::channel();
        *session.ai_run.lock().unwrap() = Some(Pending { nonce: "n".into(), deadline: Instant::now(), report: sender });
        assert!(fixture.sessions.ai_report(OWNER, &fixture.id, "n", AiReport::Exit { code: Some(0), output: String::new() }).is_err());
        assert!(reports.try_recv().is_err());
    }

    #[test]
    fn w11a_alternate_screen_and_missing_screen_reject_before_input() {
        let fixture = Fixture::new();
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, |sessions, start| {
            sessions.ai_report(OWNER, &start.id, &start.nonce, AiReport::Armed { alternate: true }).unwrap();
        });
        assert_eq!(result, Err(ALTERNATE.into()));
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, |_, _| {});
        assert_eq!(result, Err(NO_SCREEN.into()));
        assert_eq!(fixture.written.text(), "");
    }

    #[test]
    fn w11a_none_shell_has_no_suffix_and_unknown_exit_code() {
        let fixture = Fixture::new();
        let (result, _) = fixture.run("echo 12", TerminalShell::None, FAST, exits(&fixture.written, Some(0)));
        assert_eq!(result, Ok(AiExit { code: None, output: "12".into() }));
        assert_eq!(fixture.written.text(), "echo 12\r");
    }

    #[test]
    fn w11a_powershell_suffix_reads_status_first_and_survives_terminating_errors() {
        for marker in [Marker::Osc, Marker::Text] {
            let text = line("Get-Item C:\\nope", TerminalShell::PowerShell, "n1", marker);
            assert!(text.starts_with("try { Get-Item C:\\nope } finally { "), "{text}");
            let finally = &text[text.find("finally").unwrap()..];
            // 앞선 부분식이 `$?`를 참으로 바꾸므로 상태식이 첫 부분식이어야 한다.
            assert_eq!(finally.find("$("), finally.find("$(if($?){0}elseif($LASTEXITCODE){$LASTEXITCODE}else{1})"));
            assert!(text.ends_with("}\r"));
        }
    }

    /// §9의 5번: 실제 PowerShell이 cmdlet 실패·종료 오류·네이티브 실패에서 0이 아닌 종료 코드를 낸다.
    #[cfg(windows)]
    #[test]
    fn w11a_powershell_markers_report_cmdlet_and_native_failures() {
        for (command, code) in [("cmd /c exit 0", "0"), ("cmd /c exit 3", "3"), ("Get-Item C:\\zxt_nope", "1"),
            ("Get-Item C:\\zxt_nope -ErrorAction Stop", "1"), ("throw 'x'", "1")]
        {
            for marker in [Marker::Osc, Marker::Text] {
                let text = line(command, TerminalShell::PowerShell, "n1", marker);
                let output = std::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-NonInteractive", "-Command", text.trim_end()])
                    .output().unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                let expected = match marker {
                    Marker::Osc => format!("\x1b]7711;n1;{code}\x07"),
                    Marker::Text => format!("__ZXTn1:{code}"),
                };
                assert!(stdout.contains(&expected), "{command} {marker:?}: {stdout:?}");
            }
        }
    }

    #[test]
    fn w11a_echoed_text_marker_input_does_not_contain_the_output_marker() {
        for shell in [TerminalShell::Posix, TerminalShell::PowerShell] {
            let text = line("ls", shell, "n1", Marker::Text);
            assert!(!text.contains("__ZXTn1:"), "{text}");
        }
    }

    #[test]
    fn w11a_unfinished_run_blocks_until_user_enter_or_late_marker() {
        let fixture = Fixture::new();
        let (result, events) = fixture.run("ssh host", TerminalShell::Posix, FAST, armed);
        assert_eq!(result, Err(TIMED_OUT.into()));
        let written = fixture.written.text();
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, armed);
        assert_eq!(result, Err(AI_UNFINISHED.into()));
        assert_eq!(fixture.written.text(), written);
        // 늦게 도착한 같은 nonce의 종료 표지가 미종료 상태를 지운다. 다른 nonce는 지우지 않는다.
        assert!(fixture.sessions.ai_report(OWNER, &fixture.id, "0000", AiReport::Exit { code: Some(0), output: String::new() }).is_err());
        fixture.sessions.ai_report(OWNER, &fixture.id, &events[0].nonce, AiReport::Exit { code: Some(0), output: String::new() }).unwrap();
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, exits(&fixture.written, Some(0)));
        assert!(result.is_ok(), "{result:?}");

        // `none` 셸의 정지 판정 뒤에도 미종료다. 사용자 Ctrl-C가 지운다.
        let (result, _) = fixture.run("python", TerminalShell::None, FAST, exits(&fixture.written, None));
        assert!(result.is_ok(), "{result:?}");
        let session = fixture.session();
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Err(AI_UNFINISHED.into()));
        fixture.input(b"x");
        fixture.input(b"\x03");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Ok(()));
        session.set_ai_unfinished("n");
        fixture.input(b"\r");
        assert_eq!(idle(&session, Duration::ZERO, Duration::ZERO), Ok(()));
    }

    #[test]
    fn w11a_rejects_control_characters_before_writing() {
        let fixture = Fixture::new();
        let notify = |_: &AiStart| -> Result<(), String> { panic!("알림 없음") };
        for command in ["\u{15}ls", "ls\n", "ls\r", "a\u{0}", "a\u{7f}", "a\u{85}", "a\u{9f}", "a\u{2028}", "a\u{2029}", "\u{1b}[A"] {
            let result = fixture.sessions.run_with(OWNER, 0, &fixture.id, command, TerminalShell::Posix, &CancellationToken::new(), notify, FAST);
            assert_eq!(result, Err(CONTROL_CHAR.into()), "{command:?}");
        }
        assert_eq!(fixture.written.text(), "");
    }

    #[test]
    fn w11a_exit_reports_before_the_input_are_discarded() {
        let fixture = Fixture::new();
        fixture.input(b"\r");
        let (result, _) = fixture.run("ls", TerminalShell::Posix, FAST, |sessions, start| {
            armed(sessions, start);
            sessions.ai_report(OWNER, &start.id, &start.nonce, AiReport::Exit { code: Some(0), output: "이전".into() }).unwrap();
        });
        assert_eq!(result, Err(TIMED_OUT.into()));
        assert!(fixture.written.text().contains("ls; command printf"));
    }

    /// 실제 PTY의 원시 출력을 모으며 흐름 확인(ack)과 ConPTY의 첫 커서 위치 질의 응답을 한다.
    #[cfg(windows)]
    struct Pty<'a> { sessions: &'a Sessions, id: String, rx: mpsc::Receiver<crate::terminal::Event>, bytes: Vec<u8> }

    #[cfg(windows)]
    impl Pty<'_> {
        fn read_until(&mut self, from: usize, found: impl Fn(&[u8]) -> bool) -> usize {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !found(&self.bytes[from..]) {
                let wait = deadline.saturating_duration_since(Instant::now());
                match self.rx.recv_timeout(wait) {
                    Ok(crate::terminal::Event::Bytes(bytes)) => {
                        let answered = self.bytes.windows(4).any(|window| window == b"\x1b[6n");
                        self.bytes.extend_from_slice(&bytes);
                        let _ = self.sessions.ack(OWNER, &self.id, self.bytes.len() as u64);
                        if !answered && self.bytes.windows(4).any(|window| window == b"\x1b[6n") {
                            self.sessions.input(OWNER, &self.id, b"\x1b[1;1R").unwrap();
                        }
                    }
                    Ok(_) => {}
                    Err(error) => panic!("PTY 출력 대기: {error}; {:?}", String::from_utf8_lossy(&self.bytes[from..])),
                }
            }
            self.bytes.len()
        }
    }

    fn count(haystack: &[u8], needle: &[u8]) -> usize {
        haystack.windows(needle.len()).filter(|window| *window == needle).count()
    }

    /// §9의 4·5번 측정: 이 PC의 로컬 셸을 실제 ConPTY로 열고 AI 입력 진입점으로 명령을 넣는다.
    /// ConPTY가 OSC 7711을 그대로 내보내는지, 텍스트 표지는 출력 줄에만 이어진 문자열로 나오는지 원시 바이트로 확인한다.
    #[cfg(windows)]
    #[test]
    fn w11a_real_conpty_passes_osc_marker_and_text_marker_only_on_output_lines() {
        let mut shells = vec![(super::super::shell(), TerminalShell::PowerShell, "cmd /c exit 3", 3)];
        let git_bash = std::path::Path::new(r"C:\Program Files\Git\bin\bash.exe");
        if git_bash.exists() {
            let mut bash = portable_pty::CommandBuilder::new(git_bash);
            bash.args(["--noprofile", "--norc", "-i"]);
            shells.push((bash, TerminalShell::Posix, "sh -c 'exit 5'", 5));
        }
        for (command, shell, failing, code) in shells {
            let sessions = Sessions::default();
            let (tx, rx) = mpsc::channel();
            let size = portable_pty::PtySize { rows: 24, cols: 200, pixel_width: 0, pixel_height: 0 };
            let id = sessions.open(OWNER, size, command, move |event| tx.send(event).map_err(|error| error.to_string())).unwrap();
            sessions.start(OWNER, &id).unwrap();
            let mut pty = Pty { sessions: &sessions, id: id.clone(), rx, bytes: Vec::new() };
            let prompt: &[u8] = if shell == TerminalShell::PowerShell { b"PS " } else { b"$ " };
            let mut from = pty.read_until(0, |bytes| count(bytes, prompt) > 0);
            thread::sleep(Duration::from_millis(500));

            // OSC 표지: Rust 진입점으로 입력하고, 원시 출력에서 표지를 찾아 프런트처럼 보고한다.
            let (started, started_rx) = mpsc::channel();
            let result = thread::scope(|scope| {
                let runner = scope.spawn(|| sessions.run_with(OWNER, 0, &id, failing, shell, &CancellationToken::new(), |event| {
                    started.send(event.clone()).map_err(|error| error.to_string())
                }, TIMING));
                let start = started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                sessions.ai_report(OWNER, &id, &start.nonce, AiReport::Armed { alternate: false }).unwrap();
                let osc = format!("\x1b]7711;{};{code}\x07", start.nonce);
                from = pty.read_until(from, |bytes| count(bytes, osc.as_bytes()) > 0);
                sessions.ai_report(OWNER, &id, &start.nonce, AiReport::Exit { code: Some(code), output: String::new() }).unwrap();
                runner.join().unwrap()
            });
            assert_eq!(result, Ok(AiExit { code: Some(code), output: String::new() }), "{shell:?}");

            // 텍스트 표지: 에코된 입력 줄에는 이어진 표지 문자열이 없고 출력 줄에만 한 번 나온다.
            let session = sessions.get(OWNER, &id).unwrap();
            session.ai_input(line(failing, shell, "t1", Marker::Text).as_bytes()).unwrap();
            let marker = format!("__ZXTt1:{code}");
            let end = pty.read_until(from, |bytes| count(bytes, marker.as_bytes()) > 0 && count(bytes, prompt) > 0);
            assert_eq!(count(&pty.bytes[from..end], b"__ZXTt1:"), 1, "{shell:?}: {:?}", String::from_utf8_lossy(&pty.bytes[from..end]));
            let _ = sessions.close(OWNER, &id);
        }
    }

    #[test]
    fn w11a_no_tauri_command_reaches_ai_input() {
        let build = include_str!("../../build.rs");
        let commands = &build[build.find(".commands(&[").unwrap()..];
        let commands = &commands[..commands.find("]);").unwrap()];
        let names: Vec<&str> = commands.split('"').skip(1).step_by(2).collect();
        assert!(names.contains(&"terminal_ai_report"));
        let inputs: Vec<&str> = names.iter().copied().filter(|name| name.contains("input")).collect();
        assert_eq!(inputs, ["terminal_input", "rdp_input", "rdp_input_batch", "vnc_input"]);
        for source in [include_str!("ipc.rs"), include_str!("../lib.rs")] {
            assert!(!source.contains("ai_input") && !source.contains("run_in_terminal"));
        }
    }
}
