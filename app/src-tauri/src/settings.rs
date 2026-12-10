//! 전역 환경설정 `~/.zxt/settings.json`이다.
//! 파일에는 사용자가 바꾼 값만 둔다. 기본값은 화면이 채우고, 모르는 필드는 그대로 보존한다.

use std::{fs, io::{self, Write}, path::{Path, PathBuf}, sync::Mutex};

use serde_json::{Map, Value};
use tauri::{Emitter, Webview};

const FILE: &str = "settings.json";
const DAMAGED: &str = "settings.bad.json";
const CHANGED: &str = "settings-changed";

pub(crate) type Settings = Map<String, Value>;

// 읽기도 손상 파일을 옮기므로 같은 잠금 아래에서 한다.
static LOCK: Mutex<()> = Mutex::new(());

fn file_error(error: io::Error) -> String { format!("설정 파일: {error}") }

/// 객체가 아닌 JSON은 `settings.bad.json`으로 옮기고 빈 설정(모두 기본값)으로 시작한다.
fn read(home: &Path) -> Result<Settings, String> {
    let path = home.join(FILE);
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(file_error(error)),
    };
    match serde_json::from_slice(&contents) {
        Ok(Value::Object(settings)) => Ok(settings),
        _ => {
            fs::rename(&path, home.join(DAMAGED)).map_err(file_error)?;
            Ok(Map::new())
        }
    }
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

/// JSON Merge Patch(RFC 7386)다. `null`은 키를 지워 기본값으로 되돌리고, 비게 된 객체도 지운다.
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

pub(crate) fn load(home: &Path) -> Result<Settings, String> {
    let _lock = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    read(home)
}

pub(crate) fn update(home: &Path, patch: Settings) -> Result<Settings, String> {
    let _lock = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut settings = read(home)?;
    merge(&mut settings, patch);
    write(home, &settings).map_err(file_error)?;
    Ok(settings)
}

fn home() -> Result<PathBuf, String> {
    crate::home::zxt_home().ok_or_else(|| "홈 디렉터리를 찾을 수 없습니다".into())
}

#[tauri::command]
pub(crate) async fn settings_get() -> Result<Settings, String> {
    load(&home()?)
}

#[tauri::command]
pub(crate) async fn settings_update(webview: Webview, patch: Settings) -> Result<Settings, String> {
    let settings = update(&home()?, patch)?;
    let _ = webview.emit(CHANGED, &settings);
    Ok(settings)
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
        let saved = update(dir.path(), object(json!({"terminal": {"fontSize": 16}}))).unwrap();
        let expected = json!({"profiles": {"a": {"appearance": {"fontSize": 18}}}, "terminal": {"fontSize": 16, "future": true}});
        assert_eq!(Value::Object(saved), expected);
        assert_eq!(Value::Object(load(dir.path()).unwrap()), expected);
        assert!(!dir.path().join(format!("{FILE}.tmp")).exists());
    }

    #[test]
    fn damaged_file_moves_to_bad_and_defaults_are_used() {
        let dir = TestDir::new();
        for damaged in ["{\"terminal\":", "[1,2]"] {
            fs::write(dir.path().join(FILE), damaged).unwrap();
            assert!(load(dir.path()).unwrap().is_empty());
            assert_eq!(fs::read_to_string(dir.path().join(DAMAGED)).unwrap(), damaged);
            assert!(!dir.path().join(FILE).exists());
        }
    }

    #[test]
    fn resetting_a_field_deletes_its_key() {
        let dir = TestDir::new();
        update(dir.path(), object(json!({"terminal": {"fontSize": 18, "cursorBlink": true}, "other": 1}))).unwrap();
        update(dir.path(), object(json!({"terminal": {"fontSize": null}}))).unwrap();
        assert_eq!(Value::Object(load(dir.path()).unwrap()), json!({"terminal": {"cursorBlink": true}, "other": 1}));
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
        assert!(load(&home).unwrap().is_empty());
        update(&home, object(json!({"terminal": {"fontSize": 20}}))).unwrap();
        assert!(home.join(FILE).is_file());
    }
}
