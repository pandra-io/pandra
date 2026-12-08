//! Codex's login in a guest: the host's ChatGPT login of `auth.json` reaches the guest only as a
//! placeholder in the variable of the run's `pandra-chatgpt` provider; a login outside Codex's
//! store (the shell's key, a provider of `config.toml`) does not carry into a VM.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pandra_fs::EnvVars;
use pandra_harness::{
    CredentialBinding, GuestLogin, GuestLoginInput, GuestLoginUnsupported, HostFile, HostToken,
    HostTokenError, TokenSource,
};
use pandra_protocol::HeaderForm;
use serde::Deserialize;
use serde_json::Value;

use crate::adapter::{AUTH_JSON, HOST_AUTH, host_config, host_dir, in_keyring, shell_key};
use crate::config::PROVIDER_KEY_VAR;

/// The provider Codex selects without a `model_provider`, which its login serves.
const OPENAI: &str = "openai";

/// The most bytes of the host's `auth.json` a guest login reads.
const MAX_AUTH_BYTES: u64 = 64 * 1024;

/// The origin of ChatGPT's backend, where the login's token goes.
const CHATGPT_ORIGIN: &str = "https://chatgpt.com";

/// The host's `auth.json`, read whole for a guest login.
pub(crate) fn guest_login_files(env: &EnvVars, home: &Path) -> Vec<HostFile> {
    vec![HostFile {
        id: HOST_AUTH,
        path: host_dir(env, home).join(AUTH_JSON),
        max_bytes: MAX_AUTH_BYTES,
    }]
}

/// Whether the host has a login in `auth.json` that a guest may use, before its contents are
/// read; the shell's `CODEX_API_KEY` and a provider of the host's `config.toml` are refused, and
/// no `auth.json`, or a login in the keyring, is none.
fn stored_login(
    env: &EnvVars,
    host_files: &BTreeMap<&'static str, Vec<u8>>,
) -> Result<bool, GuestLoginUnsupported> {
    if shell_key(env).is_some() {
        return Err(GuestLoginUnsupported {
            reason: "this computer's CODEX_API_KEY is not given to a VM",
        });
    }
    let host = host_config(host_files);
    let provider = host
        .as_ref()
        .and_then(|host| host.get("model_provider"))
        .and_then(Value::as_str);
    if provider.is_some_and(|provider| provider != OPENAI) {
        return Err(GuestLoginUnsupported {
            reason: "this computer's Codex uses a provider of its config.toml",
        });
    }
    Ok(host_files.contains_key(HOST_AUTH) && !in_keyring(host.as_ref(), host_files))
}

/// The host's ChatGPT login as a guest uses it: its access token at ChatGPT's backend, behind
/// the placeholder of `PANDRA_CODEX_API_KEY`. A login of another kind is refused.
pub(crate) fn guest_login(
    input: &GuestLoginInput<'_>,
) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
    if !stored_login(input.env, input.host_files)? {
        return Ok(None);
    }
    // Only the kind is read here; a file that is not JSON is the token's parse error, and the
    // parse checks the kind again on the bytes each read of the token gives.
    let mode = input
        .host_files
        .get(HOST_AUTH)
        .and_then(|auth| serde_json::from_slice::<Mode>(auth).ok());
    if mode.is_some_and(|mode| !is_chatgpt(mode.auth_mode.as_ref())) {
        return Err(GuestLoginUnsupported {
            reason: "only Codex's ChatGPT login can be used",
        });
    }
    Ok(Some(GuestLogin {
        bindings: vec![CredentialBinding {
            header: "authorization",
            form: HeaderForm::Bearer,
            origin_url: CHATGPT_ORIGIN.to_owned(),
        }],
        variables: vec![PROVIDER_KEY_VAR],
        prefix: "",
        home_files: Vec::new(),
        local_endpoints: Vec::new(),
        token: TokenSource::HostFile(HOST_AUTH),
        parse,
    }))
}

/// The kind of login `auth.json` holds.
#[derive(Deserialize)]
struct Mode {
    #[serde(default, deserialize_with = "present")]
    auth_mode: Option<Value>,
}

/// The fields of `auth.json` a guest needs; the refresh token and every other field are not
/// declared, so they are never held.
#[derive(Deserialize)]
struct Stored {
    #[serde(default, deserialize_with = "present")]
    auth_mode: Option<Value>,
    tokens: Option<Tokens>,
}

/// A field's value of any JSON type, `null` included, so that only a missing field is `None`.
fn present<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(reader).map(Some)
}

/// Whether `mode`, the kind `auth.json` names, is a ChatGPT login: the text `chatgpt`, or no
/// kind at all.
fn is_chatgpt(mode: Option<&Value>) -> bool {
    mode.is_none_or(|mode| mode.as_str() == Some("chatgpt"))
}

#[derive(Deserialize)]
struct Tokens {
    access_token: Option<String>,
}

/// The claim of the access token's payload that Codex renews by.
#[derive(Deserialize)]
struct Claims {
    exp: Option<u64>,
}

/// The access token of `auth.json` and its expiry, the `exp` of its JWT payload, decoded without
/// the signature as Codex reads it; a token whose payload cannot be read has no known expiry.
fn parse(bytes: &[u8]) -> Result<HostToken, HostTokenError> {
    let stored: Stored = serde_json::from_slice(bytes).map_err(|_| HostTokenError {
        reason: "the login is not the JSON Codex writes",
    })?;
    if !is_chatgpt(stored.auth_mode.as_ref()) {
        return Err(HostTokenError {
            reason: "the login is not a ChatGPT login",
        });
    }
    let access = stored
        .tokens
        .and_then(|tokens| tokens.access_token)
        .filter(|token| !token.is_empty())
        .ok_or(HostTokenError {
            reason: "the login has no access token",
        })?;
    let expires = access
        .split('.')
        .nth(1)
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|payload| serde_json::from_slice::<Claims>(&payload).ok())
        .and_then(|claims| claims.exp)
        .and_then(|exp| UNIX_EPOCH.checked_add(Duration::from_secs(exp)));
    Ok(HostToken::new(access, expires))
}
