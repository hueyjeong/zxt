use super::*;
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    sync::Mutex,
    thread,
};

fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
}

fn bind_loopback() -> TcpListener {
    static BIND: Mutex<()> = Mutex::new(());
    let _bind = BIND.lock().unwrap();
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    let mut result = TcpListener::bind(addr);
    for _ in 0..3 {
        // 테스트 호스트의 간헐적인 Winsock WSAEFAULT만 다시 시도한다.
        if !result.as_ref().is_err_and(|error| error.raw_os_error() == Some(10014)) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
        result = TcpListener::bind(addr);
    }
    result.unwrap()
}

pub(crate) struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    pub(crate) body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// 요청 하나를 받아 기록하고 `head`(상태 줄과 추가 헤더)와 `body`로 답하는 루프백 모의 서버다.
fn serve(kind: Kind, key: Option<&str>, head: &str, body: String) -> (Endpoint, thread::JoinHandle<Seen>) {
    let (endpoint, handle) = serve_sequence(kind, key, vec![(head.to_owned(), body)]);
    (endpoint, thread::spawn(move || handle.join().unwrap().pop().unwrap()))
}

pub(crate) fn serve_sequence(kind: Kind, key: Option<&str>, responses: Vec<(String, String)>) -> (Endpoint, thread::JoinHandle<Vec<Seen>>) {
    let listener = bind_loopback();
    let mut endpoint = Endpoint::fixed_for_test(&format!("http://{}/", listener.local_addr().unwrap()));
    endpoint.kind = kind;
    endpoint.key = key.map(|key| Zeroizing::new(key.to_owned()));
    let handle = thread::spawn(move || {
        responses.into_iter().map(|(head, body)| {
        let (socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut headers = Vec::new();
        loop {
            let mut header = String::new();
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
            if header == "\r\n" { break; }
            let (name, value) = header.split_once(':').unwrap();
            headers.push((name.to_owned(), value.trim().to_owned()));
        }
        let length = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, value)| value.parse().unwrap());
        let mut raw = vec![0; length];
        reader.read_exact(&mut raw).unwrap();
        write!(reader.get_mut(), "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        Seen { line: line.trim_end().to_owned(), headers, body: serde_json::from_slice(&raw).unwrap_or(Value::Null) }
        }).collect()
    });
    (endpoint, handle)
}

const OK: &str = "HTTP/1.1 200 OK";

fn tool() -> Tool {
    Tool { name: "read_screen".into(), description: "화면 읽기".into(), parameters: json!({"type": "object", "properties": {}}) }
}

fn call(id: &str, name: &str, args: Value, extra: Option<Value>) -> Part {
    Part::ToolCall { id: id.into(), name: name.into(), args, extra }
}

fn result(id: &str, name: &str, content: &str) -> Part {
    Part::ToolResult { id: id.into(), name: name.into(), content: content.into() }
}

/// 사용자 질문, 병렬 도구 호출 두 개, 그 결과, 다음 질문으로 이어지는 대화다.
fn conversation(extra: Option<Value>) -> Vec<Message> {
    vec![
        Message { role: Role::User, parts: vec![Part::Text("질문".into()), Part::Screen("<screen>로그</screen>".into())] },
        Message { role: Role::Assistant, parts: vec![
            Part::Text("확인합니다".into()),
            call("c1", "read_screen", json!({}), extra.clone()),
            call("c2", "list", json!({"all": true}), None),
        ] },
        Message { role: Role::User, parts: vec![result("c1", "read_screen", "화면"), result("c2", "list", "목록")] },
    ]
}

fn request<'a>(messages: &'a [Message], tools: &'a [Tool], max_output: Option<u32>) -> Request<'a> {
    Request { model: "m-1", system: "시스템", messages, tools, window: 128_000, max_output }
}

#[test]
fn summary_retries_only_the_rejected_reasoning_option() {
    for (kind, error, ok, field) in [
        (Kind::Google, json!({"message":"Unknown name thinkingConfig"}), json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"done"}]}}]}), "/generationConfig/thinkingConfig"),
        (Kind::OpenAi, json!({"code":"unsupported_parameter","param":"reasoning_effort"}), json!({"choices":[{"finish_reason":"stop","message":{"content":"done"}}]}), "/reasoning_effort"),
    ] {
        let responses = vec![("HTTP/1.1 400 Bad Request".into(), json!({"error":error}).to_string()), (OK.into(), ok.to_string())];
        let (endpoint, handle) = serve_sequence(kind, None, responses);
        run(summarize(&endpoint, &request(&[], &[], Some(1024)))).unwrap();
        let seen = handle.join().unwrap();
        assert!(seen[0].body.pointer(field).is_some());
        assert!(seen[1].body.pointer(field).is_none());
        let (endpoint, handle) = serve(kind, None, "HTTP/1.1 400 Bad Request", json!({"error":{"message":"invalid model"}}).to_string());
        assert_eq!(run(summarize(&endpoint, &request(&[], &[], Some(1024)))).unwrap_err(), "HTTP 400: invalid model");
        handle.join().unwrap();
    }
}

