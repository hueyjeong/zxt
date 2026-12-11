//! 설정 내보내기·가져오기다. 묶음은 `{ version: 1, app, createdAt, files: [{ root, path, data }], secrets? }`이고,
//! 비밀번호를 걸면 파일 전체를 `age` passphrase 형식으로 암호화한다. 비밀(`mcp.json`, 대화, 저장 비밀번호·API 키)은 암호화 경로에서만 읽는다.

pub(crate) mod ipc;
#[cfg(test)]
mod tests;

use std::{collections::BTreeSet, io::{Read, Write}, path::{Path, PathBuf}};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::{Zeroize, Zeroizing};

use crate::{ai::settings as ai, connections::import as connections, tunnels::saved as tunnels};

pub(crate) const VERSION: u32 = 1;

/// UTC 현재 시각이다(chrono의 `clock` 기능 없이 쓴다).
pub(crate) fn now() -> chrono::DateTime<chrono::Utc> {
    std::time::SystemTime::now().into()
}
/// 암호화 내보내기의 비밀번호 최소 길이(문자)다.
pub(crate) const MIN_PASSWORD: usize = 12;
/// 내보내기 scrypt 작업 계수(N = 2^18)와 가져오기에서 받는 상한이다.
const WORK_FACTOR: u8 = 18;
const MAX_WORK_FACTOR: u8 = 20;
const MAX_FILES: usize = 2000;
const MAX_FILE: u64 = 16 << 20;
pub(crate) const MAX_BUNDLE: u64 = 64 << 20;
const AGE_MAGIC: &[u8] = b"age-encryption.org/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Item { Connections, Tunnels, Ai, Settings, Agent, Mcp, Conversations, Secrets }

