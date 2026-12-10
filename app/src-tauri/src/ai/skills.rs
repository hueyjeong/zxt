//! `~/.zxt/skills/<이름>/SKILL.md`(Agent Skills 규격)의 목록, 시스템 프롬프트 블록, 읽기 도구다.
//! 스킬 내용은 모델 입력일 뿐이고 승인 정책과 권한 판정에는 들어가지 않는다. 스크립트 실행은 `run_command`의 일반 승인을 거친다.

use std::{fs, path::Path};

use serde::Serialize;
use serde_json::{Value, json};

use super::{agent::instructions::read_inside, providers::Tool};

const DIR: &str = "skills";
const FILE: &str = "SKILL.md";
const COUNT: usize = 100;
const READ_LIMIT: usize = 32 * 1024;
const BLOCK_LIMIT: usize = 8 * 1024;
const SHORT_BLOCK_LIMIT: usize = 2 * 1024;

/// 설정 화면에 보이는 스킬이다. 본문은 넣지 않는다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

/// 규격의 이름 규칙: 소문자·숫자·하이픈 1~64자, 하이픈으로 시작·끝나지 않고 연속하지 않는다.
pub(crate) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-') && !name.ends_with('-') && !name.contains("--")
}

/// 이름순으로 최대 100개의 스킬 폴더를 읽는다. 폴더가 없으면 빈 목록이다. 심볼릭 링크 폴더는 건너뛴다.
pub(crate) fn list(home: &Path) -> Vec<Skill> {
    let root = home.join(DIR);
    let inside = [home, root.as_path()].iter().all(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()));
    let Some(entries) = inside.then(|| fs::read_dir(&root).ok()).flatten() else { return Vec::new() };
    let mut names: Vec<String> = entries.filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names.truncate(COUNT);
    names.into_iter().map(|folder| {
        let parsed = if valid_name(&folder) {
            read_inside(home, &[DIR, &folder, FILE], READ_LIMIT).ok_or_else(|| format!("{FILE}를 읽을 수 없음"))
                .and_then(|text| frontmatter(&text).map(|(name, description, _)| (name, description)))
                .and_then(|(name, description)| if name == folder { Ok(description) } else { Err("name이 폴더 이름과 다름".into()) })
        } else {
            Err("폴더 이름이 스킬 이름 규칙에 맞지 않음".into())
        };
        match parsed {
            Ok(description) => Skill { name: folder, description, error: None },
            Err(error) => Skill { name: folder, description: String::new(), error: Some(error) },
        }
    }).collect()
}

/// 시스템 프롬프트의 스킬 목록이다. 오류 없는 스킬만 8 KiB(윈도우 16K 미만 모델은 2 KiB)까지 넣는다. 없으면 `None`이다.
pub(crate) fn block(home: &Path, window: u32) -> Option<String> {
    let limit = if window < 16_000 { SHORT_BLOCK_LIMIT } else { BLOCK_LIMIT };
    const HEAD: &str = "<skills>\n작업이 아래 스킬의 설명에 맞으면 먼저 load_skill로 본문을 읽고 따른다.\n";
    const TAIL: &str = "</skills>";
    let mut block = String::from(HEAD);
    for skill in list(home).into_iter().filter(|skill| skill.error.is_none()) {
        let line = format!("- {}: {}\n", skill.name, skill.description.replace('\n', " "));
        if block.len() + line.len() + TAIL.len() > limit { break; }
        block.push_str(&line);
    }
    (block.len() > HEAD.len()).then(|| block + TAIL)
}

/// 스킬이 하나라도 있을 때 모델에 주는 도구다.
pub(crate) fn tools(home: Option<&Path>) -> Vec<Tool> {
    if !home.is_some_and(|home| list(home).iter().any(|skill| skill.error.is_none())) {
        return Vec::new();
    }
    let name = json!({"type": "string", "description": "<skills> 목록의 스킬 이름"});
    vec![
        Tool { name: "load_skill".into(), description: "스킬의 SKILL.md 본문을 돌려준다".into(),
            parameters: json!({"type": "object", "properties": {"name": name}, "required": ["name"]}) },
        Tool { name: "read_skill_file".into(), description: "스킬 폴더 안의 텍스트 파일을 돌려준다. path는 스킬 폴더 기준 상대 경로다".into(),
            parameters: json!({"type": "object", "properties": {"name": name, "path": {"type": "string"}}, "required": ["name", "path"]}) },
    ]
}

/// 읽은 스킬 이름과 스킬 폴더 기준 파일 경로다. 대화에 표시하며 본문은 담지 않는다.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Read { pub(crate) name: String, pub(crate) path: Option<String> }

