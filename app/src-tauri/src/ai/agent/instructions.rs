//! `~/.zxt`의 전역 지침(`AGENTS.md`, 없으면 `CLAUDE.md`)을 시스템 프롬프트에 붙인다.
//! 지침은 모델 입력일 뿐이고 승인 정책과 권한 판정(`permission.rs`)에는 들어가지 않는다.

use std::{fs, io::Read, path::Path};

/// 앞에 있는 파일이 우선이다. 비어 있지 않은 첫 파일 하나만 쓴다.
pub(crate) const FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const LIMIT: usize = 32 * 1024;
const SHORT_LIMIT: usize = 2 * 1024;

/// `home`(`~/.zxt`) 안의 일반 파일을 `limit` 바이트까지 UTF-8로 읽는다. 심볼릭 링크, 폴더, 없는 파일은 `None`이다.
/// `home`과 그 아래 경로의 각 단계가 심볼릭 링크가 아니어야 한다.
pub(crate) fn read_inside(home: &Path, relative: &[&str], limit: usize) -> Option<String> {
    let mut path = home.to_path_buf();
    if !fs::symlink_metadata(&path).ok()?.is_dir() {
        return None;
    }
    for (index, part) in relative.iter().enumerate() {
        path.push(part);
        let kind = fs::symlink_metadata(&path).ok()?.file_type();
        let last = index + 1 == relative.len();
        if kind.is_symlink() || (last && !kind.is_file()) || (!last && !kind.is_dir()) {
            return None;
        }
    }
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
    fs::File::open(&path).ok()?.take(limit as u64).read_to_end(&mut bytes).ok()?;
    // 한도에서 잘린 마지막 글자는 버린다.
    let valid = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.len(),
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => return None,
    };
    bytes.truncate(valid);
    String::from_utf8(bytes).ok()
}

/// 프롬프트에 들어가는 지침 파일 이름과 `limit` 바이트까지의 내용이다. 공백뿐인 파일은 없는 것으로 본다.
/// 공백 판정은 프롬프트 한도(32 KiB)까지 읽은 내용으로 한다.
pub(crate) fn current(home: &Path, limit: usize) -> Option<(&'static str, String)> {
    let (file, mut text) = FILES.iter()
        .find_map(|file| read_inside(home, &[file], LIMIT).filter(|text| !text.trim().is_empty()).map(|text| (*file, text)))?;
    if text.len() > limit {
        let end = (0..=limit).rev().find(|&end| text.is_char_boundary(end)).unwrap_or(0);
        text.truncate(end);
    }
    Some((file, text))
}

/// 지침 블록이다. 윈도우 16K 미만 모델은 2 KiB, 그 밖은 32 KiB까지 넣는다. 지침이 없으면 `None`이다.
pub(crate) fn block(home: &Path, window: u32) -> Option<String> {
    let (_, text) = current(home, if window < 16_000 { SHORT_LIMIT } else { LIMIT })?;
    Some(format!("<user_instructions>\n{}\n</user_instructions>", text.trim_end()))
}

/// 지침·스킬을 읽는 `~/.zxt`다. 단위 시험은 사용자 홈의 파일을 읽지 않는다.
pub(crate) fn home() -> Option<std::path::PathBuf> {
    if cfg!(test) { None } else { crate::home::zxt_home() }
}

/// 기본 시스템 프롬프트에 지침과 스킬 목록을 붙인다. 둘 다 없으면 기본 프롬프트 그대로다.
pub(crate) fn system(base: &str, home: Option<&Path>, window: u32) -> String {
    let Some(home) = home else { return base.into() };
    let mut system = base.to_owned();
    for extra in [block(home, window), crate::ai::skills::block(home, window)].into_iter().flatten() {
        system.push_str("\n\n");
        system.push_str(&extra);
    }
    system
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn agents_md_is_added_to_the_system_prompt() {
        let dir = home();
        fs::write(dir.path().join("AGENTS.md"), "모든 답의 첫 줄에 ZXT-7Q를 쓴다\n").unwrap();
        let system = system("기본", Some(dir.path()), 128_000);
        assert_eq!(system, "기본\n\n<user_instructions>\n모든 답의 첫 줄에 ZXT-7Q를 쓴다\n</user_instructions>");
    }

    #[test]
    fn only_agents_md_is_used_when_both_exist_and_empty_files_are_skipped() {
        let dir = home();
        fs::write(dir.path().join("AGENTS.md"), "에이전트").unwrap();
        fs::write(dir.path().join("CLAUDE.md"), "클로드").unwrap();
        let system = system("기본", Some(dir.path()), 128_000);
        assert!(system.contains("에이전트") && !system.contains("클로드"), "{system}");
        fs::write(dir.path().join("AGENTS.md"), " \n").unwrap();
        assert!(super::system("기본", Some(dir.path()), 128_000).contains("클로드"));
    }

    #[test]
    fn instructions_are_cut_at_32_kib_or_2_kib_for_small_windows() {
        let dir = home();
        // 한도 경계에 걸친 3바이트 글자는 통째로 버린다.
        fs::write(dir.path().join("AGENTS.md"), format!("{}가{}", "a".repeat(LIMIT - 1), "b".repeat(100))).unwrap();
        let large = block(dir.path(), 128_000).unwrap();
        assert_eq!(large.len(), "<user_instructions>\n\n</user_instructions>".len() + LIMIT - 1);
        let small = block(dir.path(), 8_000).unwrap();
        assert_eq!(small.len(), "<user_instructions>\n\n</user_instructions>".len() + SHORT_LIMIT);
    }

    #[test]
    fn without_instructions_the_prompt_is_unchanged() {
        let dir = home();
        assert_eq!(system("기본", Some(dir.path()), 128_000), "기본");
        assert_eq!(system("기본", Some(&dir.path().join("없음")), 128_000), "기본");
        assert_eq!(system("기본", None, 128_000), "기본");
    }

    #[test]
    fn skill_reads_reach_the_conversation_as_name_and_path_only() {
        let event = super::super::Event::SkillRead { name: "deploy".into(), path: Some("scripts/run.sh".into()) };
        assert_eq!(serde_json::to_value(&event).unwrap(), serde_json::json!({"kind": "skillRead", "name": "deploy", "path": "scripts/run.sh"}));
        let event = super::super::Event::SkillRead { name: "deploy".into(), path: None };
        assert_eq!(serde_json::to_value(&event).unwrap(), serde_json::json!({"kind": "skillRead", "name": "deploy", "path": null}));
    }

    #[test]
    fn symlinked_or_non_file_instructions_are_ignored() {
        let dir = home();
        fs::create_dir(dir.path().join("AGENTS.md")).unwrap();
        assert_eq!(block(dir.path(), 128_000), None);
        let outside = home();
        fs::write(outside.path().join("secret.md"), "밖의 파일").unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.path().join("secret.md"), dir.path().join("CLAUDE.md")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(outside.path().join("secret.md"), dir.path().join("CLAUDE.md")).is_ok();
        // 파일에는 정션을 쓸 수 없어, Windows에서 심볼릭 링크 권한이 없으면 건너뛴 사실만 남긴다.
        if linked {
            assert_eq!(block(dir.path(), 128_000), None);
        } else {
            eprintln!("건너뜀: CLAUDE.md 파일 링크를 만들 수 없음");
        }
    }
}