impl Item {
    /// 비밀번호를 걸었을 때만 고를 수 있는 항목이다.
    pub(crate) fn encrypted_only(self) -> bool {
        matches!(self, Item::Mcp | Item::Conversations | Item::Secrets)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Root { Config, Home }

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct File { pub(crate) root: Root, pub(crate) path: String, pub(crate) data: String }

impl Drop for File {
    fn drop(&mut self) { self.data.zeroize(); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind { Ssh, Ai }

/// 저장된 SSH 비밀번호(대상 ID) 또는 AI API 키(프로바이더 ID)다.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Secret { pub(crate) kind: Kind, pub(crate) id: String, pub(crate) value: String }

impl Drop for Secret {
    fn drop(&mut self) { self.value.zeroize(); }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Bundle {
    pub(crate) version: u32,
    pub(crate) app: String,
    pub(crate) created_at: String,
    pub(crate) files: Vec<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secrets: Option<Vec<Secret>>,
}

/// 앱 설정 폴더(`app_config_dir`)와 `~/.zxt`다.
#[derive(Clone, Debug)]
pub(crate) struct Dirs { pub(crate) config: PathBuf, pub(crate) home: PathBuf }

impl Dirs {
    fn root(&self, root: Root) -> &Path {
        match root { Root::Config => &self.config, Root::Home => &self.home }
    }
}

/// OS 자격 증명 저장소다. 시험은 가짜 저장소를 넘긴다.
pub(crate) trait Keys {
    fn read(&self, kind: Kind, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    /// 있으면 바꾸고 없으면 만든다.
    fn write(&self, kind: Kind, name: &str, value: &[u8]) -> Result<(), String>;
    /// 없는 항목을 지우는 것은 성공이다.
    fn delete(&self, kind: Kind, name: &str) -> Result<(), String>;
}

/// 실제 OS 저장소다.
pub(crate) struct OsKeys;

impl Keys for OsKeys {
    fn read(&self, kind: Kind, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        use crate::storage::compatible::KeyAccessError::Missing;
        let read = match kind {
            Kind::Ssh => crate::secrets::read(name),
            Kind::Ai => ai::key_read(name).map(|key| Zeroizing::new(key.as_bytes().to_vec())),
        };
        match read { Ok(value) => Ok(Some(value)), Err(Missing) => Ok(None), Err(error) => Err(format!("자격 증명 저장소: {error:?}")) }
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn write(&self, kind: Kind, name: &str, value: &[u8]) -> Result<(), String> {
        let mut value = Zeroizing::new(value.to_vec());
        match kind {
            Kind::Ssh => crate::secrets::replace(name, &mut value),
            Kind::Ai => ai::key_replace(name, &mut value),
        }.map_err(|error| format!("자격 증명 저장소: {error:?}"))
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn write(&self, _: Kind, _: &str, _: &[u8]) -> Result<(), String> {
        Err("이 OS에서는 자격 증명 저장소에 쓸 수 없습니다".into())
    }

    fn delete(&self, kind: Kind, name: &str) -> Result<(), String> {
        match kind { Kind::Ssh => crate::secrets::delete(name), Kind::Ai => ai::key_delete(name) }.map_err(|error| format!("자격 증명 저장소: {error:?}"))
    }
}

/// 묶음 안의 경로가 허용 목록에 있으면 그 항목이다. `/`로 나눈 상대 경로만 받는다.
pub(crate) fn allowed(root: Root, path: &str) -> Option<Item> {
    let parts: Vec<&str> = path.split('/').collect();
    let clean = parts.iter().all(|part| portable(part));
    if !clean || path.len() > 512 { return None; }
    match (root, parts.as_slice()) {
        (Root::Config, ["connections.json"]) => Some(Item::Connections),
        (Root::Config, ["tunnels.json"]) => Some(Item::Tunnels),
        (Root::Config, ["ai.json"]) => Some(Item::Ai),
        (Root::Config, ["conversations", name]) if name.ends_with(".json") => Some(Item::Conversations),
        (Root::Home, ["settings.json"]) => Some(Item::Settings),
        (Root::Home, ["themes", _, ..]) => Some(Item::Settings),
        (Root::Home, ["AGENTS.md" | "CLAUDE.md"]) => Some(Item::Agent),
        (Root::Home, ["skills", _, ..]) => Some(Item::Agent),
        (Root::Home, ["mcp.json"]) => Some(Item::Mcp),
        _ => None,
    }
}

/// 어느 OS에서도 같은 파일을 가리키는 경로 조각인지 본다. 점·공백으로 끝나는 이름과 Windows 예약 이름을 막는다.
fn portable(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !part.is_empty() && part != "." && part != ".." && !part.ends_with(['.', ' ']) && !reserved
        && !part.contains(['\\', ':', '<', '>', '"', '|', '?', '*']) && !part.chars().any(char::is_control)
}

/// 항목이 쓰는 파일 위치다. 폴더는 끝이 `/`다.
fn sources(item: Item) -> &'static [(Root, &'static str)] {
    match item {
        Item::Connections => &[(Root::Config, "connections.json")],
        Item::Tunnels => &[(Root::Config, "tunnels.json")],
        Item::Ai => &[(Root::Config, "ai.json")],
        Item::Settings => &[(Root::Home, "settings.json"), (Root::Home, "themes/")],
        Item::Agent => &[(Root::Home, "AGENTS.md"), (Root::Home, "CLAUDE.md"), (Root::Home, "skills/")],
        Item::Mcp => &[(Root::Home, "mcp.json")],
        Item::Conversations => &[(Root::Config, "conversations/")],
        Item::Secrets => &[],
    }
}

/// 링크를 따라가지 않고 일반 파일만 모은다. 상대 경로는 `/`로 잇는다.
fn walk(base: &Path, relative: &str, out: &mut Vec<String>) -> Result<(), String> {
    let path = base.join(relative);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{relative}: {error}")),
    };
    if meta.file_type().is_symlink() { return Ok(()); }
    if meta.is_file() { out.push(relative.to_owned()); return Ok(()); }
    if !meta.is_dir() { return Ok(()); }
    let mut names: Vec<String> = std::fs::read_dir(&path).map_err(|error| format!("{relative}: {error}"))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect();
    names.sort();
    for name in names { walk(base, &format!("{}/{name}", relative.trim_end_matches('/')), out)?; }
    Ok(())
}

/// 내보낸 결과다. `skipped`는 UTF-8이 아니거나 너무 커서 넣지 못한 파일이다.
pub(crate) struct Exported { pub(crate) bytes: Vec<u8>, pub(crate) files: usize, pub(crate) secrets: usize, pub(crate) skipped: Vec<String> }

/// 파일 항목만 모은다. 비밀은 읽지 않는다(평문 내보내기는 이 함수만 쓴다).
fn collect(dirs: &Dirs, items: &BTreeSet<Item>) -> Result<(Vec<File>, Vec<String>), String> {
    let (mut files, mut skipped) = (Vec::new(), Vec::new());
    for item in items {
        for (root, source) in sources(*item) {
            let mut found = Vec::new();
            walk(dirs.root(*root), source, &mut found)?;
            for path in found {
                if allowed(*root, &path) != Some(*item) { continue; }
                let full = dirs.root(*root).join(&path);
                let too_big = std::fs::metadata(&full).map_err(|error| format!("{path}: {error}"))?.len() > MAX_FILE;
                let data = if too_big { None } else { String::from_utf8(std::fs::read(&full).map_err(|error| format!("{path}: {error}"))?).ok() };
                // shortcut: 파일은 UTF-8 텍스트만 담는다. 스킬 폴더의 그림 같은 이진 파일은 건너뛰고 `skipped`로 알린다.
                let Some(mut data) = data else { skipped.push(path); continue };
                if *root == Root::Home && path == "settings.json" { data = without_mode(&data)?; }
                files.push(File { root: *root, path, data });
            }
        }
    }
    Ok((files, skipped))
}

/// `permissions.mode`는 내보내지 않는다.
fn without_mode(text: &str) -> Result<String, String> {
    let mut settings: Map<String, Value> = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| "settings.json 형식 오류".to_string())?;
    if let Some(permissions) = settings.get_mut("permissions").and_then(Value::as_object_mut) { permissions.remove("mode"); }
    serde_json::to_string_pretty(&settings).map_err(|error| error.to_string())
}

fn bundle(files: Vec<File>, secrets: Option<Vec<Secret>>) -> Bundle {
    Bundle { version: VERSION, app: format!("ZXT {}", env!("CARGO_PKG_VERSION")), created_at: now().to_rfc3339(), files, secrets }
}

/// 평문 내보내기다. 인자에 비밀번호·저장소가 없고, 비밀 항목은 받지 않는다.
pub(crate) fn export_plain(dirs: &Dirs, items: &BTreeSet<Item>) -> Result<Exported, String> {
    if items.iter().any(|item| item.encrypted_only()) { return Err("MCP 설정·대화·저장된 비밀은 비밀번호를 걸어야 내보낼 수 있습니다".into()); }
    let (files, skipped) = collect(dirs, items)?;
    let bytes = serde_json::to_vec_pretty(&bundle(files, None)).map_err(|error| error.to_string())?;
    Ok(Exported { files: 0, secrets: 0, skipped, bytes }.counted())
}

impl Exported {
    fn counted(mut self) -> Self {
        if let Ok(bundle) = serde_json::from_slice::<Bundle>(&self.bytes) {
            self.files = bundle.files.len();
            self.secrets = bundle.secrets.as_ref().map_or(0, Vec::len);
        }
        self
    }
}

/// 비밀번호를 건 내보내기다. 저장된 비밀은 연결·AI 항목을 함께 고른 경우에 그 대상의 것만 읽는다.
pub(crate) fn export_encrypted(dirs: &Dirs, items: &BTreeSet<Item>, keys: &impl Keys, password: &str, work_factor: Option<u8>) -> Result<Exported, String> {
    let with_secrets = items.contains(&Item::Secrets);
    if password.chars().count() < MIN_PASSWORD { return Err(format!("비밀번호는 {MIN_PASSWORD}자 이상입니다")); }
    let (files, skipped) = collect(dirs, items)?;
    let secrets = if with_secrets { Some(read_secrets(&files, keys)?) } else { None };
    let count = secrets.as_ref().map_or(0, Vec::len);
    let mut plain = Zeroizing::new(serde_json::to_vec(&bundle(files, secrets)).map_err(|error| error.to_string())?);
    let files = serde_json::from_slice::<Bundle>(&plain).map(|bundle| bundle.files.len()).unwrap_or(0);
    let bytes = encrypt(&plain, password, work_factor)?;
    plain.zeroize();
    Ok(Exported { bytes, files, secrets: count, skipped })
}

fn read_secrets(files: &[File], keys: &impl Keys) -> Result<Vec<Secret>, String> {
    let mut secrets = Vec::new();
    for (kind, id, name) in secret_names(files)? {
        if let Some(value) = keys.read(kind, &name)? {
            let value = String::from_utf8(value.to_vec()).map_err(|_| "저장된 비밀이 UTF-8이 아님".to_string())?;
            secrets.push(Secret { kind, id, value });
        }
    }
    Ok(secrets)
}

/// 묶음의 연결·AI 파일에서 저장 비밀번호 대상과 API 키 프로바이더의 (종류, ID, 저장소 항목 이름)이다.
fn secret_names(files: &[File]) -> Result<Vec<(Kind, String, String)>, String> {
    let mut names = Vec::new();
    for file in files {
        match (file.root, file.path.as_str()) {
            (Root::Config, "connections.json") => names.extend(connections::passwords(file.data.as_bytes())?.into_iter().map(|(id, name)| (Kind::Ssh, id, name))),
            (Root::Config, "ai.json") => names.extend(ai::parse(file.data.as_bytes()).ok_or("ai.json 형식 오류")?.providers.iter()
                .filter_map(|provider| Some((Kind::Ai, provider.id.clone(), provider.key_name()?)))),
            _ => {}
        }
    }
    Ok(names)
}

pub(crate) fn encrypt(plain: &[u8], password: &str, work_factor: Option<u8>) -> Result<Vec<u8>, String> {
    let mut recipient = age::scrypt::Recipient::new(age::secrecy::SecretString::from(password.to_owned()));
    recipient.set_work_factor(work_factor.unwrap_or(WORK_FACTOR));
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient)).map_err(|error| format!("암호화: {error}"))?;
    let mut out = Vec::new();
    let mut writer = encryptor.wrap_output(&mut out).map_err(|error| format!("암호화: {error}"))?;
    writer.write_all(plain).and_then(|()| writer.finish().map(|_| ())).map_err(|error| format!("암호화: {error}"))?;
    Ok(out)
}

/// 암호화한 묶음인지 판별한다.
pub(crate) fn encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(AGE_MAGIC)
}

pub(crate) fn decrypt(bytes: &[u8], password: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut identity = age::scrypt::Identity::new(age::secrecy::SecretString::from(password.to_owned()));
    identity.set_max_work_factor(MAX_WORK_FACTOR);
    let decryptor = age::Decryptor::new_buffered(bytes).map_err(|_| "암호화 파일 형식 오류".to_string())?;
    let mut reader = decryptor.decrypt(std::iter::once(&identity as &dyn age::Identity)).map_err(|error| match error {
        age::DecryptError::DecryptionFailed | age::DecryptError::NoMatchingKeys => "비밀번호가 틀렸거나 파일이 손상됨".to_string(),
        _ => "복호화 실패".to_string(),
    })?;
    let mut plain = Zeroizing::new(Vec::new());
    reader.read_to_end(&mut plain).map_err(|_| "파일이 손상됨".to_string())?;
    Ok(plain)
}

/// 검증을 마친 묶음과 그 항목이다.
pub(crate) struct Checked { pub(crate) bundle: Bundle }

/// 묶음을 읽고 모든 파일을 기존 검증기로 검증한다. 평문 묶음에는 비밀 항목이 있을 수 없다.
pub(crate) fn check(plain: &[u8], encrypted: bool) -> Result<Checked, String> {
    if plain.len() as u64 > MAX_BUNDLE { return Err("파일이 너무 큼".into()); }
    let bundle: Bundle = serde_json::from_slice(plain).map_err(|_| "내보내기 파일 형식이 아님".to_string())?;
    if bundle.version != VERSION { return Err(format!("지원하지 않는 버전: {}", bundle.version)); }
    if bundle.files.len() > MAX_FILES { return Err(format!("파일이 {MAX_FILES}개를 넘음")); }
    let mut seen = BTreeSet::new();
    for file in &bundle.files {
        let item = allowed(file.root, &file.path).ok_or_else(|| format!("허용되지 않은 경로: {}", file.path))?;
        if !seen.insert((file.root, file.path.to_ascii_lowercase())) { return Err(format!("중복 경로: {}", file.path)); }
        if item.encrypted_only() && !encrypted { return Err(format!("평문 파일에 들어갈 수 없는 항목: {}", file.path)); }
        if file.data.len() as u64 > MAX_FILE { return Err(format!("파일이 너무 큼: {}", file.path)); }
        validate(file)?;
    }
    if let Some(secrets) = &bundle.secrets {
        if !encrypted { return Err("평문 파일에 비밀이 있음".into()); }
        let names = secret_names(&bundle.files)?;
        for secret in secrets {
            if !names.iter().any(|(kind, id, _)| *kind == secret.kind && *id == secret.id) || secret.value.is_empty() || secret.value.len() > 4096 {
                return Err(format!("비밀의 대상이 묶음에 없음: {}", secret.id));
            }
        }
    }
    Ok(Checked { bundle })
}

fn object(text: &str) -> Option<Map<String, Value>> {
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn validate(file: &File) -> Result<(), String> {
    let bad = || format!("형식 오류: {}", file.path);
    match (file.root, file.path.as_str()) {
        (Root::Config, "connections.json") => connections::passwords(file.data.as_bytes()).map(|_| ()),
        (Root::Config, "tunnels.json") => tunnels::parse(file.data.as_bytes()).map(|_| ()).ok_or_else(bad),
        (Root::Config, "ai.json") => ai::parse(file.data.as_bytes()).map(|_| ()).ok_or_else(bad),
        (Root::Home, "settings.json") => object(&file.data).map(|_| ()).ok_or_else(bad),
        (Root::Home, "mcp.json") => crate::ai::mcp::config::parse(&file.data, &|_| Some(String::new())).map(|_| ()).map_err(|_| bad()),
        (Root::Config, _) => object(&file.data).map(|_| ()).ok_or_else(bad),
        _ => Ok(()),
    }
}

/// 가져오기 요약이다. 항목 이름과 개수, `allow` 규칙, 경로가 끊기는 연결 이름만 담는다.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary { pub(crate) items: Vec<Count>, pub(crate) allow_rules: Vec<String>, pub(crate) referenced: Vec<String> }

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Count { pub(crate) item: Item, pub(crate) added: usize, pub(crate) conflicts: usize }

fn count(counts: &mut Vec<Count>, item: Item, conflict: bool) {
    let at = counts.iter().position(|count| count.item == item).unwrap_or_else(|| { counts.push(Count { item, added: 0, conflicts: 0 }); counts.len() - 1 });
    if conflict { counts[at].conflicts += 1; } else { counts[at].added += 1; }
}

fn file_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// 쓰기 대상 경로다. 기존 경로 성분이 링크(정션 포함)이거나 일반 파일·폴더가 아니면 거부한다.
fn destination(dirs: &Dirs, file: &File) -> Result<PathBuf, String> {
    let base = dirs.root(file.root);
    let mut path = base.to_path_buf();
    let parts: Vec<&str> = file.path.split('/').collect();
    for (at, part) in parts.iter().enumerate() {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(format!("링크 경로에 쓸 수 없음: {}", file.path)),
            Ok(meta) if at + 1 < parts.len() && !meta.is_dir() => return Err(format!("폴더가 아님: {}", file.path)),
            Ok(meta) if at + 1 == parts.len() && !meta.is_file() => return Err(format!("일반 파일이 아님: {}", file.path)),
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.to_string()),
            _ => {}
        }
    }
    Ok(path)
}

