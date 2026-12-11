//! MCP 클라이언트다. `~/.zxt/mcp.json`의 서버를 첫 에이전트 턴에서 시작하고, 도구를 `mcp__<서버>__<도구>`로 모델에 준다.
//! 도구 호출은 에이전트의 권한 판정(기본 ask)과 카드를 거친다. 결과는 `<untrusted_tool_result>`로 감싼다.

pub(crate) mod client;
pub(crate) mod config;

use std::sync::LazyLock;

use serde::Serialize;

pub(crate) use client::Manager;

static MANAGER: LazyLock<Manager> = LazyLock::new(Manager::default);

pub(crate) fn manager() -> &'static Manager {
    &MANAGER
}

/// 설정 화면의 MCP 상태다.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Overview {
    servers: Vec<client::Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// 가져오기로 더한 서버 이름이다.
    #[serde(skip_serializing_if = "Option::is_none")]
    imported: Option<Vec<String>>,
}

async fn overview() -> Overview {
    let (servers, error) = manager().statuses().await;
    Overview { servers, error, imported: None }
}

#[tauri::command]
pub(crate) async fn ai_mcp_status() -> Result<Overview, String> {
    // 화면을 열 때 설정을 다시 읽어 목록을 맞춘다. 서버 시작과 확인 창은 에이전트 턴에서만 한다.
    if let Some(home) = crate::home::zxt_home() { manager().refresh(&home).await; }
    Ok(overview().await)
}

/// 서버를 끝낸다. 다음 에이전트 턴에서 다시 시작한다.
#[tauri::command]
pub(crate) async fn ai_mcp_restart(name: String) -> Result<Overview, String> {
    manager().restart(&name).await;
    Ok(overview().await)
}

/// `~/.zxt/mcp.json`을 OS의 여는 프로그램으로 연다. 없으면 빈 설정으로 만든다.
#[tauri::command]
pub(crate) async fn ai_mcp_open() -> Result<(), String> {
    let home = crate::home::zxt_home().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let path = tokio::task::spawn_blocking(move || -> Result<std::path::PathBuf, String> {
        std::fs::create_dir_all(&home).map_err(|error| error.to_string())?;
        let path = home.join(config::FILE);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(mut file) => std::io::Write::write_all(&mut file, b"{\n  \"mcpServers\": {}\n}\n").map_err(|error| error.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) { Ok(path) } else { Err("mcp.json이 일반 파일이 아님".into()) }
    }).await.map_err(|error| error.to_string())??;
    crate::home::open_with_os(path.as_os_str()).map_err(|error| format!("파일 열기: {error}"))
}

/// 고른 JSON 파일(Claude Code `.mcp.json` 등)의 `mcpServers`를 `~/.zxt/mcp.json`에 더한다. 같은 이름은 덮어쓰지 않는다.
#[tauri::command]
pub(crate) async fn ai_mcp_import(window: tauri::Window) -> Result<Overview, String> {
    let picked = rfd::AsyncFileDialog::new().set_parent(&window).set_title("MCP 설정 가져오기").add_filter("JSON", &["json"]).pick_file().await;
    let Some(file) = picked else { return Ok(overview().await) };
    let home = crate::home::zxt_home().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let source = file.path().to_owned();
    let target = home.clone();
    let added = tokio::task::spawn_blocking(move || import(&target, &source)).await.map_err(|error| error.to_string())??;
    manager().refresh(&home).await;
    Ok(Overview { imported: Some(added), ..overview().await })
}

/// 가져온 서버 이름 목록이다.
pub(crate) fn import(home: &std::path::Path, source: &std::path::Path) -> Result<Vec<String>, String> {
    use serde_json::{Map, Value};
    let meta = std::fs::metadata(source).map_err(|error| error.to_string())?;
    if !meta.is_file() || meta.len() > 1 << 20 { return Err("가져올 파일 오류".into()); }
    let text = std::fs::read_to_string(source).map_err(|error| error.to_string())?;
    let incoming: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| "JSON 형식 오류".to_string())?;
    let incoming = incoming.get("mcpServers").and_then(Value::as_object).ok_or("mcpServers 없음")?.clone();
    std::fs::create_dir_all(home).map_err(|error| error.to_string())?;
    let path = home.join(config::FILE);
    let mut current: Map<String, Value> = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| "mcp.json 형식 오류".to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error.to_string()),
    };
    let servers = current.entry("mcpServers").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or("mcp.json 형식 오류")?;
    let mut added = Vec::new();
    for (name, entry) in incoming {
        if servers.contains_key(&name) { continue; }
        servers.insert(name.clone(), entry);
        added.push(name);
    }
    let temp = home.join(format!("{}.tmp", config::FILE));
    config::write_private(&temp, &serde_json::to_vec_pretty(&current).map_err(|error| error.to_string())?).map_err(|error| error.to_string())?;
    std::fs::rename(&temp, &path).map_err(|error| error.to_string())?;
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn import_adds_new_servers_without_overwriting_existing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let source = dir.path().join(".mcp.json");
        std::fs::write(&source, json!({ "mcpServers": { "a": { "command": "new" }, "b": { "type": "http", "url": "https://b.test" } } }).to_string()).unwrap();
        assert_eq!(import(&home, &source).unwrap(), ["a", "b"]);
        std::fs::write(&source, json!({ "mcpServers": { "a": { "command": "other" }, "c": { "command": "c" } } }).to_string()).unwrap();
        assert_eq!(import(&home, &source).unwrap(), ["c"]);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.join(config::FILE)).unwrap()).unwrap();
        assert_eq!(saved["mcpServers"]["a"]["command"], "new");
        assert_eq!(config::load(&home).unwrap().len(), 3);
        std::fs::write(&source, "{}").unwrap();
        assert!(import(&home, &source).is_err());
    }

    #[test]
    fn mcp_commands_allow_only_the_local_main_webview() {
        use tauri::ipc::Origin;
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let acl = context.runtime_authority_mut();
        let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
        for command in ["ai_mcp_status", "ai_mcp_restart", "ai_mcp_open", "ai_mcp_import"] {
            assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some(), "{command}");
            assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none(), "{command}");
            assert!(acl.resolve_access(command, "main", "main", &remote).is_none(), "{command}");
        }
    }
}
