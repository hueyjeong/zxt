use std::{collections::{BTreeSet, HashMap}, sync::Mutex};

use serde_json::{Value, json};

use super::*;

/// 시험용 자격 증명 저장소다. `fail_at`번째 쓰기는 OS 저장소의 교체처럼 옛 값을 지운 뒤 실패한다.
#[derive(Default)]
struct FakeKeys { map: Mutex<HashMap<(Kind, String), Vec<u8>>>, writes: std::sync::atomic::AtomicUsize, fail_at: Option<usize> }

impl Keys for FakeKeys {
    fn read(&self, kind: Kind, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(self.map.lock().unwrap().get(&(kind, name.to_owned())).map(|value| Zeroizing::new(value.clone())))
    }
    fn write(&self, kind: Kind, name: &str, value: &[u8]) -> Result<(), String> {
        let count = self.writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if self.fail_at == Some(count) {
            self.map.lock().unwrap().remove(&(kind, name.to_owned()));
            return Err("주입한 저장소 실패".into());
        }
        self.map.lock().unwrap().insert((kind, name.to_owned()), value.to_vec());
        Ok(())
    }
    fn delete(&self, kind: Kind, name: &str) -> Result<(), String> {
        self.map.lock().unwrap().remove(&(kind, name.to_owned()));
        Ok(())
    }
}

impl FakeKeys {
    fn values(&self) -> HashMap<(Kind, String), Vec<u8>> { self.map.lock().unwrap().clone() }
}

const PROVIDER: &str = "0123456789abcdef0123456789abcdef";
const TUNNEL: &str = "fedcba9876543210fedcba9876543210";
const PASSWORD: &str = "correct horse battery";
const MARK: &str = "marker-secret-7f3a";

fn env() -> (tempfile::TempDir, Dirs) {
    let dir = tempfile::tempdir().unwrap();
    let dirs = Dirs { config: dir.path().join("config"), home: dir.path().join("home") };
    std::fs::create_dir_all(&dirs.config).unwrap();
    std::fs::create_dir_all(&dirs.home).unwrap();
    (dir, dirs)
}