/// `load_skill`, `read_skill_file` 호출의 결과 문구와, 읽기에 성공했으면 읽은 대상이다. 다른 도구 이름이면 `None`이다.
pub(crate) fn call(home: Option<&Path>, tool: &str, args: &Value) -> Option<(String, Option<Read>)> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let result = match (tool, home) {
        ("load_skill" | "read_skill_file", None) => Err("스킬 폴더를 찾을 수 없음".into()),
        ("load_skill", Some(home)) => text("name").ok_or_else(|| "name이 필요함".to_string()).and_then(|name| load(home, name)),
        ("read_skill_file", Some(home)) => match (text("name"), text("path")) {
            (Some(name), Some(path)) => read_file(home, name, path),
            _ => Err("name과 path가 필요함".into()),
        },
        _ => return None,
    };
    Some(match result {
        Ok(body) => (body, Some(Read { name: text("name").unwrap_or_default().into(), path: text("path").map(Into::into) })),
        Err(error) => (format!("오류: {error}"), None),
    })
}

/// 스킬 본문(frontmatter 뒤)을 32 KiB까지 읽는다.
pub(crate) fn load(home: &Path, name: &str) -> Result<String, String> {
    if !valid_name(name) { return Err("스킬 이름 오류".into()); }
    let text = read_inside(home, &[DIR, name, FILE], READ_LIMIT).ok_or("스킬 없음")?;
    let (found, _, body) = frontmatter(&text)?;
    if found != name { return Err("name이 폴더 이름과 다름".into()); }
    Ok(body.trim().to_owned())
}

/// 스킬 폴더 안의 파일을 32 KiB까지 읽는다. 절대 경로, `..`, 드라이브·스트림 표기, 심볼릭 링크를 거부한다.
pub(crate) fn read_file(home: &Path, name: &str, path: &str) -> Result<String, String> {
    if !valid_name(name) { return Err("스킬 이름 오류".into()); }
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let bad = |part: &&str| part.is_empty() || matches!(*part, "." | "..") || part.ends_with(['.', ' '])
        || part.contains([':', '\0']) || reserved(part);
    if path.len() > 1024 || parts.iter().any(bad) {
        return Err("스킬 폴더 안의 상대 경로가 아님".into());
    }
    let mut relative = vec![DIR, name];
    relative.extend(parts);
    read_inside(home, &relative, READ_LIMIT).ok_or_else(|| "파일 없음 또는 읽을 수 없음".into())
}

/// Windows 예약 장치 이름이다. 확장자가 붙어도 장치로 해석될 수 있다.
fn reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit())
        || ["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|rest| matches!(rest, "¹" | "²" | "³")))
}

/// SKILL.md 앞의 `---` 사이에서 `name`, `description`을 읽고 본문을 돌려준다.
/// 한 줄 값, 작은·큰따옴표 값, 접힌(`>`)·그대로(`|`) 블록을 읽는다.
pub(crate) fn frontmatter(text: &str) -> Result<(String, String, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some("---") { return Err("frontmatter 없음".into()); }
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut consumed = text.len() - lines.clone().map(str::len).sum::<usize>();
    let mut block: Option<(String, bool, Vec<String>)> = None;
    let mut closed = false;
    for line in lines {
        consumed += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some((key, folded, parts)) = block.as_mut() {
            if line.starts_with([' ', '\t']) || line.is_empty() {
                parts.push(line.trim().to_owned());
                continue;
            }
            let joined = if *folded { parts.join(" ") } else { parts.join("\n") };
            fields.push((std::mem::take(key), joined.trim().to_owned()));
            block = None;
        }
        if line == "---" { closed = true; break; }
        let Some((key, value)) = line.split_once(':') else { continue };
        if key.starts_with([' ', '\t']) { continue; }
        let value = value.trim();
        match value.trim_end_matches(['-', '+']) {
            ">" | "|" => block = Some((key.trim().to_owned(), value.starts_with('>'), Vec::new())),
            _ => fields.push((key.trim().to_owned(), unquote(value)?)),
        }
    }
    if !closed { return Err("frontmatter가 닫히지 않음".into()); }
    let field = |name: &str| fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).filter(|value| !value.is_empty());
    let name = field("name").ok_or("name 없음")?;
    let description = field("description").ok_or("description 없음")?;
    if !valid_name(&name) { return Err("name이 스킬 이름 규칙에 맞지 않음".into()); }
    if description.chars().count() > 1024 { return Err("description이 1024자 초과".into()); }
    Ok((name, description, &text[consumed..]))
}