#[test]
fn chat_completions_body_round_trips_text_tools_and_results() {
    let messages = conversation(None);
    let tools = [tool()];
    let body = chat_completions::body(Kind::OpenAi, &request(&messages, &tools, Some(1024)));
    assert_eq!(body, json!({
        "model": "m-1", "stream": false, "max_completion_tokens": 1024,
        "messages": [
            {"role": "system", "content": "시스템"},
            {"role": "user", "content": "질문\n\n<screen>로그</screen>"},
            {"role": "assistant", "content": "확인합니다", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "read_screen", "arguments": "{}"}},
                {"id": "c2", "type": "function", "function": {"name": "list", "arguments": "{\"all\":true}"}},
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": "화면"},
            {"role": "tool", "tool_call_id": "c2", "content": "목록"},
        ],
        "tools": [{"type": "function", "function": {"name": "read_screen", "description": "화면 읽기",
            "parameters": {"type": "object", "properties": {}}}}],
    }));
    let compatible = chat_completions::body(Kind::Compatible, &request(&messages, &[], Some(512)));
    assert_eq!(compatible["max_tokens"], json!(512));
    assert!(compatible.get("max_completion_tokens").is_none() && compatible.get("tools").is_none());
    assert!(chat_completions::body(Kind::OpenAi, &request(&messages, &[], None)).get("max_completion_tokens").is_none());
}

#[test]
fn chat_completions_replies_map_tool_calls_usage_and_stop_reasons() {
    let reply = chat_completions::reply(&json!({
        "choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": null, "tool_calls": [
            {"id": "a", "type": "function", "function": {"name": "one", "arguments": "{\"x\":1}"}},
            {"id": "b", "type": "function", "function": {"name": "two", "arguments": "not json"}},
        ]}}],
        "usage": {"prompt_tokens": 1000, "completion_tokens": 50, "prompt_tokens_details": {"cached_tokens": 600}},
    })).unwrap();
    assert_eq!(reply, Reply {
        parts: vec![call("a", "one", json!({"x": 1}), None), call("b", "two", json!("not json"), None)],
        usage: Usage { input: 400, output: 50, cache_read: 600, cache_write: 0 },
        stop: StopReason::ToolUse,
    });
    // 되돌려 보낼 때 해석하지 못한 인자는 원문 그대로 보낸다.
    let back = [Message { role: Role::Assistant, parts: reply.parts }];
    assert_eq!(chat_completions::body(Kind::Compatible, &request(&back, &[], None))["messages"][1]["tool_calls"][1]["function"]["arguments"],
        json!("not json"));
    for (finish, stop) in [("stop", StopReason::End), ("length", StopReason::Length), ("content_filter", StopReason::Error)] {
        let reply = chat_completions::reply(&json!({"choices": [{"finish_reason": finish, "message": {"content": "답"}}]})).unwrap();
        assert_eq!((reply.parts, reply.stop, reply.usage), (vec![Part::Text("답".into())], stop, Usage::default()));
    }
    // 도구 호출에 stop을 보내는 호환 서버도 도구 사용으로 본다.
    let reply = chat_completions::reply(&json!({"choices": [{"finish_reason": "stop", "message": {"tool_calls": [
        {"id": "a", "function": {"name": "one", "arguments": "{}"}}]}}]})).unwrap();
    assert_eq!(reply.stop, StopReason::ToolUse);
    assert!(chat_completions::reply(&json!({"choices": []})).is_none());
}

