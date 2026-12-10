//! 에이전트 도구 `read_screen`·`list_connections`·`run_command`의 정의와 명령 묶음 실행 규칙이다.
//! 명령 원문은 모델 응답에서만 오고, 웹뷰는 카드 승인 여부만 보낸다.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::connections::{self, AgentRoute, profile::{Ssh, SshAuth}};
use super::{Event, Result, Screen, bounded, command::{self, End, Outcome}, permission::{self, Permissions, Risk, Segment, Shell, Step, Verdict}};
use crate::ai::providers::Tool;
use crate::terminal::ai_run::{self, TerminalShell};

pub(super) const LOCAL: &str = "local";
const MAX_COMMAND: usize = 16 * 1024;
const MAX_CWD: usize = 4096;
/// 카드에 보내는 출력의 상한이다. 모델에는 결과 예산으로 따로 줄여 보낸다.
const CARD_OUTPUT: usize = 64 * 1024;

pub(super) struct Target {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) revision: u64,
    pub(super) route: Route,
}

pub(super) enum Route {
    /// 저장된 로컬 세션이면 시작 위치를 기본 작업 위치로 쓴다.
    Local(Option<PathBuf>),
    Ssh(Box<Ssh>),
    /// 메인 모드의 대상 탭이다. `session`은 터미널 세션 ID, `prompt`는 이 대화에서 마지막으로 확인된 프롬프트 줄이다.
    Terminal { session: String, shell: TerminalShell, local: bool, prompt: Option<String> },
    /// 순수 SSM, S3, 원격 화면, 호스트 키 미등록 SSH, 직접 입력 비밀번호 SSH다.
    None,
}

/// 메인 모드의 대상 탭 이름과 종류다. 시스템 프롬프트에 넣는다.
pub(super) struct Main { pub(super) name: String, pub(super) kind: String }

/// 메인 모드에서 거부하는 구문의 도구 오류다.
pub(super) const NOT_ONE_LINE: &str = "메인 터미널에서 실행할 수 없는 구문";
/// 승인 전 카드에 보이는 종료 표지 자리다. 입력 직전에 실제 nonce로 바꾼 원문을 다시 보낸다.
const NONCE_SHOWN: &str = "<nonce>";

impl Target {
    pub(super) fn runnable(&self) -> bool { !matches!(self.route, Route::None) }
}

/// 실행 대상 규칙: 로컬, 그리고 Agent·키 파일·저장 비밀번호 인증으로 호스트 키를 등록한 저장 SSH(직접·SSM 경유)다.
pub(super) fn load_targets(config: &Path) -> Result<Vec<Target>> {
    let mut targets = vec![Target { id: LOCAL.into(), name: "내 PC".into(), kind: "local", revision: 0, route: Route::Local(None) }];
    for target in connections::agent_targets(config)? {
        let route = match target.route {
            AgentRoute::Local { start_directory } =>
                Route::Local(Some(start_directory).filter(|path| !path.as_os_str().is_empty())),
            AgentRoute::Ssh(ssh) if matches!(ssh.auth, SshAuth::Agent { .. } | SshAuth::KeyFile { .. } | SshAuth::SavedPassword {})
                && matches!(crate::ssh::host_trust::pinned(config, &ssh), Ok(Some(_))) => Route::Ssh(ssh),
            _ => Route::None,
        };
        targets.push(Target { id: target.id, name: target.display_name, kind: target.kind, revision: target.revision.get(), route });
    }
    Ok(targets)
}

pub(super) fn listing(targets: &[Target]) -> String {
    Value::Array(targets.iter().map(|target| json!({
        "id": target.id, "displayName": target.name, "kind": target.kind, "runnable": target.runnable(),
    })).collect()).to_string()
}