fn ssh(id: &str, name: &str) -> Value {
    json!({"revision": 1, "profile": {"id": id, "groupId": "work", "displayName": name, "defaultMethod": "ssh", "ssh": {
        "host": format!("{id}.example.test"), "port": 22, "account": "deploy",
        "hostKeyFingerprint": "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "transport": {"kind": "direct"}, "auth": {"kind": "savedPassword"}}}})
}

fn connections(dir: &Path, names: [&str; 2]) -> Value {
    json!({"version": 2, "groups": [{"revision": 1, "profile": {"id": "work", "displayName": "개발"}}], "targets": [
        {"revision": 1, "profile": {"id": "local-shell", "groupId": "work", "displayName": "작업 셸", "defaultMethod": "local",
            "local": {"shell": if cfg!(windows) { "powerShell" } else { "bash" }, "startDirectory": dir}}},
        ssh("ssh-a", names[0]), ssh("ssh-b", names[1]),
    ]})
}

fn write(dirs: &Dirs, root: Root, path: &str, data: &str) {
    let path = dirs.root(root).join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

fn read(dirs: &Dirs, root: Root, path: &str) -> Option<String> {
    std::fs::read_to_string(dirs.root(root).join(path)).ok()
}

/// 연결 3개, 터널 1개, 스킬 1개, 비밀 2개와 비밀이 아닌 기타 파일이 있는 환경이다.
fn seed(dirs: &Dirs, keys: &FakeKeys) {
    write(dirs, Root::Config, "connections.json", &connections(&dirs.home, ["서버 A", "서버 B"]).to_string());
    write(dirs, Root::Config, "tunnels.json", &json!({"version": 1, "tunnels": [{"id": TUNNEL, "targetId": "ssh-a", "host": "db.internal",
        "remotePort": 5432, "localPort": 15432, "autoStart": true, "approval": "a".repeat(64)}]}).to_string());
    write(dirs, Root::Config, "ai.json", &json!({"version": 1, "providers": [{"id": PROVIDER, "kind": "compatible", "name": "공급자",
        "baseUrl": "https://ai.example.test/v1", "models": [{"id": "m", "contextWindow": 8000}]}], "selected": null}).to_string());
    write(dirs, Root::Home, "settings.json", &json!({"permissions": {"mode": "fullAuto", "allow": [{"pattern": "run:ls *", "target": "*"}], "deny": [{"pattern": "run:curl *", "target": "*"}]}, "profiles": {"ssh-a": {"shell": "fish"}, "ssh-b": {"shell": "zsh"}}, "fontSize": 14}).to_string());
    write(dirs, Root::Home, "themes/night.json", r#"{"name":"night"}"#);
    write(dirs, Root::Home, "AGENTS.md", "지침");
    write(dirs, Root::Home, "skills/deploy/SKILL.md", "---\nname: deploy\n---\n배포");
    write(dirs, Root::Home, "mcp.json", &json!({"mcpServers": {"fx": {"command": "npx", "env": {"TOKEN": format!("{MARK}-mcp")}}}}).to_string());
    write(dirs, Root::Config, "conversations/c1.json", &json!({"messages": [format!("{MARK}-conversation")]}).to_string());
    write(dirs, Root::Config, "ssh-trust/pin-x.known_hosts", "host key");
    write(dirs, Root::Config, "rdp-trust.json", "{}");
    write(dirs, Root::Config, "mcp-approved.json", "{}");
    let names = secret_names(&[File { root: Root::Config, path: "connections.json".into(), data: read(dirs, Root::Config, "connections.json").unwrap() },
        File { root: Root::Config, path: "ai.json".into(), data: read(dirs, Root::Config, "ai.json").unwrap() }]).unwrap();
    for (kind, id, name) in names.into_iter().filter(|(_, id, _)| id != "ssh-b") {
        keys.write(kind, &name, format!("{MARK}-{id}").as_bytes()).unwrap();
    }
}

fn all() -> BTreeSet<Item> {
    [Item::Connections, Item::Tunnels, Item::Ai, Item::Settings, Item::Agent, Item::Mcp, Item::Conversations, Item::Secrets].into()
}

fn plain_items() -> BTreeSet<Item> {
    all().into_iter().filter(|item| !item.encrypted_only()).collect()
}

fn exported(dirs: &Dirs, keys: &FakeKeys) -> Vec<u8> {
    export_encrypted(dirs, &all(), keys, PASSWORD, Some(10)).unwrap().bytes
}

fn checked(bytes: &[u8]) -> Checked {
    check(&decrypt(bytes, PASSWORD).unwrap(), true).unwrap()
}

#[test]
fn encrypted_round_trip_into_an_empty_environment_restores_files_and_secrets() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let out = exported(&source, &keys);
    assert!(encrypted(&out) && !out.windows(MARK.len()).any(|window| window == MARK.as_bytes()));
    let (_b, target) = env();
    let fresh = FakeKeys::default();
    let checked = checked(&out);
    apply(&target, &checked, false, &fresh, &|_| Ok(())).unwrap();
    let ids = |dirs: &Dirs| serde_json::from_str::<Value>(&read(dirs, Root::Config, "connections.json").unwrap()).unwrap()["targets"]
        .as_array().unwrap().iter().map(|entry| {
            // 예상 호스트 키 지문은 들여오지 않는다.
            let mut profile = entry["profile"].clone();
            if let Some(ssh) = profile.get_mut("ssh").and_then(Value::as_object_mut) { ssh.remove("hostKeyFingerprint"); }
            profile
        }).collect::<Vec<_>>();
    assert_eq!(ids(&target), ids(&source));
    assert_eq!(fresh.values(), keys.values());
    for (root, path) in [(Root::Home, "skills/deploy/SKILL.md"), (Root::Home, "AGENTS.md"), (Root::Home, "themes/night.json"), (Root::Home, "mcp.json"), (Root::Config, "conversations/c1.json")] {
        assert_eq!(read(&target, root, path), read(&source, root, path), "{path}");
    }
    // 가져온 터널은 다시 승인해야 시작된다.
    let tunnels = tunnels::load(&target.config).unwrap();
    assert_eq!((tunnels.len(), tunnels[0].approval.as_str(), tunnels[0].auto_start), (1, "", false));
    assert_eq!(ai::load(&target.config).unwrap().providers, ai::load(&source.config).unwrap().providers);
    let groups = |dirs: &Dirs| serde_json::from_str::<Value>(&read(dirs, Root::Config, "connections.json").unwrap()).unwrap()["groups"].clone();
    assert_eq!(groups(&target), groups(&source));
    // 설정은 `permissions.mode`만 빼고 같다(새 환경에는 모드가 없다).
    let mut settings: Value = serde_json::from_str(&read(&source, Root::Home, "settings.json").unwrap()).unwrap();
    settings["permissions"].as_object_mut().unwrap().remove("mode");
    assert_eq!(serde_json::from_str::<Value>(&read(&target, Root::Home, "settings.json").unwrap()).unwrap(), settings);
    // 승인·신뢰 기록은 오지 않는다.
    for path in ["ssh-trust/pin-x.known_hosts", "rdp-trust.json", "mcp-approved.json"] { assert!(read(&target, Root::Config, path).is_none(), "{path}"); }
}

#[test]
fn a_wrong_password_and_a_one_byte_change_fail_to_decrypt() {
    let (_a, dirs) = env();
    let keys = FakeKeys::default();
    seed(&dirs, &keys);
    let mut out = exported(&dirs, &keys);
    assert_eq!(decrypt(&out, "wrong password!!").err().as_deref(), Some("비밀번호가 틀렸거나 파일이 손상됨"));
    let at = out.len() - 20;
    out[at] ^= 1;
    assert!(decrypt(&out, PASSWORD).is_err());
}

#[test]
fn plain_export_has_no_secrets_mcp_conversations_or_permission_mode() {
    let (_a, dirs) = env();
    let keys = FakeKeys::default();
    seed(&dirs, &keys);
    let out = export_plain(&dirs, &plain_items()).unwrap();
    let text = String::from_utf8(out.bytes.clone()).unwrap();
    assert!(!text.contains(MARK) && !text.contains("mcpServers") && !text.contains("fullAuto"), "{text}");
    assert!(!text.contains("ssh-trust") && !text.contains("rdp-trust") && !text.contains("mcp-approved"));
    assert!(text.contains("run:ls *"));
    for item in [Item::Mcp, Item::Conversations, Item::Secrets] {
        assert!(export_plain(&dirs, &[Item::Connections, item].into()).is_err(), "{item:?}");
    }
    // 평문 묶음에 비밀 항목이 있으면 거부한다.
    let mut bundle: Value = serde_json::from_slice(&out.bytes).unwrap();
    bundle["files"].as_array_mut().unwrap().push(json!({"root": "home", "path": "mcp.json", "data": "{\"mcpServers\":{}}"}));
    assert!(check(bundle.to_string().as_bytes(), false).is_err());
    let mut bundle: Value = serde_json::from_slice(&out.bytes).unwrap();
    bundle["secrets"] = json!([{"kind": "ssh", "id": "ssh-a", "value": "x"}]);
    assert!(check(bundle.to_string().as_bytes(), false).is_err());
}

#[test]
fn an_encrypted_export_needs_a_password_of_twelve_characters_or_more() {
    let (_a, dirs) = env();
    let keys = FakeKeys::default();
    seed(&dirs, &keys);
    assert!(export_encrypted(&dirs, &all(), &keys, "12345678901", Some(10)).is_err());
    assert!(export_encrypted(&dirs, &all(), &keys, "123456789012", Some(10)).is_ok());
    assert!(export_encrypted(&dirs, &[Item::Mcp].into(), &keys, "12345678901", Some(10)).is_err());
    assert!(export_encrypted(&dirs, &plain_items(), &keys, "short", Some(10)).is_err());
}

#[test]
fn a_bundle_with_more_than_two_thousand_files_is_refused() {
    let files = |count: usize| (0..count).map(|index| json!({"root": "home", "path": format!("skills/s{index}/SKILL.md"), "data": "x"})).collect::<Vec<_>>();
    assert!(check(json!({"version": 1, "app": "t", "createdAt": "t", "files": files(2000)}).to_string().as_bytes(), false).is_ok());
    assert!(check(json!({"version": 1, "app": "t", "createdAt": "t", "files": files(2001)}).to_string().as_bytes(), false).is_err());
}

#[test]
fn a_shell_is_imported_only_for_targets_the_bundle_adds() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    write(&source, Root::Home, "settings.json", &json!({"profiles": {"ssh-a": {"shell": "fish"}, "local": {"shell": "posix"}, "kept": {"shell": "zsh"}}}).to_string());
    let (_b, target) = env();
    // 연결을 가져오지 않는 묶음이어도 현재 저장소의 대상 ID로 판정한다.
    write(&target, Root::Config, "connections.json", &json!({"version": 2, "groups": [{"revision": 1, "profile": {"id": "work", "displayName": "개발"}}], "targets": [ssh("kept", "기존")]}).to_string());
    let out = export_encrypted(&source, &[Item::Settings].into(), &keys, PASSWORD, Some(10)).unwrap().bytes;
    apply(&target, &checked(&out), false, &FakeKeys::default(), &|_| Ok(())).unwrap();
    let settings: Value = serde_json::from_str(&read(&target, Root::Home, "settings.json").unwrap()).unwrap();
    assert_eq!(settings["profiles"]["ssh-a"]["shell"], "fish");
    assert!(settings["profiles"]["local"].get("shell").is_none() && settings["profiles"]["kept"].get("shell").is_none(), "{settings}");
}

#[test]
fn imported_connections_drop_the_expected_host_key() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let (_b, target) = env();
    apply(&target, &checked(&exported(&source, &keys)), false, &FakeKeys::default(), &|_| Ok(())).unwrap();
    let text = read(&target, Root::Config, "connections.json").unwrap();
    assert!(read(&source, Root::Config, "connections.json").unwrap().contains("SHA256:AAAA") && !text.contains("SHA256:AAAA"), "{text}");
}

#[test]
fn escaping_paths_excluded_files_and_linked_folders_are_refused() {
    for path in ["../x", "skills/../x", "skills/./x", "/etc/passwd", "C:/x", "skills\\x\\SKILL.md", "skills//x", "skills", "ssh-trust/pin.known_hosts", "rdp-trust.json", "mcp-approved.json", "backup-1/connections.json",
        "skills/a./SKILL.md", "skills/c/NUL", "themes/CON.json", "themes/com1.json", "skills/b /SKILL.md", "themes/a?.json", "themes/a<b.json", "skills/LPT9/x"] {
        let root = if path.starts_with("ssh") || path.ends_with("trust.json") || path.starts_with("mcp-") || path.starts_with("backup") { Root::Config } else { Root::Home };
        let bundle = json!({"version": 1, "app": "t", "createdAt": "t", "files": [{"root": root, "path": path, "data": "x"}]});
        assert!(check(bundle.to_string().as_bytes(), true).is_err(), "{path}");
    }
    // 쓰기 위치의 폴더가 링크(정션)면 거부한다.
    let (dir, dirs) = env();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let link = dirs.home.join("skills");
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap().status.success());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let bundle = json!({"version": 1, "app": "t", "createdAt": "t", "files": [{"root": "home", "path": "skills/x/SKILL.md", "data": "x"}]});
    let checked = check(bundle.to_string().as_bytes(), false).unwrap();
    assert!(summary(&dirs, &checked, &FakeKeys::default()).is_err());
    assert!(apply(&dirs, &checked, true, &FakeKeys::default(), &|_| Ok(())).is_err());
    assert!(!outside.join("x").exists());
    // 내보내기는 링크를 따라가지 않는다.
    std::fs::create_dir_all(outside.join("y")).unwrap();
    std::fs::write(outside.join("y/SKILL.md"), "밖").unwrap();
    assert!(export_plain(&dirs, &[Item::Agent].into()).map(|out| !String::from_utf8(out.bytes).unwrap().contains("밖")).unwrap());
}

#[test]
fn conflicts_are_skipped_by_default_and_replaced_when_overwriting() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let out = exported(&source, &keys);
    let (_b, target) = env();
    let local = FakeKeys::default();
    write(&target, Root::Config, "connections.json", &connections(&target.home, ["기존 A", "기존 B"]).to_string());
    write(&target, Root::Home, "AGENTS.md", "기존 지침");
    write(&target, Root::Home, "settings.json", &json!({"permissions": {"mode": "readAuto", "deny": [{"pattern": "run:rm *", "target": "*"}]}, "profiles": {"ssh-b": {"shell": "bash"}}}).to_string());
    let name = connections::passwords(read(&target, Root::Config, "connections.json").unwrap().as_bytes()).unwrap()
        .into_iter().find(|(id, _)| id == "ssh-a").unwrap().1;
    local.write(Kind::Ssh, &name, b"old").unwrap();
    let checked = checked(&out);
    let summary = summary(&target, &checked, &local).unwrap();
    assert!(summary.items.contains(&Count { item: Item::Connections, added: 0, conflicts: 4 }), "{summary:?}");
    assert_eq!(summary.allow_rules, ["run:ls *"]);
    let display = |dirs: &Dirs| serde_json::from_str::<Value>(&read(dirs, Root::Config, "connections.json").unwrap()).unwrap()["targets"][1].clone();

    apply(&target, &checked, false, &local, &|_| Ok(())).unwrap();
    assert_eq!(display(&target)["profile"]["displayName"], "기존 A");
    assert_eq!(read(&target, Root::Home, "AGENTS.md").as_deref(), Some("기존 지침"));
    assert_eq!(local.read(Kind::Ssh, &name).unwrap().unwrap().as_slice(), b"old");

    apply(&target, &checked, true, &local, &|_| Ok(())).unwrap();
    assert_eq!(display(&target)["profile"]["displayName"], "서버 A");
    assert_eq!(display(&target)["revision"], 2);
    assert_eq!(read(&target, Root::Home, "AGENTS.md").as_deref(), Some("지침"));
    assert_eq!(local.read(Kind::Ssh, &name).unwrap().unwrap().as_slice(), format!("{MARK}-ssh-a").as_bytes());
    // 가져온 설정의 권한 모드는 쓰지 않고 현재 값을 둔다.
    let settings: Value = serde_json::from_str(&read(&target, Root::Home, "settings.json").unwrap()).unwrap();
    assert_eq!((&settings["permissions"]["mode"], &settings["fontSize"]), (&json!("readAuto"), &json!(14)));
    // 현재 거부 규칙은 남고 가져온 규칙이 더해진다. 저장소에 있던 대상의 셸은 현재 값(없으면 없음)이다.
    assert_eq!(settings["permissions"]["deny"], json!([{"pattern": "run:rm *", "target": "*"}, {"pattern": "run:curl *", "target": "*"}]));
    assert_eq!(settings["profiles"]["ssh-b"]["shell"], "bash");
    assert!(settings["profiles"]["ssh-a"].get("shell").is_none(), "{settings}");
}

#[test]
fn a_failure_while_writing_tunnels_restores_the_backup_and_removes_new_secrets() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let out = exported(&source, &keys);
    let (_b, target) = env();
    let local = FakeKeys::default();
    write(&target, Root::Config, "connections.json", &json!({"version": 2, "groups": [], "targets": []}).to_string());
    let before = read(&target, Root::Config, "connections.json");
    let checked = checked(&out);
    let error = apply(&target, &checked, false, &local, &|step| if step == Step::Tunnels { Err("주입한 실패".into()) } else { Ok(()) });
    assert_eq!(error.err().as_deref(), Some("주입한 실패"));
    assert_eq!(read(&target, Root::Config, "connections.json"), before);
    assert!(local.values().is_empty());
    assert!(read(&target, Root::Home, "skills/deploy/SKILL.md").is_none() && read(&target, Root::Config, "tunnels.json").is_none());
    // 백업 폴더는 남는다.
    assert!(std::fs::read_dir(&target.config).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with("backup-")));
}

