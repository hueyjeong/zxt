//! Anthropic Messages 형식이다.

use serde_json::{Value, json};

use super::{Endpoint, INVALID, Message, Part, Reply, Request, Role, StopReason, Usage, count, window};
use crate::ai::settings::{Kind, Model};

pub(super) fn body(request: &Request<'_>) -> Value {
    let messages: Vec<_> = request.messages.iter().map(|Message { role, parts }| {
        // tool_result 블록은 user 메시지의 앞에 와야 한다.
        let (results, others): (Vec<_>, Vec<_>) = parts.iter().partition(|part| matches!(part, Part::ToolResult { .. }));
        let content: Vec<_> = results.into_iter().chain(others).map(|part| match part {
            Part::Text(text) | Part::Screen(text) => json!({"type": "text", "text": text}),
            Part::ToolCall { id, name, args, .. } => json!({
                "type": "tool_use", "id": id, "name": name,
                "input": if args.is_object() { args.clone() } else { json!({}) },
            }),
            Part::ToolResult { id, content, .. } => json!({"type": "tool_result", "tool_use_id": id, "content": content}),
        }).collect();
        json!({"role": if *role == Role::User { "user" } else { "assistant" }, "content": content})
    }).collect();
    let max_tokens = request.max_output.unwrap_or_else(|| (request.window / 4).min(8192)).max(1);
    let mut body = json!({"model": request.model, "max_tokens": max_tokens, "messages": messages});
    if !request.system.is_empty() {
        body["system"] = request.system.into();
    }
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(|tool| json!({
            "name": tool.name, "description": tool.description, "input_schema": tool.parameters,
        })).collect();
    }
    body
}

pub(super) fn reply(value: &Value) -> Option<Reply> {
    let mut parts = Vec::new();
    for block in value.get("content")?.as_array()? {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => parts.push(Part::Text(block.get("text")?.as_str()?.into())),
            Some("tool_use") => parts.push(Part::ToolCall {
                id: block.get("id")?.as_str()?.into(),
                name: block.get("name")?.as_str()?.into(),
                args: block.get("input").cloned().unwrap_or_else(|| json!({})),
                extra: None,
            }),
            // 사고 블록은 사고를 켜지 않으므로 오지 않는다. 오면 버린다.
            _ => {}
        }
    }
    let stop = match value.get("stop_reason").and_then(Value::as_str) {
        Some("end_turn" | "stop_sequence") => StopReason::End,
        Some("tool_use") => StopReason::ToolUse,
        Some("max_tokens" | "model_context_window_exceeded") => StopReason::Length,
        _ => StopReason::Error,
    };
    let usage = Usage {
        input: count(value, "/usage/input_tokens"),
        output: count(value, "/usage/output_tokens"),
        cache_read: count(value, "/usage/cache_read_input_tokens"),
        cache_write: count(value, "/usage/cache_creation_input_tokens"),
    };
    Some(Reply::new(parts, usage, stop))
}

pub(super) async fn complete(endpoint: &Endpoint, request: &Request<'_>) -> Result<Reply, String> {
    let value = endpoint.post("/v1/messages", &body(request)).await?;
    reply(&value).ok_or_else(|| INVALID.into())
}

/// `data[].id`와 `max_input_tokens`다. 길이가 없으면 200K를 쓴다.
pub(super) fn parse_models(value: &Value) -> Option<Vec<Model>> {
    Some(value.get("data")?.as_array()?.iter().filter_map(|model| Some(Model {
        id: model.get("id")?.as_str()?.into(),
        context_window: window(model.get("max_input_tokens")).unwrap_or(Kind::Anthropic.default_window()),
        manual: false,
    })).collect())
}

pub(super) async fn models(endpoint: &Endpoint) -> Result<Vec<Model>, String> {
    // shortcut: 한 쪽(최대 1000개)만 읽는다. 모델이 1000개를 넘으면 `has_more`·`after_id`로 이어 읽는다.
    parse_models(&endpoint.get("/v1/models?limit=1000").await?).ok_or_else(|| INVALID.into())
}
