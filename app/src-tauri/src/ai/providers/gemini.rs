//! Gemini generateContent 형식이다. 도구 호출의 `thoughtSignature`는 `extra`로 받아 다음 요청에 그대로 돌려준다.

use serde_json::{Map, Value, json};

use super::{Endpoint, INVALID, Message, Part, Reply, Request, Role, StopReason, Usage, count, window};
use crate::ai::settings::{Kind, Model};

/// 응답에 `id`가 없는 도구 호출에 붙이는 ID의 접두사다. 이 ID는 Gemini에 보내지 않는다.
const LOCAL_ID: &str = "zxt-call-";

pub(super) fn body(request: &Request<'_>) -> Value {
    let contents: Vec<_> = request.messages.iter().map(|Message { role, parts }| {
        let parts: Vec<_> = parts.iter().map(|part| match part {
            Part::Text(text) | Part::Screen(text) => json!({"text": text}),
            Part::ToolCall { id, name, args, extra } => {
                let mut call = json!({"name": name, "args": if args.is_object() { args.clone() } else { json!({}) }});
                if !id.starts_with(LOCAL_ID) {
                    call["id"] = id.as_str().into();
                }
                let mut part = extra.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
                part.insert("functionCall".into(), call);
                Value::Object(part)
            }
            Part::ToolResult { id, name, content } => {
                let mut response = json!({"name": name, "response": {"content": content}});
                if !id.starts_with(LOCAL_ID) {
                    response["id"] = id.as_str().into();
                }
                json!({"functionResponse": response})
            }
        }).collect();
        json!({"role": if *role == Role::User { "user" } else { "model" }, "parts": parts})
    }).collect();
    let mut body = json!({"contents": contents});
    if !request.system.is_empty() {
        body["systemInstruction"] = json!({"parts": [{"text": request.system}]});
    }
    if !request.tools.is_empty() {
        let declarations: Vec<_> = request.tools.iter().map(|tool| json!({
            "name": tool.name, "description": tool.description, "parameters": schema(&tool.parameters, false),
        })).collect();
        body["tools"] = json!([{"functionDeclarations": declarations}]);
    }
    if let Some(max) = request.max_output {
        body["generationConfig"] = json!({"maxOutputTokens": max});
    }
    body
}

/// Gemini `parameters`는 OpenAPI 부분 집합이라 JSON Schema 전용 키를 재귀로 뺀다. `properties` 아래의 키는 속성 이름이라 그대로 둔다.
fn schema(value: &Value, properties: bool) -> Value {
    match value {
        Value::Object(map) => Value::Object(map.iter()
            .filter(|(key, _)| properties || !matches!(key.as_str(), "$schema" | "additionalProperties" | "$ref" | "definitions" | "$defs"))
            .map(|(key, value)| (key.clone(), schema(value, !properties && key == "properties"))).collect()),
        Value::Array(items) => Value::Array(items.iter().map(|item| schema(item, false)).collect()),
        other => other.clone(),
    }
}

pub(super) fn reply(value: &Value) -> Option<Reply> {
    let usage = Usage {
        input: count(value, "/usageMetadata/promptTokenCount").saturating_sub(count(value, "/usageMetadata/cachedContentTokenCount")),
        output: count(value, "/usageMetadata/candidatesTokenCount") + count(value, "/usageMetadata/thoughtsTokenCount"),
        cache_read: count(value, "/usageMetadata/cachedContentTokenCount"),
        cache_write: 0,
    };
    // 차단된 입력에는 후보가 없다.
    let Some(candidate) = value.get("candidates").and_then(|candidates| candidates.get(0)) else {
        return value.is_object().then(|| Reply::new(Vec::new(), usage, StopReason::Error));
    };
    let mut parts = Vec::new();
    let empty = Vec::new();
    let raw = candidate.pointer("/content/parts").and_then(Value::as_array).unwrap_or(&empty);
    for (index, part) in raw.iter().enumerate() {
        if let Some(call) = part.get("functionCall") {
            let mut extra = Map::new();
            if let Some(signature) = part.get("thoughtSignature") {
                extra.insert("thoughtSignature".into(), signature.clone());
            }
            parts.push(Part::ToolCall {
                id: call.get("id").and_then(Value::as_str).map_or_else(|| format!("{LOCAL_ID}{index}"), str::to_owned),
                name: call.get("name")?.as_str()?.into(),
                args: call.get("args").cloned().unwrap_or_else(|| json!({})),
                extra: (!extra.is_empty()).then_some(Value::Object(extra)),
            });
        } else if let Some(text) = part.get("text").and_then(Value::as_str) {
            if part.get("thought").and_then(Value::as_bool) != Some(true) && !text.is_empty() {
                parts.push(Part::Text(text.into()));
            }
        }
    }
    let stop = match candidate.get("finishReason").and_then(Value::as_str) {
        Some("STOP") => StopReason::End,
        Some("MAX_TOKENS") => StopReason::Length,
        _ => StopReason::Error,
    };
    Some(Reply::new(parts, usage, stop))
}

/// 모델 이름은 URL 경로에 들어가므로 안전한 문자만 받는다.
pub(super) fn path_model(model: &str) -> Result<&str, String> {
    let model = model.strip_prefix("models/").unwrap_or(model);
    if model.is_empty() || !model.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte)) {
        return Err("모델 이름이 올바르지 않습니다".into());
    }
    Ok(model)
}

pub(super) async fn complete(endpoint: &Endpoint, request: &Request<'_>) -> Result<Reply, String> {
    let model = path_model(request.model)?;
    let value = endpoint.post(&format!("/models/{model}:generateContent"), &body(request)).await?;
    reply(&value).ok_or_else(|| INVALID.into())
}

/// generateContent를 지원하는 모델과 `inputTokenLimit`이다.
pub(super) fn parse_models(value: &Value) -> Option<Vec<Model>> {
    Some(value.get("models")?.as_array()?.iter().filter_map(|model| {
        let methods = model.get("supportedGenerationMethods")?.as_array()?;
        if !methods.iter().any(|method| method.as_str() == Some("generateContent")) {
            return None;
        }
        let id = model.get("name")?.as_str()?;
        Some(Model {
            id: id.strip_prefix("models/").unwrap_or(id).into(),
            context_window: window(model.get("inputTokenLimit")).unwrap_or(Kind::Google.default_window()),
            manual: false,
        })
    }).collect())
}

pub(super) async fn models(endpoint: &Endpoint) -> Result<Vec<Model>, String> {
    // shortcut: 한 쪽(최대 1000개)만 읽는다. 모델이 더 많아지면 `nextPageToken`으로 이어 읽는다.
    parse_models(&endpoint.get("/models?pageSize=1000").await?).ok_or_else(|| INVALID.into())
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn mcp_tool_schemas_lose_json_schema_only_keys_for_gemini() {
        let raw = json!({"$schema": "x", "type": "object", "additionalProperties": false, "definitions": {"a": {}}, "$defs": {}, "properties": {
            "additionalProperties": {"type": "string"},
            "q": {"$ref": "#/definitions/a", "type": "object", "additionalProperties": false, "properties": {"n": {"type": "integer"}}},
            "list": {"type": "array", "items": {"$schema": "x", "type": "string"}},
        }});
        assert_eq!(schema(&raw, false), json!({"type": "object", "properties": {
            "additionalProperties": {"type": "string"},
            "q": {"type": "object", "properties": {"n": {"type": "integer"}}},
            "list": {"type": "array", "items": {"type": "string"}},
        }}));
    }
}
