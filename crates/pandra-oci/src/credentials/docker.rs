//! Docker's credential configuration, `config.json`: credential helpers, the default store, and
//! static `auths` entries, read only.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_PAD_INDIFFERENT;
use pandra_fs::EnvVars;
use pandra_protocol::normalized_registry;
use pandra_secrets::SecretValue;
use serde::Deserialize;

use super::TOKEN_USER;
use super::own::json_position;
use crate::{Credential, CredentialError, CredentialKind, CredentialSource, RegistryHost};

/// The `key` of a [`ConfigEntry::Helper`] that `credsStore` names, rather than a per-registry
/// `credHelpers` entry.
pub const CREDS_STORE_KEY: &str = "credsStore";

/// Docker's configuration file, as far as credentials go.
#[derive(Debug)]
pub struct DockerConfig {
    file: PathBuf,
    creds_store: Option<String>,
    cred_helpers: BTreeMap<String, String>,
    auths: BTreeMap<String, AuthEntry>,
    /// The `auths` keys by host as [`normalize_key`] gives it, each list in `auths` order, so a
    /// lookup by host reads its own keys instead of every key.
    auths_by_host: BTreeMap<String, Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    #[serde(default)]
    creds_store: Option<String>,
    #[serde(default)]
    cred_helpers: BTreeMap<String, String>,
    #[serde(default)]
    auths: BTreeMap<String, AuthEntry>,
}

/// One `auths` entry; `registrytoken` and other keys are ignored.
#[derive(Default, Deserialize)]
struct AuthEntry {
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    identitytoken: Option<String>,
}

impl fmt::Debug for AuthEntry {
    // The fields hold passwords and tokens: only which of them are present is shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthEntry")
            .field("auth", &self.auth.is_some())
            .field("username", &self.username.is_some())
            .field("password", &self.password.is_some())
            .field("identitytoken", &self.identitytoken.is_some())
            .finish()
    }
}

/// What Docker's configuration says about one registry.
#[derive(Debug)]
pub enum ConfigEntry {
    /// Ask the credential helper `docker-credential-<name>`.
    Helper {
        /// The helper's name after `docker-credential-`.
        name: String,
        /// The setting that names it: the `credHelpers` key, or `credsStore`.
        key: String,
    },
    /// A credential written in the file.
    Static(Credential),
}

impl DockerConfig {
    /// The largest `config.json` read.
    pub const MAX_BYTES: u64 = 1024 * 1024;

