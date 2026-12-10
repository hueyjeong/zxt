//! AI 대화 저장이다. 대화마다 `app_config_dir/conversations/<uuid>.json`에 메시지, 명령 카드, 제목, 모델, 시각을 둔다.
//! 메시지에는 도구 출력과 화면 텍스트가 평문으로 들어간다(원칙 3의 예외). 모델 키·자격 정보는 `History`에 없으므로 들어가지 않는다.
//! 턴이 끝날 때와 카드 상태가 바뀔 때 임시 파일에 끝까지 쓴 뒤 바꿔 넣는다. Unix는 0600이고 Windows는 앱 설정 폴더의 ACL을 상속한다.

use std::{fs, io::{self, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{SystemTime, UNIX_EPOCH}};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Manager, Webview};

use super::{Event, History, Result, STALE};
use crate::ai::providers::{Message, Part, Role};

const DIR: &str = "conversations";
const VERSION: u32 = 1;
const TITLE: usize = 40;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Saved {
    version: u32,
    id: String,
    title: String,
    provider_id: Option<String>,
    model: String,
    created: u64,
    updated: u64,
    messages: Vec<Message>,
    previous: Option<String>,
    calls: u64,
    /// 호출마다 마지막 카드 이벤트와, 그 카드가 속한 턴(보이는 사용자 메시지 순번, 1부터)이다.
    cards: Vec<Card>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Card { turn: usize, event: Value }

pub(crate) type Shared = Arc<Mutex<Saved>>;

/// 목록 항목이다.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary { id: String, title: String, updated: u64 }

/// 다시 열 때 화면에 보일 순서다. 도구 호출·결과만 있는 메시지는 빼고 카드는 그 턴의 사용자 메시지 바로 뒤에 둔다.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Item { Message { role: Role, content: String }, Card { card: Value } }

#[derive(Debug, Serialize)]
pub(crate) struct View { id: String, title: String, items: Vec<Item> }

/// 프런트가 만든 UUID만 받는다. 소문자 하이픈 형식이어야 파일 이름으로 쓴다.
pub(crate) fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id)
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64) }

fn path(config: &Path, id: &str) -> PathBuf { config.join(DIR).join(format!("{id}.json")) }

fn text(parts: &[Part]) -> String {
    parts.iter().filter_map(|part| match part { Part::Text(text) => Some(text.as_str()), _ => None }).collect::<Vec<_>>().join("\n")
}

/// 보이는 사용자 메시지 수다. 도구 결과만 담은 사용자 메시지는 세지 않는다.
fn user_turns(messages: &[Message]) -> usize {
    messages.iter().filter(|m| m.role == Role::User && m.parts.iter().any(|p| matches!(p, Part::Text(_)))).count()
}

impl Saved {
    fn new(id: &str) -> Self { Self { version: VERSION, id: id.into(), created: now(), ..Self::default() } }

    /// 저장 당시 결정이나 실행을 기다리던 카드는 이어 갈 수 없으므로 중단됨으로 바꾼다.
    fn interrupt(&mut self) {
        for card in &mut self.cards {
            if matches!(card.event["status"].as_str(), Some("pending" | "queued" | "running")) { card.event["status"] = "cancelled".into(); }
        }
    }

    /// 카드 이벤트면 기록하고 참이다.
    fn note(&mut self, event: &Event) -> bool {
        let Event::Command { call_id, .. } = event else { return false };
        let Ok(value) = serde_json::to_value(event) else { return false };
        let turn = user_turns(&self.messages) + 1;
        match self.cards.iter_mut().find(|card| card.event["callId"].as_str() == Some(call_id)) {
            Some(card) => card.event = value,
            None => self.cards.push(Card { turn, event: value }),
        }
        self.updated = now();
        true
    }

    fn record(&mut self, history: &History, provider_id: Option<String>, model: String) {
        self.messages = history.messages.clone();
        self.previous = history.previous.clone();
        self.calls = history.calls;
        self.provider_id = provider_id;
        self.model = model;
        self.updated = now();
        if self.title.is_empty() && let Some(first) = self.messages.iter().find(|m| m.role == Role::User).map(|m| text(&m.parts)) {
            self.title = first.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(TITLE).collect();
        }
    }

    pub(crate) fn view(&self) -> View {
        let mut items = Vec::new();
        let mut turn = 0;
        let mut cards = self.cards.iter().peekable();
        for message in &self.messages {
            let content = text(&message.parts);
            if content.trim().is_empty() { continue; }
            items.push(Item::Message { role: message.role, content });
            if message.role == Role::User {
                turn += 1;
                while let Some(card) = cards.next_if(|card| card.turn <= turn) { items.push(Item::Card { card: card.event.clone() }); }
            }
        }
        items.extend(cards.map(|card| Item::Card { card: card.event.clone() }));
        View { id: self.id.clone(), title: self.title.clone(), items }
    }
}

