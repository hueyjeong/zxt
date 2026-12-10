use serde::{Serialize, de::DeserializeOwned};
use std::{fs, path::{Path, PathBuf}};
use tauri::{Manager, Webview, ipc::{CommandArg, CommandItem, Invoke, InvokeError}};

use crate::{secrets, terminal::Sessions};
use super::{
    probe,
    profile::{GroupDraft, MethodRef, Revision, Ssh, SshAuth, SshTransport, TargetDraft, ValidatedTarget, ValidationError, valid_ssh_path},
    store::{Expected, SaveStatus, Store, StoreError},
};

/// 저장 암호를 쓸 수 있는 빌드인지다. 편집 창에 알리는 기능과 저장 검증이 같은 값을 쓴다.
const STORED_AUTH: bool = cfg!(all(feature = "stored-auth", any(windows, target_os = "linux")));

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    stored_auth: bool,
    saved_password: bool,
}

/// 편집 중인 SSH 접속 정보에 저장된 비밀번호가 있는지다. 비밀번호 자체는 응답에 넣지 않는다.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PasswordState {
    password_saved: bool,
}

/// 비밀번호 항목이 묶이는 대상 ID와 접속 신원이다. 저장 검증과 같은 규칙으로 검사한다.
pub(crate) struct PasswordIdentity {
    pub(crate) name: String,
    pub(crate) shown: String,
}

impl PasswordIdentity {
    fn parse(args: &Args<'_>) -> Result<Result<Self, EditError>, InvokeError> {
        let target_id: String = args.get("targetId")?;
        let host: String = args.get("host")?;
        let port: u16 = args.get("port")?;
        let account: String = args.get("account")?;
        Ok(Self::new(&target_id, host, port, account))
    }

    pub(crate) fn new(target_id: &str, host: String, port: u16, account: String) -> Result<Self, EditError> {
        if !secrets::SUPPORTED {
            return Err(EditError::Failed { message: "이 OS에서는 SSH 비밀번호를 저장할 수 없습니다".into() });
        }
        if !super::profile::valid_id(target_id) {
            return Err(ValidationError::TargetId.into());
        }
        let ssh = Ssh {
            host, port, account, host_key_fingerprint: None,
            transport: SshTransport::Direct {}, auth: SshAuth::SavedPassword {},
        };
        ssh.validate()?;
        let host = if ssh.host.contains(':') { format!("[{}]", ssh.host) } else { ssh.host.clone() };
        Ok(Self {
            name: secrets::name(target_id, &ssh.host, ssh.port, &ssh.account),
            shown: format!("{}@{host}:{}", ssh.account, ssh.port),
        })
    }
}

/// 저장소 오류를 상태 줄 문구로 바꾼다. 비밀번호는 오류에 들어가지 않는다.
fn password_error(error: crate::storage::compatible::KeyAccessError) -> EditError {
    use crate::storage::compatible::KeyAccessError as E;
    let message = match error {
        E::Locked => "OS 자격 증명 저장소가 잠겨 있습니다",
        E::Invalid => "저장된 SSH 비밀번호 형식 오류",
        E::OutcomeUnknown => "SSH 비밀번호 저장 결과를 확인할 수 없습니다",
        E::Cancelled => "SSH 비밀번호 저장이 취소되었습니다",
        _ => "OS 자격 증명 저장소를 사용할 수 없습니다",
    };
    EditError::Failed { message: message.into() }
}

#[derive(Serialize)]
struct Saved {
    revision: Revision,
}

/// 그룹과 대상 편집 명령, 시험 뒤 저장(`connection_save`)의 오류다. 편집 창이 필드 옆이나 상태 줄에 표시한다.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum EditError {
    Invalid { field: &'static str },
    Conflict,
    Referenced { targets: Vec<String> },
    Failed { message: String },
}

impl From<ValidationError> for EditError {
    fn from(error: ValidationError) -> Self {
        Self::Invalid { field: error.field() }
    }
}

