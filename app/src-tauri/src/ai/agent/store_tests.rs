use super::*;
use crate::ai::agent::{Binding, Id, Model, Registry, Undo, permission};
use crate::ai::providers::{self, tests::serve_sequence};
use crate::ai::settings::Kind;
use crate::connections::tests::TestDir;
use serde_json::json;

const ID: &str = "0b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";
const OTHER: &str = "1b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";

fn run<T>(f: impl std::future::Future<Output = T>) -> T { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }

fn sample() -> History {
    let mut history = History::default();
    history.messages = vec![
        Message { role: Role::User, parts: vec![Part::Text("디스크 확인해 줘".into()), Part::Screen("<screen>PS&gt;</screen>".into())] },
        Message { role: Role::Assistant, parts: vec![Part::Text("중간 설명".into()), Part::ToolCall { id: "call-1".into(), name: "run_command".into(),
            args: json!({"targetId": "local", "command": "df -h"}), extra: Some(json!({"thoughtSignature": "sig"})) }] },
        Message { role: Role::User, parts: vec![Part::ToolResult { id: "call-1".into(), name: "run_command".into(), content: "RESULT-1".into() }] },
        Message { role: Role::Assistant, parts: vec![Part::Text("여유 공간이 충분합니다".into())] },
    ];
    history.previous = Some("앞 요약".into());
    history.calls = 3;
    history
}

fn card(call: &str, status: &'static str, remote: bool) -> Event {
    Event::Command { call_id: call.into(), target: "local".into(), command: "df -h".into(), cwd: None, last_line: None, status, code: None, detail: None,
        output: None, title: "df -h".into(), explanation: None, steps: None, risk: permission::Risk::Danger, shell_known: true,
        batch_id: call.into(), index: 0, count: 1, verdict: "ask", suggestion: None, remote }
}

/// 실제 순서처럼 질문은 턴 시작에, 카드는 턴 도중에, 기록은 턴이 끝날 때 들어간다.
fn saved_file(dir: &Path) -> Saved {
    let mut saved = Saved::new(ID);
    saved.begin("디스크 확인해 줘");
    for (call, status, remote) in [("c1", "pending", false), ("c2", "running", false), ("c2", "exited", false), ("c3", "queued", false),
        ("c4", "running", false), ("c5", "running", true)] {
        saved.note(&card(call, status, remote));
    }
    saved.record(&sample(), Some("p".into()), "m".into(), Some("여유 공간이 충분합니다"));
    write(dir, &saved).unwrap();
    saved
}

fn shape(view: &View) -> Vec<String> {
    view.items.iter().map(|item| match item {
        Item::Message { role, content } => format!("{role:?}:{content}"),
        Item::Card { card } => format!("card:{}:{}", card["callId"].as_str().unwrap(), card["status"].as_str().unwrap()),
    }).collect()
}

#[test]
fn saved_history_is_restored_unchanged() {
    let dir = TestDir::new();
    let saved = saved_file(dir.path());
    assert_eq!(saved.title, "디스크 확인해 줘");
    let mut history = History::default();
    run(attach(&mut history, dir.path(), ID, None)).unwrap();
    let original = sample();
    assert_eq!(history.messages, original.messages);
    assert_eq!(history.previous, original.previous);
    assert_eq!(history.calls, 3);
    assert!(!path(dir.path(), ID).with_extension("json.tmp").exists());
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(path(dir.path(), ID)).unwrap().permissions()) & 0o777, 0o600);
}

#[test]
fn waiting_cards_reopen_as_cancelled_and_remote_running_as_unconfirmed_in_turn_order() {
    let dir = TestDir::new();
    saved_file(dir.path());
    assert_eq!(shape(&read(dir.path(), ID).unwrap().unwrap().view()), ["User:디스크 확인해 줘", "card:c1:cancelled", "card:c2:exited",
        "card:c3:cancelled", "card:c4:cancelled", "card:c5:unconfirmed", "Assistant:여유 공간이 충분합니다"]);
}

