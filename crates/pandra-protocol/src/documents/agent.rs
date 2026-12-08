//! The documents of `pandra agent`.

use std::collections::BTreeMap;

use pandra_package::Digest;
use serde::{Deserialize, Serialize};

use super::{
    ApprovalDetail, ApprovalSummary, BaseReportDocument, HookSummary, McpIdentityDocument,
    PackageResult, RegistryNameState, RemovedItem, ServerSummary, SkillSummary,
};
use crate::{Issue, Timestamp};

#[cfg(feature = "schema")]
use super::{
    ApprovalState, McpIdentityKind, example_digest, example_hook, example_summary, parsed,
};

/// What `pandra agent load --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = LoadDocument::example()))]
pub struct LoadDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The package that was loaded.
    pub package: PackageResult,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra agent list --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = AgentListDocument::example()))]
pub struct AgentListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The agents in the store.
    pub agents: Vec<AgentEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// One agent of the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentEntry {
    /// The identity the configuration matches.
    pub agent: String,
    /// A reference that runs exactly this package.
    pub reference: String,
    /// What the `NAME` column shows: the local name, or the manifest `name` of a remote package.
    pub name: String,
    /// The holders of this package under `agent` that the listing shows: the installed reference
    /// first, then the pins, or the local name.
    pub references: Vec<AgentReference>,
    /// The digest of the stored package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The manifest's `description`, or `null`.
    pub description: Option<String>,
    /// The harness a run of this agent would use, or `null` when no harness the agent could run
    /// on is usable or several are installed and nothing selects one, and then `ready` is false.
    pub harness: Option<String>,
    /// Whether nothing would stop the agent from starting now.
    pub ready: bool,
    /// What would stop it.
    pub blockers: Vec<Issue>,
}

/// A reference or local name that holds a stored package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentReference {
    /// The reference or local name as a command names it, and a pin as its pinned reference.
    pub reference: String,
    /// What the `REF` column shows: the tag or Git ref, `<default branch>`, the first 12
    /// hexadecimal digits of a pinned commit or digest, or `-` for a local name.
    pub label: String,
    /// What holds the package.
    pub held_by: HeldByKind,
    /// The path of the lockfile whose pin this is, or `null` for any other holder.
    pub lockfile: Option<String>,
}

/// What holds a stored package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HeldByKind {
    /// The identity's installed reference.
    Installed,
    /// A local name.
    LocalName,
    /// A guild's or a project's lockfile pins it.
    Pin,
}

/// What `pandra agent inspect --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = InspectDocument::example()))]
pub struct InspectDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The package that was inspected.
    pub agent: InspectedAgent,
    /// The package's skills with the tools each pre-approves, as the approval summary lists them.
    pub skills: Vec<SkillSummary>,
    /// What Pandra removes from the skills before a run.
    pub removed: Vec<RemovedItem>,
    /// The package's hooks, in the manifest's order, as the approval summary lists them.
    pub hooks: Vec<HookSummary>,
    /// Whether the configuration turns the agent's hooks off, so that none of them runs.
    pub hooks_off: bool,
    /// The package's MCP servers, in name order.
    pub mcp_servers: Vec<InspectedMcpServer>,
    /// The environment variables the package declares, in name order.
    pub environment: Vec<InspectedInput>,
    /// What the base contributes, for a project that has one.
    pub base: Option<BaseReportDocument>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
    /// For the human layout: the tag or branch reference REF named, as a command names it;
    /// `None` when REF was a digest, a commit, a local name, a package file, or a local project.
    #[serde(skip)]
    pub named_reference: Option<String>,
    /// For the human layout: the package's instructions, if it has any.
    #[serde(skip)]
    pub instructions: Option<String>,
    /// For the human layout: the package's prompt, if it has one.
    #[serde(skip)]
    pub prompt: Option<String>,
}

/// An MCP server `pandra agent inspect` shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InspectedMcpServer {
    /// The agent's name for the server.
    pub name: String,
    /// What the server is, which the human layout shows as its `Server:` and `Registry:` rows; no
    /// field claims the registry name was checked.
    pub identity: McpIdentityDocument,
    /// Whether the agent cannot do its job without it.
    pub required: bool,
    /// Its execution methods, in the author's order.
    pub methods: Vec<InspectedMethod>,
    /// The inputs the server's default method declares, in name order; empty when it has no
    /// supported default method.
    pub inputs: Vec<InspectedInput>,
    /// For the human layout: the server as the approval summary shows it, `None` when its default
    /// method is not among its methods or the output is JSON.
    #[serde(skip)]
    pub shown: Option<ServerSummary>,
}

