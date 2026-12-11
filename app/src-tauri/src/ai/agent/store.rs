//! AI 대화 저장이다. 대화마다 `app_config_dir/conversations/<uuid>.json`에 메시지, 화면 기록, 제목, 모델, 시각을 둔다.
//! 메시지에는 도구 출력과 화면 텍스트가 평문으로 들어간다(원칙 3의 예외). 모델 키·자격 정보는 `History`에 없으므로 들어가지 않는다.
//! 턴이 끝날 때와 카드 상태가 바뀔 때 임시 파일에 끝까지 쓴 뒤 바꿔 넣는다. Unix는 0600이고 Windows는 앱 설정 폴더의 ACL을 상속한다.

use std::{fs, io::{self, Read, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{SystemTime, UNIX_EPOCH}};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Manager, Webview};

use super::{Event, History, Result, STALE};
use crate::ai::providers::{Message, Part, Role};

const DIR: &str = "conversations";
const VERSION: u32 = 1;
const TITLE: usize = 40;
/// 파일 하나의 읽기 한도다. 카드 출력은 카드당 64 KB이고 메시지는 컨텍스트 창 크기를 넘지 않으므로 넉넉하다.
const MAX_FILE: u64 = 32 * 1024 * 1024;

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
    /// 모델에 보내는 정규화 기록이다. 압축되면 요약으로 바뀐다.
    messages: Vec<Message>,
    previous: Option<String>,
    calls: u64,
    /// 화면 기록이다. 압축과 무관하게 사용자 질문, 카드, 최종 답을 실시간 화면 순서로 쌓는다.
    #[serde(default)]
    items: Vec<Item>,
    /// 화면 기록이 없던 이전 형식의 카드다. 읽을 때 `items`로 옮긴다.
    #[serde(default, skip_serializing)]
    cards: Vec<Card>,
    /// 이번 턴 사용자 질문의 `items` 위치다. 실패한 턴은 질문을 지우고 카드는 남긴다.
    #[serde(skip)]
    mark: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Card { turn: usize, event: Value }

pub(crate) type Shared = Arc<Mutex<Saved>>;

/// 목록 항목이다.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary { id: String, title: String, model: String, updated: u64 }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

impl Saved {
    fn new(id: &str) -> Self { Self { version: VERSION, id: id.into(), created: now(), ..Self::default() } }

    /// 저장 당시 끝나지 않은 카드는 이어 갈 수 없다. 대기는 중단됨, 원격에서 실행 중이던 것은 종료 미확인이다.
    fn interrupt(&mut self) {
        for item in &mut self.items {
            let Item::Card { card } = item else { continue };
            match card["status"].as_str() {
                Some("pending" | "queued") => card["status"] = "cancelled".into(),
                // 메인 터미널 카드(`lastLine`이 있음)는 로컬이어도 셸 상태를 모른다.
                Some("running") => card["status"] = if card["remote"] == true || card.get("lastLine").is_some() { "unconfirmed" } else { "cancelled" }.into(),
                _ => {}
            }
        }
    }

    /// 이전 형식 파일의 화면 기록을 만든다. 압축 요약과 도구 호출만 있는 메시지는 빼고 카드는 그 턴의 질문 뒤에 둔다.
    fn upgrade(&mut self) {
        let cards = std::mem::take(&mut self.cards);
        if !self.items.is_empty() { return; }
        let mut turn = 0;
        let mut cards = cards.into_iter().peekable();
        for message in &self.messages {
            let content = text(&message.parts);
            if content.trim().is_empty() || content.starts_with(super::compaction::PREFIX) { continue; }
            self.items.push(Item::Message { role: message.role, content });
            if message.role == Role::User {
                turn += 1;
                while let Some(card) = cards.next_if(|card| card.turn <= turn) { self.items.push(Item::Card { card: card.event }); }
            }
        }
        self.items.extend(cards.map(|card| Item::Card { card: card.event }));
    }

    fn begin(&mut self, question: &str) {
        self.mark = Some(self.items.len());
        self.items.push(Item::Message { role: Role::User, content: question.into() });
    }

    /// 카드 이벤트면 화면 기록에 넣거나 바꾸고 참이다.
    fn note(&mut self, event: &Event) -> bool {
        let Event::Command { call_id, .. } = event else { return false };
        let Ok(value) = serde_json::to_value(event) else { return false };
        let found = self.items.iter_mut().rev().find_map(|item| match item {
            Item::Card { card } if card["callId"].as_str() == Some(call_id) => Some(card),
            _ => None,
        });
        match found {
            Some(card) => *card = value,
            None => self.items.push(Item::Card { card: value }),
        }
        self.updated = now();
        true
    }

    /// 턴 결과를 옮겨 쓴다. `reply`가 없으면 실패한 턴이라 이번 질문을 지운다.
    fn record(&mut self, history: &History, provider_id: Option<String>, model: String, reply: Option<&str>) {
        match (self.mark.take(), reply) {
            (_, Some(reply)) => self.items.push(Item::Message { role: Role::Assistant, content: reply.into() }),
            (Some(mark), None) if mark < self.items.len() => { self.items.remove(mark); }
            _ => {}
        }
        self.messages = history.messages.clone();
        self.previous = history.previous.clone();
        self.calls = history.calls;
        self.provider_id = provider_id;
        self.model = model;
        self.updated = now();
        let first = self.items.iter().find_map(|item| match item { Item::Message { role: Role::User, content } => Some(content), _ => None });
        if self.title.is_empty() && let Some(first) = first {
            self.title = first.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(TITLE).collect();
        }
    }

