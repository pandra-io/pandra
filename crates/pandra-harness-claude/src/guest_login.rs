//! Claude Code's login in a guest: the host's subscription token, read from the keychain item or
//! the credentials file Claude Code itself uses, reaches the guest only as a placeholder in
//! `CLAUDE_CODE_OAUTH_TOKEN`.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use pandra_fs::EnvVars;
use pandra_harness::{
    CredentialBinding, GuestLogin, GuestLoginInput, GuestLoginUnsupported, HostFile, HostToken,
    HostTokenError, TokenSource,
};
use pandra_package::Digest;
use pandra_protocol::LoginMethod;
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization as _;

use crate::adapter::HOST_SETTINGS;
use crate::credential::CREDENTIAL_METHODS;
use crate::env::{self, HostLogin, takes_login};

/// The ID of the host's `.credentials.json`, of which only the path is read here.
const CREDENTIALS: &str = "credentials";

/// Claude Code's login file in its configuration directory, where no keychain holds it.
pub(crate) const CREDENTIALS_JSON: &str = ".credentials.json";

/// The keychain service of the default configuration directory's login.
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// The keychain account when `$USER` is not a plain name.
const FALLBACK_ACCOUNT: &str = "claude-code-user";

/// The shape Claude Code checks a subscription token's start against.
const SUBSCRIPTION_PREFIX: &str = "sk-ant-oat01-";

/// The host's credentials file, beside the settings file: only its path is read here, by the
/// token's read when the keychain has no item.
pub(crate) fn guest_login_files(env: &EnvVars, home: &Path) -> Vec<HostFile> {
    let dir = env::host_config_dir(env).map_or_else(|| home.join(".claude"), PathBuf::from);
    vec![HostFile {
        id: CREDENTIALS,
        path: dir.join(CREDENTIALS_JSON),
        max_bytes: 0,
    }]
}

/// The host's subscription login as a guest uses it, unless the host's settings log Claude Code in
/// another way, which a VM does not get.
pub(crate) fn guest_login(
    input: &GuestLoginInput<'_>,
) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
    let settings = input
        .host_files
        .get(HOST_SETTINGS)
        .map_or_default(|settings| HostLogin::from_settings(settings));
    if settings.api_key_helper.is_some() {
        return Err(GuestLoginUnsupported {
            reason: "this computer's Claude Code logs in with its settings' apiKeyHelper",
        });
    }
    if settings
        .env
        .iter()
        .any(|(name, value)| takes_login(name, value))
    {
        return Err(GuestLoginUnsupported {
            reason: "this computer's Claude Code logs in with a variable of its settings' env",
        });
    }
    // The variable of a subscription token holds no refresh token, so the guest never asks for
    // one and no endpoint is answered.
    let method = CREDENTIAL_METHODS
        .iter()
        .find(|method| method.method == LoginMethod::Subscription)
        .expect("Claude Code has a subscription method");
    Ok(Some(GuestLogin {
        bindings: vec![CredentialBinding::from(method)],
        variables: vec![method.variable],
        prefix: SUBSCRIPTION_PREFIX,
        home_files: Vec::new(),
        local_endpoints: Vec::new(),
        token: TokenSource::KeychainThenFile {
            service: keychain_service(input.env),
            account: keychain_account(input.env),
            file: CREDENTIALS,
        },
        parse,
    }))
}

/// The keychain service Claude Code keeps the login of the host's configuration directory under:
/// the default directory's, or with the first 8 hexadecimal digits of the SHA-256 of the
/// directory's path in NFC.
fn keychain_service(env: &EnvVars) -> String {
    match env::host_config_dir(env) {
        None => KEYCHAIN_SERVICE.to_owned(),
        Some(dir) => {
            let normalized: String = dir.to_string_lossy().nfc().collect();
            let hex = Digest::sha256(normalized.as_bytes()).hex();
            format!("{KEYCHAIN_SERVICE}-{}", &hex[..8])
        }
    }
}

/// The keychain account: `$USER` when it is a plain name, else Claude Code's fallback.
fn keychain_account(env: &EnvVars) -> String {
    env.get("USER")
        .and_then(|user| user.to_str())
        .filter(|user| {
            !user.is_empty()
                && user
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
        .unwrap_or(FALLBACK_ACCOUNT)
        .to_owned()
}

/// The fields of Claude Code's stored login a guest needs; the refresh token is not declared, so
/// it is never held.
#[derive(Deserialize)]
struct Stored {
    #[serde(rename = "claudeAiOauth")]
    oauth: Option<Oauth>,
}

#[derive(Deserialize)]
struct Oauth {
    #[serde(rename = "accessToken")]
    access_token: Option<String>,
    /// Milliseconds since the Unix epoch.
    #[serde(rename = "expiresAt")]
    expires_at: Option<u64>,
}

/// The access token and expiry of the keychain item's or the credentials file's JSON.
fn parse(bytes: &[u8]) -> Result<HostToken, HostTokenError> {
    let stored: Stored = serde_json::from_slice(bytes).map_err(|_| HostTokenError {
        reason: "the login is not the JSON Claude Code writes",
    })?;
    let oauth = stored.oauth.ok_or(HostTokenError {
        reason: "the login has no subscription",
    })?;
    let access = oauth
        .access_token
        .filter(|token| !token.is_empty())
        .ok_or(HostTokenError {
            reason: "the login has no access token",
        })?;
    let expires = oauth
        .expires_at
        .map(|millis| UNIX_EPOCH + Duration::from_millis(millis));
    Ok(HostToken::new(access, expires))
}