impl From<String> for EditError {
    fn from(message: String) -> Self {
        Self::Failed { message }
    }
}

/// `missing_group`은 없는 그룹을 가리킨 입력 필드다. 그룹 저장은 `parentId`, 대상 저장은 `groupId`다.
pub(super) fn edited(result: Result<SaveStatus, StoreError>, missing_group: &'static str) -> Result<(), EditError> {
    match result {
        Ok(SaveStatus::Saved) => Ok(()),
        Ok(SaveStatus::GroupConflict | SaveStatus::TargetConflict) => Err(EditError::Conflict),
        Ok(SaveStatus::Referenced(targets)) => Err(EditError::Referenced { targets }),
        Err(StoreError::InvalidProfile(error)) => Err(error.into()),
        Err(StoreError::MissingGroup) => Err(EditError::Invalid { field: missing_group }),
        Err(StoreError::GroupCycle | StoreError::GroupDepth) => Err(EditError::Invalid { field: "parentId" }),
        Err(StoreError::DesktopRoute) => Err(EditError::Invalid { field: "desktop.route" }),
        Err(StoreError::Authorization(reason)) => Err(EditError::Failed { message: reason }),
        Err(other) => Err(EditError::Failed { message: format!("프로필 저장: {other:?}") }),
    }
}

fn next(revision: Option<Revision>) -> Result<Revision, EditError> {
    revision.ok_or_else(|| EditError::Failed { message: "프로필 저장: RevisionExhausted".into() })
}

/// 저장 암호 기능이 없는 빌드에서는 저장 암호를 참조하는 SSH 세션을 저장하지 않는다.
/// OS 저장소가 없는 OS에서는 저장 비밀번호 세션도 저장하지 않는다.
fn check_stored_auth(draft: &ValidatedTarget, stored_auth: bool) -> Result<(), EditError> {
    match draft.method() {
        MethodRef::Ssh { ssh } if !stored_auth && matches!(ssh.auth, SshAuth::StoredPassword { .. }) => {
            Err(ValidationError::SshItemId.into())
        }
        MethodRef::Ssh { ssh } if !secrets::SUPPORTED && matches!(ssh.auth, SshAuth::SavedPassword {}) => {
            Err(EditError::Invalid { field: "ssh.auth" })
        }
        _ => Ok(()),
    }
}

/// 고른 키 파일 경로다. 취소하면 None이고, 저장 검증을 통과하지 못하는 경로는 `ssh.auth.keyPath` 오류다.
fn picked_key_path(picked: Result<Option<PathBuf>, String>) -> Result<Option<String>, EditError> {
    let Some(path) = picked? else { return Ok(None) };
    if !valid_ssh_path(&path) {
        return Err(ValidationError::SshKeyPath.into());
    }
    Ok(path.to_str().map(str::to_owned))
}

/// SSM과 S3 세션을 시험 없이 저장할 때 기록하는 로컬 SSO 설정의 계정이다. 네트워크는 쓰지 않는다.
fn configured_account(profile: &str, region: &str) -> Option<String> {
    let scope = crate::ssm::Scope::new(profile.into(), region.into()).ok()?;
    scope.direct_sso_config().ok().map(|config| config.account)
}

#[cfg(test)]
mod capabilities_tests {
    use super::*;

    #[test]
    fn edit_errors_serialize_as_kind_and_field() {
        use serde_json::json;
        let value = |error: EditError| serde_json::to_value(error).unwrap();
        assert_eq!(value(ValidationError::SshPort.into()), json!({ "kind": "invalid", "field": "ssh.port" }));
        assert_eq!(value(EditError::Conflict), json!({ "kind": "conflict" }));
        assert_eq!(value(EditError::Referenced { targets: vec!["rdp".into()] }), json!({ "kind": "referenced", "targets": ["rdp"] }));
        assert_eq!(edited(Err(StoreError::GroupDepth), "parentId"), Err(EditError::Invalid { field: "parentId" }));
        assert_eq!(edited(Err(StoreError::MissingGroup), "groupId"), Err(EditError::Invalid { field: "groupId" }));
    }