/// 쓰기 전에 요약을 만든다. 현재 파일은 읽기만 한다.
pub(crate) fn summary(dirs: &Dirs, checked: &Checked, keys: &impl Keys) -> Result<Summary, String> {
    let mut summary = Summary::default();
    for file in &checked.bundle.files {
        let item = allowed(file.root, &file.path).expect("check에서 걸렀다");
        destination(dirs, file)?;
        match (file.root, file.path.as_str()) {
            (Root::Config, "connections.json") => {
                let merge = connections::plan(&dirs.config, file.data.as_bytes(), false)?;
                summary.items.push(Count { item, added: merge.added, conflicts: merge.conflicts });
                summary.referenced = connections::plan(&dirs.config, file.data.as_bytes(), true)?.referenced;
            }
            (Root::Config, "tunnels.json") => {
                let current = tunnels::load(&dirs.config)?;
                for tunnel in tunnels::parse(file.data.as_bytes()).unwrap_or_default() { count(&mut summary.items, item, current.iter().any(|saved| saved.id == tunnel.id)); }
            }
            (Root::Config, "ai.json") => {
                let current = ai::load(&dirs.config)?;
                for provider in ai::parse(file.data.as_bytes()).map(|settings| settings.providers).unwrap_or_default() {
                    count(&mut summary.items, item, current.providers.iter().any(|known| known.id == provider.id));
                }
            }
            _ => {
                if file.root == Root::Home && file.path == "settings.json" {
                    summary.allow_rules = object(&file.data).and_then(|settings| settings.get("permissions")?.get("allow")?.as_array().cloned()).unwrap_or_default()
                        .iter().filter_map(|rule| rule.get("pattern")?.as_str().map(str::to_owned)).collect();
                }
                count(&mut summary.items, item, dirs.root(file.root).join(&file.path).exists());
            }
        }
    }
    for (kind, _, name) in planned_secrets(dirs, checked, false)? {
        count(&mut summary.items, Item::Secrets, keys.read(kind, &name)?.is_some());
    }
    Ok(summary)
}

