//! The document of `pandra sync`.

use pandra_package::Digest;
use serde::{Deserialize, Serialize};

use super::InstallationSource;
use crate::{Backend, HarnessKind, Issue};

/// What `pandra sync --json` prints: what was fetched, installed, and prepared so that a later run
/// starts without a download.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SyncDocument::example()))]
pub struct SyncDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The agent's name, from its manifest or its definition.
    pub agent: Option<String>,
    /// The agent's version, from its manifest or its definition, or `null` when it has none.
    pub version: Option<String>,
    /// The reference that names exactly the stored package or the package file, or `null` for a
    /// project.
    pub reference: Option<String>,
    /// The canonical project directory, or `null` for a stored package or a package file.
    pub project: Option<String>,
    /// The digest of the prepared package, or `null` with `--no-install-project`.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub package_digest: Option<Digest>,
    /// The project's `pandra.lock`, or `null` when there is none.
    pub lockfile: Option<SyncLockfile>,
    /// The project's external sources.
    pub sources: SyncSources,
    /// The harness a run would start, or `null` when none could be had.
    pub harness: Option<SyncHarness>,
    /// The agent environment a later run uses, or `null` when none was prepared.
    pub environment: Option<SyncEnvironment>,
    /// The tools the configuration needs besides the harness.
    pub tools: Vec<SyncTool>,
    /// The backend a run would use.
    pub backend: Backend,
    /// What a run on the VM backend starts from, or `null` on the host.
    pub vm: Option<SyncVm>,
    /// Problems that do not stop the command, with the codes `agent list` uses.
    pub warnings: Vec<Issue>,
}

/// What `sync` prepared for a run on the VM backend, by the names a dry run's plan gives them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncVm {
    /// The image the run's disk is made from.
    pub image: Option<String>,
    /// The version of the kernel this build pins; `null` with `[vm] kernel`, a local file.
    pub kernel: Option<String>,
    /// The harness's Linux build.
    pub harness: Option<super::VmHarnessDocument>,
}

/// The lockfile `sync` read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncLockfile {
    /// Its absolute path.
    pub path: String,
    /// What happened to it.
    pub action: LockfileAction,
}

/// What `sync` did to the lockfile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LockfileAction {
    /// Read as it was.
    Used,
    /// Brought up to date (`--lock-update`).
    Updated,
    /// Written for the first time (`--lock-update`).
    Created,
}

/// How many external sources were fetched now, and how many were in the source store already.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncSources {
    /// Fetched over the network.
    pub fetched: u32,
    /// Already in the source store.
    pub cached: u32,
}

/// The harness installation a later run starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncHarness {
    /// The harness.
    pub harness: HarnessKind,
    /// The managed version, or `null` for a program `sync` does not start.
    pub version: Option<String>,
    /// Where the installation comes from.
    pub source: InstallationSource,
    /// The program a run starts.
    pub path: String,
    /// Whether `sync` installed it.
    pub installed: bool,
}

/// The agent environment `sync` prepared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncEnvironment {
    /// Its identity, which a later run of the same agent and configuration computes.
    pub environment_id: String,
}

/// A tool the configuration needs besides the harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncTool {
    /// A stable identifier: `secret-store-helper` for the tool that reads 1Password, Bitwarden,
    /// and AWS Secrets Manager.
    pub name: String,
    /// The version Pandra pins, or `null` for a program the configuration names.
    pub version: Option<String>,
    /// Whether `sync` downloaded it.
    pub installed: bool,
}

#[cfg(feature = "schema")]
impl SyncDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            agent: Some("reviewer".to_owned()),
            version: Some("1.2.0".to_owned()),
            reference: None,
            project: Some("/home/me/reviewer".to_owned()),
            package_digest: Some(super::example_digest()),
            lockfile: Some(SyncLockfile {
                path: "/home/me/reviewer/pandra.lock".to_owned(),
                action: LockfileAction::Used,
            }),
            sources: SyncSources {
                fetched: 1,
                cached: 2,
            },
            harness: Some(SyncHarness {
                harness: HarnessKind::ClaudeCode,
                version: Some("2.1.311".to_owned()),
                source: InstallationSource::Managed,
                path: "/home/me/.local/share/pandra/harnesses/claude-code/2.1.311/claude"
                    .to_owned(),
                installed: true,
            }),
            environment: Some(SyncEnvironment {
                environment_id: "3f9a2c1e7b4d5a6f".to_owned(),
            }),
            tools: vec![SyncTool {
                name: "secret-store-helper".to_owned(),
                version: Some("1.48.0".to_owned()),
                installed: true,
            }],
            backend: Backend::Host,
            vm: None,
            warnings: Vec::new(),
        }
    }
}
