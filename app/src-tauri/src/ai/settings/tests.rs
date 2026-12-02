use super::*;

fn directory() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("dev.zxt.desktop");
    (dir, directory)
}

/// 윈도우를 정해 모델 하나를 저장한다. 카탈로그가 없는 시험에서는 저장한 값이 그대로 쓰인다.
fn save_model(directory: &Path, provider_id: &str, model: &str, context_window: u32) -> Result<(), String> {
    edit_models(directory, provider_id, &[ModelEdit { id: model.into(), context_window: Some(context_window), manual: false }], &[])
}

fn draft(id: Option<&str>, kind: Kind, base_url: Option<&str>) -> Draft {
    Draft { id: id.map(str::to_owned), kind, name: " 공급자 ".into(), base_url: base_url.map(str::to_owned) }
}

#[test]
fn base_urls_are_normalized() {
    for (input, expected) in [
        ("HTTPS://API.Example.COM:443/v1/", "https://api.example.com/v1"),
        ("https://api.example.com", "https://api.example.com"),
        ("https://api.example.com:8443/v1//", "https://api.example.com:8443/v1"),
        ("http://127.0.0.1:80/v1/", "http://127.0.0.1/v1"),
        ("http://LOCALHOST:1234/v1", "http://localhost:1234/v1"),
        ("http://[::1]:8000/", "http://[::1]:8000"),
        ("  http://10.0.0.5:8000/v1  ", "http://10.0.0.5:8000/v1"),
    ] {
        assert_eq!(normalize(input).map(|(url, _)| url), Ok(expected.to_owned()), "{input}");
    }
    for invalid in ["ftp://example.com", "https://user:pw@example.com", "https://example.com/?q=1",
        "https://example.com/#x", "not a url", "file:///etc/passwd"] {
        assert_eq!(normalize(invalid), Err(INVALID_URL), "{invalid}");
    }
}

#[test]
fn compatible_url_rules_follow_the_table() {
    use Scope::{Https, LocalHttps, Loopback, Private};
    // (주소, 키 없음 결과, 키 있음 결과)
    let table = [
        ("https://api.example.com/v1", Ok(Https), Ok(Https)),
        ("https://192.168.0.10/v1", Ok(LocalHttps), Ok(LocalHttps)),
        ("https://[::1]/v1", Ok(LocalHttps), Ok(LocalHttps)),
        ("https://localhost/v1", Ok(LocalHttps), Ok(LocalHttps)),
        ("http://127.0.0.1:1234/v1", Ok(Loopback), Ok(Loopback)),
        ("http://127.8.9.10:1234", Ok(Loopback), Ok(Loopback)),
        ("http://localhost:1234/v1", Ok(Loopback), Ok(Loopback)),
        ("http://[::1]:1234", Ok(Loopback), Ok(Loopback)),
        ("http://10.1.2.3:8000/v1", Ok(Private), Err(HTTP_KEY)),
        ("http://172.16.0.1:8000", Ok(Private), Err(HTTP_KEY)),
        ("http://172.31.255.255:8000", Ok(Private), Err(HTTP_KEY)),
        ("http://192.168.1.20:8000", Ok(Private), Err(HTTP_KEY)),
        ("http://[fd12:3456::1]:8000", Ok(Private), Err(HTTP_KEY)),
        ("http://172.32.0.1:8000", Err(HTTP_REJECTED), Err(HTTP_REJECTED)),
        ("http://169.254.169.254/latest", Err(HTTP_REJECTED), Err(HTTP_REJECTED)),
        ("http://[fe80::1]:8000", Err(HTTP_REJECTED), Err(HTTP_REJECTED)),
        ("http://8.8.8.8", Err(HTTP_REJECTED), Err(HTTP_REJECTED)),
        ("http://[2001:4860::8888]", Err(HTTP_REJECTED), Err(HTTP_REJECTED)),
        ("http://llm.internal:8000/v1", Err(HTTP_REJECTED), Err(HTTP_REJECTED)),
    ];
    for (url, without_key, with_key) in table {
        assert_eq!(check_url(url, false).map(|(_, scope)| scope), without_key, "{url} 키 없음");
        assert_eq!(check_url(url, true).map(|(_, scope)| scope), with_key, "{url} 키 있음");
    }
}

