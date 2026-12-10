mod aws_install;
mod cli;
mod credentials;
mod home;
pub mod ipc;
mod plugin;
mod profile;
mod session;
pub(crate) mod target_login;
#[cfg(windows)]
pub(crate) mod windows_acl;

pub use cli::{CliError, CommandSpec};
pub(crate) use home::{sso_cache_entry, user_home};
pub(crate) use profile::{DirectSsoConfig, ExternalConfig, ProfileAuth, ProfileKind};
pub use session::{SessionLookup, StartPermit, StartRequest, VerificationError, VerifiedSession};
pub(crate) use session::{AssumedRole, ForwardGuard, ForwardPermit, SessionDocument, start_rejection, valid_session_id};
#[cfg(test)]
pub(crate) use session::fixture_start;
pub use tokio_util::sync::CancellationToken;

use cli::{Captured, Tool};
use credentials::{Credentials, export_env};
use profile::Profiles;
use serde::{Deserialize, de::DeserializeOwned};
use std::{path::{Path, PathBuf}, sync::Arc};

/// 실제 노드 시험 전용이다. 이 프로필은 앱이 지원하는 프로필이 아니어도 사용자 AWS 설정으로 자격만 내보내고,
/// 신원 확인·노드 조회·세션 시작과 종료는 앱 경로를 그대로 쓴다.
#[cfg(test)]
pub(crate) static LIVE_EXPORT_PROFILE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 두 번째 값은 `aws login` 프로필 지원 여부(AWS CLI 2.32.0 이상)다.
pub struct AwsCli(Arc<Path>, bool);

const LOGIN_CLI_MINIMUM: &str = "2.32.0";

#[derive(Clone, Eq, PartialEq)]
pub struct Scope {
    profile: Arc<str>,
    region: Arc<str>,
}

impl Scope {
    pub fn new(profile: String, region: String) -> Result<Self, CliError> {
        validate_profile(&profile)?;
        if !valid_region(&region) {
            return Err(CliError::InvalidRegion);
        }
        Ok(Self {
            profile: profile.into(),
            region: region.into(),
        })
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    pub(crate) fn direct_sso_config(&self) -> Result<DirectSsoConfig, CliError> {
        Profiles::load()?.take_sso_config(self.profile())
    }

    pub(crate) fn auth(&self) -> Result<ProfileAuth, CliError> {
        Profiles::load()?.auth(self.profile())
    }

    fn command(
        &self,
        program: &Arc<Path>,
        service: &str,
        action: &str,
        extras: &[&str],
    ) -> CommandSpec {
        let mut args = vec![
            service,
            action,
            "--region",
            &self.region,
            "--output",
            "json",
        ];
        args.extend_from_slice(extras);
        CommandSpec::aws(program, &args)
    }
}

impl AwsCli {
    pub async fn probe(cancel: &CancellationToken) -> Result<Self, CliError> {
        Profiles::load()?;
        let program = Tool::Aws.resolve()?;
        let result = CommandSpec::version(Tool::Aws, program.clone())
            .capture(cancel)
            .await?;
        let version = [&result.stdout, &result.stderr].into_iter().find_map(|output| {
            std::str::from_utf8(output)
                .ok()
                .and_then(|line| line.trim().strip_prefix("aws-cli/"))
                .and_then(|line| line.split_ascii_whitespace().next())
                .and_then(plugin::numeric_version)
                .filter(|version| version[0] == 2 && *version >= [2, 31, 0, 0])
        });
        result.success()?;
        let Some(version) = version else {
            return Err(CliError::AwsCliNotV2);
        };
        Ok(Self(program, version >= [2, 32, 0, 0]))
    }

    /// `aws login` 프로필은 `login_session`을 아는 CLI에서만 내보내거나 로그인할 수 있다.
    fn require_auth_support(&self, auth: &ProfileAuth) -> Result<(), CliError> {
        match auth {
            ProfileAuth::Login(_) if !self.1 => Err(CliError::AwsCliUpgradeRequired { minimum: LOGIN_CLI_MINIMUM }),
            _ => Ok(()),
        }
    }