/// 쓰게 될 비밀의 (종류, 묶음 안 순번, 저장소 항목 이름)이다. 충돌 정책으로 건너뛴 대상의 비밀은 뺀다.
fn planned_secrets(dirs: &Dirs, checked: &Checked, overwrite: bool) -> Result<Vec<(Kind, usize, String)>, String> {
    let Some(secrets) = &checked.bundle.secrets else { return Ok(Vec::new()) };
    let mut written: Vec<(Kind, String, String)> = Vec::new();
    for file in &checked.bundle.files {
        match (file.root, file.path.as_str()) {
            (Root::Config, "connections.json") => written.extend(connections::plan(&dirs.config, file.data.as_bytes(), overwrite)?.passwords
                .into_iter().map(|(id, name)| (Kind::Ssh, id, name))),
            (Root::Config, "ai.json") => {
                let current = ai::load(&dirs.config)?;
                written.extend(ai::parse(file.data.as_bytes()).map(|settings| settings.providers).unwrap_or_default().iter()
                    .filter(|provider| overwrite || !current.providers.iter().any(|known| known.id == provider.id))
                    .filter_map(|provider| Some((Kind::Ai, provider.id.clone(), provider.key_name()?))));
            }
            _ => {}
        }
    }
    Ok(secrets.iter().enumerate().filter_map(|(at, secret)| written.iter()
        .find(|(kind, id, _)| *kind == secret.kind && *id == secret.id).map(|(kind, _, name)| (*kind, at, name.clone()))).collect())
}