fn unquote(value: &str) -> Result<String, String> {
    if let Some(inner) = value.strip_prefix('\'') {
        return inner.strip_suffix('\'').map(|inner| inner.replace("''", "'")).ok_or_else(|| "작은따옴표가 닫히지 않음".into());
    }
    if let Some(inner) = value.strip_prefix('"') {
        let inner = inner.strip_suffix('"').ok_or("큰따옴표가 닫히지 않음")?;
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            out.push(match (c, c == '\\') {
                (_, true) => match chars.next() { Some('n') => '\n', Some('t') => '\t', Some(other) => other, None => '\\' },
                (c, false) => c,
            });
        }
        return Ok(out);
    }
    Ok(value.to_owned())
}

/// 설정 화면의 지침·스킬 상태다. 파일 내용은 넣지 않는다(스킬 설명은 계획대로 목록에 보인다).
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Extensions {
    /// 가져오기가 덮어쓰지 않는 지침 파일 이름, 크기, 프롬프트에 넣지 못하는 까닭이다. 없으면 `None`이다.
    instructions: Option<(String, u64, Option<&'static str>)>,
    /// 가져올 수 있는 다른 에이전트의 지침 파일 출처 ID다.
    candidates: Vec<&'static str>,
    skills: Vec<Skill>,
}

/// 지침 가져오기 출처: ID와 사용자 홈 기준 경로다.
const SOURCES: [(&str, [&str; 2]); 2] = [("claude", [".claude", "CLAUDE.md"]), ("codex", [".codex", "AGENTS.md"])];
const IMPORT_FILES: usize = 200;
const IMPORT_BYTES: u64 = 10 << 20;
const IMPORT_DEPTH: usize = 8;

fn regular_file(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path).ok().filter(fs::Metadata::is_file).map(|meta| meta.len())
}

/// 덮어쓰면 안 되는 첫 지침 파일과 크기, 상태다. 비었거나 ASCII 공백·UTF-8 BOM뿐인 일반 파일만 없는 것으로 본다.
/// UTF-8이 아닌 파일, 읽지 못한 파일, 일반 파일이 아닌 항목은 있는 것으로 본다. 프롬프트 판정(`instructions::current`)과 따로 둔다.
fn occupied(zxt: &Path) -> Option<(&'static str, u64, Option<&'static str>)> {
    super::agent::instructions::FILES.iter().find_map(|file| {
        let path = zxt.join(file);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return Some((*file, 0, Some("읽을 수 없음"))),
        };
        if !meta.is_file() { return Some((*file, meta.len(), Some("일반 파일이 아님"))); }
        let status = match fs::read(&path) {
            Err(_) => Some("읽을 수 없음"),
            Ok(bytes) => {
                if bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes).iter().all(u8::is_ascii_whitespace) { return None; }
                std::str::from_utf8(&bytes).err().map(|_| "읽을 수 없는 인코딩")
            }
        };
        Some((*file, meta.len(), status))
    })
}

pub(crate) fn extensions(zxt: &Path, user: &Path) -> Extensions {
    let instructions = occupied(zxt).map(|(file, size, status)| (file.to_owned(), size, status));
    let candidates = SOURCES.iter().filter(|(_, path)| regular_file(&user.join(path[0]).join(path[1])).is_some())
        .map(|(id, _)| *id).collect();
    Extensions { instructions, candidates, skills: list(zxt) }
}

/// 다른 에이전트의 지침 파일을 `~/.zxt/AGENTS.md`로 복사한다. 지침 파일이 있으면(`occupied`) 덮어쓰지 않는다.
/// 비었거나 공백·BOM뿐인 `AGENTS.md`는 없는 것으로 보고 그 자리에 쓴다.
pub(crate) fn import_instructions(zxt: &Path, user: &Path, source: &str) -> Result<(), String> {
    let (_, path) = SOURCES.iter().find(|(id, _)| *id == source).ok_or("가져올 출처 오류")?;
    let from = user.join(path[0]).join(path[1]);
    let size = regular_file(&from).ok_or("가져올 파일 없음")?;
    if size > IMPORT_BYTES { return Err("가져올 파일이 너무 큼".into()); }
    let text = fs::read(&from).map_err(|error| format!("가져올 파일: {error}"))?;
    prepare(zxt)?;
    if occupied(zxt).is_some() {
        return Err("지침 파일 있음".into());
    }
    let target = zxt.join("AGENTS.md");
    // `occupied`를 지났으면 있는 `AGENTS.md`는 공백뿐인 일반 파일이다.
    let empty = fs::symlink_metadata(&target).is_ok();
    fs::OpenOptions::new().write(true).truncate(empty).create_new(!empty).open(&target)
        .and_then(|mut file| std::io::Write::write_all(&mut file, &text))
        .map_err(|error| format!("지침 파일: {error}"))
}

