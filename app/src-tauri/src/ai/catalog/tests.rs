use super::*;
use crate::ai::settings::{self, Draft, ModelEdit};
use serde_json::json;

const NOW: u64 = 1_800_000_000;

fn directory() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("dev.zxt.desktop");
    (dir, directory)
}

fn model(context: u64, output: u64) -> Value {
    json!({"id": "x", "limit": {"context": context, "output": output}, "tool_call": false, "reasoning": false, "attachment": false,
        "modalities": {"input": ["text"], "output": ["text"]}})
}

/// models.dev `api.json`과 같은 모양의 고정 본문이다. 망가진 항목도 섞었다.
fn fixture() -> Vec<u8> {
    let mut gpt = model(128_000, 16_384);
    gpt["tool_call"] = true.into();
    gpt["attachment"] = true.into();
    gpt["modalities"]["input"] = json!(["text", "image", "pdf"]);
    gpt["cost"] = json!({"input": 2.5, "output": 10});
    let mut thinker = model(64_000, 8_000);
    thinker["reasoning"] = true.into();
    serde_json::to_vec(&json!({
        "openai": {"id": "openai", "name": "OpenAI", "models": {"gpt-4o": gpt, "zero": model(0, 0), "broken": {"id": "broken"}}},
        "anthropic": {"id": "anthropic", "models": {"claude-x": model(200_000, 64_000)}},
        "google": {"id": "google", "models": {"gemini-x": model(1_048_576, 65_536)}},
        "openrouter": {"id": "openrouter", "api": "https://openrouter.ai/api/v1", "models": {"openai/gpt-4o": model(111_000, 1)}},
        "deepseek": {"id": "deepseek", "api": "https://api.deepseek.com", "models": {"deepseek-chat": thinker}},
        "groq": {"id": "groq", "models": {"llama-x": model(131_072, 32_768)}},
        "aaa-mirror": {"id": "aaa-mirror", "api": "https://mirror.example/v1", "models": {"gpt-4o": model(99_999, 1), "vendor/only-here": model(7_000, 1)}},
        "damaged": {"id": "damaged", "models": "not a map"},
    })).unwrap()
}

fn stored(directory: &Path) -> Arc<Catalog> {
    store(directory, &fixture(), NOW).unwrap();
    cached(directory).unwrap()
}

#[test]
fn source_is_reduced_to_limits_and_capabilities() {
    let (_dir, directory) = directory();
    let catalog = stored(&directory);
    assert_eq!(catalog.find(Kind::OpenAi, "https://api.openai.com/v1", "gpt-4o"), Some(Info {
        context: 128_000, output: Some(16_384), tool_call: true, reasoning: false, attachment: true,
        input_cost: Some(2.5), output_cost: Some(10.0),
    }));
    // 길이가 0이거나 한도가 없는 모델, 형식이 틀린 프로바이더는 버리고 나머지는 남긴다.
    assert_eq!(catalog.find(Kind::OpenAi, "https://api.openai.com/v1", "zero"), None);
    assert_eq!(catalog.find(Kind::OpenAi, "https://api.openai.com/v1", "broken"), None);
    assert!(!catalog.providers.contains_key("damaged"));
    let reasoning = catalog.find(Kind::Compatible, "https://api.deepseek.com", "deepseek-chat").unwrap();
    assert!(reasoning.reasoning && !reasoning.tool_call && !reasoning.attachment && reasoning.input_cost.is_none());
    let wire = serde_json::to_value(reasoning).unwrap();
    assert_eq!(wire, json!({"context": 64_000, "output": 8_000, "toolCall": false, "reasoning": true, "attachment": false}));
}

#[test]
fn lookups_follow_kind_host_then_global_id_then_suffix() {
    let (_dir, directory) = directory();
    let catalog = stored(&directory);
    let context = |kind, url, id| catalog.find(kind, url, id).map(|info| info.context);
    assert_eq!(context(Kind::Anthropic, "https://api.anthropic.com", "claude-x"), Some(200_000));
    assert_eq!(context(Kind::Google, "https://generativelanguage.googleapis.com/v1beta", "models/gemini-x"), Some(1_048_576));
    // 고정 프로바이더는 자기 카탈로그에서만 찾는다.
    assert_eq!(context(Kind::Anthropic, "https://api.anthropic.com", "gpt-4o"), None);
    assert_eq!(context(Kind::Ollama, "http://127.0.0.1:11434", "gpt-4o"), None);
    // `api` 필드가 있는 프로바이더는 주소로, 없는 주요 프로바이더는 알려진 호스트로 고른다.
    assert_eq!(context(Kind::Compatible, "https://openrouter.ai/api/v1", "openai/gpt-4o"), Some(111_000));
    assert_eq!(context(Kind::Compatible, "https://api.groq.com/openai/v1", "llama-x"), Some(131_072));
    assert_eq!(context(Kind::Compatible, "https://mirror.example/v2", "vendor/only-here"), Some(7_000));
    // 고른 곳에 없으면 전체에서 같은 ID를 찾고, 여러 곳에 있으면 원 제공자의 값을 쓴다.
    assert_eq!(context(Kind::Compatible, "https://api.groq.com/openai/v1", "gpt-4o"), Some(128_000));
    assert_eq!(context(Kind::Compatible, "http://127.0.0.1:8000/v1", "GPT-4O"), Some(128_000));
    // 그다음 `/` 뒤 ID로 찾는다.
    assert_eq!(context(Kind::Compatible, "http://127.0.0.1:8000/v1", "acme/gpt-4o"), Some(128_000));
    assert_eq!(context(Kind::Compatible, "http://127.0.0.1:8000/v1", "acme/unknown"), None);
}