/// 적용 단계다. 시험은 단계마다 실패를 넣는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step { Backup, NewSecrets, Connections, Tunnels, Ai, Files, Secrets }

/// 백업 폴더에 쓴 파일과 원래 없던 파일이다. 경로마다 묶음 안의 상대 경로를 함께 둔다.
struct Backup { folder: PathBuf, saved: Vec<(PathBuf, PathBuf, String)>, absent: Vec<(PathBuf, String)> }

impl Backup {
    /// 되돌리지 못한 파일의 상대 경로다.
    fn restore(&self) -> Vec<String> {
        let mut failed = Vec::new();
        for (original, copy, path) in &self.saved {
            if std::fs::read(copy).and_then(|bytes| write_private(original, &bytes)).is_err() { failed.push(path.clone()); }
        }
        for (original, path) in &self.absent {
            if std::fs::remove_file(original).is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound) { failed.push(path.clone()); }
        }
        failed
    }

    fn name(&self) -> String {
        self.folder.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_owned()
    }
}

/// 남겨 두는 백업 폴더 수다.
const KEEP_BACKUPS: usize = 5;

/// 앱이 만든 백업 폴더 이름(`backup-YYYYMMDD-HHMMSS-mmm`)인지 본다.
fn backup_name(name: &str) -> bool {
    name.len() == 26 && name.starts_with("backup-")
        && name.bytes().skip(7).enumerate().all(|(at, byte)| if at == 8 || at == 15 { byte == b'-' } else { byte.is_ascii_digit() })
}