#[test]
fn transfer_commands_allow_only_the_local_main_webview() {
    use tauri::ipc::Origin;
    let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let acl = context.runtime_authority_mut();
    let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
    for command in ["transfer_export", "transfer_preview", "transfer_apply", "transfer_cancel"] {
        assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some(), "{command}");
        assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none(), "{command}");
        assert!(acl.resolve_access(command, "main", "main", &remote).is_none(), "{command}");
    }
}

#[test]
fn a_failure_after_files_are_written_removes_new_files_and_restores_changed_ones() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let out = exported(&source, &keys);
    let (_b, target) = env();
    write(&target, Root::Home, "AGENTS.md", "기존 지침");
    let checked = checked(&out);
    let error = apply(&target, &checked, true, &FakeKeys::default(), &|step| if step == Step::Secrets { Err("주입한 실패".into()) } else { Ok(()) });
    assert_eq!(error.err().as_deref(), Some("주입한 실패"));
    assert_eq!(read(&target, Root::Home, "AGENTS.md").as_deref(), Some("기존 지침"));
    for (root, path) in [(Root::Home, "skills/deploy/SKILL.md"), (Root::Home, "mcp.json"), (Root::Config, "conversations/c1.json"), (Root::Config, "connections.json")] {
        assert!(read(&target, root, path).is_none(), "{path}");
    }
}

