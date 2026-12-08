//! The credential chain: Pandra's own login file, then Docker's configuration and its helpers,
//! then anonymous access. A missing or failing helper stops the chain, so no other account's
//! credential is used in its place.

use std::collections::HashSet;
use std::path::Path;

use pandra_fs::{CancelToken, Dirs, EnvVars};

use super::helper::run_helper;
use crate::{
    ConfigEntry, Credential, CredentialError, CredentialSource, DockerConfig, OwnCredentials,
    RegistryHost,
};

/// Where an operation looks for registry credentials.
#[derive(Debug, Clone, Copy)]
pub struct CredentialChain<'a> {
    /// The environment snapshot: `DOCKER_CONFIG`, and the `PATH` and environment of helpers.
    pub env: &'a EnvVars,
    /// Pandra's data directory, for its login file, and the home directory, for Docker's.
    pub dirs: &'a Dirs,
    /// Cancels a running helper.
    pub cancel: &'a CancelToken,
}

/// One registry with a login, for `auth status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribedLogin {
    /// The registry, as `host[:port]`.
    pub host: String,
    /// Where its login comes from.
    pub source: CredentialSource,
    /// The user name, when it is known without running a helper.
    pub username: Option<String>,
}

/// The logins the chain knows of without running a helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    /// One entry per registry, in the order a pull would use them.
    pub registries: Vec<DescribedLogin>,
    /// Whether Docker's `credsStore` may hold logins for registries not listed.
    pub helpers_not_listed: bool,
}

impl CredentialChain<'_> {
    /// The credential for `host`, or `None` for anonymous access.
    ///
    /// # Errors
    ///
    /// A damaged login file or Docker configuration, and a helper that is missing, fails, or
    /// times out: never a fall-through to the next source.
    pub async fn resolve(
        &self,
        host: &RegistryHost,
    ) -> Result<Option<Credential>, CredentialError> {
        if let Some(own) = OwnCredentials::open(self.dirs).lookup(host)? {
            return Ok(Some(own));
        }
        let Some(docker) = DockerConfig::load(self.env, self.dirs.home())? else {
            return Ok(None);
        };
        match docker.entry(host)? {
            Some(ConfigEntry::Helper { name, key }) => {
                let source = helper_source(&name, docker.file(), key.clone());
                run_helper(
                    &name,
                    &host.docker_key(),
                    (docker.file(), &key),
                    source,
                    self.env,
                    self.cancel,
                )
                .await
            }
            Some(ConfigEntry::Static(credential)) => Ok(Some(credential)),
            None => Ok(None),
        }
    }

    /// The logins in Pandra's file and Docker's configuration, without running a helper.
    ///
    /// # Errors
    ///
    /// A damaged login file or Docker configuration.
    pub fn describe(&self) -> Result<Described, CredentialError> {
        let mut registries: Vec<DescribedLogin> = OwnCredentials::open(self.dirs)
            .hosts()?
            .into_iter()
            .map(|(host, username)| DescribedLogin {
                host,
                source: CredentialSource::PandraFile,
                username: Some(username),
            })
            .collect();
        let mut helpers_not_listed = false;
        if let Some(docker) = DockerConfig::load(self.env, self.dirs.home())? {
            helpers_not_listed = docker.has_creds_store();
            let mut listed: HashSet<String> =
                registries.iter().map(|login| login.host.clone()).collect();
            for host in docker.hosts() {
                if !listed.insert(host.clone()) {
                    continue;
                }
                // What a pull would use for this host: `credsStore` wins over an `auths` entry,
                // and a key a pull never matches lists nothing.
                let Some(entry) = RegistryHost::parse(&format!("oci://{host}"))
                    .ok()
                    .map(|registry| docker.entry(&registry))
                    .transpose()?
                    .flatten()
                else {
                    continue;
                };
                let (source, username) = match entry {
                    ConfigEntry::Helper { name, key } => {
                        (helper_source(&name, docker.file(), key), None)
                    }
                    ConfigEntry::Static(credential) => {
                        (credential.source, Some(credential.username))
                    }
                };
                registries.push(DescribedLogin {
                    host,
                    source,
                    username,
                });
            }
        }
        Ok(Described {
            registries,
            helpers_not_listed,
        })
    }
}

/// The source of a login that the helper `docker-credential-<name>` holds, named by `key` in
/// Docker's configuration `file`.
fn helper_source(name: &str, file: &Path, key: String) -> CredentialSource {
    CredentialSource::DockerHelper {
        helper: format!("docker-credential-{name}"),
        file: file.to_owned(),
        key,
    }
}
