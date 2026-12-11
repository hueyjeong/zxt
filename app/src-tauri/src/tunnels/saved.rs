//! 왼쪽 레일에서 저장하는 터널(`tunnels.json`)이다.
//! 저장할 때 네이티브 창으로 한 번 승인한 지문을 함께 두고, 시작할 때 지문 요소가 같으면 다시 묻지 않는다.

use std::{collections::HashSet, path::Path};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::connections::{SavedRoute, with_config_files};

const FILE: &str = "tunnels.json";
const DAMAGED: &str = "tunnels.bad.json";
const VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Saved {
    pub(crate) id: String,
    pub(crate) target_id: String,
    pub(crate) host: String,
    pub(crate) remote_port: u16,
    pub(crate) local_port: u16,
    pub(crate) auto_start: bool,
    pub(crate) approval: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    tunnels: Vec<Saved>,
}

/// 저장 값의 형식만 본다. 대상 종류와 목적지 형식은 승인할 때 전달 계획이 검사한다.
pub(crate) fn valid_fields(target_id: &str, host: &str, remote_port: u16, local_port: u16) -> Result<(), &'static str> {
    if target_id.is_empty() || target_id.len() > 256 || target_id.chars().any(char::is_control) {
        return Err("접속 정보가 올바르지 않습니다");
    }
    if host.is_empty() || host.len() > 253 || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("IP가 올바르지 않습니다");
    }
    if remote_port == 0 || local_port == 0 { return Err("포트가 올바르지 않습니다"); }
    Ok(())
}

pub(crate) fn parse(contents: &[u8]) -> Option<Vec<Saved>> {
    let file: File = serde_json::from_slice(contents).ok()?;
    let mut ids = HashSet::new();
    let valid = file.version == VERSION && file.tunnels.iter().all(|saved| {
        ids.insert(saved.id.as_str()) && valid_id(&saved.id)
            && valid_fields(&saved.target_id, &saved.host, saved.remote_port, saved.local_port).is_ok()
    });
    valid.then_some(file.tunnels)
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn encode(tunnels: &[Saved]) -> Vec<u8> {
    #[derive(Serialize)]
    struct Out<'a> { version: u32, tunnels: &'a [Saved] }
    serde_json::to_vec(&Out { version: VERSION, tunnels }).expect("저장 터널 직렬화")
}

/// 연결 설정 잠금 아래에서 목록을 읽고 바꾼다. 목록이 바뀌었을 때만 원자 교체로 쓴다.
/// 읽을 수 없는 파일은 `tunnels.bad.json`으로 백업하고 빈 목록에서 시작한다.
pub(crate) fn modify<T>(directory: &Path, change: impl FnOnce(&mut Vec<Saved>) -> Result<T, String>) -> Result<T, String> {
    let io = |error: std::io::Error| format!("저장 터널 파일: {error}");
    with_config_files(directory, |files| {
        let mut tunnels = match files.read(FILE).map_err(io)? {
            None => Vec::new(),
            Some(contents) => match parse(&contents) {
                Some(tunnels) => tunnels,
                None => {
                    files.write(DAMAGED, &contents).map_err(io)?;
                    files.write(FILE, &encode(&[])).map_err(io)?;
                    Vec::new()
                }
            },
        };
        let before = tunnels.clone();
        let result = change(&mut tunnels)?;
        if tunnels != before {
            files.write(FILE, &encode(&tunnels)).map_err(io)?;
        }
        Ok(result)
    })?
}

pub(crate) fn load(directory: &Path) -> Result<Vec<Saved>, String> {
    modify(directory, |tunnels| Ok(tunnels.clone()))
}

/// 승인 지문이다. SSH는 (대상, IP, 원격 포트, 로컬 포트, 대상 revision, 호스트 키 지문),
/// SSM은 (대상, IP, 원격 포트, 로컬 포트, 프로필, 리전, 관리 노드)를 묶는다.
/// 호스트 키는 등록된 핀만 읽고, 핀이 없으면 승인 당시와 다른 값이 된다.
pub(crate) fn approval(directory: &Path, saved: &Saved, route: &SavedRoute) -> Result<String, String> {
    let Saved { target_id, host, remote_port, local_port, .. } = saved;
    let elements = match route {
        SavedRoute::Ssh((revision, ssh)) => serde_json::json!(["ssh", target_id, host, remote_port, local_port,
            revision.get(), crate::ssh::host_trust::pinned(directory, ssh)?]),
        SavedRoute::Ssm(ssm) => serde_json::json!(["ssm", target_id, host, remote_port, local_port,
            ssm.target.profile, ssm.target.region, ssm.target.instance_id]),
    };
    Ok(Sha256::digest(elements.to_string()).iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests;