    pub async fn check_plugin(&self, cancel: &CancellationToken) -> Result<(), CliError> {
        let home = home::CliHome::new()?;
        let cwd = home.path();
        plugin::checked_path(&self.0, cwd, cancel).await?;
        Ok(())
    }

    pub async fn profiles(&self, cancel: &CancellationToken) -> Result<Vec<(String, ProfileKind)>, CliError> {
        let profiles = Profiles::load()?;
        let output = self.profiles_command().capture(cancel).await?.success()?;
        // `aws login`을 모르는 CLI에서는 login 프로필을 고를 수 없게 목록에서 뺀다.
        filter_profiles(&profiles, &output, self.1)?
            .into_iter()
            .map(|name| profiles.auth(&name).map(|auth| (name, auth.kind())))
            .collect()
    }

    /// 프로필이 하나도 없는 사용자를 위해 `aws login`으로 `default` 프로필을 만든다.
    /// CLI가 사용자 설정 파일에 직접 쓰므로, 프로필이 하나라도 있으면 어떤 종류든 실행하지 않는다.
    pub async fn first_login(&self, region: &str, cancel: &CancellationToken) -> Result<(), CliError> {
        if !valid_region(region) {
            return Err(CliError::InvalidRegion);
        }
        if !self.1 {
            return Err(CliError::AwsCliUpgradeRequired { minimum: LOGIN_CLI_MINIMUM });
        }
        if !Profiles::load()?.is_empty() {
            return Err(CliError::UnsupportedProfile);
        }
        let config = profile::config_path()?;
        let cache = profile::login_cache_dir()?;
        self.first_login_command(region).login_with_config(&config, Some(&cache), cancel).await
    }

    // 리전을 넘겨 새 프로필의 대화형 리전 질문을 막는다.
    fn first_login_command(&self, region: &str) -> CommandSpec {
        CommandSpec::aws(&self.0, &["login", "--profile", "default", "--region", region])
    }