    #[test]
    fn stored_password_targets_need_the_stored_auth_build() {
        use crate::connections::tests::{TestDir, ssh_draft, target_draft};
        use serde_json::json;
        let dir = TestDir::new();
        let validate = |input: &serde_json::Value| {
            serde_json::from_value::<TargetDraft>(target_draft(input)).unwrap().validate().unwrap()
        };
        let manual = ssh_draft(dir.path());
        let mut stored = manual.clone();
        stored["target"]["ssh"]["auth"] = json!({"kind": "storedPassword", "itemId": "21eb36c3-234d-439d-9e1f-1d3cc5ba8125"});
        assert_eq!(check_stored_auth(&validate(&stored), false), Err(EditError::Invalid { field: "ssh.auth.itemId" }));
        assert_eq!(check_stored_auth(&validate(&stored), true), Ok(()));
        assert_eq!(check_stored_auth(&validate(&manual), false), Ok(()));
    }

    #[test]
    fn picked_key_paths_are_checked_like_saved_ones() {
        let absolute = std::env::temp_dir().join("id_ed25519");
        let picked = |path: &Path| picked_key_path(Ok(Some(path.to_owned())));
        assert_eq!(picked(&absolute), Ok(Some(absolute.to_str().unwrap().to_owned())));
        assert_eq!(picked_key_path(Ok(None)), Ok(None));
        let invalid = Err(EditError::Invalid { field: "ssh.auth.keyPath" });
        assert_eq!(picked(Path::new("id_ed25519")), invalid);
        assert_eq!(picked(&absolute.join("..").join("id_ed25519")), invalid);
        assert_eq!(picked_key_path(Err("열려 있는 창을 먼저 닫으세요".into())), Err(EditError::Failed { message: "열려 있는 창을 먼저 닫으세요".into() }));
    }

    #[test]
    fn key_file_picker_acl_allows_only_the_local_main_webview() {
        use tauri::ipc::Origin;
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let acl = context.runtime_authority_mut();
        let command = "connection_pick_key_file";
        assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some());
        assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none());
        let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
        assert!(acl.resolve_access(command, "main", "main", &remote).is_none());
    }

    #[test]
    fn capabilities_serialize_stored_auth_as_camel_case() {
        let value = serde_json::to_value(Capabilities { stored_auth: true, saved_password: false }).unwrap();
        assert_eq!(value, serde_json::json!({ "storedAuth": true, "savedPassword": false }));
        assert!(value.get("stored_auth").is_none());
        let value = serde_json::to_value(Capabilities { stored_auth: false, saved_password: true }).unwrap();
        assert_eq!(value, serde_json::json!({ "storedAuth": false, "savedPassword": true }));
        assert_eq!(secrets::SUPPORTED, cfg!(any(windows, target_os = "linux")));
        assert_eq!(serde_json::to_value(PasswordState { password_saved: true }).unwrap(), serde_json::json!({ "passwordSaved": true }));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn password_identity_is_checked_like_a_saved_ssh_target() {
        let identity = PasswordIdentity::new("ssh-1", "dev.example.test".into(), 2222, "deploy".into()).unwrap();
        assert_eq!(identity.name, secrets::name("ssh-1", "dev.example.test", 2222, "deploy"));
        assert_eq!(identity.shown, "deploy@dev.example.test:2222");
        let v6 = PasswordIdentity::new("ssh-1", "2001:db8::1".into(), 22, "deploy".into()).unwrap();
        assert_eq!(v6.shown, "deploy@[2001:db8::1]:22");
        let invalid = |result: Result<PasswordIdentity, EditError>| result.err().unwrap();
        assert_eq!(invalid(PasswordIdentity::new("", "h".into(), 22, "a".into())), EditError::Invalid { field: "id" });
        assert_eq!(invalid(PasswordIdentity::new("ssh-1", "bad host".into(), 22, "a".into())), EditError::Invalid { field: "ssh.host" });
        assert_eq!(invalid(PasswordIdentity::new("ssh-1", "h".into(), 0, "a".into())), EditError::Invalid { field: "ssh.port" });
        assert_eq!(invalid(PasswordIdentity::new("ssh-1", "h".into(), 22, "-root".into())), EditError::Invalid { field: "ssh.account" });
    }

    #[test]
    fn saved_password_targets_need_an_os_secret_store() {
        use crate::connections::tests::{TestDir, ssh_draft, target_draft};
        let dir = TestDir::new();
        let mut saved = ssh_draft(dir.path());
        saved["target"]["ssh"]["auth"] = serde_json::json!({"kind": "savedPassword"});
        let draft = serde_json::from_value::<TargetDraft>(target_draft(&saved)).unwrap().validate().unwrap();
        let expected = if secrets::SUPPORTED { Ok(()) } else { Err(EditError::Invalid { field: "ssh.auth" }) };
        assert_eq!(check_stored_auth(&draft, false), expected);
    }

    #[test]
    fn password_commands_allow_only_the_local_main_webview() {
        use tauri::ipc::Origin;
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let acl = context.runtime_authority_mut();
        let remote = Origin::Remote { url: "https://remote.example.invalid".parse().unwrap() };
        for command in ["connection_password_state", "connection_password_set", "connection_password_delete"] {
            assert!(acl.resolve_access(command, "main", "main", &Origin::Local).is_some(), "{command}");
            assert!(acl.resolve_access(command, "main", "secondary", &Origin::Local).is_none(), "{command}");
            assert!(acl.resolve_access(command, "main", "main", &remote).is_none(), "{command}");
        }
    }
}

