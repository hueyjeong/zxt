//! AI 프로바이더 설정(`ai.json`)과 API 키 항목이다.
//! 파일에는 프로바이더·모델·모델별 컨텍스트 윈도우·선택 모델만 두고, API 키는 OS 자격 증명 저장소에만 둔다.
//! 사용자가 직접 정하지 않은(`manual`이 거짓인) 모델은 읽을 때 models.dev 카탈로그의 컨텍스트 길이를 윈도우로 쓴다.

use std::{collections::HashSet, fmt::Write as _, net::IpAddr, path::Path};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::catalog::Catalog;
use crate::{connections::with_config_files, storage::compatible::KeyAccessError};

const FILE: &str = "ai.json";
const DAMAGED: &str = "ai.bad.json";
const VERSION: u32 = 1;
pub(crate) const MAX_WINDOW: u32 = 100_000_000;
const MAX_PROVIDERS: usize = 64;
const MAX_MODELS: usize = 1024;
const INVALID_URL: &str = "주소가 올바르지 않습니다";
const HTTP_REJECTED: &str = "http 주소는 루프백과 사설 IP만 가능";
pub(crate) const HTTP_KEY: &str = "http 주소에는 키 불가";
pub(crate) const MISSING: &str = "프로바이더가 없습니다";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    OpenAi,
    Compatible,
    Google,
    Anthropic,
    Ollama,
}

impl Kind {
    /// 주소가 고정된 프로바이더의 주소다. Compatible만 사용자가 정한다.
    fn fixed_url(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("https://api.openai.com/v1"),
            Self::Google => Some("https://generativelanguage.googleapis.com/v1beta"),
            Self::Anthropic => Some("https://api.anthropic.com"),
            Self::Ollama => Some("http://127.0.0.1:11434"),
            Self::Compatible => None,
        }
    }

    /// 목록 응답에 길이가 없을 때 쓰는 컨텍스트 윈도우다.
    pub(crate) fn default_window(self) -> u32 {
        match self {
            Self::Anthropic => 200_000,
            Self::Ollama => 8192,
            Self::OpenAi | Self::Compatible | Self::Google => 128_000,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Model {
    pub(crate) id: String,
    pub(crate) context_window: u32,
    /// 사용자가 윈도우를 직접 정했다. 거짓이면 카탈로그 값이 저장된 값보다 앞선다.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) manual: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Provider {
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) name: String,
    pub(crate) base_url: String,
    pub(crate) models: Vec<Model>,
}

impl Provider {
    /// API 키 항목 이름이다. Ollama는 키를 두지 않는다.
    pub(crate) fn key_name(&self) -> Option<String> {
        (self.kind != Kind::Ollama).then(|| key_name(&self.id, self.kind, &self.base_url))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Selected {
    pub(crate) provider_id: String,
    pub(crate) model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings {
    pub(crate) providers: Vec<Provider>,
    pub(crate) selected: Option<Selected>,
    pending: Vec<String>,
}

impl Settings {
    fn contains(&self, selected: &Selected) -> bool {
        self.providers.iter().any(|provider| provider.id == selected.provider_id
            && provider.models.iter().any(|model| model.id == selected.model))
    }

    fn provider_mut(&mut self, id: &str) -> Result<&mut Provider, String> {
        self.providers.iter_mut().find(|provider| provider.id == id).ok_or_else(|| MISSING.into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    providers: Vec<Provider>,
    selected: Option<Selected>,
    #[serde(default, rename = "pendingKeyCleanup")]
    pending: Vec<String>,
}

/// 주소의 범위다. 프록시와 키 허용 판단에 쓴다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Https,
    LocalHttps,
    Loopback,
    Private,
}

/// scheme과 host를 소문자로, 기본 포트와 끝의 `/`를 뺀 주소와 범위를 돌려준다.
/// http는 루프백과 사설 IP 리터럴(10/8, 172.16/12, 192.168/16, fc00::/7)만 받는다. 사용자 정보·쿼리·조각은 받지 않는다.
pub(crate) fn normalize(text: &str) -> Result<(String, Scope), &'static str> {
    let url = Url::parse(text.trim()).map_err(|_| INVALID_URL)?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(INVALID_URL);
    }
    // http와 https의 host_str은 IPv4를 점 표기로, IPv6을 대괄호로, 이름을 소문자로 정규화한 값이다.
    let host = url.host_str().ok_or(INVALID_URL)?;
    let scope = match url.scheme() {
        "https" if host == "localhost" || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| classify(ip.to_canonical()).is_ok()) => Scope::LocalHttps,
        "https" => Scope::Https,
        "http" => match host.strip_prefix('[').and_then(|ip| ip.strip_suffix(']')) {
            Some(ip) => {
                let ip: std::net::Ipv6Addr = ip.parse().map_err(|_| INVALID_URL)?;
                classify(ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4))?
            }
            // localhost는 RFC 6761에서 루프백으로 예약된 이름이다.
            None if host == "localhost" => Scope::Loopback,
            None => classify(IpAddr::V4(host.parse().map_err(|_| HTTP_REJECTED)?))?,
        },
        _ => return Err(INVALID_URL),
    };
    let mut normalized = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        write!(normalized, ":{port}").expect("String 쓰기는 실패하지 않는다");
    }
    normalized.push_str(url.path().trim_end_matches('/'));
    Ok((normalized, scope))
}

