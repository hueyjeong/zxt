use super::*;
use crate::ai::agent::{Id, Registry, permission};
use crate::ai::providers::{self, tests::serve_sequence};
use crate::ai::settings::Kind;
use crate::connections::tests::TestDir;
use serde_json::json;

const ID: &str = "0b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";

fn run<T>(f: impl std::future::Future<Output = T>) -> T { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }

fn sample() -> History {
    let mut history = History::default();
    history.messages = vec![
        Message { role: Role::User, parts: vec![Part::Text("디스크 확인해 줘".into()), Part::Screen("<screen>PS&gt;</screen>".into())] },
        Message { role: Role::Assistant, parts: vec![Part::ToolCall { id: "call-1".into(), name: "run_command".into(),
            args: json!({"targetId": "local", "command": "df -h"}), extra: Some(json!({"thoughtSignature": "sig"})) }] },
        Message { role: Role::User, parts: vec![Part::ToolResult { id: "call-1".into(), name: "run_command".into(), content: "RESULT-1".into() }] },
        Message { role: Role::Assistant, parts: vec![Part::Text("여유 공간이 충분합니다".into())] },
    ];
    history.previous = Some("앞 요약".into());
    history.calls = 3;
    history
}

fn card(call: &str, status: &'static str) -> Event {
    Event::Command { call_id: call.into(), target: "local".into(), command: "df -h".into(), cwd: None, status, code: None, detail: None,
        output: None, title: "df -h".into(), explanation: None, steps: None, risk: permission::Risk::Danger, shell_known: true,
        batch_id: call.into(), index: 0, count: 1, verdict: "ask", suggestion: None }
}

fn saved_file(dir: &Path) -> Saved {
    let mut saved = Saved::new(ID);
    // 실제 순서처럼 카드는 턴 도중에, 기록은 턴이 끝날 때 들어간다.
    saved.note(&card("c1", "pending"));
    saved.note(&card("c2", "running"));
    saved.note(&card("c2", "exited"));
    saved.record(&sample(), Some("p".into()), "m".into());
    write(dir, &saved).unwrap();
    saved
}

#[test]
fn saved_history_is_restored_unchanged() {
    let dir = TestDir::new();
    let saved = saved_file(dir.path());
    assert_eq!(saved.title, "디스크 확인해 줘");
    let mut history = History::default();
    run(attach(&mut history, dir.path(), ID)).unwrap();
    let original = sample();
    assert_eq!(history.messages, original.messages);
    assert_eq!(history.previous, original.previous);
    assert_eq!(history.calls, 3);
    assert!(!path(dir.path(), ID).with_extension("json.tmp").exists());
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(path(dir.path(), ID)).unwrap().permissions()) & 0o777, 0o600);
}

#[test]
fn waiting_cards_reopen_as_cancelled_in_turn_order() {
    let dir = TestDir::new();
    saved_file(dir.path());
    let view = read(dir.path(), ID).unwrap().unwrap().view();
    let shape: Vec<_> = view.items.iter().map(|item| match item {
        Item::Message { role, content } => format!("{role:?}:{content}"),
        Item::Card { card } => format!("card:{}:{}", card["callId"].as_str().unwrap(), card["status"].as_str().unwrap()),
    }).collect();
    assert_eq!(shape, ["User:디스크 확인해 줘", "card:c1:cancelled", "card:c2:exited", "Assistant:여유 공간이 충분합니다"]);
}

#[test]
fn damaged_files_leave_the_list_and_move_to_bad() {
    let dir = TestDir::new();
    saved_file(dir.path());
    let other = "1b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";
    fs::write(path(dir.path(), other), "{broken").unwrap();
    fs::write(dir.path().join(DIR).join("../escape.json"), "{}").unwrap();
    let listed = list(dir.path()).unwrap();
    assert_eq!(listed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [ID]);
    assert!(!path(dir.path(), other).exists());
    assert_eq!(fs::read_to_string(path(dir.path(), other).with_extension("json.bad")).unwrap(), "{broken");
    assert!(!valid_id("../x") && !valid_id(&ID.to_uppercase()));
    delete(dir.path(), ID).unwrap();
    assert!(list(dir.path()).unwrap().is_empty());
}

#[test]
fn resumed_slot_uses_the_new_counter_and_has_previous_messages() {
    let dir = TestDir::new();
    saved_file(dir.path());
    let mut registry = Registry::default();
    let (_, history) = registry.begin(Id { document: 2, conversation: 9, request: 10 }, None, "next-model", false).unwrap();
    run(async {
        let mut history = history.lock().await;
        attach(&mut history, dir.path(), ID).await.unwrap();
        assert_eq!(history.messages, sample().messages);
        // 같은 슬롯은 다른 대화 파일을 붙이지 않는다.
        assert_eq!(attach(&mut history, dir.path(), "1b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10").await.unwrap_err(), STALE);
    });
    assert_eq!((registry.slot.document, registry.slot.conversation), (2, 9));
}

#[test]
fn saved_history_converts_to_every_provider_request() {
    let dir = TestDir::new();
    saved_file(dir.path());
    let restored = read(dir.path(), ID).unwrap().unwrap().messages;
    for kind in [Kind::OpenAi, Kind::Compatible, Kind::Google, Kind::Anthropic, Kind::Ollama] {
        let (endpoint, seen) = serve_sequence(kind, None, vec![("HTTP/1.1 200 OK".into(), "{}".into())]);
        let request = providers::Request { model: "m", system: "s", messages: &restored, tools: &[], window: 8192, max_output: None };
        let _ = run(providers::complete(&endpoint, &request));
        let body = seen.join().unwrap().pop().unwrap().body.to_string();
        for expected in ["디스크 확인해 줘", "run_command", "RESULT-1", "여유 공간이 충분합니다"] {
            assert!(body.contains(expected), "{kind:?}: {expected} 없음: {body}");
        }
        if matches!(kind, Kind::OpenAi | Kind::Compatible | Kind::Anthropic) { assert!(body.contains("call-1"), "{kind:?}: {body}"); }
        if kind == Kind::Google { assert!(body.contains("sig"), "{body}"); }
    }
}

#[test]
fn conversation_commands_are_registered_in_build_and_capabilities() {
    let build = include_str!("../../../build.rs");
    let capabilities = include_str!("../../../capabilities/conversations.json");
    for command in ["ai_conversations_list", "ai_conversation_open", "ai_conversation_delete"] {
        assert!(build.contains(&format!("\"{command}\"")), "{command}");
        assert!(capabilities.contains(&format!("\"allow-{}\"", command.replace('_', "-"))), "{command}");
    }
}
