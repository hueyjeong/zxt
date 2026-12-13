//! 공개 키 경로를 비운 Agent 대상은 연결 시험에서 서버가 받은 에이전트 키를 대상별로 기억한다.
//! 기억한 키는 먼저 시도할 키일 뿐이다. 키를 회전해 서버가 거절하면 ssh가 에이전트의 나머지 키로 넘어간다.

use std::{fs, path::{Path, PathBuf}, process::Command};

use ssh_key::HashAlg;

use super::ConnectionPlan;

const DIRECTORY: &str = "ssh-agent-keys";
/// 시험 실행에만 붙이는 ssh 디버그 로그 파일 이름이다.
const LOG: &str = "authentication.log";

fn path(config: &Path, id: &str) -> Option<PathBuf> {
    crate::connections::profile::valid_id(id).then(|| config.join(DIRECTORY).join(format!("{id}.pub")))
}

/// 기억한 키가 없거나 읽을 수 없으면 `None`이고, 호출자는 에이전트의 모든 키를 시도한다.
pub(crate) fn learned(config: &Path, id: &str) -> Option<String> {
    super::public_key_file::read(&path(config, id)?).ok()
}

pub(super) fn log_path(plan: &ConnectionPlan) -> PathBuf {
    plan.config.with_file_name(LOG)
}

/// 시험이 성공한 뒤 부른다. 서버가 받은 키를 에이전트 목록에서 찾아 저장한다.
/// 실패해도 연결 시험 결과는 바뀌지 않으며, 다음 접속은 에이전트의 모든 키를 시도한다.
pub(crate) fn learn(config: &Path, id: &str, plan: &ConnectionPlan) {
    let Some(target) = path(config, id) else { return };
    let Ok(log) = fs::read_to_string(log_path(plan)) else { return };
    let Some(fingerprint) = accepted(&log) else { return };
    let ssh_add = plan.ssh.with_file_name(format!("ssh-add{}", std::env::consts::EXE_SUFFIX));
    let Ok(output) = Command::new(ssh_add).arg("-L").output() else { return };
    let listing = String::from_utf8_lossy(&output.stdout);
    let Some(key) = find(&listing, fingerprint) else { return };
    let Some(directory) = target.parent() else { return };
    let staged = target.with_extension("pub.new");
    let _ = fs::create_dir_all(directory)
        .and_then(|()| fs::write(&staged, format!("{key}\n")))
        .and_then(|()| fs::rename(&staged, &target));
}

/// 시험이 실패하면 ssh 오류가 로그 파일로 갔으므로 마지막 오류 줄을 돌려준다.
pub(crate) fn failure(plan: &ConnectionPlan) -> Option<String> {
    let log = fs::read_to_string(log_path(plan)).ok()?;
    log.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("debug")).last().map(str::to_owned)
}

/// `Server accepts key: <이름> <종류> SHA256:... agent` 줄의 지문이다. 버전마다 앞뒤 항목이 달라 지문만 찾는다.
fn accepted(log: &str) -> Option<&str> {
    log.lines().filter(|line| line.contains("Server accepts key:")).last()?
        .split_whitespace().find(|word| word.starts_with("SHA256:"))
}

/// `ssh-add -L` 출력에서 지문이 같은 공개 키 줄이다.
fn find<'a>(listing: &'a str, fingerprint: &str) -> Option<&'a str> {
    listing.lines().map(str::trim).find(|line| {
        super::trust::plain_public_key(line).is_ok_and(|key| key.fingerprint(HashAlg::Sha256).to_string() == fingerprint)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti bitwarden";
    const OTHER: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIElO/0J3EMhIWoVgNH+Dvv6lL33B7S5um/9hLHm+1z3c other";

    #[test]
    fn learns_the_key_the_server_accepted() {
        let fingerprint = super::super::trust::plain_public_key(KEY).unwrap().fingerprint(HashAlg::Sha256).to_string();
        let log = format!(
            "debug1: Offering public key: other ED25519 SHA256:x agent\n\
             debug1: Authentications that can continue: publickey\n\
             debug1: Server accepts key: bitwarden ED25519 {fingerprint} agent\n\
             debug1: Authentication succeeded (publickey).\n"
        );
        let found = accepted(&log).unwrap();
        assert_eq!(found, fingerprint);
        assert_eq!(find(&format!("{OTHER}\n{KEY}\n"), found), Some(KEY));
        assert_eq!(find(&format!("{OTHER}\n"), found), None);
        assert_eq!(accepted("debug1: Authentications that can continue: publickey\n"), None);
    }

    #[test]
    fn learned_keys_stay_inside_the_directory() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(path(root.path(), "../x"), None);
        assert_eq!(path(root.path(), ""), None);
        assert_eq!(learned(root.path(), "target-1"), None);
        let file = path(root.path(), "target-1").unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, format!("{KEY}\n")).unwrap();
        assert_eq!(learned(root.path(), "target-1").as_deref(), Some(format!("{KEY}\n").as_str()));
    }
}