pub(crate) fn handle(invoke: Invoke, other: fn(Invoke) -> bool) -> bool {
    match invoke.message.command() {
        "connection_capabilities" => dispatch(invoke, "connection_capabilities", |_| {
            Ok(|_, _| Ok::<_, String>(Capabilities {
                stored_auth: STORED_AUTH,
                saved_password: secrets::SUPPORTED,
            }))
        }),
        "connection_password_state" => dispatch(invoke, "connection_password_state", |args| {
            let identity = PasswordIdentity::parse(&args)?;
            Ok(move |_, _| -> Result<PasswordState, EditError> {
                let password_saved = secrets::exists(&identity?.name).map_err(password_error)?;
                Ok(PasswordState { password_saved })
            })
        }),
        // 비밀번호는 Rust 네이티브 입력 창에서만 받는다. IPC 인자와 응답에는 접속 신원과 상태만 있다.
        "connection_password_set" => dispatch(invoke, "connection_password_set", |args| {
            let identity = PasswordIdentity::parse(&args)?;
            Ok(move |caller: Webview, document| -> Result<PasswordState, EditError> {
                let identity = identity?;
                let sessions = caller.state::<Sessions>();
                let check = || sessions.with_probes(caller.label(), document, |_| Ok(()));
                check()?;
                set_password(&identity, check, &caller)
            })
        }),
        "connection_password_delete" => dispatch(invoke, "connection_password_delete", |args| {
            let identity = PasswordIdentity::parse(&args)?;
            Ok(move |caller: Webview, document| -> Result<PasswordState, EditError> {
                let identity = identity?;
                caller.state::<Sessions>().with_probes(caller.label(), document, |_| Ok(()))?;
                delete_password(&identity)
            })
        }),
        "connection_pick_key_file" => dispatch(invoke, "connection_pick_key_file", |args| {
            let kind: crate::ssh::registration::KeyKind = args.get("kind")?;
            Ok(move |caller: Webview, _| picked_key_path(crate::ssh::registration::pick_key_file(&caller.window(), kind)))
        }),
        "connection_test_start" => dispatch(invoke, "connection_test_start", |args| {
            let draft_id = args.get("draftId")?;
            let draft_version = args.get("draftVersion")?;
            let draft = args.get("draft")?;
            Ok(move |caller: Webview, document| {
                let config = caller.path().app_config_dir().map_err(|error| format!("앱 설정 디렉터리: {error}"))?;
                let trust = caller.app_handle().get_webview_window(caller.label()).map(crate::ssh::registration::host_key_trust);
                probe::start_trusting(&caller.state::<Sessions>(), caller.label(), document, draft_id, draft_version, draft, config, trust)
            })
        }),
        "register_saved_ssh_host" => dispatch(invoke, "register_saved_ssh_host", |args| {
            let target_id: String = args.get("targetId")?;
            Ok(move |caller: Webview, document| crate::ssh::registration::register_saved(&caller, document, target_id))
        }),
        "trust_saved_ssh_host" => dispatch(invoke, "trust_saved_ssh_host", |args| {
            let target_id: String = args.get("targetId")?;
            Ok(move |caller: Webview, document| crate::ssh::registration::trust_saved(&caller, document, target_id))
        }),
        "connection_ssh_test_attach" => dispatch(invoke, "connection_ssh_test_attach", |args| {
            let run = args.get("run")?;
            let rows = args.get("rows")?;
            let cols = args.get("cols")?;
            let output = args.channel("output")?;
            Ok(move |caller: Webview, document| probe::attach(&caller.state::<Sessions>(), caller.label(), document, &run, rows, cols, output))
        }),
        "connection_test_wait" => dispatch(invoke, "connection_test_wait", |args| {
            let run = args.get("run")?;
            Ok(move |caller: Webview, document| probe::wait(&caller.state::<Sessions>(), caller.label(), document, &run))
        }),
        "connection_test_cancel" => dispatch(invoke, "connection_test_cancel", |args| {
            let run = args.get("run")?;
            Ok(move |caller: Webview, document| probe::cancel(&caller.state::<Sessions>(), caller.label(), document, &run))
        }),
        "connection_save" => dispatch(invoke, "connection_save", |args| {
            let request = args.get("request")?;
            Ok(move |caller: Webview, document| {
                probe::save_confirmed(&caller.state::<Sessions>(), caller.label(), document, request, &store(&caller)?)
            })
        }),
        "connection_group_save" => dispatch(invoke, "connection_group_save", |args| {
            let draft: GroupDraft = args.get("draft")?;
            Ok(move |caller: Webview, document| -> Result<Saved, EditError> {
                let draft = draft.validate()?;
                let revision = next(draft.next_revision())?;
                let sessions = caller.state::<Sessions>();
                let authorize = || sessions.with_probes(caller.label(), document, |_| Ok(()));
                edited(store(&caller)?.save_group(draft, authorize), "parentId")?;
                Ok(Saved { revision })
            })
        }),
        "connection_group_delete" => dispatch(invoke, "connection_group_delete", |args| {
            let id: String = args.get("id")?;
            let revision: Revision = args.get("revision")?;
            let expected: Vec<Expected> = args.get("expected")?;
            Ok(move |caller: Webview, document| -> Result<(), EditError> {
                let sessions = caller.state::<Sessions>();
                let authorize = || sessions.with_probes(caller.label(), document, |_| Ok(()));
                delete_group(&config_dir(&caller)?, &id, revision, expected, authorize)
            })
        }),
        "connection_target_delete" => dispatch(invoke, "connection_target_delete", |args| {
            let id: String = args.get("id")?;
            let revision: Revision = args.get("revision")?;
            Ok(move |caller: Webview, document| -> Result<(), EditError> {
                let sessions = caller.state::<Sessions>();
                let authorize = || sessions.with_probes(caller.label(), document, |_| Ok(()));
                delete_target(&config_dir(&caller)?, &id, revision, authorize)
            })
        }),
        "connection_target_save" => dispatch(invoke, "connection_target_save", |args| {
            let draft: TargetDraft = args.get("draft")?;
            Ok(move |caller: Webview, document| -> Result<Saved, EditError> {
                let draft = draft.validate()?;
                check_stored_auth(&draft, STORED_AUTH)?;
                let revision = next(draft.next_revision())?;
                let sessions = caller.state::<Sessions>();
                let authorize = || sessions.with_probes(caller.label(), document, |_| Ok(()));
                edited(store(&caller)?.save_validated(draft, configured_account, authorize), "groupId")?;
                Ok(Saved { revision })
            })
        }),
        "connections_load" => dispatch(invoke, "connections_load", |_| {
            Ok(|caller: Webview, document| {
                let sessions = caller.state::<Sessions>();
                let check = || sessions.with_probes(caller.label(), document, |_| Ok(()));
                check()?;
                let result = store(&caller)?.load();
                check()?;
                result.map_err(|error| format!("프로필 읽기: {error:?}"))
            })
        }),
        _ => return other(invoke),
    }
    true
}