#[test]
fn cache_expires_after_a_day_and_failed_downloads_keep_the_old_cache() {
    let (_dir, directory) = directory();
    assert!(stale(&directory, NOW));
    stored(&directory);
    assert!(!stale(&directory, NOW + 60 * 60));
    assert!(stale(&directory, NOW + 24 * 60 * 60));
    assert!(stale(&directory, NOW - 1));
    // 받은 본문이 틀리면 저장하지 않고 오래된 캐시를 그대로 쓴다.
    for bad in [&b"<html>"[..], b"{}", b"{\"x\": {\"models\": 1}}"] {
        assert!(store(&directory, bad, NOW + 2 * 24 * 60 * 60).is_err());
        let catalog = cached(&directory).unwrap();
        assert_eq!(catalog.fetched_at, NOW);
        assert_eq!(catalog.find(Kind::OpenAi, "", "gpt-4o").map(|info| info.context), Some(128_000));
    }
    // 캐시 형식이 바뀌었으면 없는 것으로 본다.
    std::fs::write(directory.join(FILE), br#"{"version": 99, "fetchedAt": 1, "providers": {}}"#).unwrap();
    assert!(cached(&directory).is_none());
}

fn provider(directory: &Path, kind: Kind) -> String {
    settings::save_provider(directory, Draft { id: None, kind, name: "공급자".into(), base_url: None }, |_| Ok(false), |_| Ok(())).unwrap()
}

fn edit(id: &str, context_window: Option<u32>, manual: bool) -> ModelEdit {
    ModelEdit { id: id.into(), context_window, manual }
}

fn windows(directory: &Path) -> Vec<(String, u32, bool)> {
    settings::load(directory).unwrap().providers[0].models.iter().map(|model| (model.id.clone(), model.context_window, model.manual)).collect()
}

#[test]
fn catalog_windows_apply_until_the_user_sets_one_and_return_on_reset() {
    let (_dir, directory) = directory();
    let id = provider(&directory, Kind::OpenAi);
    // 캐시가 없으면 저장된 값과 종류 기본값을 쓴다.
    settings::edit_models(&directory, &id, &[edit("gpt-4o", Some(8192), false), edit("custom", None, false)], &[]).unwrap();
    assert_eq!(windows(&directory), [("gpt-4o".into(), 8192, false), ("custom".into(), 128_000, false)]);
    stored(&directory);
    // 수동이 아닌 모델은 카탈로그 값이 저장된 값보다 앞선다. 파일은 그대로다.
    assert_eq!(windows(&directory), [("gpt-4o".into(), 128_000, false), ("custom".into(), 128_000, false)]);
    assert!(std::fs::read_to_string(directory.join("ai.json")).unwrap().contains("8192"));
    // 직접 고친 값은 카탈로그보다 앞선다.
    settings::edit_models(&directory, &id, &[edit("gpt-4o", Some(32_000), true)], &[]).unwrap();
    assert_eq!(windows(&directory)[0], ("gpt-4o".into(), 32_000, true));
    let view = settings::view(&settings::load(&directory).unwrap(), cached(&directory).as_deref(), |_| Ok(false));
    assert_eq!(view["providers"][0]["models"][0]["manual"], true);
    assert_eq!(view["providers"][0]["models"][0]["info"]["context"], 128_000);
    assert!(view["providers"][0]["models"][1]["info"].is_null());
    // `기본값`은 수동 표시를 지우고 카탈로그 값으로 돌아간다.
    settings::edit_models(&directory, &id, &[edit("gpt-4o", None, true)], &[]).unwrap();
    assert_eq!(windows(&directory)[0], ("gpt-4o".into(), 128_000, false));
    // 제거와 추가는 한 번에 커밋하고, 올바르지 않은 항목이 있으면 아무것도 바꾸지 않는다.
    assert!(settings::edit_models(&directory, &id, &[edit("ok", None, false), edit("bad id", None, false)], &["custom".into()]).is_err());
    assert_eq!(windows(&directory).len(), 2);
    settings::edit_models(&directory, &id, &[edit("ok", None, false)], &["custom".into()]).unwrap();
    assert_eq!(windows(&directory), [("gpt-4o".into(), 128_000, false), ("ok".into(), 128_000, false)]);
}

#[test]
fn ollama_show_supplies_context_length_and_capabilities() {
    let show = json!({
        "model_info": {"general.architecture": "qwen3", "qwen3.context_length": 40_960, "other.context_length": 1},
        "capabilities": ["completion", "tools", "thinking"],
    });
    assert_eq!(ollama_info(&show), Some(Info {
        context: 40_960, output: None, tool_call: true, reasoning: true, attachment: false, input_cost: None, output_cost: None,
    }));
    let vision = json!({"model_info": {"llama.context_length": 131_072}, "capabilities": ["completion", "vision"]});
    assert_eq!(ollama_info(&vision).map(|info| (info.context, info.attachment, info.tool_call)), Some((131_072, true, false)));
    assert_eq!(ollama_info(&json!({"model_info": {"general.architecture": "x"}})), None);
    assert_eq!(ollama_info(&json!({"model_info": {"x.context_length": 0}})), None);
}