#[test]
fn key_names_bind_provider_kind_and_normalized_url_without_collisions() {
    let id = "0123456789abcdef0123456789abcdef";
    let base = key_name(id, Kind::Compatible, "https://a.example/v1");
    assert!(base.starts_with("dev.zxt.desktop.ai:v1:"));
    assert_eq!(base.len(), KEY_PREFIX.len() + 64);
    assert!(base[KEY_PREFIX.len()..].bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    let identity = serde_json::to_vec(&(id, "compatible", "https://a.example/v1")).unwrap();
    let expected: String = Sha256::digest(identity).iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(base, format!("{KEY_PREFIX}{expected}"));
    for other in [key_name(id, Kind::OpenAi, "https://a.example/v1"), key_name(id, Kind::Compatible, "https://b.example/v1"),
        key_name("fedcba9876543210fedcba9876543210", Kind::Compatible, "https://a.example/v1")] {
        assert_ne!(base, other);
    }
    assert_ne!(key_name("a", Kind::Compatible, "bc"), key_name("ab", Kind::Compatible, "c"));
}

#[test]
fn settings_round_trip_through_ai_json() {
    let (_dir, directory) = directory();
    assert_eq!(load(&directory).unwrap(), Settings::default());
    let id = save_provider(&directory, draft(None, Kind::Compatible, Some("HTTP://127.0.0.1:1234/v1/")), |_| Ok(false), |_| Ok(())).unwrap();
    assert!(valid_id(&id));
    save_model(&directory, &id, "qwen3", 32_768).unwrap();
    save_model(&directory, &id, "qwen3", 40_000).unwrap();
    select(&directory, Some(Selected { provider_id: id.clone(), model: "qwen3".into() })).unwrap();
    let stored: Value = serde_json::from_slice(&std::fs::read(directory.join(FILE)).unwrap()).unwrap();
    assert_eq!(stored, json!({"version": 1, "providers": [{
        "id": id, "kind": "compatible", "name": "공급자", "baseUrl": "http://127.0.0.1:1234/v1",
        "models": [{"id": "qwen3", "contextWindow": 40_000}],
    }], "selected": {"providerId": id, "model": "qwen3"}}));
    let settings = load(&directory).unwrap();
    assert_eq!(settings.providers.len(), 1);
    assert_eq!(settings.selected, Some(Selected { provider_id: id.clone(), model: "qwen3".into() }));
    assert_eq!(select(&directory, Some(Selected { provider_id: id.clone(), model: "other".into() })).unwrap_err(), "모델이 없습니다");
    assert_eq!(save_model(&directory, &id, "qwen3", 0).unwrap_err(), "컨텍스트 윈도우가 올바르지 않습니다");
    assert_eq!(save_model(&directory, &id, "bad model", 1).unwrap_err(), "모델 이름이 올바르지 않습니다");
    assert!(!directory.join("ai.json.tmp").exists());
    // 키 상태만 보내고, 키 항목 이름이나 키는 보내지 않는다.
    let shown = view(&settings, None, |_| Ok(true));
    assert!(view(&settings, None, |_| Err("잠김".into()))["providers"][0]["keySaved"].is_null());
    assert_eq!(shown["providers"][0]["keySaved"], json!(true));
    assert!(!shown.to_string().contains(KEY_PREFIX));
}

#[test]
fn fixed_kinds_ignore_the_requested_url() {
    let (_dir, directory) = directory();
    for (kind, url) in [(Kind::OpenAi, "https://api.openai.com/v1"), (Kind::Google, "https://generativelanguage.googleapis.com/v1beta"),
        (Kind::Anthropic, "https://api.anthropic.com"), (Kind::Ollama, "http://127.0.0.1:11434")] {
        let id = save_provider(&directory, draft(None, kind, Some("http://8.8.8.8")), |_| Ok(false), |_| Ok(())).unwrap();
        let settings = load(&directory).unwrap();
        assert_eq!(settings.providers.iter().find(|provider| provider.id == id).unwrap().base_url, url);
    }
    assert_eq!(save_provider(&directory, draft(None, Kind::Compatible, None), |_| Ok(false), |_| Ok(())).unwrap_err(), INVALID_URL);
    assert_eq!(save_provider(&directory, Draft { name: " ".into(), ..draft(None, Kind::OpenAi, None) }, |_| Ok(false), |_| Ok(())).unwrap_err(),
        "이름이 올바르지 않습니다");
    let ollama = load(&directory).unwrap().providers.into_iter().find(|provider| provider.kind == Kind::Ollama).unwrap();
    assert_eq!(ollama.key_name(), None);
}

#[test]
fn changing_kind_or_url_forgets_the_old_key_after_commit() {
    let (_dir, directory) = directory();
    let id = save_provider(&directory, draft(None, Kind::Compatible, Some("https://a.example/v1")), |_| Ok(false), |_| Ok(())).unwrap();
    save_model(&directory, &id, "m", 1000).unwrap();
    let first = load(&directory).unwrap().providers[0].key_name().unwrap();
    // 이름만 바꾸면 키와 모델을 유지한다.
    let renamed = Draft { name: "새 이름".into(), ..draft(Some(&id), Kind::Compatible, Some("https://A.example/v1/")) };
    assert_eq!(save_provider(&directory, renamed, |_| Ok(true), |_| panic!("이름 변경 시 키 삭제")).unwrap(), id);
    assert_eq!(load(&directory).unwrap().providers[0].models.len(), 1);
    // 주소를 바꾸면 커밋 뒤 옛 키를 지우고, 새 이름에는 키가 없어 `없음`이 된다.
    let deleted = std::cell::RefCell::new(Vec::new());
    let forget = |name: &str| { deleted.borrow_mut().push(name.to_owned()); Ok(()) };
    save_provider(&directory, draft(Some(&id), Kind::Compatible, Some("https://b.example/v1")), |_| Ok(true), forget).unwrap();
    let moved = load_cleaned(&directory, forget).unwrap();
    assert!(moved.providers[0].models.is_empty());
    let second = moved.providers[0].key_name().unwrap();
    assert_ne!(first, second);
    assert_eq!(*deleted.borrow(), [second.clone(), first.clone()]);
    assert_eq!(view(&moved, None, |name| Ok(name == first))["providers"][0]["keySaved"], json!(false));
    // 종류를 바꿔도 옛 키를 지운다.
    save_provider(&directory, draft(Some(&id), Kind::OpenAi, None), |_| Ok(true), forget).unwrap();
    load_cleaned(&directory, forget).unwrap();
    assert_eq!(deleted.borrow().last(), Some(&second));
    // 저장이 실패하면 지울 항목을 돌려주지 않고 파일도 그대로다.
    let before = load(&directory).unwrap();
    assert!(save_provider(&directory, draft(Some(&id), Kind::Compatible, Some("http://8.8.8.8")), |_| Ok(true), forget).is_err());
    assert_eq!(load(&directory).unwrap(), before);
    assert_eq!(save_provider(&directory, draft(Some("fedcba9876543210fedcba9876543210"), Kind::OpenAi, None), |_| Ok(false), forget).unwrap_err(), MISSING);
}

#[test]
fn failed_cleanup_is_reported_and_revisiting_an_address_requires_a_clean_key_slot() {
    let (_dir, directory) = directory();
    let a = "https://a.example/v1";
    let b = "https://b.example/v1";
    let id = save_provider(&directory, draft(None, Kind::Compatible, Some(a)), |_| Ok(false), |_| Ok(())).unwrap();
    let first = key_name(&id, Kind::Compatible, a);
    let locked = |name: &str| if name == first { Err("키 삭제 실패".into()) } else { Ok(()) };
    save_provider(&directory, draft(Some(&id), Kind::Compatible, Some(b)), |_| Ok(true), locked).unwrap();
    let state = load_cleaned(&directory, locked).unwrap();
    assert_eq!(view(&state, None, |_| Ok(false))["keyCleanupPending"], true);
    assert_eq!(save_provider(&directory, draft(Some(&id), Kind::Compatible, Some(a)), |_| Ok(true), locked).unwrap_err(), "키 삭제 실패");
    assert_eq!(load(&directory).unwrap().providers[0].base_url, b);
    save_provider(&directory, draft(Some(&id), Kind::Compatible, Some(a)), |_| Ok(true), |_| Ok(())).unwrap();
    assert_eq!(load(&directory).unwrap().providers[0].base_url, a);
}

#[test]
fn a_provider_with_a_key_cannot_move_to_private_http() {
    let (_dir, directory) = directory();
    let id = save_provider(&directory, draft(None, Kind::Compatible, Some("https://a.example/v1")), |_| Ok(false), |_| Ok(())).unwrap();
    let to_private = || draft(Some(&id), Kind::Compatible, Some("http://192.168.0.10:8000/v1"));
    assert_eq!(save_provider(&directory, to_private(), |_| Ok(true), |_| Ok(())).unwrap_err(), HTTP_KEY);
    assert_eq!(save_provider(&directory, to_private(), |_| Err("잠김".into()), |_| Ok(())).unwrap_err(), "잠김");
    assert_eq!(load(&directory).unwrap().providers[0].base_url, "https://a.example/v1");
    // 키가 없으면 사설 http로 바꿀 수 있다.
    save_provider(&directory, to_private(), |_| Ok(false), |_| Ok(())).unwrap();
    assert_eq!(load(&directory).unwrap().providers[0].base_url, "http://192.168.0.10:8000/v1");
}

#[test]
fn deleting_a_provider_persists_cleanup_and_clears_the_selection() {
    let (_dir, directory) = directory();
    let id = save_provider(&directory, draft(None, Kind::Anthropic, None), |_| Ok(false), |_| Ok(())).unwrap();
    save_model(&directory, &id, "claude", 200_000).unwrap();
    select(&directory, Some(Selected { provider_id: id.clone(), model: "claude".into() })).unwrap();
    let name = load(&directory).unwrap().providers[0].key_name();
    delete_provider(&directory, &id).unwrap();
    let pending = load_cleaned(&directory, |_| Err("잠김".into())).unwrap();
    assert!(pending.providers.is_empty() && pending.selected.is_none());
    let wire = view(&pending, None, |_| Ok(false));
    assert_eq!(wire["keyCleanupPending"], true);
    assert!(!wire.to_string().contains(KEY_PREFIX));
    assert_eq!(load(&directory).unwrap(), pending);
    load_cleaned(&directory, |deleted| { assert_eq!(Some(deleted), name.as_deref()); Ok(()) }).unwrap();
    assert_eq!(load(&directory).unwrap(), Settings::default());
    assert_eq!(delete_provider(&directory, &id).unwrap_err(), MISSING);
}

#[test]
fn model_edits_keep_old_files_compatible_and_mark_manual_windows() {
    let (_dir, directory) = directory();
    let id = save_provider(&directory, draft(None, Kind::Compatible, Some("https://a.example/v1")), |_| Ok(false), |_| Ok(())).unwrap();
    edit_models(&directory, &id, &[
        ModelEdit { id: "auto".into(), context_window: None, manual: true },
        ModelEdit { id: "fixed".into(), context_window: Some(4096), manual: true },
    ], &[]).unwrap();
    assert_eq!(load(&directory).unwrap().providers[0].models, [
        Model { id: "auto".into(), context_window: 128_000, manual: false },
        Model { id: "fixed".into(), context_window: 4096, manual: true },
    ]);
    let stored: Value = serde_json::from_slice(&std::fs::read(directory.join(FILE)).unwrap()).unwrap();
    assert_eq!(stored["providers"][0]["models"], json!([{"id": "auto", "contextWindow": 128_000}, {"id": "fixed", "contextWindow": 4096, "manual": true}]));
    edit_models(&directory, &id, &[], &["auto".into(), "missing".into()]).unwrap();
    assert_eq!(load(&directory).unwrap().providers[0].models.len(), 1);
    assert_eq!(edit_models(&directory, "fedcba9876543210fedcba9876543210", &[], &[]).unwrap_err(), MISSING);
}

#[test]
fn damaged_settings_are_backed_up_and_start_empty() {
    let (_dir, directory) = directory();
    let id = "0123456789abcdef0123456789abcdef";
    let provider = |url: &str| json!({"id": id, "kind": "compatible", "name": "a", "baseUrl": url, "models": []});
    for damaged in [
        b"{not json".to_vec(),
        serde_json::to_vec(&json!({"version": 2, "providers": [], "selected": null})).unwrap(),
        serde_json::to_vec(&json!({"version": 1, "providers": [provider("http://8.8.8.8")], "selected": null})).unwrap(),
        serde_json::to_vec(&json!({"version": 1, "providers": [provider("https://a.example/")], "selected": null})).unwrap(),
        serde_json::to_vec(&json!({"version": 1, "providers": [provider("https://a.example"), provider("https://a.example")], "selected": null})).unwrap(),
        serde_json::to_vec(&json!({"version": 1, "providers": [], "selected": {"providerId": id, "model": "m"}})).unwrap(),
        serde_json::to_vec(&json!({"version": 1, "providers": [], "selected": null, "apiKey": "sk-x"})).unwrap(),
    ] {
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(FILE), &damaged).unwrap();
        assert_eq!(load(&directory).unwrap(), Settings::default());
        assert_eq!(std::fs::read(directory.join(DAMAGED)).unwrap(), damaged);
    }
}