struct Args<'a>(&'a Invoke, &'static str);

impl Args<'_> {
    fn get<T: DeserializeOwned>(&self, key: &'static str) -> Result<T, InvokeError> {
        let Invoke { message, acl, .. } = self.0;
        T::from_command(CommandItem { name: self.1, key, plugin: None, message, acl })
    }

    fn channel(&self, key: &'static str) -> Result<tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>, InvokeError> {
        let Invoke { message, acl, .. } = self.0;
        CommandArg::from_command(CommandItem { name: self.1, key, plugin: None, message, acl })
    }
}

fn dispatch<T, E, Job>(invoke: Invoke, name: &'static str, parse: impl FnOnce(Args<'_>) -> Result<Job, InvokeError>)
where
    T: Serialize + Send + 'static,
    E: Serialize + Send + 'static,
    Job: FnOnce(Webview, u64) -> Result<T, E> + Send + 'static,
{
    let caller = invoke.message.webview_ref();
    // Tauri의 로컬 ACL을 통과한 요청에서 세대를 먼저 읽고, 작업 스레드에서 다시 검사한다.
    if caller.label() != "main" || caller.window_ref().label() != "main" || invoke.acl.is_none() {
        invoke.resolver.reject("앱의 로컬 기본 창에서만 연결 프로필을 사용할 수 있습니다");
        return;
    }
    let document = caller.state::<Sessions>().document(caller.label());
    let job = match parse(Args(&invoke, name)) {
        Ok(job) => job,
        Err(error) => { invoke.resolver.invoke_error(error); return; }
    };
    let caller = caller.clone();
    invoke.resolver.respond_async(async move {
        tauri::async_runtime::spawn_blocking(move || job(caller, document)).await
            .map_err(|error| InvokeError::from(format!("연결 작업: {error}")))?
            .map_err(InvokeError::from)
    });
}