/// 정책이 차단이면 `run_command`를 목록에서 뺀다. 메인 모드는 `run_command` 대신 `run_in_terminal`을 준다.
pub(super) fn definitions(blocked: bool, main: bool) -> Vec<Tool> {
    let empty = json!({"type": "object", "properties": {}});
    let mut tools = vec![
        Tool { name: "read_screen".into(), parameters: empty.clone(),
            description: "사용자 앱의 현재 활성 탭 화면을 텍스트로 읽는다. 이번 메시지에 화면이 첨부돼 있으면 그 첨부를 돌려준다".into() },
        Tool { name: "list_connections".into(), parameters: empty,
            description: "저장된 연결 목록을 id, displayName, kind, runnable로 돌려준다. id가 local인 항목은 사용자의 로컬 PC다".into() },
    ];
    if !blocked && main {
        tools.push(Tool {
            name: "run_in_terminal".into(),
            description: "사용자가 지정한 메인 터미널 탭에 한 줄 명령을 입력하고 종료 코드와 출력을 돌려준다. 개행, 명령 치환, heredoc, 주석, 끝의 &·\\는 쓰지 않는다".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "입력할 한 줄 명령"},
                    "title": {"type": "string", "description": "카드 제목. 명령이 하는 일을 40자 이하로"},
                    "explanation": {"type": "string", "description": "무엇을 왜 하는지 한두 문장"},
                },
                "required": ["command", "title", "explanation"],
            }),
        });
    } else if !blocked {
        tools.push(Tool {
            name: "run_command".into(),
            description: "runnable 대상에서 비대화형 명령을 실행하고 종료 코드와 출력을 돌려준다. 로컬 Windows는 Windows PowerShell, 로컬 Linux는 /bin/sh, SSH는 원격 로그인 셸 문법이다. 입력은 닫혀 있고 제한 시간은 120초다. 한 응답의 명령은 순서대로 실행되며 앞 명령이 실패하면 나머지는 실행되지 않는다".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "targetId": {"type": "string", "description": "list_connections의 id"},
                    "command": {"type": "string", "description": "실행할 명령 원문"},
                    "cwd": {"type": "string", "description": "작업 위치. 생략하면 대상의 기본 위치"},
                    "title": {"type": "string", "description": "카드 제목. 명령이 하는 일을 40자 이하로"},
                    "explanation": {"type": "string", "description": "무엇을 왜 하는지 한두 문장"},
                },
                "required": ["targetId", "command", "title", "explanation"],
            }),
        });
    }
    tools
}

