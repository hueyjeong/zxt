use std::{path::PathBuf, time::{Duration, SystemTime}};

use aws_credential_types::{Credentials, provider::{ProvideCredentials, error::CredentialsError, future::ProvideCredentials as ProvideFuture}};
use aws_sdk_sso::{Client, config::Region};
use aws_smithy_async::time::SharedTimeSource;
use aws_smithy_runtime::expiring_cache::ExpiringCache;
use aws_smithy_runtime_api::client::http::SharedHttpClient;
use aws_smithy_types::{DateTime, retry::RetryConfig};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::ssm::{DirectSsoConfig, sso_cache_entry};

#[derive(Debug)]
pub(super) struct LoginRequired;

impl std::fmt::Display for LoginRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSO login required")
    }
}
impl std::error::Error for LoginRequired {}

/// 사용자 설정으로 자격을 내보내지 못한 이유. `sdk_error`가 화면 오류로 바꾼다.
#[derive(Debug)]
pub(super) struct ExportFailed(pub(super) crate::ssm::CliError);

impl std::fmt::Display for ExportFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AWS profile export failed")
    }
}
impl std::error::Error for ExportFailed {}

/// 정적 키·`credential_process`·역할 프로필의 자격을 사용자 실제 설정으로 내보낸다.
pub(super) struct External {
    scope: crate::ssm::Scope,
    /// 저장 때 시험한 계정. 다시 내보낼 때마다 대조한다. 연결 시험이면 없다.
    expected: Option<String>,
    cache: ExpiringCache<Credentials, CredentialsError>,
}

impl std::fmt::Debug for External {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("External")
    }
}

/// 만료 시각이 없는 자격도 이 간격마다 다시 내보낸다.
const EXTERNAL_REFRESH: Duration = Duration::from_secs(15 * 60);

impl External {
    pub(super) fn new(scope: crate::ssm::Scope, expected: Option<String>) -> Self {
        Self { scope, expected, cache: ExpiringCache::new(Duration::from_secs(60)) }
    }

    async fn fetch(&self) -> Result<(Credentials, SystemTime), CredentialsError> {
        // 열기 한도에 걸려 이 future가 버려지면 `kill_on_drop`이 자식을 끝낸다.
        let credentials = crate::ssm::export_external(&self.scope, self.expected.as_deref(), &crate::ssm::CancellationToken::new()).await
            .map_err(|error| CredentialsError::provider_error(ExportFailed(error)))?;
        let refresh = SystemTime::now() + EXTERNAL_REFRESH;
        let expiry = credentials.expiry().map_or(refresh, |expiry| expiry.min(refresh));
        Ok((credentials, expiry))
    }
}

impl ProvideCredentials for External {
    fn provide_credentials<'a>(&'a self) -> ProvideFuture<'a> where Self: 'a {
        ProvideFuture::new(async move {
            if let Some(credentials) = self.cache.yield_or_clear_if_expired(SystemTime::now()).await {
                return Ok(credentials);
            }
            self.cache.get_or_load(|| self.fetch()).await
        })
    }
}

#[derive(Debug)]
pub(super) struct Provider {
    client: Client,
    account: String,
    role: String,
    token_path: PathBuf,
    clock: SharedTimeSource,
    cache: ExpiringCache<Credentials, CredentialsError>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedToken {
    access_token: String,
    expires_at: String,
}

impl Provider {
    pub(super) fn new(config: DirectSsoConfig, home: PathBuf, transport: SharedHttpClient, clock: SharedTimeSource) -> Self {
        let token_path = home.join(sso_cache_entry(config.cache_key()));
        let region = config.region;
        let endpoint = format!("https://portal.sso.{region}.{}", super::dns_suffix(&region));
        let client = Client::from_conf(aws_sdk_sso::Config::builder()
            .behavior_version_latest()
            .region(Region::new(region))
            .endpoint_url(endpoint)
            .http_client(transport)
            .retry_config(RetryConfig::disabled())
            .timeout_config(super::response_timeout())
            .sleep_impl(aws_smithy_async::rt::sleep::TokioSleep::new())
            .build());
        Self { client, account: config.account, role: config.role, token_path, clock,
            cache: ExpiringCache::new(Duration::from_secs(15)) }
    }

