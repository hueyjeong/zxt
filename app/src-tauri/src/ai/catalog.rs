//! models.dev 모델 카탈로그다. 모델별 컨텍스트·출력 한도와 기능을 설정 디렉터리의 캐시 파일로 둔다.
//! 캐시는 24시간마다 다시 받는다. 받지 못하면 오래된 캐시를 쓰고, 캐시도 없으면 설정에 저장된 윈도우를 쓴다.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{Client, Url, redirect, retry};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::settings::{Kind, valid_window};

const SOURCE: &str = "https://models.dev/api.json";
const FILE: &str = "models-catalog.json";
const VERSION: u32 = 1;
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;

/// 카탈로그 프로바이더 ID 중 전체 검색에서 먼저 보는 순서다. 같은 ID가 여러 곳에 있으면 원 제공자의 값을 쓴다.
const PRIORITY: &[&str] = &["openai", "anthropic", "google", "deepseek", "mistral", "xai", "groq", "togetherai", "fireworks-ai", "openrouter"];

/// `api` 필드가 없는 주요 프로바이더의 API 호스트다.
const KNOWN_HOSTS: &[(&str, &str)] = &[
    ("api.openai.com", "openai"),
    ("api.anthropic.com", "anthropic"),
    ("generativelanguage.googleapis.com", "google"),
    ("openrouter.ai", "openrouter"),
    ("api.deepseek.com", "deepseek"),
    ("api.groq.com", "groq"),
    ("api.mistral.ai", "mistral"),
    ("api.x.ai", "xai"),
    ("api.together.xyz", "togetherai"),
    ("api.together.ai", "togetherai"),
    ("api.fireworks.ai", "fireworks-ai"),
    ("api.cerebras.ai", "cerebras"),
    ("api.deepinfra.com", "deepinfra"),
    ("api.perplexity.ai", "perplexity"),
];

/// 설정 창과 모델 선택에 보내는 모델 정보다. 비용은 100만 토큰당 달러다.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Info {
    pub(crate) context: u32,
    pub(crate) output: Option<u32>,
    pub(crate) tool_call: bool,
    pub(crate) reasoning: bool,
    /// 이미지 입력을 받는다.
    pub(crate) attachment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) input_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) output_cost: Option<f64>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<String>,
    models: BTreeMap<String, Info>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cache {
    version: u32,
    fetched_at: u64,
    providers: BTreeMap<String, Entry>,
}

/// 캐시에서 읽은 카탈로그다. `global`은 소문자 모델 ID로 찾는 전체 색인이다.
#[derive(Debug)]
pub(crate) struct Catalog {
    fetched_at: u64,
    providers: BTreeMap<String, Entry>,
    global: HashMap<String, Info>,
}

impl Catalog {
    fn new(fetched_at: u64, providers: BTreeMap<String, Entry>) -> Self {
        let mut global = HashMap::new();
        let ordered = PRIORITY.iter().filter_map(|id| providers.get(*id))
            .chain(providers.iter().filter(|(id, _)| !PRIORITY.contains(&id.as_str())).map(|(_, entry)| entry));
        for entry in ordered {
            for (id, info) in &entry.models {
                global.entry(id.to_lowercase()).or_insert(*info);
            }
        }
        Self { fetched_at, providers, global }
    }

    fn model(&self, provider: &str, model: &str) -> Option<Info> {
        self.providers.get(provider)?.models.get(model).copied()
    }

    /// Compatible 주소에 맞는 카탈로그 프로바이더다. `api` 주소가 같은 것, 같은 호스트의 것, 알려진 호스트 순이다.
    fn candidates(&self, base_url: &str) -> Vec<&str> {
        let Some(host) = authority(base_url) else { return Vec::new() };
        let mut exact = Vec::new();
        let mut same_host = Vec::new();
        for (id, entry) in &self.providers {
            let Some(api) = entry.api.as_deref() else { continue };
            if api.trim_end_matches('/') == base_url {
                exact.push(id.as_str());
            } else if authority(api).as_deref() == Some(host.as_str()) {
                same_host.push(id.as_str());
            }
        }
        exact.extend(same_host);
        exact.extend(KNOWN_HOSTS.iter().filter(|(known, _)| *known == host).map(|(_, id)| *id));
        exact
    }