fn classify(ip: IpAddr) -> Result<Scope, &'static str> {
    match ip {
        IpAddr::V4(ip) if ip.is_loopback() => Ok(Scope::Loopback),
        IpAddr::V4(ip) if ip.is_private() => Ok(Scope::Private),
        IpAddr::V6(ip) if ip.is_loopback() => Ok(Scope::Loopback),
        IpAddr::V6(ip) if ip.segments()[0] & 0xfe00 == 0xfc00 => Ok(Scope::Private),
        _ => Err(HTTP_REJECTED),
    }
}

/// Compatible 주소 규칙이다. 키를 평문으로 LAN에 보내지 않도록 사설 IP의 http에는 키를 둘 수 없다.
pub(crate) fn check_url(text: &str, has_key: bool) -> Result<(String, Scope), &'static str> {
    let (url, scope) = normalize(text)?;
    if has_key && scope == Scope::Private {
        return Err(HTTP_KEY);
    }
    Ok((url, scope))
}

const KEY_PREFIX: &str = "dev.zxt.desktop.ai:v1:";

/// 프로바이더 ID·종류·정규화 주소에 묶은 키 항목 이름이다. JSON 배열로 직렬화해 구분자 충돌 없이 해시한다.
pub(crate) fn key_name(provider_id: &str, kind: Kind, base_url: &str) -> String {
    let identity = serde_json::to_vec(&(provider_id, kind, base_url)).expect("문자열은 직렬화할 수 있다");
    let mut name = String::with_capacity(KEY_PREFIX.len() + 64);
    name.push_str(KEY_PREFIX);
    for byte in Sha256::digest(identity) {
        write!(name, "{byte:02x}").expect("String 쓰기는 실패하지 않는다");
    }
    name
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 64 && !name.chars().any(char::is_control)
}

pub(crate) fn valid_model_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(crate) fn valid_window(window: u32) -> bool {
    (1..=MAX_WINDOW).contains(&window)
}

fn valid(settings: &Settings) -> bool {
    let mut ids = HashSet::new();
    settings.providers.len() <= MAX_PROVIDERS
        && settings.providers.iter().all(|provider| {
            let mut models = HashSet::new();
            ids.insert(provider.id.as_str()) && valid_id(&provider.id) && valid_name(&provider.name)
                && normalize(&provider.base_url).is_ok_and(|(url, _)| url == provider.base_url)
                && provider.kind.fixed_url().is_none_or(|fixed| fixed == provider.base_url)
                && provider.models.len() <= MAX_MODELS
                && provider.models.iter().all(|model| models.insert(model.id.as_str())
                    && valid_model_id(&model.id) && valid_window(model.context_window))
        })
        && settings.pending.iter().all(|name| name.strip_prefix(KEY_PREFIX).is_some_and(|hash|
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
            && !settings.providers.iter().any(|p| p.key_name().as_ref() == Some(name)))
        && settings.selected.as_ref().is_none_or(|selected| settings.contains(selected))
}

pub(crate) fn parse(contents: &[u8]) -> Option<Settings> {
    let file: File = serde_json::from_slice(contents).ok()?;
    let settings = Settings { providers: file.providers, selected: file.selected, pending: file.pending };
    (file.version == VERSION && valid(&settings)).then_some(settings)
}

fn encode(settings: &Settings) -> Vec<u8> {
    #[derive(Serialize)]
    struct Out<'a> {
        version: u32, providers: &'a [Provider], selected: &'a Option<Selected>,
        #[serde(rename = "pendingKeyCleanup", skip_serializing_if = "Vec::is_empty")]
        pending: &'a Vec<String>,
    }
    serde_json::to_vec(&Out { version: VERSION, providers: &settings.providers, selected: &settings.selected, pending: &settings.pending })
        .expect("AI 설정 직렬화")
}

