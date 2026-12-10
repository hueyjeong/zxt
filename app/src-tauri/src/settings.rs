//! 전역 환경설정 `~/.zxt/settings.json`이다.
//! 파일에는 사용자가 바꾼 값만 둔다. 기본값은 화면이 채우고, 모르는 필드는 그대로 보존한다.

use std::{fs, io::{self, Write}, path::{Path, PathBuf}, sync::Mutex, time::{SystemTime, UNIX_EPOCH}};

use serde::Serialize;
use serde_json::{Map, Value};
use tauri::{Emitter, Webview};

const FILE: &str = "settings.json";
const CHANGED: &str = "settings-changed";

pub(crate) type Settings = Map<String, Value>;

/// 읽은 설정이다. 손상 파일을 옮겼으면 옮긴 파일 이름을 함께 알린다.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Loaded {
    pub(crate) settings: Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) damaged: Option<String>,
}

// 읽기도 손상 파일을 옮기므로 같은 잠금 아래에서 한다.
static LOCK: Mutex<()> = Mutex::new(());

fn file_error(error: io::Error) -> String { format!("설정 파일: {error}") }

/// UTF-8 BOM은 떼고 읽는다. 객체가 아닌 JSON은 기존 백업을 덮어쓰지 않는 `settings.bad-<밀리초>.json`으로 옮기고
/// 빈 설정(모두 기본값)으로 시작한다.
fn read(home: &Path) -> Result<Loaded, String> {
    let path = home.join(FILE);
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Loaded { settings: Map::new(), damaged: None }),
        Err(error) => return Err(file_error(error)),
    };
    if let Ok(Value::Object(settings)) = serde_json::from_slice(contents.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&contents)) {
        return Ok(Loaded { settings, damaged: None });
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis());
    // 같은 잠금 아래에서만 옮기므로 이름을 고른 뒤 다른 쓰기와 겹치지 않는다.
    let name = (0..).map(|n| if n == 0 { format!("settings.bad-{stamp}.json") } else { format!("settings.bad-{stamp}-{n}.json") })
        .find(|name| !home.join(name).exists()).expect("빈 백업 이름");
    fs::rename(&path, home.join(&name)).map_err(file_error)?;
    Ok(Loaded { settings: Map::new(), damaged: Some(name) })
}