/// 승인·실행을 앱과 시험이 각자 제공한다.
pub(super) trait Host {
    /// 결정 시점의 권한 설정이다. 읽지 못하면 확인 모드다.
    async fn permissions(&self) -> Permissions;
    /// 정책 차단 여부와 정책 revision이다.
    fn policy(&self) -> (bool, u64);
    async fn targets(&self) -> Result<Vec<Target>>;
    /// 오류는 도구 결과 문구다.
    async fn screen(&self, token: &CancellationToken) -> Result<Screen>;
    /// 묶음의 결정을 받기 시작한다. 이전 묶음의 결정은 버린다.
    fn open(&self, batch: &str, calls: Vec<super::Call>);
    /// 항목의 결정을 기다린다. 미리 받은 결정이 있으면 바로 돌려준다. 기다리는 동안 권한 설정이 바뀌면 `judge`로 다시 판정한다.
    /// 거부·취소·대화 종료는 `Reject`다.
    async fn decide(&self, call: &str, token: &CancellationToken, judge: &(dyn Fn(&Permissions) -> Verdict + Sync)) -> Decision;
    /// 설정 판정(허용·거부)으로 정해진 호출을 결정 칸에서 빼고, 사용자가 미리 정한 결정이 있으면 돌려준다.
    fn settle(&self, call: &str) -> Option<bool>;
    /// 남은 결정을 버린다.
    fn close(&self);
    async fn run(&self, target: &Target, command: &str, cwd: Option<&str>, token: &CancellationToken) -> Outcome;
    /// 메인 모드의 대상 탭이다.
    fn main(&self) -> Option<Main> { None }
    /// 대상 탭의 확인된 프롬프트 줄을 바꾼다.
    fn confirm_prompt(&self, _session: &str, _line: String) {}
    /// 대상 탭 화면의 마지막 줄이다.
    async fn last_line(&self, _session: &str, _token: &CancellationToken) -> Result<String> { Ok(String::new()) }
    /// 대상 탭에 명령을 넣는다. `started`로 입력 직전에 PTY에 쓸 원문(끝의 CR 제외)을 보낸다.
    async fn run_terminal(&self, _target: &Target, _command: &str, _token: &CancellationToken, _started: tokio::sync::mpsc::UnboundedSender<String>) -> Outcome {
        Outcome { end: End::Failed("실행할 수 없는 대상입니다".into()), output: String::new() }
    }
    /// 켜진 MCP 서버를 시작하고 도구 정의를 돌려준다. 처음 보는 서버 정의는 네이티브 확인 창을 거친다.
    async fn mcp_tools(&self) -> Vec<Tool> { Vec::new() }
    /// 모델 도구 이름의 서버와 원래 도구 이름이다.
    async fn mcp_resolve(&self, _name: &str) -> Option<(String, String)> { None }
    /// 도구 결과 텍스트다. MCP 오류 결과는 `Err`이다.
    async fn mcp_call(&self, _server: &str, _tool: &str, _args: &Value) -> std::result::Result<String, String> { Err("MCP 서버 없음".into()) }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Decision { Run, Reject, Deny }

/// 설정 판정과 사용자가 이미 정한 결정을 합친다. 정책 거부가 가장 앞이고, 사용자의 거부는 설정 허용보다 앞이다.
pub(super) fn settled(verdict: Verdict, recorded: Option<bool>) -> Decision {
    match (verdict, recorded) {
        (Verdict::Deny, _) => Decision::Deny,
        (_, Some(false)) => Decision::Reject,
        _ => Decision::Run,
    }
}

/// 앱 경로의 실행이다. 로컬은 자식 셸, SSH는 저장 대상의 고정 계획으로 실행한다.
pub(super) async fn run_target(config: PathBuf, target: &Target, command: &str, cwd: Option<&str>, token: &CancellationToken) -> Outcome {
    match &target.route {
        Route::Local(start) => {
            let cwd = cwd.map(PathBuf::from).or_else(|| start.clone());
            command::local(command, cwd.as_deref(), token).await
        }
        Route::Ssh(ssh) => command::ssh(config, target.id.clone(), (**ssh).clone(), command, cwd, token).await,
        Route::Terminal { .. } | Route::None => Outcome { end: End::Failed("실행할 수 없는 대상입니다".into()), output: String::new() },
    }
}

struct Item {
    index: usize,
    batch_id: String,
    position: usize,
    count: usize,
    /// 카드의 판정이다. 결정 시점에 다시 판정하면 바뀐다.
    verdict: std::sync::Mutex<&'static str>,
    call_id: String,
    target_id: String,
    target: String,
    revision: u64,
    command: String,
    cwd: Option<String>,
    /// 실행 전에 정해진 `실행 안 함` 사유다.
    skip: Option<&'static str>,
    title: String,
    explanation: Option<String>,
    steps: Option<Vec<Step>>,
    risk: Risk,
    shell_known: bool,
    shell: Shell,
    segments: Option<Vec<Segment>>,
    suggestion: Option<String>,
    remote: bool,
    /// 메인 모드 항목이다. 전체 자동을 읽기 자동으로 다루고, 탭의 첫 명령은 묻는다.
    terminal: Option<Terminal>,
}

/// `last_line`이 없으면 대상 탭 화면을 읽지 못한 것이다. `shell`·`session`은 묶음 시작 때의 값이다.
struct Terminal { prompt: Option<String>, last_line: std::sync::Mutex<Option<String>>, shell: TerminalShell, session: String, typed: std::sync::Mutex<String> }

impl Item {
    fn card(&self, status: &'static str, code: Option<i32>, detail: Option<String>, output: Option<String>) -> Event {
        Event::Command {
            call_id: self.call_id.clone(), target: self.target.clone(), cwd: self.cwd.clone(),
            command: self.terminal.as_ref().map_or_else(|| self.command.clone(), |terminal| terminal.typed.lock().unwrap().clone()),
            last_line: self.terminal.as_ref().map(|terminal| terminal.last_line.lock().unwrap().clone()),
            status, code, detail, output, title: self.title.clone(), explanation: self.explanation.clone(),
            steps: self.steps.clone(), risk: self.risk, shell_known: self.shell_known,
            batch_id: self.batch_id.clone(), index: self.position, count: self.count, verdict: *self.verdict.lock().unwrap(),
            // 메인 카드는 로컬 탭이어도 Ctrl-C 뒤 셸 상태를 모르므로 다시 열면 종료 미확인이다.
            suggestion: self.suggestion.clone(), remote: self.remote || self.terminal.is_some(),
        }
    }