#[test]
fn a_failed_overwrite_of_an_existing_secret_puts_the_original_value_back() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let out = exported(&source, &keys);
    let (_b, target) = env();
    write(&target, Root::Config, "connections.json", &connections(&target.home, ["기존 A", "기존 B"]).to_string());
    let name = connections::passwords(read(&target, Root::Config, "connections.json").unwrap().as_bytes()).unwrap()
        .into_iter().find(|(id, _)| id == "ssh-a").unwrap().1;
    // 1번째 쓰기는 새 AI 키, 2번째는 기존 SSH 비밀번호 덮어쓰기다. 2번째가 옛 값을 지운 뒤 실패한다.
    let local = FakeKeys { fail_at: Some(2), ..FakeKeys::default() };
    local.map.lock().unwrap().insert((Kind::Ssh, name.clone()), b"old".to_vec());
    let error = apply(&target, &checked(&out), true, &local, &|_| Ok(())).err().unwrap();
    assert_eq!(error, "주입한 저장소 실패");
    assert_eq!(local.values(), HashMap::from([((Kind::Ssh, name), b"old".to_vec())]));
}

#[test]
fn only_the_live_preview_can_be_applied_once() {
    use std::time::{Duration, Instant};
    let bundle = || check(json!({"version": 1, "app": "t", "createdAt": "t", "files": []}).to_string().as_bytes(), false).unwrap();
    let now = Instant::now();
    let mut slot = Some(ipc::Pending { id: 1, at: now, checked: bundle() });
    assert!(ipc::take(&mut slot, 2, now).is_err() && slot.is_some());
    assert!(ipc::take(&mut slot, 1, now).is_ok());
    assert_eq!(ipc::take(&mut slot, 1, now).err().as_deref(), Some("미리 보기가 끝났습니다"));
    // 취소 뒤에는 적용할 수 없다.
    slot = Some(ipc::Pending { id: 3, at: now, checked: bundle() });
    slot.take_if(|pending| pending.id == 3);
    assert!(ipc::take(&mut slot, 3, now).is_err());
    // 10분이 지나면 버린다.
    slot = Some(ipc::Pending { id: 4, at: now, checked: bundle() });
    assert!(ipc::take(&mut slot, 4, now + Duration::from_secs(601)).is_err() && slot.is_none());
}