    /// 저장된 프로바이더 종류·주소와 모델 ID로 정보를 찾는다. Ollama는 카탈로그를 쓰지 않는다.
    pub(crate) fn find(&self, kind: Kind, base_url: &str, model: &str) -> Option<Info> {
        match kind {
            Kind::OpenAi => self.model("openai", model),
            Kind::Anthropic => self.model("anthropic", model),
            Kind::Google => self.model("google", model.strip_prefix("models/").unwrap_or(model)),
            Kind::Ollama => None,
            Kind::Compatible => self.candidates(base_url).into_iter().find_map(|provider| self.model(provider, model))
                .or_else(|| self.global.get(&model.to_lowercase()).copied())
                .or_else(|| model.rsplit_once('/').and_then(|(_, tail)| self.global.get(&tail.to_lowercase()).copied())),
        }
    }
}

/// `scheme://host:port` 비교용 문자열이다. 기본 포트는 뺀다.
fn authority(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// 형식이 맞지 않는 항목 하나 때문에 전체를 버리지 않도록 항목 단위로 읽는다.
struct Lenient<T>(Option<T>);

impl<'de, T: DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(T::deserialize(Value::deserialize(deserializer)?).ok()))
    }
}

#[derive(Deserialize)]
struct RawProvider {
    #[serde(default)]
    api: Option<String>,
    models: BTreeMap<String, Lenient<RawModel>>,
}

#[derive(Deserialize)]
struct RawModel {
    limit: RawLimit,
    #[serde(default)]
    tool_call: bool,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    attachment: bool,
    #[serde(default)]
    modalities: Option<RawModalities>,
    #[serde(default)]
    cost: Option<RawCost>,
}

#[derive(Deserialize)]
struct RawLimit {
    context: u64,
    #[serde(default)]
    output: Option<u64>,
}

#[derive(Deserialize)]
struct RawModalities {
    #[serde(default)]
    input: Vec<String>,
}

#[derive(Deserialize)]
struct RawCost {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    output: Option<f64>,
}

fn window(value: u64) -> Option<u32> {
    u32::try_from(value).ok().filter(|value| valid_window(*value))
}

/// models.dev `api.json`(프로바이더 ID → `api`, `models`)에서 필요한 값만 남긴다.
fn parse_source(body: &[u8]) -> Result<BTreeMap<String, Entry>, String> {
    let raw: BTreeMap<String, Lenient<RawProvider>> = serde_json::from_slice(body).map_err(|_| "카탈로그 형식이 올바르지 않습니다".to_string())?;
    let providers: BTreeMap<_, _> = raw.into_iter().filter_map(|(id, provider)| {
        let provider = provider.0?;
        let models: BTreeMap<_, _> = provider.models.into_iter().filter_map(|(id, model)| {
            let model = model.0?;
            let image = model.modalities.as_ref().is_some_and(|modalities| modalities.input.iter().any(|kind| kind == "image"));
            Some((id, Info {
                context: window(model.limit.context)?,
                output: model.limit.output.and_then(window),
                tool_call: model.tool_call,
                reasoning: model.reasoning,
                attachment: image || (model.attachment && model.modalities.is_none()),
                input_cost: model.cost.as_ref().and_then(|cost| cost.input).filter(|cost| cost.is_finite()),
                output_cost: model.cost.as_ref().and_then(|cost| cost.output).filter(|cost| cost.is_finite()),
            }))
        }).collect();
        let api = provider.api.filter(|api| api.starts_with("https://") || api.starts_with("http://"));
        Some((id, Entry { api, models }))
    }).collect();
    if providers.is_empty() {
        return Err("카탈로그가 비어 있습니다".into());
    }
    Ok(providers)
}

/// 받은 본문을 캐시 파일로 원자 교체한다. 형식이 틀리면 기존 캐시를 그대로 둔다.
fn store(directory: &Path, body: &[u8], now: u64) -> Result<(), String> {
    let providers = parse_source(body)?;
    let cache = serde_json::to_vec(&Cache { version: VERSION, fetched_at: now, providers }).map_err(|_| "카탈로그 직렬화".to_string())?;
    crate::connections::with_config_files(directory, |files| files.write(FILE, &cache))?
        .map_err(|error| format!("카탈로그 캐시 파일: {error}"))
}