#[test]
fn api_keys_are_visible_ascii_within_the_prompt_limit() {
    assert!(valid_key(b"sk-proj-abc_DEF.123"));
    assert!(valid_key(&[b'a'; 1022]));
    for invalid in [&b""[..], &[b'a'; 1023], b"sk abc", b"sk\tabc", b"sk\nabc", "키".as_bytes(), b"\x7f"] {
        assert!(!valid_key(invalid), "{invalid:?}");
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        let name = key_name("0123456789abcdef0123456789abcdef", Kind::OpenAi, "https://api.openai.com/v1");
        assert_eq!(key_replace(&name, &mut Zeroizing::new(b"sk bad".to_vec())), Err(KeyAccessError::Invalid));
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
#[ignore = "실제 OS 자격 증명 저장소에 시험 항목을 쓴다"]
fn one_key_round_trips_and_is_replaced_then_deleted() {
    let name = key_name("zxt-live-test", Kind::Compatible, "https://dev.example.invalid/v1");
    key_delete(&name).unwrap();
    assert_eq!(key_exists(&name), Ok(false));
    key_replace(&name, &mut Zeroizing::new(b"sk-first".to_vec())).unwrap();
    key_replace(&name, &mut Zeroizing::new(b"sk-second".to_vec())).unwrap();
    assert_eq!(key_read(&name).unwrap().as_str(), "sk-second");
    key_delete(&name).unwrap();
    key_delete(&name).unwrap();
    assert_eq!(key_read(&name).err(), Some(KeyAccessError::Missing));
}