/// 없으면 `None`이다. 읽을 수 없는 파일은 `<uuid>.json.bad`로 옮기고 `None`이다.
fn read(config: &Path, id: &str) -> io::Result<Option<Saved>> {
    let file = path(config, id);
    let bytes = match fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match serde_json::from_slice::<Saved>(&bytes) {
        Ok(mut saved) if saved.version == VERSION && saved.id == id => { saved.interrupt(); Ok(Some(saved)) }
        _ => { fs::rename(&file, file.with_extension("json.bad"))?; Ok(None) }
    }
}

fn write(config: &Path, saved: &Saved) -> io::Result<()> {
    let directory = config.join(DIR);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700).create(&directory)?;
    #[cfg(not(unix))]
    fs::create_dir_all(&directory)?;
    let destination = path(config, &saved.id);
    let temporary = destination.with_extension("json.tmp");
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut output = options.open(&temporary)?;
        output.write_all(&serde_json::to_vec(saved)?)?;
        output.sync_all()?;
        drop(output);
        fs::rename(&temporary, &destination)
    })();
    if result.is_err() { let _ = fs::remove_file(&temporary); }
    result
}

/// 최근에 바뀐 순서다. 읽을 수 없는 파일은 목록에서 빠지고 `.bad`로 옮긴다.
pub(crate) fn list(config: &Path) -> io::Result<Vec<Summary>> {
    let entries = match fs::read_dir(config.join(DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut summaries = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let Some(id) = entry.file_name().to_str().and_then(|name| name.strip_suffix(".json")).filter(|id| valid_id(id)).map(str::to_owned) else { continue };
        if let Some(saved) = read(config, &id)? { summaries.push(Summary { id, title: saved.title, updated: saved.updated }); }
    }
    summaries.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    Ok(summaries)
}

pub(crate) fn delete(config: &Path, id: &str) -> io::Result<()> {
    match fs::remove_file(path(config, id)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

// 쓰기는 항상 그 시점의 최신 상태를 직렬화하므로 늦게 끝난 쓰기가 앞선 내용으로 덮지 않는다.
static WRITE: Mutex<()> = Mutex::new(());

fn persist(shared: &Shared, config: &Path) {
    let (shared, config) = (shared.clone(), config.to_owned());
    tauri::async_runtime::spawn_blocking(move || {
        let _write = WRITE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = shared.lock().unwrap().clone();
        if !saved.messages.is_empty() || !saved.cards.is_empty() { let _ = write(&config, &saved); }
    });
}

/// 턴을 시작할 때 대화 저장을 붙인다. 이 슬롯의 첫 턴이면 파일에서 `History`를 복원한다. 다른 대화의 UUID면 거부한다.
pub(super) async fn attach(history: &mut History, config: &Path, id: &str) -> Result<Shared> {
    if let Some(shared) = &history.saved {
        return if shared.lock().unwrap().id == id { Ok(shared.clone()) } else { Err(STALE.into()) };
    }
    let (directory, owned) = (config.to_owned(), id.to_owned());
    let loaded = tauri::async_runtime::spawn_blocking(move || read(&directory, &owned)).await
        .map_err(|error| error.to_string())?.map_err(|error| format!("대화 파일: {error}"))?;
    let saved = match loaded {
        Some(saved) if history.messages.is_empty() => {
            history.messages = saved.messages.clone();
            history.previous = saved.previous.clone();
            history.calls = history.calls.max(saved.calls);
            saved
        }
        _ => Saved::new(id),
    };
    let shared = Arc::new(Mutex::new(saved));
    history.saved = Some(shared.clone());
    Ok(shared)
}

/// 명령 카드 이벤트를 호출 ID마다 마지막 상태로 기록한다.
pub(super) fn observe(shared: Option<&Shared>, config: Option<&Path>, event: &Event) {
    let (Some(shared), Some(config)) = (shared, config) else { return };
    if shared.lock().unwrap().note(event) { persist(shared, config); }
}

/// 턴이 끝나면 대화 기록과 모델을 옮겨 쓴다. 실패한 턴은 되돌린 뒤의 기록이 들어간다.
pub(super) fn finish(shared: &Shared, config: &Path, history: &History, provider_id: Option<String>, model: String) {
    shared.lock().unwrap().record(history, provider_id, model);
    persist(shared, config);
}

fn config(webview: &Webview) -> Result<PathBuf> {
    webview.path().app_config_dir().map_err(|_| "앱 설정 디렉터리를 찾을 수 없습니다".into())
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?.map_err(|error| format!("대화 파일: {error}"))
}

#[tauri::command]
pub(crate) async fn ai_conversations_list(webview: Webview) -> Result<Vec<Summary>> {
    let config = config(&webview)?;
    blocking(move || list(&config)).await
}

#[tauri::command]
pub(crate) async fn ai_conversation_open(webview: Webview, id: String) -> Result<View> {
    if !valid_id(&id) { return Err(super::INVALID.into()); }
    let config = config(&webview)?;
    blocking(move || read(&config, &id)).await?.map(|saved| saved.view()).ok_or_else(|| "대화가 없습니다".into())
}

#[tauri::command]
pub(crate) async fn ai_conversation_delete(webview: Webview, id: String) -> Result<()> {
    if !valid_id(&id) { return Err(super::INVALID.into()); }
    let config = config(&webview)?;
    blocking(move || delete(&config, &id)).await
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
