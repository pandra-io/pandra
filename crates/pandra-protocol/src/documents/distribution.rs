//! The documents of `pandra pull`, `push`, and `auth`.

use pandra_package::{Digest, Untrusted};
use serde::{Deserialize, Serialize};

use super::{ApprovalDetail, ApprovalSummary};
use crate::Issue;

#[cfg(feature = "schema")]
use super::{ApprovalChange, ApprovalState, ChangeKind, example_digest, example_summary, parsed};

/// What `pandra pull --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = PullDocument::example()))]
pub struct PullDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The package that was pulled.
    pub pulled: PulledAgent,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The package `pandra pull` installed, and the installed reference it replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PulledAgent {
    /// The package.
    #[serde(flatten)]
    pub package: PulledPackage,
    /// The identity's installed reference that the pull replaced with another, or `null` when
    /// it replaced none.
    pub replaced: Option<Replaced>,
}

/// An installed reference that a pull or a run replaced with another reference of its identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Replaced {
    /// The replaced reference, as a command takes it.
    pub reference: String,
    /// The version of its package, or `null` when the manifest has none or cannot be read.
    pub version: Option<String>,
    /// The digest of its package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// Whether its package left the store, as nothing else held it.
    pub package_deleted: bool,
}

impl Replaced {
    /// The replaced reference as `pull` and `run` show it: `<reference> <version>`, without the
    /// version when its package has none, both through [`Untrusted`].
    #[must_use]
    pub fn shown(&self) -> String {
        match &self.version {
            Some(version) => format!("{} {}", Untrusted(&self.reference), Untrusted(version)),
            None => Untrusted(&self.reference).to_string(),
        }
    }
}

/// A package `pandra pull` stored or found unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PulledPackage {
    /// The reference as given.
    pub reference: String,
    /// The package's agent name.
    pub agent: String,
    /// The digest of the package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The Git commit it was built from, or `null` for an OCI package.
    pub revision: Option<String>,
    /// Whether the reference already named this package.
    pub unchanged: bool,
    /// What the package contains.
    pub summary: ApprovalSummary,
    /// Whether it may run without a question; pulling approves nothing.
    pub approval: ApprovalDetail,
}

/// What `pandra push --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = PushDocument::example()))]
pub struct PushDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The package that was pushed.
    pub pushed: PushedPackage,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A package `pandra push` published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PushedPackage {
    /// The package's name, from its manifest.
    pub name: String,
    /// The package's version, from its manifest.
    pub version: String,
    /// What it was pushed from: the project's absolute directory, or the `--from` reference as
    /// given.
    pub from: String,
    /// The reference it was pushed to, with its tag.
    pub to: String,
    /// The digest of the package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
}

/// What `pandra auth login --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = AuthLoginDocument::example()))]
pub struct AuthLoginDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The login that was stored.
    pub login: Login,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A login stored in Pandra's login file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Login {
    /// The registry host, with its port if any.
    pub host: String,
    /// The user name.
    pub username: String,
}

/// What `pandra auth logout --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = AuthLogoutDocument::example()))]
pub struct AuthLogoutDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// What the logout did.
    pub logout: Logout,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra auth logout` removed, and what still applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Logout {
    /// The registry host, with its port if any.
    pub host: String,
    /// Whether Pandra's login file had a login for the host.
    pub removed: bool,
    /// Whether Docker's configuration has a login for the host that still applies.
    pub docker_still_applies: bool,
    /// Whether Docker's `credsStore` may hold a login for the host.
    pub docker_may_apply: bool,
}

/// What `pandra auth status --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = AuthStatusDocument::example()))]
pub struct AuthStatusDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The registries with a login, in host order.
    pub registries: Vec<RegistryCredentialEntry>,
    /// Whether Docker's `credsStore` may hold logins that are not listed, because listing them
    /// would run its helper.
    pub helpers_not_listed: bool,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// Where the logins of registries come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CredentialSourceKind {
    /// Pandra's login file.
    PandraFile,
    /// A credential helper Docker's configuration names.
    DockerHelper,
    /// An `auths` entry of Docker's configuration.
    DockerAuths,
}

/// A registry login `pandra auth status` lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RegistryCredentialEntry {
    /// The registry host, with its port if any.
    pub host: String,
    /// Where the login comes from.
    pub source: CredentialSourceKind,
    /// The credential helper's name, or `null`.
    pub helper: Option<String>,
    /// The user name when it is known without running a helper, or `null`.
    pub username: Option<String>,
}

#[cfg(feature = "schema")]
impl PullDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            pulled: PulledAgent {
                package: PulledPackage {
                    reference: "ghcr.io/acme/reviewer:1.2.0".to_owned(),
                    agent: "reviewer".to_owned(),
                    package_digest: example_digest(),
                    revision: None,
                    unchanged: false,
                    summary: example_summary(),
                    approval: ApprovalDetail {
                        state: ApprovalState::NeedsApproval,
                        approved_digest: Some(parsed(
                            "sha256:0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9",
                        )),
                        approved_at: Some(parsed("2026-11-10T12:00:00Z")),
                        changes: vec![ApprovalChange {
                            kind: ChangeKind::ServerAdded,
                            server: Some("github".to_owned()),
                            skill: None,
                            entry: None,
                            detail: "connects to https://api.githubcopilot.com".to_owned(),
                            arguments: None,
                            hook: None,
                            directory: None,
                        }],
                    },
                },
                replaced: Some(Replaced {
                    reference: "ghcr.io/acme/reviewer:1.1.0".to_owned(),
                    version: Some("1.1.0".to_owned()),
                    package_digest: parsed(
                        "sha256:0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9",
                    ),
                    package_deleted: true,
                }),
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl PushDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            pushed: PushedPackage {
                name: "reviewer".to_owned(),
                version: "1.2.0".to_owned(),
                from: "/home/user/reviewer".to_owned(),
                to: "ghcr.io/acme/reviewer:1.2.0".to_owned(),
                package_digest: example_digest(),
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl AuthLoginDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            login: Login {
                host: "ghcr.io".to_owned(),
                username: "me".to_owned(),
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl AuthLogoutDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            logout: Logout {
                host: "ghcr.io".to_owned(),
                removed: true,
                docker_still_applies: false,
                docker_may_apply: false,
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl AuthStatusDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            registries: vec![RegistryCredentialEntry {
                host: "ghcr.io".to_owned(),
                source: CredentialSourceKind::PandraFile,
                helper: None,
                username: Some("me".to_owned()),
            }],
            helpers_not_listed: false,
            warnings: Vec::new(),
        }
    }
}