#[test]
fn damaged_files_leave_the_list_and_move_to_bad() {
    let dir = TestDir::new();
    saved_file(dir.path());
    fs::write(path(dir.path(), OTHER), "{broken").unwrap();
    let listed = list(dir.path()).unwrap();
    assert_eq!(listed.iter().map(|s| (s.id.as_str(), s.model.as_str())).collect::<Vec<_>>(), [(ID, "m")]);
    assert!(!path(dir.path(), OTHER).exists());
    assert_eq!(fs::read_to_string(path(dir.path(), OTHER).with_extension("json.bad")).unwrap(), "{broken");
    assert!(!valid_id("../x") && !valid_id(&ID.to_uppercase()));
    // 한도를 넘는 파일은 그 파일만 건너뛰고 옮기지 않는다.
    let large = "2b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";
    fs::File::create(path(dir.path(), large)).unwrap().set_len(MAX_FILE + 1).unwrap();
    assert_eq!(list(dir.path()).unwrap().len(), 1);
    assert!(path(dir.path(), large).exists());
}

#[test]
fn delete_removes_side_files_and_later_writes_do_not_revive_it() {
    let dir = TestDir::new();
    // 지운 UUID는 이 실행의 쓰기를 막으므로 다른 시험과 겹치지 않는 UUID를 쓴다.
    let id = "3b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";
    let mut saved = Saved::new(id);
    saved.begin("질문");
    saved.record(&sample(), None, "m".into(), Some("답"));
    write(dir.path(), &saved).unwrap();
    let shared: Shared = Arc::new(Mutex::new(saved));
    fs::write(path(dir.path(), id).with_extension("json.bad"), "x").unwrap();
    fs::write(path(dir.path(), id).with_extension("json.tmp"), "x").unwrap();
    delete(dir.path(), id).unwrap();
    run(finish(&shared, dir.path(), &sample(), None, "m".into(), Some("늦은 답"))).unwrap();
    assert_eq!(fs::read_dir(dir.path().join(DIR)).unwrap().count(), 0);
}

#[test]
fn resumed_slot_uses_the_new_counter_and_has_previous_messages() {
    let dir = TestDir::new();
    saved_file(dir.path());
    let mut registry = Registry::default();
    let (_, history) = registry.begin(Id { document: 2, conversation: 9, request: 10 }, None, "next-model", false).unwrap();
    run(async {
        let mut history = history.lock().await;
        // `execute`와 같은 순서다. 복원 뒤 되돌리기 기준점을 잡으므로 실패한 첫 턴도 복원한 기록을 남긴다.
        let shared = attach(&mut history, dir.path(), ID, Some("다시 확인")).await.unwrap();
        let undo = Undo::new(&history);
        history.messages.push(Message { role: Role::User, parts: vec![Part::Text("다시 확인".into())] });
        undo.restore(&mut history);
        assert_eq!(history.messages, sample().messages);
        finish(&shared, dir.path(), &history, None, "next-model".into(), None).await.unwrap();
        assert_eq!(attach(&mut history, dir.path(), OTHER, None).await.unwrap_err(), STALE);
    });
    assert_eq!((registry.slot.document, registry.slot.conversation), (2, 9));
    let reopened = read(dir.path(), ID).unwrap().unwrap();
    assert_eq!(reopened.messages, sample().messages);
    assert!(!shape(&reopened.view()).contains(&"User:다시 확인".to_owned()));
}

#[test]
fn compaction_of_a_reopened_conversation_is_saved_and_the_screen_keeps_the_turns() {
    let dir = TestDir::new();
    saved_file(dir.path());
    let reply = json!({"choices":[{"finish_reason":"stop","message":{"content":"요약"}}],"usage":{"prompt_tokens":16,"completion_tokens":2}});
    let (endpoint, seen) = serve_sequence(Kind::Compatible, None, vec![("HTTP/1.1 200 OK".into(), reply.to_string())]);
    let model = Model { endpoint, binding: Binding { kind: Kind::Compatible, base: String::new(), key_digest: None, window: 8192 }, name: "m".into() };
    let mut history = History::default();
    run(async {
        let shared = attach(&mut history, dir.path(), ID, None).await.unwrap();
        let mut undo = Undo::new(&history);
        history.compact(&model, &[], &|_| Ok(()), &mut undo).await.unwrap();
        finish(&shared, dir.path(), &history, None, "m".into(), None).await.unwrap();
    });
    seen.join().unwrap();
    let reopened = read(dir.path(), ID).unwrap().unwrap();
    assert!(text(&reopened.messages[0].parts).starts_with(super::super::compaction::PREFIX));
    assert_eq!(shape(&reopened.view()), shape(&read_saved_before()));
}