    /// Reads `config.json` in `DOCKER_CONFIG` when it is set and not empty, else in
    /// `<home>/.docker`; `None` when there is no such file.
    ///
    /// # Errors
    ///
    /// [`CredentialError::ConfigInvalid`] when the file cannot be read, is larger than
    /// [`DockerConfig::MAX_BYTES`], or is not JSON of the expected shape.
    pub fn load(env: &EnvVars, home: &Path) -> Result<Option<DockerConfig>, CredentialError> {
        let dir = env
            .get("DOCKER_CONFIG")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join(".docker"), PathBuf::from);
        let file = dir.join("config.json");
        let invalid = |reason: String| CredentialError::ConfigInvalid {
            file: file.clone(),
            reason,
        };
        let opened = match File::open(&file) {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(invalid(format!("cannot be read: {error}"))),
        };
        let Some(bytes) = pandra_fs::read_capped(opened, Self::MAX_BYTES)
            .map_err(|error| invalid(format!("cannot be read: {error}")))?
        else {
            return Err(invalid(format!("larger than {} bytes", Self::MAX_BYTES)));
        };
        let raw: Raw = serde_json::from_slice(&bytes)
            .map_err(|error| invalid(format!("not JSON: {}", json_position(&error))))?;
        let mut auths_by_host: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for key in raw.auths.keys() {
            auths_by_host
                .entry(normalize_key(key))
                .or_default()
                .push(key.clone());
        }
        Ok(Some(DockerConfig {
            file,
            creds_store: raw.creds_store.filter(|name| !name.is_empty()),
            cred_helpers: raw.cred_helpers,
            auths: raw.auths,
            auths_by_host,
        }))
    }

    /// The configuration's entry for `host`: its `credHelpers` entry, else `credsStore`, else an
    /// `auths` entry by its exact key, then by host with the scheme and path removed. An entry
    /// with neither `auth`, `username` and `password`, nor `identitytoken` is no entry.
    ///
    /// # Errors
    ///
    /// [`CredentialError::ConfigInvalid`] for an `auth` value that is not base64 `user:password`.
    pub fn entry(&self, host: &RegistryHost) -> Result<Option<ConfigEntry>, CredentialError> {
        let key = host.docker_key();
        if let Some(name) = self.cred_helpers.get(&key) {
            return Ok(Some(ConfigEntry::Helper {
                name: name.clone(),
                key,
            }));
        }
        if let Some(name) = &self.creds_store {
            return Ok(Some(ConfigEntry::Helper {
                name: name.clone(),
                key: CREDS_STORE_KEY.to_owned(),
            }));
        }
        let aliases: &[&str] = if host.is_docker_hub() {
            &["index.docker.io", "docker.io", "registry-1.docker.io"]
        } else {
            &[host.as_str()]
        };
        let exact = self.auths.get(&key).into_iter();
        let mut candidates: Vec<&String> = aliases
            .iter()
            .filter_map(|alias| self.auths_by_host.get(*alias))
            .flatten()
            .filter(|candidate| **candidate != key)
            .collect();
        // In `auths` order, as a scan of every key would find them.
        candidates.sort();
        let by_host = candidates
            .into_iter()
            .filter_map(|candidate| self.auths.get(candidate));
        for entry in exact.chain(by_host) {
            if let Some(credential) = self.static_credential(entry)? {
                return Ok(Some(ConfigEntry::Static(credential)));
            }
        }
        Ok(None)
    }

    /// Every `credHelpers` key and every `auths` key, with a credential or without one, as a
    /// registry host (Docker Hub as `docker.io`); a host two keys name comes twice. Docker writes
    /// an empty `auths` entry for each host its `credsStore` holds.
    #[must_use]
    pub fn hosts(&self) -> Vec<String> {
        self.cred_helpers
            .keys()
            .chain(self.auths.keys())
            .map(|key| registry_of(key))
            .collect()
    }

    /// Whether `credsStore` names a default helper.
    pub fn has_creds_store(&self) -> bool {
        self.creds_store.is_some()
    }

    /// The configuration file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    fn static_credential(&self, entry: &AuthEntry) -> Result<Option<Credential>, CredentialError> {
        let source = CredentialSource::DockerAuths {
            file: self.file.clone(),
        };
        if let Some(token) = entry
            .identitytoken
            .as_ref()
            .filter(|token| !token.is_empty())
        {
            return Ok(Some(Credential {
                username: TOKEN_USER.to_owned(),
                secret: SecretValue::new(token.clone()),
                kind: CredentialKind::IdentityToken,
                source,
            }));
        }
        if let Some(auth) = entry.auth.as_ref().filter(|auth| !auth.is_empty()) {
            let (username, password) = STANDARD_PAD_INDIFFERENT
                .decode(auth)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| {
                    text.split_once(':')
                        .map(|(user, password)| (user.to_owned(), password.to_owned()))
                })
                .ok_or_else(|| CredentialError::ConfigInvalid {
                    file: self.file.clone(),
                    reason: "auth is not base64 user:password".to_owned(),
                })?;
            return Ok(Some(Credential {
                username,
                secret: SecretValue::new(password),
                kind: CredentialKind::Password,
                source,
            }));
        }
        if let (Some(username), Some(password)) = (&entry.username, &entry.password) {
            return Ok(Some(Credential {
                username: username.clone(),
                secret: SecretValue::new(password.clone()),
                kind: CredentialKind::Password,
                source,
            }));
        }
        Ok(None)
    }
}

/// An `auths` key as a host: without `http://` or `https://`, cut at the first `/`, lowercase.
fn normalize_key(key: &str) -> String {
    let rest = key
        .strip_prefix("https://")
        .or_else(|| key.strip_prefix("http://"))
        .unwrap_or(key);
    rest.split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// A key as the registry host Pandra names it, as references do (Docker Hub as `docker.io`), or
/// the key's host form when it is not one.
fn registry_of(key: &str) -> String {
    let host = normalize_key(key);
    normalized_registry(&host).unwrap_or(host)
}