    async fn fetch(&self) -> Result<(Credentials, SystemTime), CredentialsError> {
        use std::io::{ErrorKind, Read};
        let path = self.token_path.clone();
        let token = tokio::task::spawn_blocking(move || {
            let io_error = |error: std::io::Error| if error.kind() == ErrorKind::NotFound {
                CredentialsError::provider_error(LoginRequired)
            } else {
                CredentialsError::provider_error(error)
            };
            let metadata = path.symlink_metadata().map_err(io_error)?;
            if !metadata.is_file() || metadata.len() > 1024 * 1024 {
                return Err(CredentialsError::unhandled("invalid SSO cache file"));
            }
            let mut bytes = Zeroizing::new(Vec::new());
            std::fs::File::open(path).and_then(|file| file.take(1024 * 1024 + 1).read_to_end(&mut bytes)).map_err(io_error)?;
            if bytes.len() > 1024 * 1024 {
                return Err(CredentialsError::unhandled("invalid SSO cache size"));
            }
            let token: CachedToken = serde_json::from_slice(&bytes).map_err(CredentialsError::unhandled)?;
            Ok::<_, CredentialsError>((Zeroizing::new(token.access_token), token.expires_at))
        }).await.map_err(CredentialsError::unhandled)??;
        let (token, expires_at) = token;
        let expiration: SystemTime = DateTime::from_str(&expires_at, aws_smithy_types::date_time::Format::DateTime)
            .map_err(CredentialsError::unhandled)?.try_into().map_err(CredentialsError::unhandled)?;
        if token.is_empty() || expiration <= self.clock.now() {
            return Err(CredentialsError::provider_error(LoginRequired));
        }
        let output = self.client.get_role_credentials().account_id(&self.account).role_name(&self.role)
            .access_token(&*token).send().await.map_err(CredentialsError::provider_error)?;
        let role = output.role_credentials.ok_or_else(|| CredentialsError::unhandled("SSO role credentials missing"))?;
        let expiry: SystemTime = DateTime::from_millis(role.expiration).try_into().map_err(CredentialsError::unhandled)?;
        let required = || CredentialsError::unhandled("incomplete SSO role credentials");
        let access = role.access_key_id.filter(|value| !value.is_empty()).ok_or_else(required)?;
        let secret = role.secret_access_key.filter(|value| !value.is_empty()).ok_or_else(required)?;
        let token = role.session_token.filter(|value| !value.is_empty()).ok_or_else(required)?;
        if expiry <= self.clock.now() { return Err(required()); }
        Ok((Credentials::builder().access_key_id(access).secret_access_key(secret).session_token(token)
            .expiry(expiry).account_id(&self.account).provider_name("approved-sso").build(), expiry))
    }
}

impl ProvideCredentials for Provider {
    fn provide_credentials<'a>(&'a self) -> ProvideFuture<'a> where Self: 'a {
        ProvideFuture::new(async move {
            if let Some(credentials) = self.cache.yield_or_clear_if_expired(self.clock.now()).await {
                return Ok(credentials);
            }
            self.cache.get_or_load(|| self.fetch()).await
        })
    }
}

/// 계정 불일치를 한 번 본 공급자는 탭이 살아 있는 동안 다시 내보내지 않는다.
/// 생체 인증 창을 띄우는 `credential_process`가 S3 작업마다 다시 뜨지 않게 한다.
#[derive(Debug)]
pub(super) struct StopAfterMismatch<P> {
    inner: P,
    stopped: std::sync::atomic::AtomicBool,
}

impl<P> StopAfterMismatch<P> {
    pub(super) fn new(inner: P) -> Self {
        Self { inner, stopped: std::sync::atomic::AtomicBool::new(false) }
    }
}

fn mismatch() -> CredentialsError {
    CredentialsError::provider_error(ExportFailed(crate::ssm::CliError::CallerChanged))
}

impl<P: ProvideCredentials> ProvideCredentials for StopAfterMismatch<P> {
    fn provide_credentials<'a>(&'a self) -> ProvideFuture<'a> where Self: 'a {
        use std::{error::Error as _, sync::atomic::Ordering};
        ProvideFuture::new(async move {
            if self.stopped.load(Ordering::SeqCst) {
                return Err(mismatch());
            }
            let result = self.inner.provide_credentials().await;
            if let Err(error) = &result
                && error.source().and_then(|source| source.downcast_ref::<ExportFailed>())
                    .is_some_and(|ExportFailed(error)| *error == crate::ssm::CliError::CallerChanged)
            {
                self.stopped.store(true, Ordering::SeqCst);
            }
            result
        })
    }
}
