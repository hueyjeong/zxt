use super::{Captured, CliError, decode};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use std::{ffi::OsStr, time::SystemTime};
use zeroize::Zeroizing;

pub(super) const NULL_CONFIG: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Export {
    version: u32,
    access_key_id: String,
    secret_access_key: String,
    #[serde(default)]
    session_token: String,
    expiration: Option<String>,
}

impl Drop for Export {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_key_id.zeroize();
        self.secret_access_key.zeroize();
        self.session_token.zeroize();
    }
}

pub(super) struct Credentials {
    export: Export,
    /// `None`은 수명 정보가 없는 자격(정적 키, 만료를 알리지 않는 `credential_process`)이다.
    expires: Option<SystemTime>,
    home: super::home::CliHome,
}

impl Credentials {
    pub(super) fn parse(captured: Captured) -> Result<Self, CliError> {
        let bytes = Zeroizing::new(captured.success()?);
        let export: Export = decode(&bytes)?;
        let expires = export.expiration.as_deref()
            .map(|value| DateTime::<FixedOffset>::parse_from_rfc3339(value).map(SystemTime::from))
            .transpose()
            .map_err(|_| CliError::InvalidResponse)?;
        let graphic = |value: &str| value.bytes().all(|byte| byte.is_ascii_graphic());
        if export.version != 1
            || [&export.access_key_id, &export.secret_access_key]
                .into_iter()
                .any(|value| value.is_empty() || !graphic(value))
            || !graphic(&export.session_token)
        {
            return Err(CliError::InvalidResponse);
        }
        let credentials = Self {
            export,
            expires,
            home: super::home::CliHome::new()?,
        };
        credentials.require_current()?;
        Ok(credentials)
    }

    #[cfg(test)]
    pub(super) fn expire_for_test(&mut self) {
        self.expires = Some(SystemTime::UNIX_EPOCH);
    }

    /// 수명 정보가 없는 자격은 어떤 만료 시각보다도 늦게 끝나는 것으로 본다.
    pub(super) fn expires_after(&self, other: &Self) -> bool {
        match (self.expires, other.expires) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(mine), Some(theirs)) => mine > theirs,
        }
    }

    #[cfg(test)]
    pub(super) fn expire_in_for_test(&mut self, after: std::time::Duration) {
        self.expires = Some(SystemTime::now() + after);
    }

    /// 남은 수명이 `margin`보다 짧으면 참이다. 수명 정보가 없으면 거짓이다.
    pub(super) fn expires_within(&self, margin: std::time::Duration) -> bool {
        self.expires.is_some_and(|expires| expires <= SystemTime::now() + margin)
    }

    pub(super) fn require_current(&self) -> Result<(), CliError> {
        if self.expires.is_some_and(|expires| expires <= SystemTime::now()) {
            return Err(CliError::CredentialsExpired);
        }
        Ok(())
    }

    pub(super) fn is_temporary(&self) -> bool {
        self.expires.is_some() && !self.export.session_token.is_empty()
    }

    /// S3 SDK 공급자에 넘길 값. 키는 이 호출에서만 복사한다.
    pub(crate) fn sdk(&self, provider: &'static str) -> aws_credential_types::Credentials {
        let mut builder = aws_credential_types::Credentials::builder()
            .access_key_id(&self.export.access_key_id)
            .secret_access_key(&self.export.secret_access_key)
            .provider_name(provider);
        if !self.export.session_token.is_empty() {
            builder = builder.session_token(&self.export.session_token);
        }
        if let Some(expires) = self.expires {
            builder = builder.expiry(expires);
        }
        builder.build()
    }

    pub(super) fn home(&self) -> &super::home::CliHome {
        &self.home
    }

    // AWS CLI의 명시적 --profile은 환경 자격 공급자를 끈다. 호출자는 Scope만 유지한다.
    pub(super) fn env(&self, region: &str, mut set: impl FnMut(&str, &OsStr)) {
        self.home.env(&mut set);
        // 토큰이 없는 정적 키에는 AWS_SESSION_TOKEN을 넣지 않는다. 상속 값은 CommandSpec이 이미 지운다.
        if !self.export.session_token.is_empty() {
            set("AWS_SESSION_TOKEN", OsStr::new(&self.export.session_token));
        }
        for (key, value) in [
            ("AWS_ACCESS_KEY_ID", self.export.access_key_id.as_str()),
            ("AWS_SECRET_ACCESS_KEY", &self.export.secret_access_key),
            ("AWS_CONFIG_FILE", NULL_CONFIG),
            ("AWS_SHARED_CREDENTIALS_FILE", NULL_CONFIG),
            ("AWS_DEFAULT_REGION", region),
            ("AWS_REGION", region),
        ] {
            set(key, OsStr::new(value));
        }
    }
}

pub(super) fn export_env(config: &std::path::Path, mut set: impl FnMut(&str, &OsStr)) {
    set("AWS_CONFIG_FILE", config.as_os_str());
    set("AWS_SHARED_CREDENTIALS_FILE", OsStr::new(NULL_CONFIG));
}