    fn judge(&self, permissions: &Permissions) -> Verdict {
        // 원격 대상의 셸 설정이 묶음 시작 때와 달라졌으면 나눈 결과를 믿을 수 없어 셸을 모르는 것으로 본다.
        let shell_known = self.shell_known && (!self.remote || permissions.shell(&self.target_id) == Some(self.shell));
        let Some(terminal) = &self.terminal else {
            return permission::classify(&self.command, self.segments.as_deref(), permissions, &self.target_id, self.shell, shell_known, self.remote);
        };
        let mut permissions = permissions.clone();
        if permissions.mode == permission::Mode::FullAuto { permissions.mode = permission::Mode::ReadAuto; }
        // 메인 탭은 로컬이어도 원격과 같은 넓은 판정을 받는다.
        match permission::classify(&self.command, self.segments.as_deref(), &permissions, &self.target_id, self.shell, shell_known, true) {
            // 자동 판정은 입력 직전의 마지막 줄이 확인된 프롬프트 줄과 같을 때만 유지한다(첫 명령, 읽지 못한 화면, 바뀐 문맥은 묻는다).
            // 판정한 셸과 실제 셸이 다를 수 있어 cmd.exe·셸 특수 문자 `&`·`^`·`%`가 어디든 있으면 묻는다.
            Verdict::Allow if { let line = terminal.last_line.lock().unwrap(); line.is_none() || *line != terminal.prompt }
                || self.command.contains(['&', '^', '%', '<', '>']) => Verdict::Ask,
            verdict => verdict,
        }
    }

