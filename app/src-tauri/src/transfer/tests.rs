use std::{collections::{BTreeSet, HashMap}, sync::Mutex};

use serde_json::{Value, json};

use super::*;

/// 시험용 자격 증명 저장소다.
#[derive(Default)]
struct FakeKeys(Mutex<HashMap<(Kind, String), Vec<u8>>>);

impl Keys for FakeKeys {
    fn read(&self, kind: Kind, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(self.0.lock().unwrap().get(&(kind, name.to_owned())).map(|value| Zeroizing::new(value.clone())))
    }
    fn write(&self, kind: Kind, name: &str, value: &[u8]) -> Result<(), String> {
        self.0.lock().unwrap().insert((kind, name.to_owned()), value.to_vec());
        Ok(())
    }
    fn delete(&self, kind: Kind, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(&(kind, name.to_owned()));
        Ok(())
    }
}

impl FakeKeys {
    fn values(&self) -> HashMap<(Kind, String), Vec<u8>> { self.0.lock().unwrap().clone() }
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
    write(dirs, Root::Home, "settings.json", &json!({"permissions": {"mode": "fullAuto", "allow": [{"pattern": "run:ls *", "target": "*"}]}, "fontSize": 14}).to_string());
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
        .as_array().unwrap().iter().map(|entry| entry["profile"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&target), ids(&source));
    assert_eq!(fresh.values(), keys.values());
    for (root, path) in [(Root::Home, "skills/deploy/SKILL.md"), (Root::Home, "AGENTS.md"), (Root::Home, "themes/night.json"), (Root::Home, "mcp.json"), (Root::Config, "conversations/c1.json")] {
        assert_eq!(read(&target, root, path), read(&source, root, path), "{path}");
    }
    // 가져온 터널은 다시 승인해야 시작된다.
    let tunnels = tunnels::load(&target.config).unwrap();
    assert_eq!((tunnels.len(), tunnels[0].approval.as_str(), tunnels[0].auto_start), (1, "", false));
    assert_eq!(ai::load(&target.config).unwrap().providers[0].id, PROVIDER);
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
fn a_password_shorter_than_twelve_characters_is_refused_when_secrets_are_included() {
    let (_a, dirs) = env();
    let keys = FakeKeys::default();
    seed(&dirs, &keys);
    assert!(export_encrypted(&dirs, &all(), &keys, "12345678901", Some(10)).is_err());
    assert!(export_encrypted(&dirs, &all(), &keys, "123456789012", Some(10)).is_ok());
    assert!(export_encrypted(&dirs, &plain_items(), &keys, "short", Some(10)).is_ok());
}

#[test]
fn escaping_paths_excluded_files_and_linked_folders_are_refused() {
    for path in ["../x", "skills/../x", "skills/./x", "/etc/passwd", "C:/x", "skills\\x\\SKILL.md", "skills//x", "skills", "ssh-trust/pin.known_hosts", "rdp-trust.json", "mcp-approved.json", "backup-1/connections.json"] {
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
    write(&target, Root::Home, "settings.json", &json!({"permissions": {"mode": "readAuto"}}).to_string());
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