fn read_settings(files: &crate::connections::ConfigFiles<'_>) -> std::io::Result<Settings> {
    let Some(contents) = files.read(FILE)? else { return Ok(Settings::default()) };
    if let Some(settings) = parse(&contents) { return Ok(settings); }
    let settings = Settings::default();
    files.write(DAMAGED, &contents)?;
    files.write(FILE, &encode(&settings))?;
    Ok(settings)
}

fn file_error(error: std::io::Error) -> String { format!("AI 설정 파일: {error}") }

/// 파일 잠금 안에서 누락된 모델 선택을 지우고 변경된 설정만 원자 교체한다.
pub(crate) fn modify<T>(directory: &Path, change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Result<T, String> {
    with_config_files(directory, |files| {
        let mut settings = read_settings(files).map_err(file_error)?;
        let before = settings.clone();
        let result = change(&mut settings)?;
        if settings.selected.as_ref().is_some_and(|selected| !settings.contains(selected)) {
            settings.selected = None;
        }
        if settings != before {
            files.write(FILE, &encode(&settings)).map_err(file_error)?;
        }
        Ok(result)
    })?
}

/// 수동으로 정하지 않은 모델의 윈도우를 카탈로그 값으로 바꾼다. 파일에는 쓰지 않는다.
fn resolve(mut settings: Settings, catalog: Option<&Catalog>) -> Settings {
    let Some(catalog) = catalog else { return settings };
    for provider in &mut settings.providers {
        for model in provider.models.iter_mut().filter(|model| !model.manual) {
            if let Some(info) = catalog.find(provider.kind, &provider.base_url, &model.id) {
                model.context_window = info.context;
            }
        }
    }
    settings
}

/// 카탈로그 규칙을 적용한 설정이다. 에이전트는 이 값의 윈도우를 쓴다.
pub(crate) fn load(directory: &Path) -> Result<Settings, String> {
    let settings = with_config_files(directory, |files| read_settings(files).map_err(file_error))??;
    Ok(resolve(settings, super::catalog::cached(directory).as_deref()))
}

/// 설정을 커밋한 뒤 남은 키 삭제를 재시도한다. 성공한 항목만 대기열에서 지운다.
pub(crate) fn load_cleaned(directory: &Path, delete_key: impl Fn(&str) -> Result<(), String>) -> Result<Settings, String> {
    let settings = with_config_files(directory, |files| {
        let mut settings = read_settings(files).map_err(file_error)?;
        let pending = std::mem::take(&mut settings.pending);
        for name in &pending {
            if delete_key(name).is_err() { settings.pending.push(name.clone()); }
        }
        // 설정은 이미 커밋됐다. 정리 결과를 기록할 수 없으면 디스크와 같은 대기 상태를 반환한다.
        if settings.pending.len() != pending.len() && files.write(FILE, &encode(&settings)).is_err() {
            settings.pending = pending;
        }
        Ok::<_, String>(settings)
    })??;
    Ok(resolve(settings, super::catalog::cached(directory).as_deref()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Draft {
    pub(crate) id: Option<String>,
    pub(crate) kind: Kind,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) base_url: Option<String>,
}

/// 프로바이더 설정과 옛 키 정리 예약을 함께 커밋하고 ID를 돌려준다.
/// 종류나 주소가 바뀌면 키 항목 이름이 바뀌어 옛 키를 지우고 모델 목록도 비운다.
/// 키가 있는 프로바이더는 사설 IP의 http 주소로 바꿀 수 없다.
pub(crate) fn save_provider(directory: &Path, draft: Draft, key_saved: impl Fn(&str) -> Result<bool, String>, delete_key: impl Fn(&str) -> Result<(), String>) -> Result<String, String> {
    let name = draft.name.trim().to_owned();
    if !valid_name(&name) {
        return Err("이름이 올바르지 않습니다".into());
    }
    let requested = match (draft.kind.fixed_url(), draft.base_url) {
        (Some(fixed), _) => fixed.to_owned(),
        (None, Some(url)) => url,
        (None, None) => return Err(INVALID_URL.into()),
    };
    modify(directory, |settings| {
        let old = match &draft.id {
            Some(id) => Some(settings.providers.iter().find(|provider| &provider.id == id).ok_or(MISSING)?.clone()),
            None if settings.providers.len() >= MAX_PROVIDERS => return Err("프로바이더 수 한도를 초과했습니다".into()),
            None => None,
        };
        let old_key = old.as_ref().and_then(Provider::key_name);
        let (base_url, scope) = normalize(&requested)?;
        if scope == Scope::Private && old_key.as_deref().map(&key_saved).transpose()?.unwrap_or(false) {
            return Err(HTTP_KEY.into());
        }
        let existing = draft.id.is_some();
        let id = draft.id.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let same = old.as_ref().is_some_and(|old| old.kind == draft.kind && old.base_url == base_url);
        let provider = Provider {
            id: id.clone(), kind: draft.kind, name, base_url,
            models: old.filter(|_| same).map(|old| old.models).unwrap_or_default(),
        };
        // 이전 커밋 직후 앱이 종료됐어도 같은 주소로 돌아갈 때 남은 키를 되살리지 않는다.
        if existing && !same && let Some(next) = provider.key_name() {
            delete_key(&next)?;
            settings.pending.retain(|name| name != &next);
        }
        if let Some(name) = old_key.filter(|_| !same) { settings.pending.push(name); }
        match settings.providers.iter_mut().find(|saved| saved.id == id) {
            Some(saved) => *saved = provider,
            None => settings.providers.push(provider),
        }
        Ok(id)
    })
}

/// 프로바이더 삭제와 옛 키의 정리 예약을 함께 커밋한다.
pub(crate) fn delete_provider(directory: &Path, id: &str) -> Result<(), String> {
    modify(directory, |settings| {
        let index = settings.providers.iter().position(|provider| provider.id == id).ok_or(MISSING)?;
        if let Some(name) = settings.providers.remove(index).key_name() { settings.pending.push(name); }
        Ok(())
    })
}

/// 모델 추가·윈도우 변경 한 건이다. 윈도우가 없으면 카탈로그, 저장된 값, 종류 기본값 순으로 정하고 수동 표시를 지운다.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ModelEdit {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) context_window: Option<u32>,
    #[serde(default)]
    pub(crate) manual: bool,
}

/// 모델을 추가하거나 고치고 `remove`의 모델을 지운다. 하나라도 올바르지 않으면 아무것도 바꾸지 않는다.
pub(crate) fn edit_models(directory: &Path, provider_id: &str, edits: &[ModelEdit], remove: &[String]) -> Result<(), String> {
    if edits.iter().any(|edit| !valid_model_id(&edit.id)) {
        return Err("모델 이름이 올바르지 않습니다".into());
    }
    if edits.iter().any(|edit| edit.context_window.is_some_and(|window| !valid_window(window))) {
        return Err("컨텍스트 윈도우가 올바르지 않습니다".into());
    }
    let catalog = super::catalog::cached(directory);
    modify(directory, |settings| {
        let provider = settings.provider_mut(provider_id)?;
        provider.models.retain(|model| !remove.contains(&model.id));
        for edit in edits {
            let index = provider.models.iter().position(|saved| saved.id == edit.id);
            let context_window = match edit.context_window {
                Some(window) => window,
                None => catalog.as_deref().and_then(|catalog| catalog.find(provider.kind, &provider.base_url, &edit.id)).map(|info| info.context)
                    .or_else(|| index.map(|index| provider.models[index].context_window))
                    .unwrap_or(provider.kind.default_window()),
            };
            let model = Model { id: edit.id.clone(), context_window, manual: edit.manual && edit.context_window.is_some() };
            match index {
                Some(index) => provider.models[index] = model,
                None if provider.models.len() >= MAX_MODELS => return Err("모델 수 한도를 초과했습니다".into()),
                None => provider.models.push(model),
            }
        }
        Ok(())
    })
}

pub(crate) fn select(directory: &Path, selected: Option<Selected>) -> Result<(), String> {
    modify(directory, |settings| {
        if selected.as_ref().is_some_and(|selected| !settings.contains(selected)) {
            return Err("모델이 없습니다".into());
        }
        settings.selected = selected;
        Ok(())
    })
}

/// 설정 창에 보내는 값이다. 키는 넣지 않고 `keySaved` 상태만 넣는다. 모델마다 `manual`과 카탈로그 `info`(없으면 null)를 붙인다.
pub(crate) fn view(settings: &Settings, catalog: Option<&Catalog>, key_saved: impl Fn(&str) -> Result<bool, String>) -> Value {
    let providers: Vec<_> = settings.providers.iter().map(|provider| {
        let mut value = serde_json::to_value(provider).expect("AI 설정 직렬화");
        value["keySaved"] = provider.key_name().map_or(Some(false), |name| key_saved(&name).ok()).into();
        value["models"] = provider.models.iter().map(|model| json!({
            "id": model.id, "contextWindow": model.context_window, "manual": model.manual,
            "info": catalog.and_then(|catalog| catalog.find(provider.kind, &provider.base_url, &model.id)),
        })).collect();
        value
    }).collect();
    let mut value = json!({ "providers": providers, "selected": settings.selected });
    if !settings.pending.is_empty() { value["keyCleanupPending"] = true.into(); }
    value
}

// Windows는 항목 이름의 접두사로, Linux는 Secret Service의 application 속성으로 SSH·S3 항목과 구분한다.
#[cfg(windows)]
const APPLICATION: &str = KEY_PREFIX;
#[cfg(target_os = "linux")]
const APPLICATION: &str = "dev.zxt.desktop.ai";
#[cfg(any(windows, target_os = "linux"))]
const LABEL: &str = "ZXT AI API 키";
const MAX_KEY: usize = 1022;

#[cfg(any(windows, target_os = "linux"))]
pub(crate) const PROMPT: crate::desktop_dialog::PromptSpec = crate::desktop_dialog::PromptSpec {
    title: "AI API 키",
    labels: &["API 키"],
    max_len: MAX_KEY,
    charset: crate::desktop_dialog::Charset::Utf8,
};

/// HTTP 헤더에 그대로 넣을 수 있는 보이는 ASCII 키만 받는다.
fn valid_key(key: &[u8]) -> bool {
    (1..=MAX_KEY).contains(&key.len()) && key.iter().all(|byte| (0x21..=0x7e).contains(byte))
}

pub(crate) fn key_exists(name: &str) -> Result<bool, KeyAccessError> {
    match key_read(name) {
        Ok(_) => Ok(true),
        Err(KeyAccessError::Missing) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn key_read(name: &str) -> Result<Zeroizing<String>, KeyAccessError> {
    let mut key = crate::storage::compatible::keyring::read_bytes(APPLICATION, name)?;
    if !valid_key(&key) {
        return Err(KeyAccessError::Invalid);
    }
    Ok(Zeroizing::new(String::from_utf8(std::mem::take(&mut *key)).map_err(|_| KeyAccessError::Invalid)?))
}

/// 입력을 검증한 뒤 OS 저장소에서 기존 항목을 교체한다.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn key_replace(name: &str, key: &mut Zeroizing<Vec<u8>>) -> Result<(), KeyAccessError> {
    if !valid_key(key) {
        return Err(KeyAccessError::Invalid);
    }
    crate::storage::compatible::keyring::replace_bytes(APPLICATION, name, LABEL, key)
}

/// 없는 항목을 지우는 것은 성공이다.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn key_delete(name: &str) -> Result<(), KeyAccessError> {
    match crate::storage::compatible::keyring::delete_bytes(APPLICATION, name) {
        Err(KeyAccessError::Missing) => Ok(()),
        result => result,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn key_read(_: &str) -> Result<Zeroizing<String>, KeyAccessError> {
    Err(KeyAccessError::Unavailable)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn key_delete(_: &str) -> Result<(), KeyAccessError> {
    Err(KeyAccessError::Unavailable)
}

#[cfg(test)]
mod tests;