    /// 판정이 바뀌면 카드를 다시 보낸다.
    fn set_verdict(&self, verdict: Verdict, emit: &impl Fn(Event) -> Result<()>) -> Result<()> {
        let label = if verdict == Verdict::Allow { "auto" } else { "ask" };
        if std::mem::replace(&mut *self.verdict.lock().unwrap(), label) != label { emit(self.card(if label == "auto" { "queued" } else { "pending" }, None, None, None))?; }
        Ok(())
    }
}

struct Described { title: String, segments: Option<Vec<Segment>>, steps: Option<Vec<Step>>, risk: Risk, shell: Shell, shell_known: bool, remote: bool }

/// 카드의 제목·단계·위험·셸 확인 여부다. 제목이 없으면 첫 단계 원문을 쓴다.
/// 로컬은 셸을 안다. 원격은 설정의 `profiles.<대상 ID>.shell`이 있을 때만 알고, 없으면 원격 로그인 셸(fish, cmd.exe 등)을
/// 모르므로 POSIX로 추정해 나누고 판정한다.
fn describe(command: &str, title: Option<String>, target: Option<&Target>, permissions: &Permissions) -> Described {
    let local = matches!(target.map(|target| &target.route), Some(Route::Local(_) | Route::Terminal { local: true, .. }));
    let configured = target.filter(|_| !local).and_then(|target| permissions.shell(&target.id));
    let mut shell_known = local || configured.is_some();
    let remote = target.is_some() && !local;
    let mut shell = configured.unwrap_or(if cfg!(windows) && local { Shell::PowerShell } else { Shell::Posix });
    // 로컬 탭의 셸은 탭의 프로필에서 안다. `none`(cmd.exe 등)은 나눌 수 없어 셸을 모르는 것으로 본다.
    if let Some(Route::Terminal { shell: own, local: true, .. }) = target.map(|target| &target.route) {
        match own {
            TerminalShell::Posix => shell = Shell::Posix,
            TerminalShell::PowerShell => shell = Shell::PowerShell,
            TerminalShell::None => shell_known = false,
        }
    }
    let segments = permission::split(command, shell).ok();
    let title = title.map(|title| title.trim().to_owned()).filter(|title| !title.is_empty())
        .or_else(|| segments.as_ref().map(|segments| segments[0].text.clone()))
        .unwrap_or_else(|| command.trim().lines().next().unwrap_or_default().to_owned());
    let steps: Option<Vec<_>> = segments.as_ref().map(|segments| segments.iter().map(|segment| Step {
        risk: if permission::dangerous(segment, shell, remote) { Risk::Danger } else { Risk::Normal }, op: segment.op, text: segment.text.clone(),
    }).collect());
    let risk = if steps.as_ref().is_some_and(|steps| steps.iter().all(|step| step.risk == Risk::Normal)) { Risk::Normal } else { Risk::Danger };
    Described { title: title.chars().take(40).collect(), segments, steps, risk, shell, shell_known, remote }
}

fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// 한 모델 응답의 `run_command` 호출을 한 묶음으로 승인하고 순서대로 실행한다. 결과는 호출 순번과 모델에 줄 문구다.
pub(super) async fn run_batch(host: &impl Host, calls: Vec<(usize, &Value)>, next: &mut u64,
    emit: &impl Fn(Event) -> Result<()>, token: &CancellationToken) -> Result<Vec<(usize, String)>> {
    let (blocked, policy) = host.policy();
    let targets = if blocked { Ok(Vec::new()) } else { host.targets().await };
    let batch_id = (*next + 1).to_string();
    let permissions = host.permissions().await;
    let main = host.main();
    let mut items: Vec<Item> = Vec::with_capacity(calls.len());
    let mut refused = Vec::new();
    // 셸 `기타` 탭은 끝을 알 수 없어 한 응답에서 첫 명령만 입력한다.
    let mut none_taken = false;
    for (index, args) in calls {
        let position = items.len();
        // 메인 모드의 대상은 지정한 탭 하나다.
        let target_id = main.as_ref().and_then(|_| targets.as_ref().ok()?.first().map(|target| target.id.clone()))
            .unwrap_or_else(|| text(args, "targetId").unwrap_or_default());
        let command = text(args, "command").unwrap_or_default();
        let cwd = text(args, "cwd").filter(|cwd| !cwd.is_empty());
        let found = targets.as_ref().ok().and_then(|targets| targets.iter().find(|target| target.id == target_id));
        let mut skip = if blocked { Some("정책 차단") }
            else if targets.is_err() { Some("연결 목록을 읽을 수 없음") }
            else if command.trim().is_empty() || command.len() > MAX_COMMAND || command.contains('\0')
                || cwd.as_ref().is_some_and(|cwd| cwd.len() > MAX_CWD || cwd.contains('\0')) { Some("명령 형식 오류") }
            else if found.is_none() { Some("대상 없음") }
            else if !found.is_some_and(Target::runnable) { Some("실행할 수 없는 대상") }
            else { None };
        let Described { title, segments, steps, risk, shell, shell_known, remote } = describe(&command, text(args, "title"), found, &permissions);
        let terminal = match found.map(|target| &target.route) {
            Some(Route::Terminal { shell: TerminalShell::None, .. }) if skip.is_none() && none_taken => {
                skip = Some("셸 기타 탭은 한 번에 한 명령");
                None
            }
            Some(Route::Terminal { .. }) if skip.is_none() && !permission::one_line(&command, shell) => {
                skip = Some(NOT_ONE_LINE);
                refused.push(index);
                None
            }
            Some(Route::Terminal { session, shell: own, prompt, .. }) if skip.is_none() => {
                none_taken |= *own == TerminalShell::None;
                let last_line = host.last_line(session, token).await.ok();
                Some(Terminal { prompt: prompt.clone(), last_line: std::sync::Mutex::new(last_line), shell: *own, session: session.clone(), typed: std::sync::Mutex::new(ai_run::typed(&command, *own, NONCE_SHOWN)) })
            }
            _ => None,
        };
        *next += 1;
        let suggestion = permission::suggestion(segments.as_deref(), shell, shell_known, remote);
        let mut item = Item {
            index, batch_id: batch_id.clone(), position, count: 0, verdict: std::sync::Mutex::new("ask"), terminal,
            shell, segments, suggestion, call_id: next.to_string(), target: found.map_or_else(|| target_id.clone(), |target| target.name.clone()), target_id,
            revision: found.map_or(0, |target| target.revision), remote, command, cwd, skip,
            title, explanation: text(args, "explanation").filter(|text| !text.trim().is_empty()), steps, risk, shell_known,
        };
        let verdict = item.judge(&permissions);
        *item.verdict.get_mut().unwrap() = if verdict == Verdict::Allow { "auto" } else { "ask" };
        item.skip = item.skip.or((verdict == Verdict::Deny).then_some("정책 거부"));
        items.push(item);
    }
    let count = items.len();
    for item in &mut items { item.count = count; }
    // 자동 항목도 결정 시점에 확인으로 바뀔 수 있으므로 실행할 항목 전부의 결정 칸을 연다.
    let approvable: Vec<_> = items.iter().filter(|item| item.skip.is_none()).map(|item| super::Call {
        id: item.call_id.clone(), danger: item.risk == Risk::Danger, rule: item.suggestion.clone().map(|pattern| (pattern, item.target_id.clone())),
    }).collect();
    // 카드가 보이기 전에 결정 칸을 열어 둬야 먼저 누른 결정을 잃지 않는다.
    let asking = !approvable.is_empty();
    if asking { host.open(&batch_id, approvable); }
    // 취소되면 이 future가 버려지므로 결정 칸은 drop에서 닫는다.
    let _close = asking.then_some(Close(host));
    let mut results = run_items(host, &items, policy, emit, token).await?;
    for (index, text) in &mut results { if refused.contains(index) { *text = NOT_ONE_LINE.into(); } }
    Ok(results)
}

/// 실행 중에 턴이 취소돼 future가 버려지면 카드의 마지막 상태를 보낸다.
/// 로컬은 자식 트리를 끝내므로 `cancelled`, SSH는 원격 명령이 멈췄는지 알 수 없어 `unconfirmed`다.
struct Running<'a, F: Fn(Event) -> Result<()>> { item: &'a Item, emit: &'a F, remote: bool, done: bool }

impl<F: Fn(Event) -> Result<()>> Drop for Running<'_, F> {
    fn drop(&mut self) {
        if !self.done { let _ = (self.emit)(self.item.card(if self.remote { "unconfirmed" } else { "cancelled" }, None, None, None)); }
    }
}