/// `~/.zxt`를 만들고, 심볼릭 링크가 아닌 폴더인지 확인한다.
fn prepare(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) { Ok(()) } else { Err("설정 폴더가 일반 폴더가 아님".into()) }
}

/// 고른 폴더를 `~/.zxt/skills/<name>`로 복사한다. `SKILL.md`의 name을 폴더 이름으로 쓴다.
/// 심볼릭 링크가 있거나 파일 200개, 10 MiB, 깊이 8을 넘으면 복사하지 않는다. 같은 이름의 스킬은 덮어쓰지 않는다.
pub(crate) fn import_skill(zxt: &Path, folder: &Path) -> Result<String, String> {
    if !fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) { return Err("폴더가 아님".into()); }
    let skill_file = folder.join(FILE);
    let size = regular_file(&skill_file).ok_or("SKILL.md 없음")?;
    if size > READ_LIMIT as u64 { return Err("SKILL.md가 32 KiB 초과".into()); }
    let text = fs::read_to_string(&skill_file).map_err(|_| "SKILL.md를 읽을 수 없음".to_string())?;
    let (name, _, _) = frontmatter(&text)?;
    let mut files = Vec::new();
    collect(folder, Path::new(""), 0, &mut files, &mut 0)?;
    let root = zxt.join(DIR);
    prepare(zxt)?;
    prepare(&root)?;
    let target = root.join(&name);
    fs::create_dir(&target).map_err(|error| if error.kind() == std::io::ErrorKind::AlreadyExists {
        "같은 이름의 스킬 있음".to_string()
    } else {
        format!("스킬 폴더: {error}")
    })?;
    let copied = files.iter().try_for_each(|relative| {
        let to = target.join(relative);
        match fs::symlink_metadata(folder.join(relative)) {
            Ok(meta) if meta.is_dir() => fs::create_dir(&to),
            _ => fs::copy(folder.join(relative), &to).map(drop),
        }
    });
    if let Err(error) = copied {
        let _ = fs::remove_dir_all(&target);
        return Err(format!("스킬 복사: {error}"));
    }
    Ok(name)
}

/// 복사할 상대 경로를 부모 폴더가 먼저 오는 순서로 모은다.
fn collect(root: &Path, relative: &Path, depth: usize, files: &mut Vec<std::path::PathBuf>, bytes: &mut u64) -> Result<(), String> {
    if depth > IMPORT_DEPTH { return Err("폴더가 너무 깊음".into()); }
    let mut entries: Vec<_> = fs::read_dir(root.join(relative)).map_err(|error| error.to_string())?
        .collect::<Result<_, _>>().map_err(|error| error.to_string())?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = relative.join(entry.file_name());
        let meta = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
        if meta.file_type().is_symlink() { return Err("심볼릭 링크가 있음".into()); }
        files.push(path.clone());
        if files.len() > IMPORT_FILES { return Err("파일이 200개 초과".into()); }
        if meta.is_dir() {
            collect(root, &path, depth + 1, files, bytes)?;
        } else if meta.is_file() {
            *bytes += meta.len();
            if *bytes > IMPORT_BYTES { return Err("10 MiB 초과".into()); }
        } else {
            return Err("일반 파일이 아닌 항목이 있음".into());
        }
    }
    Ok(())
}

fn homes() -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let missing = || "홈 디렉터리를 찾을 수 없습니다".to_string();
    Ok((crate::home::zxt_home().ok_or_else(missing)?, dirs::home_dir().ok_or_else(missing)?))
}

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(job).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn ai_extensions() -> Result<Extensions, String> {
    blocking(|| homes().map(|(zxt, user)| extensions(&zxt, &user))).await
}

#[tauri::command]
pub(crate) async fn ai_instructions_import(source: String) -> Result<Extensions, String> {
    blocking(move || {
        let (zxt, user) = homes()?;
        import_instructions(&zxt, &user, &source)?;
        Ok(extensions(&zxt, &user))
    }).await
}

/// 편집기 탭에서 열 지침 파일이다. 프롬프트에 들어가는 파일, 없으면 `AGENTS.md`이고 없으면 빈 파일로 만든다.
pub(crate) fn instructions_file(zxt: &Path, user: &Path) -> Result<std::path::PathBuf, String> {
    prepare(zxt)?;
    let file = extensions(zxt, user).instructions.map_or("AGENTS.md".into(), |(file, ..)| file);
    let path = zxt.join(file);
    match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(format!("지침 파일: {error}")),
        _ => {}
    }
    regular_file(&path).map(|_| path).ok_or_else(|| "지침 파일이 일반 파일이 아님".into())
}