/// 오래된 백업 폴더를 지워 최근 것만 남긴다. 링크와 형식이 다른 이름은 건드리지 않는다.
/// 이번 실행의 백업(`current`)은 빼고 다른 백업 중 최근 것만 남긴다. 시계가 뒤로 간 기기에서도 새 백업을 지우지 않는다.
fn prune_backups(config: &Path, current: &str) {
    let Ok(entries) = std::fs::read_dir(config) else { return };
    let mut names: Vec<String> = entries.filter_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name().into_string().ok()?;
        (backup_name(&name) && name != current && std::fs::symlink_metadata(entry.path()).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())).then_some(name)
    }).collect();
    names.sort();
    let old = names.len().saturating_sub(KEEP_BACKUPS - 1);
    for name in &names[..old] { let _ = std::fs::remove_dir_all(config.join(name)); }
}

fn backup(dirs: &Dirs, files: &[File]) -> Result<Backup, String> {
    let folder = dirs.config.join(format!("backup-{}", now().format("%Y%m%d-%H%M%S-%3f")));
    std::fs::create_dir_all(&folder).map_err(|error| format!("백업: {error}"))?;
    let mut backup = Backup { folder: folder.clone(), saved: Vec::new(), absent: Vec::new() };
    for file in files {
        let original = destination(dirs, file)?;
        match file_bytes(&original)? {
            Some(bytes) => {
                let copy = folder.join(match file.root { Root::Config => "config", Root::Home => "home" }).join(&file.path);
                std::fs::create_dir_all(copy.parent().expect("파일 경로")).map_err(|error| format!("백업: {error}"))?;
                write_private(&copy, &bytes).map_err(|error| format!("백업: {error}"))?;
                backup.saved.push((original, copy, file.path.clone()));
            }
            None => backup.absent.push((original, file.path.clone())),
        }
    }
    Ok(backup)
}