struct Close<'a, H: Host>(&'a H);

impl<H: Host> Drop for Close<'_, H> {
    fn drop(&mut self) { self.0.close(); }
}

/// 종료 표지 뒤 프롬프트가 다 그려진 마지막 줄이다. 100ms 간격으로 읽어 연속 두 번 같은 값이면 돌려주고, 1초 안에 안정되지 않으면 없다.
async fn stable_line(host: &impl Host, session: &str, token: &CancellationToken) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let mut previous = None;
    loop {
        let line = host.last_line(session, token).await.ok().filter(|line| !line.is_empty());
        if line.is_some() && line == previous { return line; }
        if std::time::Instant::now() >= deadline { return None; }
        previous = line;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// 항목을 순서대로 결정받아 실행한다. 거부·실패·취소 뒤 항목은 기다리지 않고 끝낸다.
async fn run_items(host: &impl Host, items: &[Item], policy: u64, emit: &impl Fn(Event) -> Result<()>,
    token: &CancellationToken) -> Result<Vec<(usize, String)>> {
    for item in items {
        emit(match item.skip {
            Some(reason) => item.card("skipped", None, Some(reason.into()), None),
            None => item.card(if *item.verdict.lock().unwrap() == "auto" { "queued" } else { "pending" }, None, None, None),
        })?;
    }
    let mut stop: Option<String> = None;
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        let n = item.position + 1;
        if let Some(reason) = item.skip {
            stop.get_or_insert_with(|| format!("{n}번째 명령 건너뜀"));
            results.push((item.index, format!("실행 안 함({reason})")));
            continue;
        }
        if token.is_cancelled() { results.push((item.index, "취소됨".into())); continue; }
        if let Some(reason) = &stop {
            emit(item.card("skipped", None, Some(reason.clone()), None))?;
            results.push((item.index, format!("실행 안 함({reason})")));
            continue;
        }
        // 판정은 결정 시점의 설정으로 다시 한다.
        // 메인 탭은 항목마다 입력 직전의 마지막 줄을 다시 읽어 판정한다(앞 항목 뒤에 사용자가 다른 문맥으로 들어간 경우).
        if let Some(terminal) = &item.terminal {
            let line = host.last_line(&terminal.session, token).await.ok();
            if std::mem::replace(&mut *terminal.last_line.lock().unwrap(), line.clone()) != line { emit(item.card(if *item.verdict.lock().unwrap() == "auto" { "queued" } else { "pending" }, None, None, None))?; }
        }
        let verdict = item.judge(&host.permissions().await);
        item.set_verdict(verdict, emit)?;
        let decision = match verdict {
            Verdict::Allow | Verdict::Deny => settled(verdict, host.settle(&item.call_id)),
            Verdict::Ask => host.decide(&item.call_id, token, &|permissions| item.judge(permissions)).await,
        };
        if decision == Decision::Deny {
            emit(item.card("skipped", None, Some("정책 거부".into()), None))?;
            stop = Some(format!("{n}번째 명령 건너뜀"));
            results.push((item.index, "실행 안 함(정책 거부)".into()));
            continue;
        }
        if decision == Decision::Reject {
            if token.is_cancelled() { results.push((item.index, "취소됨".into())); continue; }
            emit(item.card("rejected", None, None, None))?;
            stop = Some(format!("사용자가 {n}번째 명령부터 거부"));
            results.push((item.index, format!("사용자가 {n}번째 명령부터 거부했습니다")));
            continue;
        }
        // 결정 뒤에 정책이나 대상 설정이 바뀌었으면 실행하지 않는다.
        let fresh = host.targets().await.ok();
        let target = fresh.as_ref().and_then(|targets| targets.iter().find(|target| target.id == item.target_id))
            .filter(|target| target.revision == item.revision && target.runnable())
            // 메인 탭은 승인한 원문의 접미사를 만든 셸과 세션이 그대로여야 한다.
            .filter(|target| item.terminal.as_ref().is_none_or(|terminal| matches!(&target.route,
                Route::Terminal { shell, session, .. } if *shell == terminal.shell && *session == terminal.session)));
        let reason = if host.policy() != (false, policy) { Some("정책 변경") } else if target.is_none() { Some("대상 설정 변경") } else { None };
        if let Some(reason) = reason {
            emit(item.card("skipped", None, Some(reason.into()), None))?;
            stop = Some(format!("{n}번째 명령 건너뜀"));
            results.push((item.index, format!("실행 안 함({reason})")));
            continue;
        }
        emit(item.card("running", None, None, None))?;
        let target = target.unwrap();
        let mut running = Running { item, emit, remote: matches!(target.route, Route::Ssh(_) | Route::Terminal { .. }), done: false };
        let outcome = match &item.terminal {
            Some(terminal) => {
                let (started, mut typed) = tokio::sync::mpsc::unbounded_channel();
                let run = host.run_terminal(target, &item.command, token, started);
                tokio::pin!(run);
                let outcome = loop {
                    tokio::select! {
                        biased;
                        Some(line) = typed.recv() => {
                            *terminal.typed.lock().unwrap() = line;
                            emit(item.card("running", None, None, None))?;
                        }
                        outcome = &mut run => break outcome,
                    }
                };
                // 실행이 먼저 끝나도 입력한 원문을 결과 카드에 남긴다.
                if let Ok(line) = typed.try_recv() { *terminal.typed.lock().unwrap() = line; }
                outcome
            }
            None => host.run(target, &item.command, item.cwd.as_deref(), token).await,
        };
        running.done = true;
        // 확인된 프롬프트 줄: 종료 표지로 끝난 AI 명령은 끝난 뒤의 마지막 줄, 사용자가 승인해 입력된 명령은 카드에 보인 줄이다.
        if let Some(terminal) = &item.terminal {
            let written = matches!(outcome.end, End::Exited(_) | End::NoCode) || matches!(&outcome.end, End::Failed(detail) if detail == ai_run::TIMED_OUT);
            let line = if matches!(outcome.end, End::Exited(_)) { stable_line(host, &terminal.session, token).await }
                else { terminal.last_line.lock().unwrap().clone().filter(|_| written && verdict == Verdict::Ask) };
            // 입력 중인 줄 표시는 프롬프트가 아니다.
            if let Some(line) = line.filter(|line| line != super::TYPED_LINE) {
                host.confirm_prompt(&terminal.session, line);
            }
        }
        let output = Some(bounded(&outcome.output, CARD_OUTPUT));
        if !outcome.ok() { stop = Some(format!("{n}번째 명령 실패")); }
        results.push((item.index, match outcome.end {
            End::Exited(code) => {
                emit(item.card("exited", Some(code), None, output))?;
                format!("종료 코드 {code}\n{}", outcome.output)
            }
            End::NoCode => {
                emit(item.card("exited", None, None, output))?;
                format!("종료 코드 없음\n{}", outcome.output)
            }
            End::Failed(detail) => {
                emit(item.card("failed", None, Some(detail.clone()), output))?;
                format!("실패: {detail}\n{}", outcome.output)
            }
        }));
    }
    Ok(results)
}

