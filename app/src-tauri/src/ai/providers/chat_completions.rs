//! OpenAI Chat Completions 형식이다. OpenAI와 OpenAI-Compatible 서버가 쓴다.

use serde_json::{Value, json};

use super::{Endpoint, INVALID, Message, Part, Reply, Request, Role, StopReason, Usage, count, joined_text, window};
use crate::ai::settings::{Kind, Model};

pub(super) fn body(kind: Kind, request: &Request<'_>) -> Value {
    let mut messages = Vec::new();
    if !request.system.is_empty() {
        messages.push(json!({"role": "system", "content": request.system}));
    }
    for Message { role, parts } in request.messages {
        let text = joined_text(parts);
        match role {
            Role::User => {
                // 도구 결과는 도구 호출을 낸 assistant 메시지 바로 뒤에 와야 한다.
                for part in parts {
                    if let Part::ToolResult { id, content, .. } = part {
                        messages.push(json!({"role": "tool", "tool_call_id": id, "content": content}));
                    }
                }
                if !text.is_empty() {
                    messages.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let calls: Vec<_> = parts.iter().filter_map(|part| match part {
                    Part::ToolCall { id, name, args, .. } => Some(json!({
                        "id": id, "type": "function",
                        "function": {"name": name, "arguments": match args { Value::String(raw) => raw.clone(), args => args.to_string() }},
                    })),
                    _ => None,
                }).collect();
                let mut message = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { text.into() }});
                if !calls.is_empty() {
                    message["tool_calls"] = calls.into();
                }
                messages.push(message);
            }
        }
    }
    let mut body = json!({"model": request.model, "messages": messages, "stream": false});
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(|tool| json!({
            "type": "function",
            "function": {"name": tool.name, "description": tool.description, "parameters": tool.parameters},
        })).collect();
    }
    if let Some(max) = request.max_output {
        // OpenAI는 새 필드만 받고, 호환 서버 대부분은 옛 필드만 받는다.
        body[if kind == Kind::OpenAi { "max_completion_tokens" } else { "max_tokens" }] = max.into();
    }
    body
}

pub(super) fn reply(value: &Value) -> Option<Reply> {
    let choice = value.get("choices")?.get(0)?;
    let message = choice.get("message")?;
    let mut parts = Vec::new();
    if let Some(text) = message.get("content").and_then(Value::as_str).filter(|text| !text.is_empty()) {
        parts.push(Part::Text(text.into()));
    }
    for call in message.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
        let function = call.get("function")?;
        let raw = function.get("arguments").and_then(Value::as_str).unwrap_or("{}");
        parts.push(Part::ToolCall {
            id: call.get("id")?.as_str()?.into(),
            name: function.get("name")?.as_str()?.into(),
            args: serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into())),
            extra: None,
        });
    }
    let stop = match choice.get("finish_reason").and_then(Value::as_str) {
        Some("stop") => StopReason::End,
        Some("tool_calls" | "function_call") => StopReason::ToolUse,
        Some("length") => StopReason::Length,
        _ => StopReason::Error,
    };
    let cached = count(value, "/usage/prompt_tokens_details/cached_tokens");
    let usage = Usage {
        input: count(value, "/usage/prompt_tokens").saturating_sub(cached),
        output: count(value, "/usage/completion_tokens"),
        cache_read: cached,
        cache_write: 0,
    };
    Some(Reply::new(parts, usage, stop))
}

pub(super) async fn complete(endpoint: &Endpoint, request: &Request<'_>) -> Result<Reply, String> {
    let value = endpoint.post("/chat/completions", &body(endpoint.kind, request)).await?;
    reply(&value).ok_or_else(|| INVALID.into())
}

/// `/models`의 `data[].id`다. 호환 서버가 `context_length`(OpenRouter 등)나 `max_model_len`(vLLM)을 주면 윈도우로 쓴다.
pub(super) fn parse_models(kind: Kind, value: &Value) -> Option<Vec<Model>> {
    Some(value.get("data")?.as_array()?.iter().filter_map(|model| Some(Model {
        id: model.get("id")?.as_str()?.into(),
        context_window: (kind == Kind::Compatible)
            .then(|| window(model.get("context_length")).or_else(|| window(model.get("max_model_len"))))
            .flatten()
            .unwrap_or(kind.default_window()),
        manual: false,
    })).collect())
}

pub(super) async fn models(endpoint: &Endpoint) -> Result<Vec<Model>, String> {
    parse_models(endpoint.kind, &endpoint.get("/models").await?).ok_or_else(|| INVALID.into())
}