    pub async fn configured_region(
        &self,
        profile: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, CliError> {
        validate_profile(profile)?;
        require_supported_profile(profile)?;
        parse_region(self.region_command(profile).capture(cancel).await?)
    }

    pub async fn online_nodes(
        &self,
        scope: &Scope,
        cancel: &CancellationToken,
    ) -> Result<Vec<OnlineNode>, CliError> {
        self.online_inventory(scope, cancel).await.map(|(_, nodes)| nodes)
    }

    /// 노드 목록과, 노드 수와 관계없이 그 목록을 조회한 STS 호출자 ARN.
    pub(crate) async fn online_inventory(
        &self,
        scope: &Scope,
        cancel: &CancellationToken,
    ) -> Result<(Arc<str>, Vec<OnlineNode>), CliError> {
        #[cfg(test)]
        if LIVE_EXPORT_PROFILE.get().is_some_and(|live| live == scope.profile()) {
            let source = Source::Isolated { config: String::new(), home: Arc::new(home::CliHome::new()?) };
            return self.online_nodes_with(scope, source, |spec| async move {
                if spec.args().get(1).is_some_and(|arg| arg == "export-credentials") {
                    let args = ["configure", "export-credentials", "--profile", scope.profile(), "--format", "process"];
                    return CommandSpec::aws(&self.0, &args).capture(cancel).await;
                }
                spec.capture(cancel).await
            }).await;
        }
        let source = self.source(scope, &scope.auth()?, cancel).await?;
        self.online_nodes_with(scope, source, |spec| async move { spec.capture(cancel).await }).await
    }

    /// SSO·`aws login`은 합성 설정과 격리 홈에서, `External`은 사용자 실제 설정에서 자격을 내보낸다.
    async fn source(&self, scope: &Scope, auth: &ProfileAuth, cancel: &CancellationToken) -> Result<Source, CliError> {
        self.require_auth_support(auth)?;
        match auth {
            ProfileAuth::External(ExternalConfig { interactive: true, .. }) => Err(CliError::InteractiveRequired),
            ProfileAuth::External(_) => Ok(Source::user()?),
            _ => Ok(Source::Isolated {
                config: auth.cli_ini_for("default", scope.region())?,
                home: Arc::new(export_home(auth, cancel).await?),
            }),
        }
    }

    /// 격리 홈 밖에서 실행하는 유일한 호출이다. 프로필 목록을 읽은 설정·자격 파일 경로를 명시하고,
    /// 상속 환경의 `AWS_*`는 CommandSpec이 지운다. 입력은 닫혀 있고 한도는 일반 조회와 같다.
    fn user_export_command(&self, profile: &str, config: PathBuf, credentials: PathBuf) -> Result<CommandSpec, CliError> {
        validate_profile(profile)?;
        Ok(CommandSpec::aws(&self.0, &["configure", "export-credentials", "--profile", profile, "--format", "process"])
            .with_user_files(config, credentials))
    }

    /// 프로필 자격을 내보내고 STS 신원 확인만 한다. 노드 조회는 하지 않는다.
    pub(crate) async fn check_identity(
        &self,
        scope: &Scope,
        auth: &ProfileAuth,
        cancel: &CancellationToken,
    ) -> Result<(), CliError> {
        let source = self.source(scope, auth, cancel).await?;
        let mut capture = |spec: CommandSpec| async move { spec.capture(cancel).await };
        self.caller_with(scope, source, &mut capture).await.map(drop)
    }

    // Tauri 작업은 캡처 클로저를 빌리지 않는 Send 퓨처를 사용한다.
    async fn online_nodes_with<F>(
        &self,
        scope: &Scope,
        source: Source,
        mut capture: impl FnMut(CommandSpec) -> F + Send,
    ) -> Result<(Arc<str>, Vec<OnlineNode>), CliError>
    where
        F: Future<Output = Result<Captured, CliError>> + Send,
    {
        let (credentials, owner, role) = self.caller_with(scope, source, &mut capture).await?;
        let result = capture(
            self.nodes_command(scope)
                .with_credentials(scope, &credentials),
        )
        .await?;
        self.parse_online_nodes(scope, owner.clone(), role, credentials, result).map(|nodes| (owner, nodes))
    }

    async fn caller_with<F>(
        &self,
        scope: &Scope,
        source: Source,
        capture: &mut (impl FnMut(CommandSpec) -> F + Send),
    ) -> Result<(Arc<Credentials>, Arc<str>, Option<Arc<AssumedRole>>), CliError>
    where
        F: Future<Output = Result<Captured, CliError>> + Send,
    {
        use std::io::Write;

        let (config, home) = match source {
            Source::Isolated { config, home } => (config, home),
            Source::User { config, credentials } => {
                let exported = interactive_on_timeout(capture(self.user_export_command(scope.profile(), config, credentials)?).await);
                let credentials = Arc::new(Credentials::parse(exported?)?);
                let identity = session::identity_command(&self.0, scope, &credentials);
                let (owner, role) = session::captured_caller(capture(identity).await?)?;
                return Ok((credentials, owner, role));
            }
        };
        let mut snapshot =
            tempfile::NamedTempFile::new_in(home.path()).map_err(|_| CliError::ProcessIo)?;
        snapshot
            .write_all(config.as_bytes())
            .map_err(|_| CliError::ProcessIo)?;
        let export = CommandSpec::aws(
            &self.0,
            &[
                "configure",
                "export-credentials",
                "--profile",
                "default",
                "--format",
                "process",
            ],
        )
        .with_config(snapshot.path(), home.clone());
        let credentials = Arc::new(Credentials::parse(capture(export).await?)?);
        // SSO·aws login은 임시 자격만 낸다. 토큰이나 만료가 빠졌으면 응답 오류다.
        if !credentials.is_temporary() {
            return Err(CliError::InvalidResponse);
        }
        drop(snapshot);
        // 마지막 참조이므로 `aws login` 갱신 잠금도 여기서 풀린다. 신원 조회는 잠금 밖에서 한다.
        drop(home);
        let identity = session::identity_command(&self.0, scope, &credentials);
        let (owner, role) = session::captured_caller(capture(identity).await?)?;
        Ok((credentials, owner, role))
    }

    #[cfg(test)]
    pub fn relogin_command(&self, scope: &Scope, cause: CliError) -> Result<CommandSpec, CliError> {
        if cause != CliError::SsoLoginRequired {
            return Err(CliError::SsoLoginNotApplicable);
        }
        self.login_command(scope, &scope.auth()?)
    }

    pub async fn relogin(
        &self,
        scope: &Scope,
        cause: CliError,
        cancel: &CancellationToken,
    ) -> Result<(), CliError> {
        if cause != CliError::SsoLoginRequired {
            return Err(CliError::SsoLoginNotApplicable);
        }
        self.relogin_saved(scope, &scope.auth()?, cancel).await
    }

    pub(crate) async fn relogin_saved(
        &self, scope: &Scope, approved: &ProfileAuth, cancel: &CancellationToken,
    ) -> Result<(), CliError> {
        use std::io::Write;

        if scope.auth()? != *approved { return Err(CliError::CallerChanged); }
        self.require_auth_support(approved)?;
        let cache = match approved {
            ProfileAuth::Sso(_) => None,
            ProfileAuth::Login(_) => Some(profile::login_cache_dir()?),
            ProfileAuth::External(_) => return Err(CliError::SsoLoginNotApplicable),
        };
        let mut snapshot = tempfile::NamedTempFile::new().map_err(|_| CliError::ProcessIo)?;
        snapshot.write_all(approved.cli_ini_for(scope.profile(), scope.region())?.as_bytes()).map_err(|_| CliError::ProcessIo)?;
        self.login_command(scope, approved)?.login_with_config(snapshot.path(), cache.as_deref(), cancel).await
    }

    fn login_command(&self, scope: &Scope, auth: &ProfileAuth) -> Result<CommandSpec, CliError> {
        let profile = scope.profile();
        Ok(match auth {
            // 로그인 리전은 관리 노드 리전이 아니라 프로필의 IAM Identity Center 설정을 따른다.
            ProfileAuth::Sso(_) => CommandSpec::aws(&self.0, &["sso", "login", "--profile", profile]),
            // 리전을 넘겨 CLI의 대화형 리전 질문을 막는다. 다른 계정으로 로그인하면 CLI가 덮어쓰기를 묻고,
            // 입력이 닫혀 있으므로 실패한다.
            ProfileAuth::Login(config) => CommandSpec::aws(
                &self.0, &["login", "--profile", profile, "--region", config.login_region(scope.region())],
            ),
            ProfileAuth::External(_) => return Err(CliError::SsoLoginNotApplicable),
        })
    }

    fn profiles_command(&self) -> CommandSpec {
        CommandSpec::aws(&self.0, &["configure", "list-profiles"])
    }

    fn region_command(&self, profile: &str) -> CommandSpec {
        CommandSpec::aws(
            &self.0,
            &["configure", "get", "region", "--profile", profile],
        )
    }

    fn nodes_command(&self, scope: &Scope) -> CommandSpec {
        scope.command(&self.0, "ssm", "describe-instance-information", &[])
    }

    /// `--instance-ids`와 달리 필터는 종료돼 없어진 ID가 섞여도 묶음 전체를 거부하지 않는다.
    fn instances_command(&self, scope: &Scope, ids: &[String]) -> CommandSpec {
        let filter = format!("Name=instance-id,Values={}", ids.join(","));
        scope.command(&self.0, "ec2", "describe-instances", &["--filters", &filter])
    }

    /// EC2 노드 이름을 Name 태그로 바꾼다. 태그 조회가 실패하면 SSM 응답의 호스트 이름을 그대로 둔다.
    pub async fn apply_name_tags(&self, nodes: &mut [OnlineNode], cancel: &CancellationToken) -> Result<(), CliError> {
        self.apply_name_tags_with(nodes, |spec| async move { spec.capture_with_timeout(cancel, TAG_LOOKUP_TIMEOUT).await })
            .await
    }

    async fn apply_name_tags_with<F>(
        &self,
        nodes: &mut [OnlineNode],
        mut capture: impl FnMut(CommandSpec) -> F + Send,
    ) -> Result<(), CliError>
    where
        F: Future<Output = Result<Captured, CliError>> + Send,
    {
        let ids: Vec<String> = nodes.iter().map(|node| node.instance_id.clone()).filter(|id| id.starts_with("i-")).collect();
        for chunk in ids.chunks(TAG_LOOKUP_BATCH) {
            let spec = self.instances_command(&nodes[0].scope, chunk).with_credentials(&nodes[0].scope, &nodes[0].credentials);
            match capture(spec).await {
                Err(CliError::Cancelled) => return Err(CliError::Cancelled),
                result => {
                    if let Err(error) = merge_name_tags(nodes, result) {
                        // 오류 분류만 남긴다. CLI 원문과 자격 정보는 남기지 않는다.
                        eprintln!("SSM 이름 태그 조회 실패, 호스트 이름 사용: {error:?}");
                        // 한 묶음이 실패하면 남은 묶음도 같은 이유로 한도까지 기다리므로 그만둔다.
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

const TAG_LOOKUP_BATCH: usize = 100;
/// EC2 엔드포인트가 막힌 망에서 이미 받은 노드 목록을 오래 붙잡지 않도록 일반 조회 한도보다 짧게 둔다.
const TAG_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reservations {
    reservations: Vec<Reservation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reservation {
    instances: Vec<Ec2Instance>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Ec2Instance {
    instance_id: String,
    #[serde(default)]
    tags: Vec<Tag>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Tag {
    key: String,
    value: String,
}

fn merge_name_tags(nodes: &mut [OnlineNode], result: Result<Captured, CliError>) -> Result<(), CliError> {
    let response = decode::<Reservations>(&result?.success()?)?;
    for instance in response.reservations.into_iter().flat_map(|reservation| reservation.instances) {
        let Some(name) = instance.tags.into_iter().find(|tag| tag.key == "Name").map(|tag| tag.value).filter(|name| !name.is_empty()) else {
            continue;
        };
        if let Some(node) = nodes.iter_mut().find(|node| node.instance_id == instance.instance_id) {
            node.name = Some(name);
        }
    }
    Ok(())
}

/// 자격을 내보낼 위치.
enum Source {
    Isolated { config: String, home: Arc<home::CliHome> },
    /// 프로필 목록을 읽은 것과 같은 실제 설정·자격 파일 경로.
    User { config: PathBuf, credentials: PathBuf },
}

impl Source {
    fn user() -> Result<Self, CliError> {
        Ok(Self::User { config: profile::config_path()?, credentials: profile::credentials_path()? })
    }
}

/// 입력을 기다리다 한도를 넘긴 `credential_process`나 MFA 프롬프트다.
fn interactive_on_timeout(result: Result<Captured, CliError>) -> Result<Captured, CliError> {
    match result {
        Err(CliError::TimedOut) => Err(CliError::InteractiveRequired),
        result => result,
    }
}

/// S3 경로의 내보내기 한도. S3 열기 전체 한도(25초)보다 짧아야 입력 대기가 `InteractiveRequired`로 보인다.
pub(crate) const EXTERNAL_EXPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// `External` 프로필의 자격을 사용자 실제 설정으로 내보낸다. S3 SDK 공급자가 쓴다.
/// `expected`가 있으면 내보낼 때마다 STS 계정을 대조해, 다르면 `CallerChanged`다.
pub(crate) async fn export_external(scope: &Scope, expected: Option<&str>, cancel: &CancellationToken) -> Result<aws_credential_types::Credentials, CliError> {
    match scope.auth()? {
        ProfileAuth::External(ExternalConfig { interactive: true, .. }) => return Err(CliError::InteractiveRequired),
        ProfileAuth::External(_) => {}
        _ => return Err(CliError::UnsupportedProfile),
    }
    let (config, credentials) = (profile::config_path()?, profile::credentials_path()?);
    let cli = AwsCli::probe(cancel).await?;
    let export = cli.user_export_command(scope.profile(), config, credentials)?;
    let exported = Arc::new(Credentials::parse(interactive_on_timeout(export.capture_with_timeout(cancel, EXTERNAL_EXPORT_TIMEOUT).await)?)?);
    if let Some(expected) = expected {
        let (owner, _) = session::captured_caller(session::identity_command(&cli.0, scope, &exported).capture(cancel).await?)?;
        if session::caller_account_id(&owner) != expected {
            return Err(CliError::CallerChanged);
        }
    }
    Ok(exported.sdk("zxt-external"))
}

fn filter_profiles(profiles: &Profiles, output: &[u8], login: bool) -> Result<Vec<String>, CliError> {
    Ok(text(output)?
        .lines()
        .filter(|line| validate_profile(line).is_ok() && profiles.require(line).is_ok())
        .filter(|line| login || !profiles.is_login(line))
        .map(str::to_owned)
        .collect())
}
fn require_supported_profile(profile: &str) -> Result<(), CliError> {
    Profiles::load()?.require(profile)
}

/// 내보내기용 격리 홈. SSO는 선택한 토큰만 복사하고, `aws login`은 사용자 로그인 캐시를 가리킨다.
///
/// `aws login` 갱신은 갱신 토큰을 바꿔 캐시에 다시 쓴다. 앱 안의 내보내기끼리 같은 토큰으로 동시에
/// 갱신하지 않도록 login_session별 잠금을 홈에 담는다. 잠금은 내보내기가 끝나 홈을 버릴 때 풀린다.
async fn export_home(auth: &ProfileAuth, cancel: &CancellationToken) -> Result<home::CliHome, CliError> {
    let mut home = home::CliHome::new()?;
    match auth {
        ProfileAuth::Sso(config) => home.import_sso_token(&home::user_home()?, config.cache_key())?,
        ProfileAuth::Login(config) => {
            let lock = login_refresh_lock(&config.session);
            let guard = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CliError::Cancelled),
                guard = lock.lock_owned() => guard,
            };
            home.use_login_cache(profile::login_cache_dir()?, guard);
        }
        ProfileAuth::External(_) => return Err(CliError::SsoLoginNotApplicable),
    }
    Ok(home)
}

fn login_refresh_lock(session: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        std::sync::LazyLock::new(Default::default);
    LOCKS.lock().unwrap().entry(session.to_owned()).or_default().clone()
}

pub(crate) fn validate_profile(profile: &str) -> Result<(), CliError> {
    if profile.is_empty()
        || profile.trim() != profile
        || profile.starts_with('-')
        || profile.chars().any(char::is_control)
    {
        return Err(CliError::InvalidProfile);
    }
    Ok(())
}

pub(crate) fn valid_region(region: &str) -> bool {
    let (Some(first), Some(last)) = (region.as_bytes().first(), region.as_bytes().last()) else {
        return false;
    };
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    region.len() <= 63
        && alphanumeric(*first)
        && alphanumeric(*last)
        && region.bytes().all(|b| alphanumeric(b) || b == b'-')
}

fn parse_region(captured: Captured) -> Result<Option<String>, CliError> {
    // `configure get`은 키가 없을 때 본문과 오류 없이 1을 반환한다.
    if captured.exit_code == Some(1)
        && captured.stdout.is_empty()
        && (captured.stderr.is_empty()
            || captured
                .stderr
                .strip_suffix(b"\r\n")
                .or_else(|| captured.stderr.strip_suffix(b"\n"))
                == Some(cli::HISTORY_WARNING))
    {
        return Ok(None);
    }
    let stdout = captured.success()?;
    let region = text(&stdout)?.trim_end_matches(['\r', '\n']);
    if !valid_region(region) {
        return Err(CliError::InvalidRegion);
    }
    Ok(Some(region.to_owned()))
}

pub struct OnlineNode {
    scope: Scope,
    instance_id: String,
    name: Option<String>,
    ip: Option<String>,
    platform: Option<String>,
    owner: Arc<str>,
    role: Option<Arc<AssumedRole>>,
    credentials: Arc<Credentials>,
    program: Arc<Path>,
}

impl OnlineNode {
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// 노드 목록을 조회한 STS 호출자의 계정.
    pub fn account_id(&self) -> &str {
        session::caller_account_id(&self.owner)
    }

    /// 저장 때 연결 시험으로 확인한 계정과 STS 호출자 계정이 다르면 `CallerChanged`다.
    pub fn require_account(&self, expected: Option<&str>) -> Result<(), CliError> {
        match expected {
            Some(expected) if expected != self.account_id() => Err(CliError::CallerChanged),
            _ => Ok(()),
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn ip(&self) -> Option<&str> {
        self.ip.as_deref()
    }

    pub fn platform(&self) -> Option<&str> {
        self.platform.as_deref()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InstanceInformation {
    instance_information_list: Vec<InstanceRecord>,
    next_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InstanceRecord {
    instance_id: String,
    ping_status: PingStatus,
    computer_name: Option<String>,
    #[serde(rename = "IPAddress")]
    ip_address: Option<String>,
    platform_name: Option<String>,
    /// 하이브리드 활성화(`mi-`) 노드에만 있는 이름이다.
    name: Option<String>,
}

#[derive(Deserialize)]
enum PingStatus {
    Online,
    ConnectionLost,
    Inactive,
}

impl AwsCli {
    fn parse_online_nodes(
        &self,
        scope: &Scope,
        owner: Arc<str>,
        role: Option<Arc<AssumedRole>>,
        credentials: Arc<Credentials>,
        captured: Captured,
    ) -> Result<Vec<OnlineNode>, CliError> {
        let inventory: InstanceInformation = decode(&captured.success()?)?;
        if inventory.next_token.is_some() {
            return Err(CliError::InvalidResponse);
        }
        let mut nodes = Vec::new();
        for node in inventory.instance_information_list {
            if !valid_instance_id(&node.instance_id) {
                return Err(CliError::InvalidResponse);
            }
            if matches!(node.ping_status, PingStatus::Online) {
                let present = |value: Option<String>| value.filter(|value| !value.is_empty());
                let ssm_name = present(node.name).filter(|_| node.instance_id.starts_with("mi-"));
                nodes.push(OnlineNode {
                    scope: scope.clone(),
                    name: ssm_name.or(present(node.computer_name)),
                    ip: present(node.ip_address),
                    platform: present(node.platform_name),
                    instance_id: node.instance_id,
                    owner: owner.clone(),
                    role: role.clone(),
                    credentials: credentials.clone(),
                    program: self.0.clone(),
                });
            }
        }
        Ok(nodes)
    }
}

pub(crate) fn valid_instance_id(id: &str) -> bool {
    let suffix = if let Some(suffix) = id.strip_prefix("mi-") {
        (suffix.len() == 17).then_some(suffix)
    } else {
        id.strip_prefix("i-")
            .filter(|suffix| matches!(suffix.len(), 8 | 17))
    };
    suffix.is_some_and(|suffix| {
        suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn text(bytes: &[u8]) -> Result<&str, CliError> {
    std::str::from_utf8(bytes).map_err(|_| CliError::InvalidResponse)
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, CliError> {
    serde_json::from_slice(bytes).map_err(|_| CliError::InvalidResponse)
}

#[cfg(test)]
mod tests;
