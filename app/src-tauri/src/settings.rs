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

/// 잠금 안에서 읽고 고쳐 쓴다. 읽은 값에 더하는 갱신(배열 추가 등)이 동시 쓰기에 지워지지 않는다.
pub(crate) fn edit(home: &Path, change: impl FnOnce(&mut Settings)) -> Result<Loaded, String> {
    let _lock = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut loaded = read(home)?;
    change(&mut loaded.settings);
    write(home, &loaded.settings).map_err(file_error)?;
    Ok(loaded)
}

// 파일 읽기·쓰기는 비동기 작업 스레드를 막지 않게 블로킹 스레드에서 한다.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

fn home() -> Result<PathBuf, String> {
    crate::home::zxt_home().ok_or_else(|| "홈 디렉터리를 찾을 수 없습니다".into())
}

#[tauri::command]
pub(crate) async fn settings_get(webview: Webview) -> Result<Loaded, String> {
    let loaded = blocking(|| load(&home()?)).await?;
    if loaded.damaged.is_some() { let _ = webview.emit(CHANGED, &loaded); }
    Ok(loaded)
}

const THEME_LIMIT: u64 = 1 << 20;
const THEME_COUNT: usize = 100;

/// `~/.zxt/themes`의 `.json` 파일이다. 읽지 못한 파일은 `text` 대신 `error`가 있다.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct ThemeFile {
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// 이름순으로 최대 100개, 파일마다 1 MiB까지 읽는다. 폴더가 없으면 빈 목록이다.
pub(crate) fn themes(home: &Path) -> Result<Vec<ThemeFile>, String> {
    let entries = match fs::read_dir(home.join("themes")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("테마 폴더: {error}")),
    };
    let mut files: Vec<_> = entries.filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok().map(|name| (name, entry.path())))
        .filter(|(name, _)| name.to_ascii_lowercase().ends_with(".json"))
        .collect();
    files.sort();
    let skipped = files.len().saturating_sub(THEME_COUNT);
    files.truncate(THEME_COUNT);
    let mut listed: Vec<_> = files.into_iter().map(|(file, path)| {
        let text = fs::metadata(&path).map_err(|error| error.to_string())
            .and_then(|metadata| if metadata.len() > THEME_LIMIT { Err("1 MiB 초과".into()) } else { Ok(()) })
            .and_then(|()| fs::read_to_string(&path).map_err(|error| error.to_string()));
        match text {
            Ok(text) => ThemeFile { file, text: Some(text), error: None },
            Err(error) => ThemeFile { file, text: None, error: Some(error) },
        }
    }).collect();
    if skipped > 0 {
        listed.push(ThemeFile { file: format!("{skipped}개 파일"), text: None, error: Some(format!("테마는 {THEME_COUNT}개까지 읽음")) });
    }
    Ok(listed)
}

#[tauri::command]
pub(crate) async fn settings_themes() -> Result<Vec<ThemeFile>, String> {
    blocking(|| themes(&home()?)).await
}

#[tauri::command]
pub(crate) async fn settings_update(webview: Webview, patch: Settings) -> Result<Loaded, String> {
    let loaded = blocking(move || update(&home()?, patch)).await?;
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
        for command in ["settings_get", "settings_update", "settings_themes"] {
            assert!(build.contains(&format!("\"{command}\"")), "{command}");
            assert!(capabilities.contains(&format!("\"allow-{}\"", command.replace('_', "-"))), "{command}");
        }
    }

    #[test]
    fn themes_list_only_readable_json_files_by_name() {
        let dir = TestDir::new();
        assert_eq!(themes(dir.path()).unwrap(), Vec::new());
        let folder = dir.path().join("themes");
        fs::create_dir_all(folder.join("nested.json")).unwrap();
        fs::write(folder.join("b.JSON"), "{}").unwrap();
        fs::write(folder.join("a.json"), "{\"name\":\"A\"}").unwrap();
        fs::write(folder.join("note.txt"), "x").unwrap();
        fs::write(folder.join("big.json"), vec![b' '; (THEME_LIMIT + 1) as usize]).unwrap();
        let listed = themes(dir.path()).unwrap();
        assert_eq!(listed.iter().map(|theme| theme.file.as_str()).collect::<Vec<_>>(), ["a.json", "b.JSON", "big.json"]);
        assert_eq!(listed[0].text.as_deref(), Some("{\"name\":\"A\"}"));
        assert!(listed[2].text.is_none() && listed[2].error.is_some());
    }

    #[test]
    fn forgetting_one_target_keeps_other_profiles() {
        let dir = TestDir::new();
        update(dir.path(), object(json!({"profiles": {
            "gone": {"appearance": {"fontSize": 18}, "vaultItem": "x"},
            "kept": {"appearance": {"theme": "zxt-light"}, "vaultItem": "y"},
        }}))).unwrap();
        let saved = update(dir.path(), object(json!({"profiles": {"gone": null}}))).unwrap().settings;
        assert_eq!(Value::Object(saved), json!({"profiles": {"kept": {"appearance": {"theme": "zxt-light"}, "vaultItem": "y"}}}));
    }

    #[test]
    fn themes_beyond_the_limit_are_reported_in_one_entry() {
        let dir = TestDir::new();
        let folder = dir.path().join("themes");
        fs::create_dir_all(&folder).unwrap();
        for n in 0..THEME_COUNT + 3 { fs::write(folder.join(format!("t{n:03}.json")), "{}").unwrap(); }
        let listed = themes(dir.path()).unwrap();
        assert_eq!(listed.len(), THEME_COUNT + 1);
        assert_eq!(listed[THEME_COUNT], ThemeFile { file: "3개 파일".into(), text: None, error: Some("테마는 100개까지 읽음".into()) });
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