#[test]
fn anthropic_body_and_reply_keep_all_usage_fields() {
    let messages = conversation(None);
    let tools = [tool()];
    let body = anthropic::body(&request(&messages, &tools, None));
    assert_eq!(body, json!({
        "model": "m-1", "max_tokens": 8192, "system": "시스템",
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "질문"}, {"type": "text", "text": "<screen>로그</screen>"}]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "확인합니다"},
                {"type": "tool_use", "id": "c1", "name": "read_screen", "input": {}},
                {"type": "tool_use", "id": "c2", "name": "list", "input": {"all": true}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c1", "content": "화면"},
                {"type": "tool_result", "tool_use_id": "c2", "content": "목록"},
            ]},
        ],
        "tools": [{"name": "read_screen", "description": "화면 읽기", "input_schema": {"type": "object", "properties": {}}}],
    }));
    // 출력 상한이 없으면 min(8192, window/4)다.
    let small = Request { window: 8192, ..request(&messages, &[], None) };
    assert_eq!(anthropic::body(&small)["max_tokens"], json!(2048));
    assert_eq!(anthropic::body(&request(&messages, &[], Some(300)))["max_tokens"], json!(300));
    // 결과 블록은 user 메시지의 앞으로 옮긴다.
    let mixed = [Message { role: Role::User, parts: vec![Part::Text("이어서".into()), result("c1", "x", "r")] }];
    assert_eq!(anthropic::body(&request(&mixed, &[], None))["messages"][0]["content"][0]["type"], json!("tool_result"));

    let reply = anthropic::reply(&json!({
        "content": [{"type": "thinking", "thinking": "..."}, {"type": "text", "text": "답"},
            {"type": "tool_use", "id": "t1", "name": "one", "input": {"a": 1}},
            {"type": "tool_use", "id": "t2", "name": "two", "input": {}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 10, "output_tokens": 20, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 40},
    })).unwrap();
    assert_eq!(reply, Reply {
        parts: vec![Part::Text("답".into()), call("t1", "one", json!({"a": 1}), None), call("t2", "two", json!({}), None)],
        usage: Usage { input: 10, output: 20, cache_read: 30, cache_write: 40 },
        stop: StopReason::ToolUse,
    });
    for (reason, stop) in [("end_turn", StopReason::End), ("stop_sequence", StopReason::End), ("max_tokens", StopReason::Length),
        ("model_context_window_exceeded", StopReason::Length), ("refusal", StopReason::Error)] {
        assert_eq!(anthropic::reply(&json!({"content": [], "stop_reason": reason})).unwrap().stop, stop);
    }
}

#[test]
fn gemini_round_trips_thought_signatures_and_counts_thinking_as_output() {
    let signature = json!({"thoughtSignature": "c2lnbmF0dXJl"});
    let messages = conversation(Some(signature.clone()));
    let tools = [tool()];
    let body = gemini::body(&request(&messages, &tools, Some(2048)));
    assert_eq!(body, json!({
        "systemInstruction": {"parts": [{"text": "시스템"}]},
        "contents": [
            {"role": "user", "parts": [{"text": "질문"}, {"text": "<screen>로그</screen>"}]},
            {"role": "model", "parts": [
                {"text": "확인합니다"},
                {"functionCall": {"id": "c1", "name": "read_screen", "args": {}}, "thoughtSignature": "c2lnbmF0dXJl"},
                {"functionCall": {"id": "c2", "name": "list", "args": {"all": true}}},
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"id": "c1", "name": "read_screen", "response": {"content": "화면"}}},
                {"functionResponse": {"id": "c2", "name": "list", "response": {"content": "목록"}}},
            ]},
        ],
        "tools": [{"functionDeclarations": [{"name": "read_screen", "description": "화면 읽기",
            "parameters": {"type": "object", "properties": {}}}]}],
        "generationConfig": {"maxOutputTokens": 2048},
    }));

    let reply = gemini::reply(&json!({
        "candidates": [{"finishReason": "STOP", "content": {"role": "model", "parts": [
            {"text": "생각", "thought": true},
            {"functionCall": {"name": "one", "args": {"a": 1}}, "thoughtSignature": "c2ln"},
            {"functionCall": {"name": "two", "args": {}}},
        ]}}],
        "usageMetadata": {"promptTokenCount": 1000, "cachedContentTokenCount": 300, "candidatesTokenCount": 40, "thoughtsTokenCount": 60},
    })).unwrap();
    assert_eq!(reply, Reply {
        parts: vec![
            call("zxt-call-1", "one", json!({"a": 1}), Some(json!({"thoughtSignature": "c2ln"}))),
            call("zxt-call-2", "two", json!({}), None),
        ],
        usage: Usage { input: 700, output: 100, cache_read: 300, cache_write: 0 },
        stop: StopReason::ToolUse,
    });
    // ID가 없던 호출은 ID 없이, 서명은 그대로 돌려준다.
    let back = [Message { role: Role::Assistant, parts: reply.parts }, Message { role: Role::User, parts: vec![result("zxt-call-1", "one", "r")] }];
    let body = gemini::body(&request(&back, &[], None));
    assert_eq!(body["contents"][0]["parts"][0], json!({"functionCall": {"name": "one", "args": {"a": 1}}, "thoughtSignature": "c2ln"}));
    assert_eq!(body["contents"][1]["parts"][0], json!({"functionResponse": {"name": "one", "response": {"content": "r"}}}));
    assert!(body.get("generationConfig").is_none());
    for (reason, stop) in [("MAX_TOKENS", StopReason::Length), ("SAFETY", StopReason::Error)] {
        assert_eq!(gemini::reply(&json!({"candidates": [{"finishReason": reason, "content": {"parts": [{"text": "a"}]}}]})).unwrap().stop, stop);
    }
    assert_eq!(gemini::reply(&json!({"promptFeedback": {"blockReason": "SAFETY"}})).unwrap().stop, StopReason::Error);
}