/// 압축 전과 같은 화면 기록이다.
fn read_saved_before() -> View {
    let dir = TestDir::new();
    saved_file(dir.path());
    read(dir.path(), ID).unwrap().unwrap().view()
}

#[test]
fn old_format_files_get_a_screen_without_the_summary() {
    let dir = TestDir::new();
    fs::create_dir_all(dir.path().join(DIR)).unwrap();
    let summary = format!("{}요약</summary>", super::super::compaction::PREFIX);
    let old = json!({"version": 1, "id": ID, "title": "t", "providerId": null, "model": "m", "created": 0, "updated": 0, "previous": null, "calls": 1,
        "messages": [{"role": "user", "parts": [{"text": summary}]}, {"role": "user", "parts": [{"text": "질문"}]}, {"role": "assistant", "parts": [{"text": "답"}]}],
        "cards": [{"turn": 1, "event": serde_json::to_value(card("c1", "exited", false)).unwrap()}]});
    fs::write(path(dir.path(), ID), old.to_string()).unwrap();
    assert_eq!(shape(&read(dir.path(), ID).unwrap().unwrap().view()), ["User:질문", "card:c1:exited", "Assistant:답"]);
}

#[test]
fn a_failed_write_is_reported() {
    let dir = TestDir::new();
    fs::write(dir.path().join(DIR), "file in the way").unwrap();
    let shared: Shared = Arc::new(Mutex::new(Saved::new(ID)));
    let error = run(finish(&shared, dir.path(), &sample(), None, "m".into(), Some("답"))).unwrap_err();
    assert!(!error.is_empty());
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

#[test]
fn w11b_main_terminal_cards_reopen_like_other_cards_with_tab_and_last_line() {
    let dir = TestDir::new();
    let mut saved = Saved::new(ID);
    saved.begin("메인 터미널에서 확인해 줘");
    let Event::Command { status, .. } = card("t1", "running", true) else { unreachable!() };
    let mut main = card("t1", status, true);
    if let Event::Command { target, last_line, command, .. } = &mut main {
        *target = "터미널 1".into();
        *last_line = Some(Some("user@host:~$".into()));
        *command = "df -h; command printf '\\033]7711;n1;%s\\007' \"$?\"".into();
    }
    saved.note(&main);
    // 로컬 탭의 메인 카드도 `remote: true`로 오고, 화면을 읽지 못한 카드는 `lastLine`이 `null`이다.
    let mut local = card("t2", "running", true);
    if let Event::Command { target, last_line, .. } = &mut local { *target = "로컬 1".into(); *last_line = Some(None); }
    saved.note(&local);
    saved.record(&sample(), Some("p".into()), "m".into(), Some("끝"));
    write(dir.path(), &saved).unwrap();
    let view = read(dir.path(), ID).unwrap().unwrap().view();
    assert_eq!(shape(&view), ["User:메인 터미널에서 확인해 줘", "card:t1:unconfirmed", "card:t2:unconfirmed", "Assistant:끝"]);
    let Item::Card { card: local } = &view.items[2] else { panic!() };
    assert!(local["lastLine"].is_null() && local.as_object().unwrap().contains_key("lastLine"));
    let Item::Card { card } = &view.items[1] else { panic!() };
    assert_eq!((card["target"].as_str(), card["lastLine"].as_str()), (Some("터미널 1"), Some("user@host:~$")));
    assert!(card["command"].as_str().unwrap().contains("7711;n1;"));
}

#[test]
fn running_main_cards_reopen_as_unconfirmed_even_when_marked_local() {
    let dir = TestDir::new();
    let mut saved = Saved::new(ID);
    saved.begin("확인");
    let mut main = card("m1", "running", false);
    if let Event::Command { last_line, .. } = &mut main { *last_line = Some(Some("PS C:\\>".into())); }
    saved.note(&main);
    saved.note(&card("l1", "running", false));
    saved.record(&sample(), Some("p".into()), "m".into(), Some("끝"));
    write(dir.path(), &saved).unwrap();
    assert_eq!(shape(&read(dir.path(), ID).unwrap().unwrap().view()), ["User:확인", "card:m1:unconfirmed", "card:l1:cancelled", "Assistant:끝"]);
}
