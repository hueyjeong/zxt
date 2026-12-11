//! 에이전트 도구 `read_screen`·`list_connections`·`run_command`의 정의와 명령 묶음 실행 규칙이다.
//! 명령 원문은 모델 응답에서만 오고, 웹뷰는 카드 승인 여부만 보낸다.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::connections::{self, AgentRoute, profile::{Ssh, SshAuth}};
use super::{Event, Result, Screen, bounded, command::{self, End, Outcome}, permission::{self, Risk, Shell, Step}};
use crate::ai::providers::Tool;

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
    /// 순수 SSM, S3, 원격 화면, 호스트 키 미등록 SSH, 직접 입력 비밀번호 SSH다.
    None,
}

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

/// 정책이 차단이면 `run_command`를 목록에서 뺀다.
pub(super) fn definitions(blocked: bool) -> Vec<Tool> {
    let empty = json!({"type": "object", "properties": {}});
    let mut tools = vec![
        Tool { name: "read_screen".into(), parameters: empty.clone(),
            description: "사용자 앱의 현재 활성 탭 화면을 텍스트로 읽는다. 이번 메시지에 화면이 첨부돼 있으면 그 첨부를 돌려준다".into() },
        Tool { name: "list_connections".into(), parameters: empty,
            description: "저장된 연결 목록을 id, displayName, kind, runnable로 돌려준다. id가 local인 항목은 사용자의 로컬 PC다".into() },
    ];
    if !blocked {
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
    /// 켜져 있으면 승인 대기 없이 실행한다.
    fn auto(&self) -> bool;
    /// 정책 차단 여부와 정책 revision이다.
    fn policy(&self) -> (bool, u64);
    async fn targets(&self) -> Result<Vec<Target>>;
    /// 오류는 도구 결과 문구다.
    async fn screen(&self, token: &CancellationToken) -> Result<Screen>;
    /// 카드의 `실행`이면 참이다. 거부·취소·대화 종료면 거짓이다.
    async fn decide(&self, calls: Vec<String>, token: &CancellationToken) -> bool;
    async fn run(&self, target: &Target, command: &str, cwd: Option<&str>, token: &CancellationToken) -> Outcome;
}

/// 앱 경로의 실행이다. 로컬은 자식 셸, SSH는 저장 대상의 고정 계획으로 실행한다.
pub(super) async fn run_target(config: PathBuf, target: &Target, command: &str, cwd: Option<&str>, token: &CancellationToken) -> Outcome {
    match &target.route {
        Route::Local(start) => {
            let cwd = cwd.map(PathBuf::from).or_else(|| start.clone());
            command::local(command, cwd.as_deref(), token).await
        }
        Route::Ssh(ssh) => command::ssh(config, target.id.clone(), (**ssh).clone(), command, cwd, token).await,
        Route::None => Outcome { end: End::Failed("실행할 수 없는 대상입니다".into()), output: String::new() },
    }
}

struct Item {
    index: usize,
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
}

impl Item {
    fn card(&self, status: &'static str, code: Option<i32>, detail: Option<String>, output: Option<String>) -> Event {
        Event::Command {
            call_id: self.call_id.clone(), target: self.target.clone(), command: self.command.clone(), cwd: self.cwd.clone(),
            status, code, detail, output, title: self.title.clone(), explanation: self.explanation.clone(),
            steps: self.steps.clone(), risk: self.risk, shell_known: self.shell_known,
        }
    }
}

/// 카드의 제목·단계·위험·셸 확인 여부다. 제목이 없으면 첫 단계 원문을 쓴다.
/// 로컬만 셸을 안다. SSH는 원격 로그인 셸(fish, cmd.exe 등)을 모르므로 POSIX로 추정해 나누고 판정한다.
fn describe(command: &str, title: Option<String>, target: Option<&Target>) -> (String, Option<Vec<Step>>, Risk, bool) {
    let shell_known = matches!(target.map(|target| &target.route), Some(Route::Local(_)));
    let shell = if cfg!(windows) && shell_known { Shell::PowerShell } else { Shell::Posix };
    let segments = permission::split(command, shell).ok();
    let title = title.map(|title| title.trim().to_owned()).filter(|title| !title.is_empty())
        .or_else(|| segments.as_ref().map(|segments| segments[0].text.clone()))
        .unwrap_or_else(|| command.trim().lines().next().unwrap_or_default().to_owned());
    let steps: Option<Vec<_>> = segments.map(|segments| segments.into_iter().map(|segment| Step {
        risk: if permission::risky(&segment, shell) { Risk::Danger } else { Risk::Normal }, op: segment.op, text: segment.text,
    }).collect());
    let risk = if steps.as_ref().is_some_and(|steps| steps.iter().all(|step| step.risk == Risk::Normal)) { Risk::Normal } else { Risk::Danger };
    (title.chars().take(40).collect(), steps, risk, shell_known)
}

fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// 한 모델 응답의 `run_command` 호출을 한 묶음으로 승인하고 순서대로 실행한다. 결과는 호출 순번과 모델에 줄 문구다.
pub(super) async fn run_batch(host: &impl Host, calls: Vec<(usize, &Value)>, next: &mut u64,
    emit: &impl Fn(Event) -> Result<()>, token: &CancellationToken) -> Result<Vec<(usize, String)>> {
    let (blocked, policy) = host.policy();
    let targets = if blocked { Ok(Vec::new()) } else { host.targets().await };
    let mut items = Vec::with_capacity(calls.len());
    for (index, args) in calls {
        *next += 1;
        let target_id = text(args, "targetId").unwrap_or_default();
        let command = text(args, "command").unwrap_or_default();
        let cwd = text(args, "cwd").filter(|cwd| !cwd.is_empty());
        let found = targets.as_ref().ok().and_then(|targets| targets.iter().find(|target| target.id == target_id));
        let skip = if blocked { Some("정책 차단") }
            else if targets.is_err() { Some("연결 목록을 읽을 수 없음") }
            else if command.trim().is_empty() || command.len() > MAX_COMMAND || command.contains('\0')
                || cwd.as_ref().is_some_and(|cwd| cwd.len() > MAX_CWD || cwd.contains('\0')) { Some("명령 형식 오류") }
            else if found.is_none() { Some("대상 없음") }
            else if !found.is_some_and(Target::runnable) { Some("실행할 수 없는 대상") }
            else { None };
        let (title, steps, risk, shell_known) = describe(&command, text(args, "title"), found);
        items.push(Item {
            index, call_id: next.to_string(), target: found.map_or_else(|| target_id.clone(), |target| target.name.clone()), target_id,
            revision: found.map_or(0, |target| target.revision), command, cwd, skip,
            title, explanation: text(args, "explanation").filter(|text| !text.trim().is_empty()), steps, risk, shell_known,
        });
    }
    let auto = host.auto();
    for item in &items {
        emit(match item.skip {
            Some(reason) => item.card("skipped", None, Some(reason.into()), None),
            None => item.card(if auto { "queued" } else { "pending" }, None, None, None),
        })?;
    }
    let approvable: Vec<_> = items.iter().filter(|item| item.skip.is_none()).map(|item| item.call_id.clone()).collect();
    if !auto && !approvable.is_empty() && !host.decide(approvable, token).await {
        let cancelled = token.is_cancelled();
        let mut results = Vec::with_capacity(items.len());
        for item in &items {
            results.push((item.index, match item.skip {
                Some(reason) => format!("실행 안 함({reason})"),
                None if cancelled => "취소됨".into(),
                None => {
                    emit(item.card("rejected", None, None, None))?;
                    "사용자가 실행을 거부했습니다".into()
                }
            }));
        }
        return Ok(results);
    }
    // 승인 뒤에 정책이나 대상 설정이 바뀌었으면 실행하지 않는다.
    let fresh = if approvable_any(&items) { host.targets().await.ok() } else { None };
    let mut failed = false;
    let mut results = Vec::with_capacity(items.len());
    for item in &items {
        let reason = if let Some(reason) = item.skip { Some(reason) }
            else if failed { Some("앞 명령 실패") }
            else if host.policy() != (false, policy) { Some("정책 변경") }
            else if !fresh.as_ref().and_then(|targets| targets.iter().find(|target| target.id == item.target_id))
                .is_some_and(|target| target.revision == item.revision && target.runnable()) { Some("대상 설정 변경") }
            else { None };
        if let Some(reason) = reason {
            if item.skip.is_none() { emit(item.card("skipped", None, Some(reason.into()), None))?; }
            failed = true;
            results.push((item.index, format!("실행 안 함({reason})")));
            continue;
        }
        let target = fresh.as_ref().and_then(|targets| targets.iter().find(|target| target.id == item.target_id)).unwrap();
        emit(item.card("running", None, None, None))?;
        let outcome = host.run(target, &item.command, item.cwd.as_deref(), token).await;
        let output = Some(bounded(&outcome.output, CARD_OUTPUT));
        failed = !outcome.ok();
        results.push((item.index, match outcome.end {
            End::Exited(code) => {
                emit(item.card("exited", Some(code), None, output))?;
                format!("종료 코드 {code}\n{}", outcome.output)
            }
            End::Failed(detail) => {
                emit(item.card("failed", None, Some(detail.clone()), output))?;
                format!("실패: {detail}\n{}", outcome.output)
            }
        }));
    }
    Ok(results)
}

fn approvable_any(items: &[Item]) -> bool {
    items.iter().any(|item| item.skip.is_none())
}