/// 지침 파일을 CLI 열기(`zxt <파일>`)와 같은 경로로 main 창의 편집기 탭에 연다.
#[tauri::command]
pub(crate) async fn ai_instructions_open(app: tauri::AppHandle) -> Result<(), String> {
    use crate::editor::cli::{Opening, Pending, Request};
    let path = blocking(|| homes().and_then(|(zxt, user)| instructions_file(&zxt, &user))).await?;
    let (reply, _replied) = tokio::sync::oneshot::channel();
    let (opened, mut attached) = tokio::sync::oneshot::channel();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let opening = Opening::new(deadline);
    let expire = opening.clone();
    // CLI 연결처럼 기한이 지나면 대기 중인 제안을 취소하고, 편집기 쪽이 정리를 끝낼 때까지 기다린다.
    let watchdog = async move {
        tokio::time::sleep_until(deadline).await;
        expire.cancel_pending();
        std::future::pending::<()>().await
    };
    tokio::select! {
        () = crate::editor::prepare_cli(app, Pending::new(Request::local(path), reply, opened, opening)) => {}
        () = watchdog => {}
    }
    attached.try_recv().map_err(|_| "편집기 탭을 열지 못함".to_string())
}

/// `~/.zxt/skills`다. 없으면 만들고, 심볼릭 링크가 아닌 폴더인지 확인한다.
pub(crate) fn skills_folder(zxt: &Path) -> Result<std::path::PathBuf, String> {
    let root = zxt.join(DIR);
    prepare(zxt)?;
    prepare(&root)?;
    Ok(root)
}

/// 스킬 폴더를 OS 탐색기로 연다. 경로는 앱이 정한다.
#[tauri::command]
pub(crate) async fn ai_skills_open() -> Result<(), String> {
    let root = blocking(|| homes().and_then(|(zxt, _)| skills_folder(&zxt))).await?;
    crate::home::open_with_os(root.as_os_str()).map_err(|error| format!("폴더 열기: {error}"))
}