/// An input or environment variable a package declares, as `pandra agent inspect` shows it. No
/// value is shown, only what the author tells the user about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InspectedInput {
    /// Its name, as the author wrote it or the registry entry gives it.
    pub name: String,
    /// What it is for, or `null` when the author gave no description.
    pub description: Option<String>,
    /// Whether a value is required.
    pub required: bool,
    /// Whether the value is a secret.
    pub secret: bool,
}

/// An execution method of an MCP server, and whether it can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InspectedMethod {
    /// The method's identifier.
    pub id: String,
    /// Whether it is the author's default.
    pub default: bool,
    /// Whether it can run.
    pub supported: bool,
    /// Why it cannot run; empty when it can.
    pub reasons: Vec<String>,
}

/// A package `pandra agent inspect` shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InspectedAgent {
    /// A reference that runs exactly this package.
    pub reference: String,
    /// The digest of the package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The identities the store records for the package.
    pub identities: Vec<InspectedIdentity>,
    /// Whether the package may run without a question.
    pub approval: ApprovalDetail,
    /// The package's manifest as the package format defines it.
    pub manifest: serde_json::Value,
}

/// An identity the store records for a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InspectedIdentity {
    /// The identity text.
    pub agent: String,
    /// How the package entered the store, or `null` for a remote source.
    pub origin: Option<OriginKind>,
    /// The project directory or package file it came from, or `null`.
    pub path: Option<String>,
    /// When it was stored, or `null`.
    pub stored_at: Option<Timestamp>,
    /// For a remote identity, whether each MCP server's registry name was checked when the
    /// package was fetched, by server name; `null` for a local name.
    pub registry_names: Option<BTreeMap<String, RegistryNameState>>,
    /// Whether a run of this identity may start without a question, as its own approval finds
    /// it; `not_applicable` for a package built from a local project.
    pub approval: ApprovalDetail,
}

/// How a package with a local name entered the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    /// `pandra build`.
    Build,
    /// `pandra agent load`.
    Load,
}

/// What `pandra agent remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = AgentRemoveDocument::example()))]
pub struct AgentRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The references and local names that were removed, in the order given.
    pub removed: Vec<RemovedReference>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A reference or local name `pandra agent remove` removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovedReference {
    /// The reference or local name as a command names it.
    pub reference: String,
    /// Its identity.
    pub agent: String,
    /// The package's manifest `name`, or the identity when the manifest cannot be read.
    pub name: String,
    /// The package's manifest `version`, or `null`.
    pub version: Option<String>,
    /// The digest of its package; `null` for a record of an older form, which `--force` removes
    /// without reading it.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub package_digest: Option<Digest>,
    /// Whether the package went with its last reference or local name.
    pub package_deleted: bool,
    /// The approval that removing it removed, as `pandra agent untrust --json` gives it in
    /// `removed`: that of its source when it was the last reference of its identity, or that of
    /// its digest when it was the last local name `pandra agent load` gave that digest; `null`
    /// otherwise.
    pub approval_removed: Option<ApprovalEntry>,
}

/// What `pandra agent save --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SaveDocument::example()))]
pub struct SaveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The package file that was written.
    pub file: SavedFile,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A package file `pandra agent save` wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SavedFile {
    /// The manifest's `name`.
    pub name: String,
    /// The manifest's `version`, or `null`.
    pub version: Option<String>,
    /// The absolute path of the file.
    pub path: String,
    /// The digest of the package in it.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The tag recorded in the file, or `null`.
    pub tag: Option<String>,
}