struct Memo {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
    catalog: Arc<Catalog>,
}

static MEMO: Mutex<Option<Memo>> = Mutex::new(None);

/// 캐시 파일의 카탈로그다. 파일이 바뀌지 않았으면 읽어 둔 값을 쓴다. 쓰기는 원자 교체라 잠금 없이 읽는다.
pub(crate) fn cached(directory: &Path) -> Option<Arc<Catalog>> {
    let path = directory.join(FILE);
    let metadata = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
    let modified = metadata.modified().ok()?;
    let mut memo = MEMO.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(memo) = memo.as_ref().filter(|memo| memo.path == path && memo.modified == modified && memo.len == metadata.len()) {
        return Some(memo.catalog.clone());
    }
    let cache: Cache = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    if cache.version != VERSION {
        return None;
    }
    let catalog = Arc::new(Catalog::new(cache.fetched_at, cache.providers));
    *memo = Some(Memo { path, modified, len: metadata.len(), catalog: catalog.clone() });
    Some(catalog)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// 캐시가 없거나 24시간이 지났으면 참이다.
fn stale(directory: &Path, now: u64) -> bool {
    cached(directory).is_none_or(|catalog| now.saturating_sub(catalog.fetched_at) >= MAX_AGE.as_secs() || catalog.fetched_at > now)
}

/// 사용자 정보와 쿠키 없이 고정 주소에서 받는다. 리디렉션은 따르지 않는다.
async fn download() -> Result<Vec<u8>, String> {
    let client = Client::builder()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| "HTTP 클라이언트를 만들 수 없습니다".to_string())?;
    let mut response = client.get(SOURCE).send().await.map_err(|_| "카탈로그 연결에 실패했습니다".to_string())?;
    if !response.status().is_success() {
        return Err(format!("카탈로그 HTTP {}", response.status().as_u16()));
    }
    if response.content_length().is_some_and(|length| length > MAX_SOURCE_BYTES as u64) {
        return Err("카탈로그 크기 한도를 초과했습니다".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "카탈로그 연결에 실패했습니다".to_string())? {
        if chunk.len() > MAX_SOURCE_BYTES - body.len() {
            return Err("카탈로그 크기 한도를 초과했습니다".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

static REFRESH: LazyLock<tokio::sync::Mutex<Option<Instant>>> = LazyLock::new(|| tokio::sync::Mutex::new(None));

/// 캐시가 만료됐으면 다시 받는다. 동시에 부르면 앞의 갱신을 기다린 뒤 다시 판단하고, 실패 뒤 10분 동안은 다시 받지 않는다.
pub(crate) async fn refresh(directory: PathBuf) {
    let mut failed = REFRESH.lock().await;
    if !stale(&directory, now()) || failed.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
        return;
    }
    let result = match download().await {
        Ok(body) => tauri::async_runtime::spawn_blocking(move || store(&directory, &body, now())).await
            .unwrap_or_else(|_| Err("카탈로그 저장 작업에 실패했습니다".into())),
        Err(error) => Err(error),
    };
    *failed = result.is_err().then(Instant::now);
}

/// Ollama `/api/show` 응답의 `model_info.<구조>.context_length`와 `capabilities`로 만든 정보다.
pub(crate) fn ollama_info(show: &Value) -> Option<Info> {
    let info = show.get("model_info")?.as_object()?;
    let architecture = info.get("general.architecture").and_then(Value::as_str);
    let context = architecture.and_then(|name| info.get(&format!("{name}.context_length")))
        .or_else(|| info.iter().find(|(key, _)| key.ends_with(".context_length")).map(|(_, value)| value))
        .and_then(Value::as_u64).and_then(window)?;
    let capabilities: Vec<&str> = show.get("capabilities").and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    Some(Info {
        context,
        output: None,
        tool_call: capabilities.contains(&"tools"),
        reasoning: capabilities.contains(&"thinking"),
        attachment: capabilities.contains(&"vision"),
        input_cost: None,
        output_cost: None,
    })
}

#[cfg(test)]
mod tests;