/// 폴더 선택 창에서 고른 스킬 폴더를 가져온다. 취소하면 현재 상태를 돌려준다.
#[tauri::command]
pub(crate) async fn ai_skill_import(window: tauri::Window) -> Result<Extensions, String> {
    let picked = rfd::AsyncFileDialog::new().set_parent(&window).set_title("스킬 폴더 선택").pick_folder().await;
    blocking(move || {
        let (zxt, user) = homes()?;
        if let Some(folder) = picked { import_skill(&zxt, folder.path())?; }
        Ok(extensions(&zxt, &user))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(home: &Path, folder: &str, text: &str) {
        fs::create_dir_all(home.join(DIR).join(folder)).unwrap();
        fs::write(home.join(DIR).join(folder).join(FILE), text).unwrap();
    }

    #[test]
    fn frontmatter_table() {
        let cases: [(&str, Result<(&str, &str), &str>); 7] = [
            ("---\nname: deploy\ndescription: 배포한다\n---\n본문", Ok(("deploy", "배포한다"))),
            ("---\r\nname: \"deploy\"\r\ndescription: '서버 ''A''에 배포: \"x\"'\r\n---\r\n", Ok(("deploy", "서버 'A'에 배포: \"x\""))),
            ("---\nname: deploy\ndescription: >\n  여러 줄을\n  한 줄로\nlicense: MIT\n---\n", Ok(("deploy", "여러 줄을 한 줄로"))),
            ("---\nname: deploy\ndescription: |-\n  첫 줄\n  둘째 줄\n---\n", Ok(("deploy", "첫 줄\n둘째 줄"))),
            ("---\nname: deploy\n---\n", Err("description 없음")),
            ("---\ndescription: 설명\n---\n", Err("name 없음")),
            ("name: deploy\ndescription: 설명\n", Err("frontmatter 없음")),
        ];
        for (text, expected) in cases {
            let parsed = frontmatter(text).map(|(name, description, _)| (name, description));
            assert_eq!(parsed, expected.map(|(n, d)| (n.into(), d.into())).map_err(String::from), "{text:?}");
        }
        assert_eq!(frontmatter("---\nname: a\ndescription: b\n---\n# 본문\n").unwrap().2, "# 본문\n");
        assert!(frontmatter("---\nname: Deploy\ndescription: b\n---\n").is_err());
    }

    #[test]
    fn listing_block_and_tools_use_only_valid_skills() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list(dir.path()).is_empty() && block(dir.path(), 128_000).is_none() && tools(Some(dir.path())).is_empty());
        skill(dir.path(), "deploy", "---\nname: deploy\ndescription: 배포 절차\n---\n순서대로 실행한다\n");
        skill(dir.path(), "other", "---\nname: wrong\ndescription: x\n---\n");
        skill(dir.path(), "Bad_Name", "---\nname: bad\ndescription: x\n---\n");
        let listed = list(dir.path());
        assert_eq!(listed.iter().map(|s| (s.name.as_str(), s.error.is_some())).collect::<Vec<_>>(),
            [("Bad_Name", true), ("deploy", false), ("other", true)]);
        let block = block(dir.path(), 128_000).unwrap();
        assert!(block.starts_with("<skills>\n") && block.contains("- deploy: 배포 절차\n") && block.ends_with("</skills>"), "{block}");
        assert!(!block.contains("other") && !block.contains("순서대로"));
        assert_eq!(tools(Some(dir.path())).iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["load_skill", "read_skill_file"]);
        // 대화에 보이는 읽기 정보에는 이름과 경로만 있다.
        assert_eq!(call(Some(dir.path()), "load_skill", &json!({"name": "deploy"})).unwrap(),
            ("순서대로 실행한다".into(), Some(Read { name: "deploy".into(), path: None })));
        fs::write(dir.path().join(DIR).join("deploy").join("run.sh"), "echo ok").unwrap();
        assert_eq!(call(Some(dir.path()), "read_skill_file", &json!({"name": "deploy", "path": "run.sh"})).unwrap(),
            ("echo ok".into(), Some(Read { name: "deploy".into(), path: Some("run.sh".into()) })));
        assert_eq!(call(Some(dir.path()), "load_skill", &json!({"name": "other"})).unwrap().1, None);
        assert_eq!(call(Some(dir.path()), "read_screen", &json!({})), None);
        // WebView로 가는 목록에는 본문이 없다.
        assert!(!serde_json::to_string(&listed).unwrap().contains("순서대로"));
    }

    #[test]
    fn block_stops_at_8_kib() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            skill(dir.path(), &format!("s{i:02}"), &format!("---\nname: s{i:02}\ndescription: {}\n---\n", "가".repeat(300)));
        }
        let large = block(dir.path(), 128_000).unwrap();
        assert!(large.len() <= BLOCK_LIMIT && large.ends_with("</skills>"), "{}", large.len());
        assert!(large.contains("- s00:") && !large.contains("- s19:"));
        let small = block(dir.path(), 8_000).unwrap();
        assert!(small.len() <= SHORT_BLOCK_LIMIT && small.len() < large.len() && small.contains("- s00:"), "{}", small.len());
    }

    #[test]
    fn read_skill_file_rejects_paths_outside_the_skill_folder() {
        let dir = tempfile::tempdir().unwrap();
        skill(dir.path(), "deploy", "---\nname: deploy\ndescription: d\n---\n");
        fs::create_dir_all(dir.path().join(DIR).join("deploy").join("scripts")).unwrap();
        fs::write(dir.path().join(DIR).join("deploy").join("scripts").join("run.sh"), "echo ok").unwrap();
        fs::write(dir.path().join("AGENTS.md"), "밖").unwrap();
        assert_eq!(read_file(dir.path(), "deploy", "scripts/run.sh").unwrap(), "echo ok");
        assert_eq!(read_file(dir.path(), "deploy", "scripts\\run.sh").unwrap(), "echo ok");
        for path in ["../../AGENTS.md", "../deploy/SKILL.md", "/etc/passwd", "C:\\Windows\\win.ini", "scripts/./run.sh",
            "scripts//run.sh", "SKILL.md:stream", "", "scripts/run.sh.", "NUL", "con.txt", "scripts/COM1", "lpt9.log",
            "aux .md", "CONIN$", "COM²"] {
            assert!(read_file(dir.path(), "deploy", path).is_err(), "{path:?}");
        }
        for name in ["..", "deploy/../x", "DEPLOY", "a\\b"] {
            assert_eq!(load(dir.path(), name), Err("스킬 이름 오류".into()), "{name:?}");
        }
        assert!(read_file(dir.path(), "deploy", "scripts").is_err());
        for part in ["console.txt", "COM", "COM10", "nullable", "auxiliary.md"] {
            assert!(!reserved(part), "{part}");
        }
    }

    #[test]
    fn symlinked_skill_folders_and_files_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join(FILE), "---\nname: linked\ndescription: 밖\n---\n비밀").unwrap();
        fs::create_dir_all(dir.path().join(DIR).join("plain")).unwrap();
        let folder = dir.path().join(DIR).join("linked");
        let file = dir.path().join(DIR).join("plain").join(FILE);
        #[cfg(unix)]
        let (folder_linked, file_linked) = (std::os::unix::fs::symlink(outside.path(), &folder).is_ok(),
            std::os::unix::fs::symlink(outside.path().join(FILE), &file).is_ok());
        #[cfg(windows)]
        let (folder_linked, file_linked) = (
            // 심볼릭 링크 권한이 없으면 권한 없이 만들 수 있는 정션으로 시험한다.
            std::os::windows::fs::symlink_dir(outside.path(), &folder).is_ok()
                || std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(&folder).arg(outside.path())
                    .output().is_ok_and(|output| output.status.success()),
            std::os::windows::fs::symlink_file(outside.path().join(FILE), &file).is_ok());
        if folder_linked {
            assert!(fs::symlink_metadata(&folder).unwrap().file_type().is_symlink());
            assert!(load(dir.path(), "linked").is_err());
            assert!(read_file(dir.path(), "linked", FILE).is_err());
            assert!(list(dir.path()).iter().all(|skill| skill.name != "linked"));
        } else {
            eprintln!("건너뜀: 스킬 폴더 링크를 만들 수 없음");
        }
        if file_linked {
            assert!(load(dir.path(), "plain").is_err());
        } else {
            eprintln!("건너뜀: SKILL.md 파일 링크를 만들 수 없음");
        }
        assert!(block(dir.path(), 128_000).is_none());
    }

    #[test]
    fn opening_creates_a_blank_instructions_file_that_import_can_fill() {
        let user = tempfile::tempdir().unwrap();
        let zxt = user.path().join(".zxt");
        fs::create_dir_all(user.path().join(".claude")).unwrap();
        fs::write(user.path().join(".claude").join("CLAUDE.md"), "클로드 지침").unwrap();
        assert_eq!(instructions_file(&zxt, user.path()).unwrap(), zxt.join("AGENTS.md"));
        fs::write(zxt.join("AGENTS.md"), " \n").unwrap();
        let shown = extensions(&zxt, user.path());
        assert_eq!((shown.instructions, shown.candidates), (None, vec!["claude"]));
        import_instructions(&zxt, user.path(), "claude").unwrap();
        assert_eq!(fs::read_to_string(zxt.join("AGENTS.md")).unwrap(), "클로드 지침");
        assert_eq!(import_instructions(&zxt, user.path(), "claude"), Err("지침 파일 있음".into()));
        // 내용이 있는 CLAUDE.md만 있어도 덮어쓰지 않는다.
        fs::write(zxt.join("AGENTS.md"), "").unwrap();
        fs::write(zxt.join("CLAUDE.md"), "기존").unwrap();
        assert_eq!(import_instructions(&zxt, user.path(), "claude"), Err("지침 파일 있음".into()));
        assert_eq!(fs::read_to_string(zxt.join("AGENTS.md")).unwrap(), "");
    }

    #[test]
    fn import_keeps_instructions_in_other_encodings() {
        let user = tempfile::tempdir().unwrap();
        let zxt = user.path().join(".zxt");
        fs::create_dir_all(user.path().join(".claude")).unwrap();
        fs::write(user.path().join(".claude").join("CLAUDE.md"), "클로드 지침").unwrap();
        fs::create_dir_all(&zxt).unwrap();
        let utf16: Vec<u8> = [0xFEFF].into_iter().chain("내 지침".encode_utf16()).flat_map(u16::to_le_bytes).collect();
        fs::write(zxt.join("AGENTS.md"), &utf16).unwrap();
        let shown = extensions(&zxt, user.path());
        assert_eq!(shown.instructions, Some(("AGENTS.md".into(), utf16.len() as u64, Some("읽을 수 없는 인코딩"))));
        assert_eq!(import_instructions(&zxt, user.path(), "claude"), Err("지침 파일 있음".into()));
        assert_eq!(fs::read(zxt.join("AGENTS.md")).unwrap(), utf16);
    }

    #[test]
    fn import_fills_instructions_with_only_whitespace_and_bom() {
        let user = tempfile::tempdir().unwrap();
        let zxt = user.path().join(".zxt");
        fs::create_dir_all(user.path().join(".claude")).unwrap();
        fs::write(user.path().join(".claude").join("CLAUDE.md"), "클로드 지침").unwrap();
        fs::create_dir_all(&zxt).unwrap();
        fs::write(zxt.join("AGENTS.md"), b"\xEF\xBB\xBF \r\n\t").unwrap();
        assert_eq!(extensions(&zxt, user.path()).instructions, None);
        import_instructions(&zxt, user.path(), "claude").unwrap();
        assert_eq!(fs::read_to_string(zxt.join("AGENTS.md")).unwrap(), "클로드 지침");
    }

    #[test]
    fn importing_copies_instructions_and_skill_folders_without_overwriting() {
        let user = tempfile::tempdir().unwrap();
        let zxt = user.path().join(".zxt");
        assert_eq!(extensions(&zxt, user.path()), Extensions { instructions: None, candidates: vec![], skills: vec![] });
        fs::create_dir_all(user.path().join(".codex")).unwrap();
        fs::write(user.path().join(".codex").join("AGENTS.md"), "코덱스 지침").unwrap();
        assert_eq!(extensions(&zxt, user.path()).candidates, ["codex"]);
        assert_eq!(import_instructions(&zxt, user.path(), "claude"), Err("가져올 파일 없음".into()));
        import_instructions(&zxt, user.path(), "codex").unwrap();
        assert_eq!(fs::read_to_string(zxt.join("AGENTS.md")).unwrap(), "코덱스 지침");
        assert_eq!(extensions(&zxt, user.path()).instructions, Some(("AGENTS.md".into(), 16, None)));
        assert_eq!(import_instructions(&zxt, user.path(), "codex"), Err("지침 파일 있음".into()));
        assert_eq!(import_instructions(&zxt, user.path(), "../x"), Err("가져올 출처 오류".into()));

        let source = tempfile::tempdir().unwrap();
        fs::write(source.path().join(FILE), "---\nname: deploy\ndescription: 배포\n---\n본문").unwrap();
        fs::create_dir(source.path().join("scripts")).unwrap();
        fs::write(source.path().join("scripts").join("run.sh"), "echo ok").unwrap();
        assert_eq!(import_skill(&zxt, source.path()), Ok("deploy".into()));
        assert_eq!(read_file(&zxt, "deploy", "scripts/run.sh").unwrap(), "echo ok");
        assert_eq!(import_skill(&zxt, source.path()), Err("같은 이름의 스킬 있음".into()));
        let listed = serde_json::to_value(extensions(&zxt, user.path())).unwrap();
        assert_eq!(listed["skills"], json!([{"name": "deploy", "description": "배포"}]));

        let too_many = tempfile::tempdir().unwrap();
        fs::write(too_many.path().join(FILE), "---\nname: many\ndescription: d\n---\n").unwrap();
        for i in 0..IMPORT_FILES { fs::write(too_many.path().join(format!("{i}.txt")), "x").unwrap(); }
        assert_eq!(import_skill(&zxt, too_many.path()), Err("파일이 200개 초과".into()));
        assert!(fs::symlink_metadata(zxt.join(DIR).join("many")).is_err());
        let unnamed = tempfile::tempdir().unwrap();
        fs::write(unnamed.path().join(FILE), "---\nname: ../x\ndescription: d\n---\n").unwrap();
        assert!(import_skill(&zxt, unnamed.path()).is_err());
    }

    #[test]
    fn open_targets_stay_inside_zxt() {
        let user = tempfile::tempdir().unwrap();
        let zxt = user.path().join(".zxt");
        let root = skills_folder(&zxt).unwrap();
        assert_eq!(root, zxt.join("skills"));
        let command = crate::home::opener(root.as_os_str()).unwrap();
        assert_eq!(command.as_std().get_args().collect::<Vec<_>>(), [zxt.join("skills").as_os_str()]);

        assert_eq!(instructions_file(&zxt, user.path()).unwrap(), zxt.join("AGENTS.md"));
        assert_eq!(fs::read(zxt.join("AGENTS.md")).unwrap(), b"");
        fs::write(zxt.join("CLAUDE.md"), "클로드").unwrap();
        // 프롬프트에 들어가는 파일을 연다.
        assert_eq!(instructions_file(&zxt, user.path()).unwrap(), zxt.join("CLAUDE.md"));
        fs::write(zxt.join("AGENTS.md"), "에이전트").unwrap();
        assert_eq!(instructions_file(&zxt, user.path()).unwrap(), zxt.join("AGENTS.md"));
        assert_eq!(fs::read_to_string(zxt.join("AGENTS.md")).unwrap(), "에이전트");
    }

    #[test]
    fn skills_commands_allow_only_the_local_main_webview() {
        use tauri::ipc::Origin;
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let acl = context.runtime_authority_mut();
        let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
        for command in ["ai_extensions", "ai_instructions_import", "ai_skill_import", "ai_instructions_open", "ai_skills_open"] {
            assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some(), "{command}");
            assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none(), "{command}");
            assert!(acl.resolve_access(command, "main", "main", &remote).is_none(), "{command}");
        }
    }
}
