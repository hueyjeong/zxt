//! 외부 모델 프로바이더 어댑터다. 대화는 정규화 타입으로 주고받고 어댑터가 각 API 형식으로 바꾼다.
//! 키는 요청 헤더로만 보내고 오류 문구에서는 `***`로 바꾼다. 리디렉션은 따르지 않는다.
// 다음 PR의 에이전트 루프가 대화 호출을 쓴다. 이번 PR에서는 모델 목록 조회만 앱에서 쓴다.
#![cfg_attr(not(test), allow(dead_code))]

mod anthropic;
mod chat_completions;
mod gemini;

use std::time::Duration;

use reqwest::{Client, RequestBuilder, StatusCode, header::HeaderValue, redirect, retry};
use serde_json::Value;
use zeroize::Zeroizing;

use super::settings::{Kind, Model, Provider, Scope, check_url};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_CHARS: usize = 300;
const INVALID: &str = "응답 형식이 올바르지 않습니다";

// 대화 저장(`agent/store.rs`)이 프로바이더와 무관한 이 형식 그대로 파일에 쓴다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Message {
    pub(crate) role: Role,
    pub(crate) parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Part {
    Text(String),
    /// `<screen>` 요소로 만든 화면 텍스트다. 어댑터는 텍스트로 보낸다.
    Screen(String),
    /// `extra`는 프로바이더가 다시 받아야 하는 값이다(Gemini `thoughtSignature`).
    ToolCall { id: String, name: String, args: Value, extra: Option<Value> },
    ToolResult { id: String, name: String, content: String },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub(crate) input: u64,
    pub(crate) output: u64,
    pub(crate) cache_read: u64,
    pub(crate) cache_write: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    End,
    ToolUse,
    Length,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct Tool {
    pub(crate) name: String,
    pub(crate) description: String,
    /// JSON Schema 객체다.
    pub(crate) parameters: Value,
}

pub(crate) struct Request<'a> {
    pub(crate) model: &'a str,
    pub(crate) system: &'a str,
    pub(crate) messages: &'a [Message],
    pub(crate) tools: &'a [Tool],
    /// 모델의 컨텍스트 윈도우다. Ollama는 `num_ctx`로, Anthropic은 기본 출력 상한 계산에 쓴다.
    pub(crate) window: u32,
    pub(crate) max_output: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reply {
    pub(crate) parts: Vec<Part>,
    pub(crate) usage: Usage,
    pub(crate) stop: StopReason,
}

impl Reply {
    /// 도구 호출이 있으면 정상 종료를 도구 사용으로 본다. 일부 서버는 도구 호출에도 `stop`을 보낸다.
    pub(super) fn new(parts: Vec<Part>, usage: Usage, stop: StopReason) -> Self {
        let calls = parts.iter().any(|part| matches!(part, Part::ToolCall { .. }));
        let stop = if calls && stop == StopReason::End { StopReason::ToolUse } else { stop };
        Self { parts, usage, stop }
    }
}

/// 메시지의 텍스트와 화면 조각을 이어 붙인다.
pub(super) fn joined_text(parts: &[Part]) -> String {
    parts.iter().filter_map(|part| match part {
        Part::Text(text) | Part::Screen(text) => Some(text.as_str()),
        _ => None,
    }).collect::<Vec<_>>().join("\n\n")
}

pub(super) fn count(value: &Value, pointer: &str) -> u64 {
    value.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

/// 목록 응답의 길이를 설정 범위 안의 윈도우로 바꾼다.
fn window(value: Option<&Value>) -> Option<u32> {
    value.and_then(Value::as_u64).and_then(|value| u32::try_from(value).ok()).filter(|value| super::settings::valid_window(*value))
}

/// 프로바이더 주소와 키, HTTP 클라이언트다. 주소는 저장할 때와 같은 규칙으로 다시 검사한다.
pub(crate) struct Endpoint {
    pub(super) kind: Kind,
    base: String,
    key: Option<Zeroizing<String>>,
    client: Client,
}

fn client(scope: Scope) -> Result<Client, String> {
    let builder = Client::builder()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT);
    // 루프백과 사설 IP는 환경 변수 프록시를 거치지 않는다.
    let builder = if scope == Scope::Https { builder } else { builder.no_proxy() };
    builder.build().map_err(|_| "HTTP 클라이언트를 만들 수 없습니다".to_string())
}

impl Endpoint {
    pub(crate) fn new(provider: &Provider, key: Option<Zeroizing<String>>) -> Result<Self, String> {
        let (base, scope) = check_url(&provider.base_url, key.is_some())?;
        Ok(Self { kind: provider.kind, base, key, client: client(scope)? })
    }

    /// 시험에서 루프백 모의 서버로 보낸다. 배포 코드에서는 호출할 수 없다.
    #[cfg(test)]
    pub(crate) fn fixed_for_test(base: &str) -> Self {
        Self { kind: Kind::Compatible, base: base.trim_end_matches('/').into(), key: None, client: client(Scope::Loopback).unwrap() }
    }

    fn authorize(&self, builder: RequestBuilder) -> Result<RequestBuilder, String> {
        let builder = if self.kind == Kind::Anthropic { builder.header("anthropic-version", "2023-06-01") } else { builder };
        let Some(key) = &self.key else { return Ok(builder) };
        let (name, value) = match self.kind {
            Kind::Anthropic => ("x-api-key", Zeroizing::new(key.as_str().to_owned())),
            Kind::Google => ("x-goog-api-key", Zeroizing::new(key.as_str().to_owned())),
            Kind::OpenAi | Kind::Compatible | Kind::Ollama => ("authorization", Zeroizing::new(format!("Bearer {}", key.as_str()))),
        };
        let mut value = HeaderValue::from_str(&value).map_err(|_| "API 키 형식이 올바르지 않습니다".to_string())?;
        value.set_sensitive(true);
        Ok(builder.header(name, value))
    }

    async fn get(&self, path: &str) -> Result<Value, String> {
        self.send(self.client.get(format!("{}{path}", self.base))).await
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.send(self.client.post(format!("{}{path}", self.base)).json(body)).await
    }
    async fn summary_post(&self, path: &str, mut body: Value, option: &str) -> Result<Value, String> {
        let fields = if self.kind == Kind::Google { &mut body["generationConfig"] } else { &mut body };
        fields[option] = if self.kind == Kind::Google { serde_json::json!({"thinkingBudget": 512}) } else { "low".into() };
        match self.post(path, &body).await {
            Err(error) if error == OPTION_REJECTED => {
                let fields = if self.kind == Kind::Google { &mut body["generationConfig"] } else { &mut body };
                fields.as_object_mut().unwrap().remove(option);
                self.post(path, &body).await
            }
            result => result,
        }
    }

    async fn send(&self, builder: RequestBuilder) -> Result<Value, String> {
        let mut response = self.authorize(builder)?.send().await.map_err(transport)?;
        let status = response.status();
        if response.content_length().is_some_and(|length| length > MAX_RESPONSE_BYTES as u64) {
            return Err("응답 크기 한도를 초과했습니다".into());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err("응답 크기 한도를 초과했습니다".into());
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let value = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
            let message = value.pointer("/error/message").and_then(Value::as_str);
            if status == StatusCode::BAD_REQUEST && rejected_option(self.kind, &value, message.unwrap_or_default()) {
                return Err(OPTION_REJECTED.into());
            }
            return Err(error_text(status, message, self.key.as_deref().map(String::as_str)));
        }
        serde_json::from_slice(&body).map_err(|_| INVALID.into())
    }
}

const OPTION_REJECTED: &str = "HTTP 400: 요약 추론 옵션을 지원하지 않습니다";

fn rejected_option(kind: Kind, value: &Value, message: &str) -> bool {
    match kind {
        Kind::OpenAi => value.pointer("/error/code").and_then(Value::as_str) == Some("unsupported_parameter")
            && (value.pointer("/error/param").and_then(Value::as_str) == Some("reasoning_effort") || message.contains("reasoning_effort")),
        Kind::Google => ["thinkingconfig", "thinking_config", "thinkingbudget", "thinking_budget"]
            .iter().any(|field| message.to_ascii_lowercase().contains(*field)),
        _ => false,
    }
}

/// 상태 코드와 `error.message`(최대 300자)다. 메시지 안의 키는 자르기 전에 `***`로 바꾼다.
fn error_text(status: StatusCode, message: Option<&str>, key: Option<&str>) -> String {
    let mut text = format!("HTTP {}", status.as_u16());
    if let Some(message) = message {
        let message: String = message.chars().filter(|c| !c.is_control()).collect();
        let message = match key {
            Some(key) if !key.is_empty() => message.replace(key, "***"),
            _ => message,
        };
        let message: String = message.chars().take(MAX_ERROR_CHARS).collect();
        if !message.trim().is_empty() {
            text.push_str(": ");
            text.push_str(message.trim());
        }
    }
    text
}

/// 요약에만 추론 예산과 해당 필드 거부 시의 단일 재시도를 적용한다.
pub(crate) async fn summarize(endpoint: &Endpoint, request: &Request<'_>) -> Result<Reply, String> {
    let value = match endpoint.kind {
        Kind::OpenAi => endpoint.summary_post("/chat/completions", chat_completions::body(endpoint.kind, request), "reasoning_effort").await?,
        Kind::Google => {
            let model = gemini::path_model(request.model)?;
            let value = endpoint.summary_post(&format!("/models/{model}:generateContent"), gemini::body(request), "thinkingConfig").await?;
            return gemini::reply(&value).ok_or_else(|| INVALID.into());
        }
        _ => return complete(endpoint, request).await,
    };
    chat_completions::reply(&value).ok_or_else(|| INVALID.into())
}
fn transport(error: reqwest::Error) -> String {
    if error.is_timeout() { "응답 대기 시간이 초과됐습니다" } else { "연결에 실패했습니다" }.into()
}

/// 대화 한 번을 보낸다.
pub(crate) async fn complete(endpoint: &Endpoint, request: &Request<'_>) -> Result<Reply, String> {
    match endpoint.kind {
        Kind::OpenAi | Kind::Compatible => chat_completions::complete(endpoint, request).await,
        Kind::Anthropic => anthropic::complete(endpoint, request).await,
        Kind::Google => gemini::complete(endpoint, request).await,
        Kind::Ollama => {
            let ollama = super::Ollama::new().map_err(|error| error.to_string())?;
            #[cfg(test)]
            let ollama = {
                let mut ollama = ollama;
                if endpoint.base.strip_prefix("http://127.0.0.1:").is_some_and(|port| port.parse::<u16>().is_ok()) {
                    ollama.test_url = Some(format!("{}/api/chat", endpoint.base));
                }
                ollama
            };
            ollama.complete(request).await.map_err(|error| error.to_string())
        }
    }
}

/// 모델 목록과 컨텍스트 윈도우 기본값을 조회한다.
pub(crate) async fn models(endpoint: &Endpoint) -> Result<Vec<Model>, String> {
    let mut models = match endpoint.kind {
        Kind::OpenAi | Kind::Compatible => chat_completions::models(endpoint).await?,
        Kind::Anthropic => anthropic::models(endpoint).await?,
        Kind::Google => gemini::models(endpoint).await?,
        Kind::Ollama => super::Ollama::new().map_err(|error| error.to_string())?.models().await
            .map_err(|error| error.to_string())?
            .into_iter().map(|id| Model { id, context_window: Kind::Ollama.default_window(), manual: false }).collect(),
    };
    if let Some(key) = &endpoint.key && models.iter().any(|model| model.id.contains(key.as_str())) {
        return Err(INVALID.into());
    }
    models.retain(|model| super::settings::valid_model_id(&model.id));
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

#[cfg(test)]
pub(crate) mod tests;