/// 임시 파일에 끝까지 쓴 뒤 바꿔 넣는다.
fn write(home: &Path, settings: &Settings) -> io::Result<()> {
    fs::create_dir_all(home)?;
    let temporary = home.join(format!("{FILE}.tmp"));
    let result = (|| {
        let mut output = fs::File::create(&temporary)?;
        output.write_all(&serde_json::to_vec_pretty(settings)?)?;
        output.sync_all()?;
        drop(output);
        fs::rename(&temporary, home.join(FILE))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// RFC 7386 변형이다. `null`은 키를 지워 기본값으로 되돌리고, 그 결과 비게 된 객체도 지운다.
fn merge(target: &mut Settings, patch: Settings) {
    for (key, value) in patch {
        match value {
            Value::Null => { target.remove(&key); }
            Value::Object(patch) => {
                let mut child = match target.remove(&key) { Some(Value::Object(child)) => child, _ => Map::new() };
                merge(&mut child, patch);
                if !child.is_empty() { target.insert(key, Value::Object(child)); }
            }
            value => { target.insert(key, value); }
        }
    }
}

pub(crate) fn load(home: &Path) -> Result<Loaded, String> {
    let _lock = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    read(home)
}

pub(crate) fn update(home: &Path, patch: Settings) -> Result<Loaded, String> {
    let _lock = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut loaded = read(home)?;
    merge(&mut loaded.settings, patch);
    write(home, &loaded.settings).map_err(file_error)?;
    Ok(loaded)
}

fn home() -> Result<PathBuf, String> {
    crate::home::zxt_home().ok_or_else(|| "홈 디렉터리를 찾을 수 없습니다".into())
}

#[tauri::command]
pub(crate) async fn settings_get(webview: Webview) -> Result<Loaded, String> {
    let loaded = load(&home()?)?;
    if loaded.damaged.is_some() { let _ = webview.emit(CHANGED, &loaded); }
    Ok(loaded)
}

#[tauri::command]
pub(crate) async fn settings_update(webview: Webview, patch: Settings) -> Result<Loaded, String> {
    let loaded = update(&home()?, patch)?;
    let _ = webview.emit(CHANGED, &loaded);
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::tests::TestDir;
    use serde_json::json;

    fn object(value: Value) -> Settings {
        let Value::Object(map) = value else { panic!("객체가 아님") };
        map
    }

    #[test]
    fn unknown_fields_survive_an_update_round_trip() {
        let dir = TestDir::new();
        fs::write(dir.path().join(FILE), r#"{"profiles":{"a":{"appearance":{"fontSize":18}}},"terminal":{"fontSize":12,"future":true}}"#).unwrap();
        let saved = update(dir.path(), object(json!({"terminal": {"fontSize": 16}}))).unwrap().settings;
        let expected = json!({"profiles": {"a": {"appearance": {"fontSize": 18}}}, "terminal": {"fontSize": 16, "future": true}});
        assert_eq!(Value::Object(saved), expected);
        assert_eq!(Value::Object(load(dir.path()).unwrap().settings), expected);
        assert!(!dir.path().join(format!("{FILE}.tmp")).exists());
    }

    #[test]
    fn damaged_files_move_to_new_backups_and_defaults_are_used() {
        let dir = TestDir::new();
        let mut backups = Vec::new();
        for damaged in ["{\"terminal\":", "[1,2]"] {
            fs::write(dir.path().join(FILE), damaged).unwrap();
            let loaded = load(dir.path()).unwrap();
            assert!(loaded.settings.is_empty());
            let name = loaded.damaged.unwrap();
            assert!(name.starts_with("settings.bad-") && name.ends_with(".json"), "{name}");
            assert!(!dir.path().join(FILE).exists());
            assert!(load(dir.path()).unwrap().damaged.is_none());
            backups.push((name, damaged));
        }
        // 손상이 이어져도 첫 원본이 남는다.
        assert_ne!(backups[0].0, backups[1].0);
        for (name, damaged) in backups {
            assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), damaged);
        }
    }

    #[test]
    fn utf8_bom_is_read_as_normal_settings() {
        let dir = TestDir::new();
        fs::write(dir.path().join(FILE), b"\xEF\xBB\xBF{\"terminal\":{\"fontSize\":18}}").unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.damaged, None);
        assert_eq!(Value::Object(loaded.settings), json!({"terminal": {"fontSize": 18}}));
        assert!(dir.path().join(FILE).exists());
    }

    #[test]
    fn resetting_a_field_deletes_its_key() {
        let dir = TestDir::new();
        update(dir.path(), object(json!({"terminal": {"fontSize": 18, "cursorBlink": true}, "other": 1}))).unwrap();
        update(dir.path(), object(json!({"terminal": {"fontSize": null}}))).unwrap();
        assert_eq!(Value::Object(load(dir.path()).unwrap().settings), json!({"terminal": {"cursorBlink": true}, "other": 1}));
        update(dir.path(), object(json!({"terminal": {"cursorBlink": null}}))).unwrap();
        let text = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"other": 1}));
    }

    #[test]
    fn settings_commands_are_registered_in_build_and_capabilities() {
        let build = include_str!("../build.rs");
        let capabilities = include_str!("../capabilities/settings.json");
        for command in ["settings_get", "settings_update"] {
            assert!(build.contains(&format!("\"{command}\"")), "{command}");
            assert!(capabilities.contains(&format!("\"allow-{}\"", command.replace('_', "-"))), "{command}");
        }
    }

    #[test]
    fn missing_home_starts_from_defaults_and_is_created_on_save() {
        let dir = TestDir::new();
        let home = dir.path().join(".zxt");
        assert!(load(&home).unwrap().settings.is_empty());
        update(&home, object(json!({"terminal": {"fontSize": 20}}))).unwrap();
        assert!(home.join(FILE).is_file());
    }
}