#[test]
fn later_named_backups_never_remove_the_backup_of_a_failed_import() {
    let (_a, source) = env();
    let keys = FakeKeys::default();
    seed(&source, &keys);
    let out = exported(&source, &keys);
    let (_b, target) = env();
    for at in 0..5 { std::fs::create_dir_all(target.config.join(format!("backup-29991231-00000{at}-000"))).unwrap(); }
    write(&target, Root::Home, "AGENTS.md", "기존 지침");
    let checked = checked(&out);
    let error = apply(&target, &checked, true, &FakeKeys::default(), &|step| if step == Step::Secrets { Err("주입한 실패".into()) } else { Ok(()) });
    assert_eq!(error.err().as_deref(), Some("주입한 실패"));
    assert_eq!(read(&target, Root::Home, "AGENTS.md").as_deref(), Some("기존 지침"));
    // 성공하면 이번 백업은 남고 이름이 늦은 다른 백업 중 넷만 남는다.
    let done = apply(&target, &checked, true, &FakeKeys::default(), &|_| Ok(())).unwrap();
    assert!(target.config.join(&done.backup).is_dir());
    assert!(!target.config.join("backup-29991231-000000-000").exists() && target.config.join("backup-29991231-000004-000").is_dir());
}

#[test]
fn only_the_five_newest_backup_folders_are_kept() {
    let (_a, dirs) = env();
    for at in 0..7 { std::fs::create_dir_all(dirs.config.join(format!("backup-20260101-00000{at}-000"))).unwrap(); }
    std::fs::create_dir_all(dirs.config.join("backup-mine")).unwrap();
    write(&dirs, Root::Home, "AGENTS.md", "지침");
    let made = backup(&dirs, &[File { root: Root::Home, path: "AGENTS.md".into(), data: String::new() }]).unwrap();
    prune_backups(&dirs.config, &made.name());
    let mut names: Vec<String> = std::fs::read_dir(&dirs.config).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("backup-")).collect();
    names.sort();
    assert_eq!(names.len(), 6, "{names:?}");
    assert!(names.contains(&"backup-mine".into()) && !names.contains(&"backup-20260101-000002-000".into()));
}