/// 새 파일은 소유자만 읽게(Unix 0600) 임시 파일에 쓴 뒤 바꾼다.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_file_name(format!(".{}.import-tmp", path.file_name().and_then(|name| name.to_str()).unwrap_or("file")));
    let _ = std::fs::remove_file(&temp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut output = options.open(&temp)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    drop(output);
    std::fs::rename(&temp, path)
}

/// 가져오기 결과다. 백업 폴더 이름만 돌려준다.
#[derive(Debug, Serialize)]
pub(crate) struct Applied { pub(crate) backup: String }

/// 적용한다. 순서: 백업 → 새 이름의 비밀 → 연결 → 터널 → AI 설정 → `~/.zxt`·대화 → 기존 비밀 덮어쓰기.
/// 실패하면 파일을 백업으로 되돌리고 이번 실행이 만든 비밀을 지운다.
pub(crate) fn apply(dirs: &Dirs, checked: &Checked, overwrite: bool, keys: &impl Keys, before: &dyn Fn(Step) -> Result<(), String>) -> Result<Applied, String> {
    let files = &checked.bundle.files;
    let secrets = planned_secrets(dirs, checked, overwrite)?;
    // 연결을 쓰기 전의 대상 ID다. 가져온 셸 지정은 이 목록에 없는 새 대상에만 쓴다.
    let mut existing_targets = connections::ids(&dirs.config)?;
    existing_targets.push("local".into()); // 내장 로컬 대상(`ai/agent/tools.rs`의 `LOCAL`)
    before(Step::Backup)?;
    let backup = backup(dirs, files)?;
    let mut created: Vec<(Kind, String)> = Vec::new();
    // 덮어쓰기 전에 읽어 둔 기존 비밀이다. 실패하면 이 값으로 되돌린다.
    let mut replaced: Vec<(Kind, String, Zeroizing<Vec<u8>>)> = Vec::new();
    let result = (|| -> Result<(), String> {
        let values = checked.bundle.secrets.as_deref().unwrap_or_default();
        let mut existing = Vec::new();
        before(Step::NewSecrets)?;
        for (kind, at, name) in &secrets {
            if keys.read(*kind, name)?.is_some() { existing.push((*kind, *at, name.clone())); continue; }
            keys.write(*kind, name, values[*at].value.as_bytes())?;
            created.push((*kind, name.clone()));
        }
        for file in files.iter().filter(|file| file.root == Root::Config && file.path == "connections.json") {
            before(Step::Connections)?;
            connections::write(&dirs.config, file.data.as_bytes(), overwrite)?;
        }
        for file in files.iter().filter(|file| file.root == Root::Config && file.path == "tunnels.json") {
            before(Step::Tunnels)?;
            let incoming = tunnels::parse(file.data.as_bytes()).ok_or("tunnels.json 형식 오류")?;
            tunnels::modify(&dirs.config, |current| {
                for mut tunnel in incoming {
                    // 가져온 터널은 이 기기에서 다시 승인해야 시작된다.
                    tunnel.approval = String::new();
                    tunnel.auto_start = false;
                    match current.iter().position(|saved| saved.id == tunnel.id) {
                        Some(at) if overwrite => current[at] = tunnel,
                        Some(_) => {}
                        None => current.push(tunnel),
                    }
                }
                Ok(())
            })?;
        }
        for file in files.iter().filter(|file| file.root == Root::Config && file.path == "ai.json") {
            before(Step::Ai)?;
            let incoming = ai::parse(file.data.as_bytes()).ok_or("ai.json 형식 오류")?;
            ai::modify(&dirs.config, |current| {
                for provider in incoming.providers {
                    match current.providers.iter().position(|known| known.id == provider.id) {
                        Some(at) if overwrite => current.providers[at] = provider,
                        Some(_) => {}
                        None => current.providers.push(provider),
                    }
                }
                Ok(())
            })?;
        }
        before(Step::Files)?;
        for file in files.iter().filter(|file| !matches!((file.root, file.path.as_str()), (Root::Config, "connections.json" | "tunnels.json" | "ai.json"))) {
            let path = destination(dirs, file)?;
            if path.exists() && !overwrite { continue; }
            let data = if file.root == Root::Home && file.path == "settings.json" { keep_mode(&path, &file.data, &existing_targets)? } else { file.data.clone() };
            std::fs::create_dir_all(path.parent().expect("파일 경로")).map_err(|error| format!("{}: {error}", file.path))?;
            write_private(&path, data.as_bytes()).map_err(|error| format!("{}: {error}", file.path))?;
        }
        before(Step::Secrets)?;
        for (kind, at, name) in existing {
            if let Some(original) = keys.read(kind, &name)? { replaced.push((kind, name.clone(), original)); }
            keys.write(kind, &name, values[at].value.as_bytes())?;
        }
        Ok(())
    })();
    let Err(error) = result else {
        prune_backups(&dirs.config, &backup.name());
        return Ok(Applied { backup: backup.name() });
    };
    let files = backup.restore();
    let unrestored = replaced.iter().filter(|(kind, name, original)| keys.write(*kind, name, original).is_err()).count();
    let undeleted = created.iter().filter(|(kind, name)| keys.delete(*kind, name).is_err()).count();
    let mut message = error;
    if !files.is_empty() { message.push_str(&format!(" · 되돌리지 못한 파일: {} · 백업: {}", files.join(", "), backup.name())); }
    if unrestored > 0 { message.push_str(&format!(" · 되돌리지 못한 비밀 {unrestored}개")); }
    if undeleted > 0 { message.push_str(&format!(" · 지우지 못한 새 비밀 {undeleted}개")); }
    Err(message)
}