/// 연결 대상을 지우고 그 대상을 전달 경로로 쓰던 RDP 계정 이름도 지운다.
pub(super) fn delete_target(directory: &Path, id: &str, revision: Revision, authorize: impl FnMut() -> Result<(), String>) -> Result<(), EditError> {
    edited(store_at(directory)?.delete_target(id, revision, authorize), "groupId")?;
    forget_rdp_accounts(directory, &[id]);
    Ok(())
}

/// 그룹과 하위 항목을 지우고 함께 지워진 연결 대상을 전달 경로로 쓰던 RDP 계정 이름도 지운다.
pub(super) fn delete_group(directory: &Path, id: &str, revision: Revision, expected: Vec<Expected>, authorize: impl FnMut() -> Result<(), String>) -> Result<(), EditError> {
    let removed: Vec<String> = expected.iter().filter_map(|entry| entry.target_id().map(str::to_owned)).collect();
    edited(store_at(directory)?.delete_group(id, revision, expected, authorize), "parentId")?;
    forget_rdp_accounts(directory, &removed.iter().map(String::as_str).collect::<Vec<_>>());
    Ok(())
}

/// 지운 연결 대상을 전달 경로로 쓰던 RDP 계정 이름을 지운다. 실패해도 삭제 결과는 바꾸지 않는다.
fn forget_rdp_accounts(directory: &Path, routes: &[&str]) {
    let _ = crate::rdp::accounts::forget(&directory.join(crate::rdp::accounts::FILE), routes);
}

