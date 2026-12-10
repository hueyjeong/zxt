use std::path::Path;

pub(crate) mod ipc;
pub(crate) mod probe;
pub(crate) mod profile;
mod store;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) fn register(directory: &Path, draft: profile::ValidatedDraft) -> Result<(String, String), crate::ai::cli::Error> {
    use crate::ai::cli::Error;

    ipc::prepare_config_parent(directory).map_err(|_| Error::StoreUnavailable)?;
    let id = draft.target_id().to_owned();
    match store::Store::new(directory).register(draft) {
        Ok(store::SaveStatus::Saved) => Ok((id, profile::Revision::MIN.to_string())),
        Ok(store::SaveStatus::GroupConflict) => Err(Error::GroupConflict),
        Ok(store::SaveStatus::TargetConflict) => Err(Error::TargetConflict),
        // 원격 화면의 SSH 경로는 Agent·키 파일·저장 비밀번호 인증의 저장된 직접 SSH 대상만 가리킨다.
        Ok(store::SaveStatus::Referenced(_)) | Err(store::StoreError::DesktopRoute) => Err(Error::InvalidRequest),
        Err(_) => Err(Error::StoreUnavailable),
    }
}

pub(crate) fn with_saved_method<T>(directory: &Path, id: &str, use_method: impl FnOnce(profile::MethodRef<'_>, Option<&str>) -> Result<T, String>) -> Result<T, String> {
    let file = store::Store::new(directory).load().map_err(|error| format!("프로필 읽기: {error:?}"))?;
    let target = file.targets.into_iter().find(|entry| entry.profile.id.as_str() == id)
        .ok_or("저장된 연결 대상을 찾을 수 없습니다")?;
    use_method(target.profile.method(), target.tested_account_id.as_deref())
}

/// 저장된 대상의 표시 이름이다. 없거나 읽지 못하면 `None`이다.
pub(crate) fn saved_name(directory: &Path, id: &str) -> Option<String> {
    store::Store::new(directory).load().ok()?.targets.into_iter()
        .find(|entry| entry.profile.id.as_str() == id)
        .map(|entry| entry.profile.display_name)
}

pub(crate) fn with_saved_ssh<T>(
    directory: &Path,
    id: &str,
    read: impl FnOnce(Option<(std::num::NonZeroU64, profile::Ssh)>) -> T,
) -> Result<T, String> {
    store::Store::new(directory).with_loaded(|file| {
        let saved = file.targets.into_iter().find(|entry| entry.profile.id.as_str() == id)
            .and_then(|entry| match entry.profile.method {
                profile::Method::Ssh { ssh } => Some((entry.revision, ssh)),
                _ => None,
            });
        read(saved)
    }).map_err(|error| format!("프로필 읽기: {error:?}"))
}

/// 터널 탭이 승인 범위로 고정하는 저장 대상이다.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SavedRoute {
    Ssh((std::num::NonZeroU64, profile::Ssh)),
    Ssm(SavedSsm),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SavedSsm {
    pub(crate) revision: std::num::NonZeroU64,
    pub(crate) target: profile::Ssm,
    /// 저장된 RDP·VNC 프로필의 SSM 경로면 그 프로필의 고정 서비스다. SSM 대상이면 없다.
    pub(crate) desktop: Option<SavedDesktop>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SavedDesktop {
    pub(crate) protocol: crate::tunnels::ipc::Protocol,
    /// RDP는 TLS 인증 DNS 이름을 노드에서 접속할 원격 호스트로 쓴다. VNC는 노드 자신의 서비스만 연다.
    pub(crate) host: Option<String>,
    pub(crate) port: u16,
}

/// SSH 대상, SSM 대상, SSM 경로를 쓰는 저장 RDP·VNC 프로필만 터널 경로로 돌려준다.
pub(crate) fn with_saved_route<T>(directory: &Path, id: &str, read: impl FnOnce(Option<SavedRoute>) -> T) -> Result<T, String> {
    use crate::tunnels::ipc::Protocol;
    store::Store::new(directory).with_loaded(|file| {
        let saved = file.targets.into_iter().find(|entry| entry.profile.id.as_str() == id).and_then(|entry| {
            let revision = entry.revision;
            let ssm = |target, desktop| Some(SavedRoute::Ssm(SavedSsm { revision, target, desktop }));
            match entry.profile.method {
                profile::Method::Ssh { ssh } => Some(SavedRoute::Ssh((revision, ssh))),
                profile::Method::Ssm { ssm: target } => ssm(target, None),
                profile::Method::Rdp { rdp: profile::Rdp { host, port, route: profile::DesktopRoute::Ssm(target), .. } } =>
                    ssm(target, Some(SavedDesktop { protocol: Protocol::Rdp, host: Some(host), port })),
                profile::Method::Vnc { vnc: profile::Vnc { port, route: profile::DesktopRoute::Ssm(target), .. } } =>
                    ssm(target, Some(SavedDesktop { protocol: Protocol::Vnc, host: None, port })),
                _ => None,
            }
        });
        read(saved)
    }).map_err(|error| format!("프로필 읽기: {error:?}"))
}

pub(crate) use store::ConfigFiles;
pub(crate) use store::transfer as import;

/// 연결 설정 잠금 아래에서 옆의 설정 파일을 읽고 쓴다. 잠금을 쥔 동안 연결 설정을 읽으면 교착되므로 `change`에서 읽지 않는다.
pub(crate) fn with_config_files<T>(directory: &Path, change: impl FnOnce(&ConfigFiles<'_>) -> T) -> Result<T, String> {
    ipc::prepare_config_parent(directory)?;
    store::Store::new(directory).with_files(change).map_err(|error| format!("설정 잠금: {error:?}"))
}

#[cfg(test)]
pub(crate) fn save_test_profile(directory: &Path, draft: profile::ValidatedDraft) {
    assert_eq!(store::Store::new(directory).save(draft).unwrap(), store::SaveStatus::Saved);
}

pub(crate) fn with_ai_targets<T>(
    directory: &Path,
    read: impl FnOnce(Vec<crate::ai::SelectedTarget>) -> T,
) -> Result<T, String> {
    ipc::prepare_config_parent(directory)?;
    store::Store::new(directory)
        .with_loaded(|file| {
            let targets = file.targets.into_iter().filter_map(|entry| {
                let (ssm_profile, region, node_id) = match entry.profile.method() {
                    profile::MethodRef::Local { .. } => (None, String::new(), "내 PC".into()),
                    profile::MethodRef::Ssm { profile, region, instance_id } => (Some(profile.into()), region.into(), instance_id.into()),
                    profile::MethodRef::Ssh { .. } | profile::MethodRef::S3 { .. } | profile::MethodRef::Desktop { .. } => return None,
                };
                Some(crate::ai::SelectedTarget {
                    profile_id: entry.profile.id.as_str().to_owned(),
                    display_name: entry.profile.display_name,
                    ssm_profile,
                    region,
                    node_id,
                    generation: entry.revision,
                })
            }).collect();
            read(targets)
        })
        .map_err(|_| "저장된 조회 대상을 읽을 수 없습니다".into())
}

/// 에이전트가 고를 수 있는 저장 대상이다. 실행 경로는 로컬과 SSH만 남기고 나머지는 종류만 알린다.
pub(crate) struct AgentTarget {
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) kind: &'static str,
    pub(crate) revision: std::num::NonZeroU64,
    pub(crate) route: AgentRoute,
}

pub(crate) enum AgentRoute {
    Local { start_directory: std::path::PathBuf },
    Ssh(Box<profile::Ssh>),
    Other,
}

pub(crate) fn agent_targets(directory: &Path) -> Result<Vec<AgentTarget>, String> {
    ipc::prepare_config_parent(directory)?;
    store::Store::new(directory).with_loaded(|file| file.targets.into_iter().map(|entry| {
        let (kind, route) = match entry.profile.method {
            profile::Method::Local { local } => ("local", AgentRoute::Local { start_directory: local.start_directory }),
            profile::Method::Ssh { ssh } => ("ssh", AgentRoute::Ssh(Box::new(ssh))),
            profile::Method::Ssm { .. } => ("ssm", AgentRoute::Other),
            profile::Method::S3 { .. } => ("s3", AgentRoute::Other),
            profile::Method::Rdp { .. } => ("rdp", AgentRoute::Other),
            profile::Method::Vnc { .. } => ("vnc", AgentRoute::Other),
        };
        AgentTarget { id: entry.profile.id.as_str().to_owned(), display_name: entry.profile.display_name, kind, revision: entry.revision, route }
    }).collect()).map_err(|_| "저장된 연결을 읽을 수 없습니다".into())
}

pub(crate) fn ai_aliases(directory: &Path) -> Result<Vec<crate::ai::cli::Alias>, String> {
    ipc::prepare_config_parent(directory)?;
    let file = store::Store::new(directory).load()
        .map_err(|_| "저장된 조회 대상을 읽을 수 없습니다")?;
    Ok(file.targets.into_iter().filter_map(|entry| {
        let method = match entry.profile.method() {
            profile::MethodRef::Local { .. } => "local",
            profile::MethodRef::Ssm { .. } => "ssm",
            profile::MethodRef::Ssh { .. } | profile::MethodRef::S3 { .. } | profile::MethodRef::Desktop { .. } => return None,
        };
        Some(crate::ai::cli::Alias {
            id: entry.profile.id.as_str().into(),
            generation: entry.revision.to_string(),
            method: method.into(),
            display_name: entry.profile.display_name,
        })
    }).collect())
}