/// 가져온 `settings.json`의 권한을 현재 설정과 합친다. `permissions.mode`는 현재 값, `deny`·`ask`는 현재 규칙에 가져온 규칙을 더하고,
/// `allow`는 가져온 값(요약에 보임), 가져오기 전부터 있던 대상의 `profiles.<id>.shell`은 현재 값을 둔다.
fn keep_mode(current: &Path, incoming: &str, existing: &[String]) -> Result<String, String> {
    let current = file_bytes(current)?.and_then(|bytes| object(&String::from_utf8_lossy(&bytes))).unwrap_or_default();
    let mut settings = object(incoming).ok_or("settings.json 형식 오류")?;
    let now = current.get("permissions").cloned().unwrap_or(Value::Null);
    let permissions = settings.entry("permissions").or_insert_with(|| Value::Object(Map::new()));
    if !permissions.is_object() { *permissions = Value::Object(Map::new()); }
    let permissions = permissions.as_object_mut().expect("객체로 맞췄다");
    match now.get("mode") { Some(mode) => { permissions.insert("mode".into(), mode.clone()); } None => { permissions.remove("mode"); } }
    for key in ["deny", "ask"] {
        let mut rules: Vec<Value> = now.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        for rule in permissions.get(key).and_then(Value::as_array).cloned().unwrap_or_default() {
            if !rules.contains(&rule) { rules.push(rule); }
        }
        if rules.is_empty() { permissions.remove(key); } else { permissions.insert(key.into(), Value::Array(rules)); }
    }
    // 가져오기 전부터 있던 대상(내장 local 포함)은 셸 지정이 바뀌면 확인이 빠지므로 현재 값을 둔다.
    let configured = current.get("profiles").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(Value::Object(profiles)) = settings.get_mut("profiles") {
        for (id, profile) in profiles.iter_mut() {
            let Some(profile) = profile.as_object_mut() else { continue };
            if !(existing.iter().any(|known| known == id) || configured.contains_key(id)) { continue; }
            match configured.get(id).and_then(|known| known.get("shell")) {
                Some(shell) => { profile.insert("shell".into(), shell.clone()); }
                None => { profile.remove("shell"); }
            }
        }
    }
    serde_json::to_string_pretty(&settings).map_err(|error| error.to_string())
}