/// MCP 도구 호출을 하나씩 카드로 결정받아 부른다. 판정은 `mcp:` 규칙만 보고(기본 확인), 결과는 신뢰할 수 없는 블록으로 감싼다.
pub(super) async fn run_mcp(host: &impl Host, calls: Vec<(usize, &str, &Value)>, limit: usize, next: &mut u64,
    emit: &impl Fn(Event) -> Result<()>, token: &CancellationToken) -> Result<Vec<(usize, String)>> {
    let mut results = Vec::with_capacity(calls.len());
    for (index, name, args) in calls {
        *next += 1;
        // 카드마다 정책 revision을 잡아, 앞 카드 동안 바뀌었다 돌아온 정책이 뒤 카드를 건너뛰게 하지 않는다.
        let (_, policy) = host.policy();
        if token.is_cancelled() { results.push((index, "취소됨".into())); continue; }
        let resolved = host.mcp_resolve(name).await;
        let verdict = permission::classify_mcp(name, &host.permissions().await);
        let skip = if host.policy().0 { Some("정책 차단") } else if resolved.is_none() { Some("MCP 도구 없음") }
            else if verdict == Verdict::Deny { Some("정책 거부") } else { None };
        let (server, tool) = resolved.unwrap_or_default();
        let shown = if args.is_null() { "{}".into() } else { args.to_string() };
        let pattern = format!("mcp:{}", name.strip_prefix("mcp__").unwrap_or(name));
        let item = Item {
            index, batch_id: next.to_string(), position: 0, count: 1,
            verdict: std::sync::Mutex::new(if verdict == Verdict::Allow { "auto" } else { "ask" }),
            call_id: next.to_string(), target_id: format!("mcp:{server}"), target: format!("MCP {server}"), revision: 0,
            command: shown, cwd: None, skip, title: tool.chars().take(40).collect(), explanation: None, steps: None, risk: Risk::Normal,
            shell_known: true, shell: Shell::Posix, segments: None, suggestion: Some(pattern.clone()), remote: true, terminal: None,
        };
        if let Some(reason) = skip {
            emit(item.card("skipped", None, Some(reason.into()), None))?;
            results.push((index, format!("실행 안 함({reason})")));
            continue;
        }
        host.open(&item.batch_id, vec![super::Call { id: item.call_id.clone(), danger: false, rule: Some((pattern, "*".into())) }]);
        let _close = Close(host);
        emit(item.card(if verdict == Verdict::Allow { "queued" } else { "pending" }, None, None, None))?;
        let decision = match verdict {
            Verdict::Allow | Verdict::Deny => settled(verdict, host.settle(&item.call_id)),
            Verdict::Ask => host.decide(&item.call_id, token, &|permissions| permission::classify_mcp(name, permissions)).await,
        };
        match decision {
            Decision::Deny => {
                emit(item.card("skipped", None, Some("정책 거부".into()), None))?;
                results.push((index, "실행 안 함(정책 거부)".into()));
                continue;
            }
            Decision::Reject if token.is_cancelled() => { results.push((index, "취소됨".into())); continue; }
            Decision::Reject => {
                emit(item.card("rejected", None, None, None))?;
                results.push((index, "사용자가 거부했습니다".into()));
                continue;
            }
            Decision::Run => {}
        }
        // 결정 뒤에 정책이 바뀌었으면 부르지 않는다.
        if host.policy() != (false, policy) {
            emit(item.card("skipped", None, Some("정책 변경".into()), None))?;
            results.push((index, "실행 안 함(정책 변경)".into()));
            continue;
        }
        emit(item.card("running", None, None, None))?;
        // 서버가 도구를 멈췄는지 알 수 없어 취소되면 종료 미확인이다.
        let mut running = Running { item: &item, emit, remote: true, done: false };
        let outcome = host.mcp_call(&server, &tool, args).await;
        running.done = true;
        let text = match &outcome { Ok(text) | Err(text) => text.clone() };
        emit(match &outcome {
            Ok(_) => item.card("exited", Some(0), None, Some(bounded(&text, CARD_OUTPUT))),
            Err(_) => item.card("failed", None, Some("도구 오류".into()), Some(bounded(&text, CARD_OUTPUT))),
        })?;
        let wrapped = crate::ai::mcp::config::untrusted(&server, &tool, &text, limit);
        results.push((index, if outcome.is_ok() { wrapped } else { format!("도구 오류\n{wrapped}") }));
    }
    Ok(results)
}