/// 네이티브 창으로 받은 비밀번호로 항목을 바꾼다. 창을 취소하면 저장 상태만 다시 읽는다.
/// 바꾸기가 쓰기에서 실패하면 옛 값은 이미 지워졌으므로 편집 창은 오류와 함께 `없음`을 표시한다.
#[cfg(any(windows, target_os = "linux"))]
fn set_password(identity: &PasswordIdentity, check: impl Fn() -> Result<(), String>, caller: &Webview) -> Result<PasswordState, EditError> {
    let Some(mut password) = tauri::async_runtime::block_on(secrets::prompt(caller, &secrets::PROMPT, identity.shown.clone()))? else {
        return Ok(PasswordState { password_saved: secrets::exists(&identity.name).map_err(password_error)? });
    };
    // 창이 열린 동안 문서가 바뀌었으면 저장하지 않는다.
    check()?;
    secrets::replace(&identity.name, &mut password).map_err(password_error)?;
    Ok(PasswordState { password_saved: true })
}

#[cfg(not(any(windows, target_os = "linux")))]
fn set_password(_: &PasswordIdentity, _: impl Fn() -> Result<(), String>, _: &Webview) -> Result<PasswordState, EditError> {
    Err(EditError::Failed { message: "이 OS에서는 SSH 비밀번호를 저장할 수 없습니다".into() })
}

fn delete_password(identity: &PasswordIdentity) -> Result<PasswordState, EditError> {
    secrets::delete(&identity.name).map_err(password_error)?;
    Ok(PasswordState { password_saved: false })
}

fn config_dir(caller: &Webview) -> Result<std::path::PathBuf, String> {
    caller.path().app_config_dir().map_err(|error| format!("앱 설정 디렉터리: {error}"))
}

fn store(caller: &Webview) -> Result<Store, String> {
    store_at(&config_dir(caller)?)
}

pub(crate) fn initialize_ssh_registration(app: &tauri::App) -> Result<crate::ssh::registration::Registration, String> {
    use crate::ssh::{Error, TrustStore, registration::Registration};
    let config = app.path().app_config_dir().map_err(|error| format!("앱 설정 디렉터리: {error}"))?;
    store_at(&config)?.load().map_err(|error| format!("프로필 읽기: {error:?}"))?;
    let root = config.join(crate::ssh::TRUST_DIRECTORY);
    let store = match TrustStore::open(&root) {
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => TrustStore::create(&root),
        result => result,
    }.map_err(|error| format!("SSH 신뢰 저장소: {error:?}"))?;
    Ok(Registration::new(store))
}

fn store_at(directory: &Path) -> Result<Store, String> {
    prepare_config_parent(directory)?;
    Ok(Store::new(directory))
}

pub(super) fn prepare_config_parent(directory: &Path) -> Result<(), String> {
    let parent = directory.parent().filter(|_| directory.is_absolute() && directory.file_name().is_some())
        .ok_or("앱 설정 디렉터리 경로가 올바르지 않습니다")?;
    // 설정 경로는 Tauri가 결정한다. 앱 디렉터리 자체는 Store가 생성하고 검사한다.
    fs::create_dir_all(parent).map_err(|error| format!("사용자 설정 디렉터리: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::tests::TestDir;

    #[test]
    fn c01_first_load_initializes_only_the_config_parent_before_store_runs() {
        let temp = TestDir::new();
        let directory = temp.path().join("missing").join("config").join("dev.zxt.desktop");
        let store = store_at(&directory).unwrap();
        assert!(directory.parent().unwrap().is_dir());
        assert!(!directory.exists());
        assert!(store.load().unwrap().targets.is_empty());
        assert!(directory.is_dir());
    }
}