#[test]
fn model_lists_use_provider_context_lengths_or_defaults() {
    assert_eq!(chat_completions::parse_models(Kind::Compatible, &json!({"data": [
        {"id": "router", "context_length": 200_000}, {"id": "vllm", "max_model_len": 32_768}, {"id": "plain"},
        {"id": "zero", "context_length": 0},
    ]})).unwrap(), [
        Model { id: "router".into(), context_window: 200_000, manual: false }, Model { id: "vllm".into(), context_window: 32_768, manual: false },
        Model { id: "plain".into(), context_window: 128_000, manual: false }, Model { id: "zero".into(), context_window: 128_000, manual: false },
    ]);
    assert_eq!(chat_completions::parse_models(Kind::OpenAi, &json!({"data": [{"id": "gpt", "context_length": 5}]})).unwrap(),
        [Model { id: "gpt".into(), context_window: 128_000, manual: false }]);
    assert_eq!(anthropic::parse_models(&json!({"data": [{"id": "a", "max_input_tokens": 1_000_000}, {"id": "b", "max_input_tokens": null}]})).unwrap(),
        [Model { id: "a".into(), context_window: 1_000_000, manual: false }, Model { id: "b".into(), context_window: 200_000, manual: false }]);
    assert_eq!(gemini::parse_models(&json!({"models": [
        {"name": "models/gemini-x", "inputTokenLimit": 1_048_576, "supportedGenerationMethods": ["generateContent", "countTokens"]},
        {"name": "models/embedding", "inputTokenLimit": 2048, "supportedGenerationMethods": ["embedContent"]},
    ]})).unwrap(), [Model { id: "gemini-x".into(), context_window: 1_048_576, manual: false }]);
}

#[test]
fn chat_completions_send_the_key_only_as_a_bearer_header() {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {"content": "응답"}}], "usage": {"prompt_tokens": 3, "completion_tokens": 2}});
    let (endpoint, server) = serve(Kind::OpenAi, Some("sk-secret"), OK, body.to_string());
    let messages = [Message { role: Role::User, parts: vec![Part::Text("안녕".into())] }];
    let reply = run(complete(&endpoint, &request(&messages, &[], None))).unwrap();
    assert_eq!(reply.parts, [Part::Text("응답".into())]);
    assert_eq!(reply.usage, Usage { input: 3, output: 2, cache_read: 0, cache_write: 0 });
    let seen = server.join().unwrap();
    assert_eq!(seen.line, "POST /chat/completions HTTP/1.1");
    assert_eq!(seen.header("authorization"), Some("Bearer sk-secret"));
    assert!(!seen.body.to_string().contains("sk-secret"));
    assert_eq!(seen.body["messages"][1], json!({"role": "user", "content": "안녕"}));
}