    pub(crate) fn view(&self) -> View { View { id: self.id.clone(), title: self.title.clone(), items: self.items.clone() } }
}

// 쓰기·읽기·삭제를 차례로 한다. 쓰기는 그 시점의 최신 상태를 직렬화하므로 늦게 끝난 쓰기가 앞선 내용으로 덮지 않는다.
static WRITE: Mutex<()> = Mutex::new(());
/// 이 실행에서 지운 대화다. 지운 뒤 끝난 쓰기가 파일을 되살리지 않게 한다.
static DELETED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn lock() -> std::sync::MutexGuard<'static, ()> { WRITE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

/// 없으면 `None`이다. 읽을 수 없는 파일은 `<uuid>.json.bad`로 옮기고 `None`이다. 한도를 넘는 파일은 오류다.
fn read(config: &Path, id: &str) -> io::Result<Option<Saved>> {
    let _lock = lock();
    let file = path(config, id);
    let mut bytes = Vec::new();
    match fs::File::open(&file) {
        Ok(opened) => { opened.take(MAX_FILE + 1).read_to_end(&mut bytes)?; }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    if bytes.len() as u64 > MAX_FILE { return Err(io::Error::other("대화 파일이 32 MiB를 넘습니다")); }
    match serde_json::from_slice::<Saved>(&bytes) {
        Ok(mut saved) if saved.version == VERSION && saved.id == id => { saved.upgrade(); saved.interrupt(); Ok(Some(saved)) }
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

fn save(shared: &Shared, config: &Path) -> io::Result<()> {
    let _lock = lock();
    let saved = shared.lock().unwrap().clone();
    if (saved.messages.is_empty() && saved.items.is_empty()) || DELETED.lock().unwrap().contains(&saved.id) { return Ok(()); }
    write(config, &saved)
}

/// 최근에 바뀐 순서다. 읽을 수 없는 파일은 그 파일만 건너뛴다.
pub(crate) fn list(config: &Path) -> io::Result<Vec<Summary>> {
    let entries = match fs::read_dir(config.join(DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut summaries = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let Some(id) = entry.file_name().to_str().and_then(|name| name.strip_suffix(".json")).filter(|id| valid_id(id)).map(str::to_owned) else { continue };
        if let Ok(Some(saved)) = read(config, &id) { summaries.push(Summary { id, title: saved.title, model: saved.model, updated: saved.updated }); }
    }
    summaries.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    Ok(summaries)
}

/// 손상 이동본과 임시 파일까지 지우고, 이 대화의 이후 쓰기를 막는다.
pub(crate) fn delete(config: &Path, id: &str) -> io::Result<()> {
    let _lock = lock();
    DELETED.lock().unwrap().push(id.to_owned());
    let file = path(config, id);
    for target in [file.clone(), file.with_extension("json.bad"), file.with_extension("json.tmp")] {
        match fs::remove_file(target) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// 턴을 시작할 때 대화 저장을 붙인다. 이 슬롯의 첫 턴이면 파일에서 `History`를 복원한다. 다른 대화의 UUID면 거부한다.
/// `question`이 있으면 화면 기록에 이번 질문을 넣는다.
pub(super) async fn attach(history: &mut History, config: &Path, id: &str, question: Option<&str>) -> Result<Shared> {
    let shared = match &history.saved {
        Some(shared) if shared.lock().unwrap().id == id => shared.clone(),
        Some(_) => return Err(STALE.into()),
        None => {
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
            shared
        }
    };
    if let Some(question) = question { shared.lock().unwrap().begin(question); }
    Ok(shared)
}

/// 명령 카드 이벤트를 호출 ID마다 마지막 상태로 기록한다. 쓰기 실패는 턴 끝의 저장에서 알린다.
pub(super) fn observe(shared: Option<&Shared>, config: Option<&Path>, event: &Event) {
    let (Some(shared), Some(config)) = (shared, config) else { return };
    if !shared.lock().unwrap().note(event) { return; }
    let (shared, config) = (shared.clone(), config.to_owned());
    tauri::async_runtime::spawn_blocking(move || if let Err(error) = save(&shared, &config) { eprintln!("대화 저장 실패: {error}"); });
}

/// 턴이 끝나면 대화 기록과 모델을 옮겨 쓰고 쓰기가 끝날 때까지 기다린다. 실패한 턴은 되돌린 뒤의 기록이 들어간다.
pub(super) async fn finish(shared: &Shared, config: &Path, history: &History, provider_id: Option<String>, model: String, reply: Option<&str>) -> Result<()> {
    shared.lock().unwrap().record(history, provider_id, model, reply);
    let (shared, config) = (shared.clone(), config.to_owned());
    tauri::async_runtime::spawn_blocking(move || save(&shared, &config)).await
        .map_err(|error| error.to_string())?.map_err(|error| error.to_string())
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