#[cfg(feature = "schema")]
impl LoadDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            package: PackageResult {
                package_digest: example_digest(),
                name: "reviewer".to_owned(),
                version: Some("1.2.0".to_owned()),
                file: None,
                local_name: Some("reviewer".to_owned()),
                previous_digest: None,
                previous_deleted: false,
                unchanged: false,
                previous_name: None,
                settings: Vec::new(),
                secrets: Vec::new(),
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl AgentListDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            agents: vec![AgentEntry {
                agent: "reviewer".to_owned(),
                reference: format!("reviewer@{}", example_digest()),
                name: "reviewer".to_owned(),
                references: vec![AgentReference {
                    reference: "reviewer".to_owned(),
                    label: "-".to_owned(),
                    held_by: HeldByKind::LocalName,
                    lockfile: None,
                }],
                package_digest: example_digest(),
                description: Some("Reviews pull requests".to_owned()),
                harness: Some("claude".to_owned()),
                ready: true,
                blockers: Vec::new(),
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl InspectDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            agent: InspectedAgent {
                reference: format!("reviewer@{}", example_digest()),
                package_digest: example_digest(),
                identities: vec![InspectedIdentity {
                    agent: "reviewer".to_owned(),
                    origin: Some(OriginKind::Build),
                    path: Some("/home/me/reviewer".to_owned()),
                    stored_at: Some(parsed("2026-11-09T06:12:03Z")),
                    registry_names: None,
                    approval: ApprovalDetail {
                        state: ApprovalState::NotApplicable,
                        approved_digest: None,
                        approved_at: None,
                        changes: Vec::new(),
                    },
                }],
                approval: ApprovalDetail {
                    state: ApprovalState::NotApplicable,
                    approved_digest: None,
                    approved_at: None,
                    changes: Vec::new(),
                },
                manifest: serde_json::json!({ "name": "reviewer", "version": "1.2.0" }),
            },
            skills: vec![SkillSummary {
                name: "review".to_owned(),
                namespace: None,
                allowed_tools: Some(vec!["Bash(git diff:*)".to_owned()]),
            }],
            removed: vec![RemovedItem::Hooks {
                skill: "review".to_owned(),
            }],
            hooks: vec![example_hook()],
            hooks_off: false,
            mcp_servers: vec![InspectedMcpServer {
                name: "github".to_owned(),
                identity: McpIdentityDocument {
                    kind: McpIdentityKind::Registry,
                    name: Some("io.github.github/github-mcp-server".to_owned()),
                    registry: Some("https://registry.modelcontextprotocol.io".to_owned()),
                    version: Some("1.4.0".to_owned()),
                    runtime: None,
                    digest: None,
                },
                required: false,
                methods: vec![InspectedMethod {
                    id: "remote:https://api.githubcopilot.com/mcp/".to_owned(),
                    default: true,
                    supported: true,
                    reasons: Vec::new(),
                }],
                inputs: vec![InspectedInput {
                    name: "Authorization".to_owned(),
                    description: Some(
                        "Authorization header with authentication token (PAT or App token)"
                            .to_owned(),
                    ),
                    required: true,
                    secret: true,
                }],
                shown: None,
            }],
            environment: vec![InspectedInput {
                name: "SLACK_CHANNEL".to_owned(),
                description: Some("The channel to post to".to_owned()),
                required: false,
                secret: false,
            }],
            base: None,
            warnings: Vec::new(),
            named_reference: None,
            instructions: Some("Post the weekly report.".to_owned()),
            prompt: None,
        }
    }
}

#[cfg(feature = "schema")]
impl AgentRemoveDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed: vec![RemovedReference {
                reference: "ghcr.io/acme/reviewer:1.2.0".to_owned(),
                agent: "ghcr.io/acme/reviewer".to_owned(),
                name: "reviewer".to_owned(),
                version: Some("1.2.0".to_owned()),
                package_digest: Some(example_digest()),
                package_deleted: true,
                approval_removed: Some(example_approval_entry()),
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl SaveDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            file: SavedFile {
                name: "reviewer".to_owned(),
                version: Some("1.2.0".to_owned()),
                path: "/home/me/reviewer.agent.tar".to_owned(),
                package_digest: example_digest(),
                tag: Some("1.2.0".to_owned()),
            },
            warnings: Vec::new(),
        }
    }
}

/// What an approval covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// A remote source and its later revisions that need no approval.
    Source,
    /// One package digest: a package file or a loaded package.
    Digest,
}

/// An approval record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApprovalEntry {
    /// The source's identity, or the digest.
    pub subject: String,
    /// What the approval covers.
    pub kind: ApprovalKind,
    /// The digest that was approved; `null` only for a removed approval of an older form, which
    /// Pandra removes without reading it.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub approved_digest: Option<Digest>,
    /// When it was approved; `null` only for a removed approval of an older form.
    pub approved_at: Option<Timestamp>,
}

/// What `pandra agent trust --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = TrustDocument::example()))]
pub struct TrustDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The approval that was written.
    pub approved: ApprovalEntry,
    /// What was approved.
    pub summary: ApprovalSummary,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra agent untrust --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = UntrustDocument::example()))]
pub struct UntrustDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The approval that was removed.
    pub removed: Option<ApprovalEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

#[cfg(feature = "schema")]
fn example_approval_entry() -> ApprovalEntry {
    ApprovalEntry {
        subject: "ghcr.io/acme/reviewer".to_owned(),
        kind: ApprovalKind::Source,
        approved_digest: Some(example_digest()),
        approved_at: Some(parsed("2026-11-10T12:00:00Z")),
    }
}

#[cfg(feature = "schema")]
impl TrustDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            approved: example_approval_entry(),
            summary: example_summary(),
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl UntrustDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed: Some(example_approval_entry()),
            warnings: Vec::new(),
        }
    }
}