#[test]
fn anthropic_sends_the_key_and_version_headers() {
    let body = json!({"content": [{"type": "text", "text": "답"}], "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}});
    let (endpoint, server) = serve(Kind::Anthropic, Some("ak-secret"), OK, body.to_string());
    let messages = [Message { role: Role::User, parts: vec![Part::Text("안녕".into())] }];
    assert_eq!(run(complete(&endpoint, &request(&messages, &[], None))).unwrap().stop, StopReason::End);
    let seen = server.join().unwrap();
    assert_eq!(seen.line, "POST /v1/messages HTTP/1.1");
    assert_eq!((seen.header("x-api-key"), seen.header("anthropic-version")), (Some("ak-secret"), Some("2023-06-01")));
    assert_eq!(seen.header("authorization"), None);

    let (endpoint, server) = serve(Kind::Anthropic, Some("ak-secret"), OK, json!({"data": [{"id": "claude-x"}]}).to_string());
    assert_eq!(run(models(&endpoint)).unwrap(), [Model { id: "claude-x".into(), context_window: 200_000, manual: false }]);
    assert_eq!(server.join().unwrap().line, "GET /v1/models?limit=1000 HTTP/1.1");
}

#[test]
fn gemini_sends_the_key_header_and_the_model_in_the_path() {
    let body = json!({"candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "답"}]}}]});
    let (endpoint, server) = serve(Kind::Google, Some("gk-secret"), OK, body.to_string());
    let messages = [Message { role: Role::User, parts: vec![Part::Text("안녕".into())] }];
    let mut gemini = request(&messages, &[], None);
    gemini.model = "gemini-2.5-flash";
    assert_eq!(run(complete(&endpoint, &gemini)).unwrap().parts, [Part::Text("답".into())]);
    let seen = server.join().unwrap();
    assert_eq!(seen.line, "POST /models/gemini-2.5-flash:generateContent HTTP/1.1");
    assert_eq!(seen.header("x-goog-api-key"), Some("gk-secret"));
    assert!(!seen.line.contains("gk-secret") && seen.header("authorization").is_none());
    // 경로에 들어갈 수 없는 모델 이름은 보내지 않는다.
    gemini.model = "../files?x=1";
    let endpoint = Endpoint { kind: Kind::Google, ..Endpoint::fixed_for_test("http://127.0.0.1:9") };
    assert_eq!(run(complete(&endpoint, &gemini)).unwrap_err(), "모델 이름이 올바르지 않습니다");
}

#[test]
fn errors_show_status_and_message_without_the_key() {
    let message = format!("Incorrect API key provided: sk-secret. {}", "x".repeat(400));
    let body = json!({"error": {"message": message, "type": "invalid_request_error"}});
    let (endpoint, server) = serve(Kind::OpenAi, Some("sk-secret"), "HTTP/1.1 401 Unauthorized", body.to_string());
    let error = run(models(&endpoint)).unwrap_err();
    server.join().unwrap();
    assert!(error.starts_with("HTTP 401: Incorrect API key provided: ***. xxx"), "{error}");
    assert!(!error.contains("sk-secret"));
    assert_eq!(error.chars().count(), "HTTP 401: ".len() + MAX_ERROR_CHARS);

    let (endpoint, server) = serve(Kind::Compatible, None, "HTTP/1.1 500 Internal Server Error", "plain".into());
    assert_eq!(run(models(&endpoint)).unwrap_err(), "HTTP 500");
    server.join().unwrap();
    assert_eq!(error_text(StatusCode::BAD_REQUEST, Some("bad k\nk"), Some("k")), "HTTP 400: bad ******");
    assert_eq!(error_text(StatusCode::BAD_REQUEST, Some("bad sk-\nsecret"), Some("sk-secret")), "HTTP 400: bad ***");
}

#[test]
fn reflected_key_in_a_model_id_never_reaches_settings() {
    let (endpoint, server) = serve(Kind::Compatible, Some("sk-secret"), OK, json!({"data": [{"id": "model-sk-secret"}]}).to_string());
    assert_eq!(run(models(&endpoint)).unwrap_err(), INVALID);
    server.join().unwrap();
}

#[test]
fn redirects_are_not_followed_and_large_responses_are_rejected() {
    let (endpoint, server) = serve(Kind::Compatible, Some("sk-secret"), "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/steal", String::new());
    assert_eq!(run(models(&endpoint)).unwrap_err(), "HTTP 302");
    server.join().unwrap();

    let huge = format!("{{\"data\":[],\"pad\":\"{}\"}}", "a".repeat(MAX_RESPONSE_BYTES));
    let (endpoint, server) = serve(Kind::Compatible, None, OK, huge);
    assert_eq!(run(models(&endpoint)).unwrap_err(), "응답 크기 한도를 초과했습니다");
    let _ = server.join();
}

#[test]
fn endpoints_recheck_the_url_rules_with_the_key() {
    let provider = |base_url: &str| Provider {
        id: "0123456789abcdef0123456789abcdef".into(), kind: Kind::Compatible, name: "a".into(), base_url: base_url.into(), models: vec![],
    };
    let key = || Some(Zeroizing::new("sk".to_owned()));
    assert!(Endpoint::new(&provider("http://192.168.0.2:8000/v1"), None).is_ok());
    assert_eq!(Endpoint::new(&provider("http://192.168.0.2:8000/v1"), key()).err(), Some(crate::ai::settings::HTTP_KEY.into()));
    assert!(Endpoint::new(&provider("http://127.0.0.1:8000/v1"), key()).is_ok());
    assert!(Endpoint::new(&provider("https://api.example.com/v1"), key()).is_ok());
    assert!(Endpoint::new(&provider("http://169.254.169.254"), None).is_err());
}
