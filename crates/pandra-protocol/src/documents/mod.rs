//! The documents the commands print with `--json`, one module per command family; the types two
//! families' documents share are here.

use std::path::Path;

use pandra_package::bundle::Runtime;
use pandra_package::{Digest, Escaped, Untrusted};
use serde::{Deserialize, Serialize};

use crate::Timestamp;

mod agent;
mod config;
mod distribution;
mod dry_run;
mod guild;
mod harness;
mod mcp_search;
mod policy;
mod project;
mod schema;
mod session;
mod skill;
mod sync;
mod system;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's list of its documents, which the crate root re-exports with a glob"
)]
pub use {
    agent::{
        AgentEntry, AgentListDocument, AgentReference, AgentRemoveDocument, ApprovalEntry,
        ApprovalKind, HeldByKind, InspectDocument, InspectedAgent, InspectedIdentity,
        InspectedInput, InspectedMcpServer, InspectedMethod, LoadDocument, OriginKind,
        RemovedReference, SaveDocument, SavedFile, TrustDocument, UntrustDocument,
    },
    config::{
        AgentServerStatus, AgentTarget, AgentVariable, AgentVmSettings, ChangeDocument,
        ChangeValue, ConfigEditDocument, ConfigFileDocument, ConfigShowAgentDocument,
        ConfigShowDocument, ConfigWriteDocument, EditAction, GrantStateDocument, ListedSecret,
        ListedTarget, McpKindDocument, McpListDocument, McpRemoveDocument, McpSetDocument,
        McpUnuseDocument, McpUseDocument, RemovedValue, SecretCheckDocument, SecretListDocument,
        SecretRemoveDocument, SecretSetDocument, SetupDocument, SetupTarget, ShownCredential,
        ShownInput, ShownMcp, ShownSecret, ShownTarget, ShownValue, StoredValue,
        TargetListDocument, TargetRemoveDocument, TargetSelection, TargetSetDocument,
        TargetUnuseDocument, TargetUseDocument, WriteAction,
    },
    distribution::{
        AuthLoginDocument, AuthLogoutDocument, AuthStatusDocument, CredentialSourceKind, Login,
        Logout, PullDocument, PulledAgent, PulledPackage, PushDocument, PushedPackage,
        RegistryCredentialEntry, Replaced,
    },
    dry_run::{
        AddedFiles, BackendPlanDocument, CredentialDelivery, DroppedTarget, DryRunDocument,
        FoundFiles, LeftOutFile, LeftOutReason, NetworkDestination, NetworkSection, Planned,
        PlannedAdded, PlannedAgentDocument, PlannedCredential, PlannedHarness, PlannedHooks,
        PlannedInstallation, PlannedLogin, PlannedPreload, PlannedProblem, PlannedToken,
        PlannedVar, PlannedWorkspaceDocument, PolicyPlanDocument, PromptSource, RunPlanDocument,
        SecretRef, VmHarnessDocument, VmPlanDocument,
    },
    guild::{
        DetachedQuestDocument, GuildDocument, GuildListDocument, GuildMemberEntry,
        GuildMemberOutcome, GuildProfileEntry, GuildProfileMember, GuildPsDocument,
        GuildQuestCheck, GuildQuestEntry, GuildQuestStep, GuildSessionEntry, MemberOutcome,
        QuestInspectDocument, QuestListDocument, QuestListEntry, QuestRemoveDocument,
        QuestStopDocument, QuestTurn, QuestWaitDocument, RemovedQuest, Rerun, StoppedQuest,
    },
    harness::{
        HarnessEntry, HarnessInUse, HarnessInstallDocument, HarnessListDocument,
        HarnessPinLocation, HarnessPinRecord, HarnessRemoveDocument, HarnessUnuseDocument,
        HarnessUseDocument, InUse, InstalledHarness, SupportReason, SupportStatus,
    },
    mcp_search::{McpSearchDocument, SearchedMethod, SearchedServer, SearchedStatus},
    policy::{PolicyDocument, PolicyRefused, SavedPolicy},
    project::{
        AddDocument, BasePart, BasePartKind, BaseReportDocument, BuildDocument, ComponentChange,
        ComponentKind, ComponentUpdate, FilesChanged, InheritedServer, InitDocument, InitResult,
        InputRenamed, LeftOutKind, LeftOutPart, LockDocument, LockfileChanges, LockfileVersions,
        MarkedEntry, MarkedHook, McpAdded, McpMethodSource, McpUnsupported, NameSource,
        NotTakenHook, OutsideReference, PartFate, PluginDependency, PluginReport,
        PluginServerReport, PluginVersion, RemoveComponentsDocument, SkillTools,
    },
    schema::{SchemaEntry, SchemaKind, SchemaListDocument},
    session::{
        AddedRun, AncestryDetail, ChildDetail, DetachedRunDocument, EffectiveDetail,
        IdentityDetail, IdentityKind, LineageDetail, LineageRelation, McpUse, RecordedInstructions,
        RecordedPreload, RemovalDetail, RemovedSession, RunDetail, RunVm, RuntimeMcpServer,
        RuntimeTransport, SessionBackendDetail, SessionDetail, SessionInspectDocument,
        SessionListDocument, SessionPruneDocument, SessionRemoveDocument, SessionSendDocument,
        SessionStopDocument, SessionSummary, SessionWaitDocument, SkippedSession, StoppedSession,
        WorktreeDetail,
    },
    skill::{SkillDocument, SkillFile},
    sync::{
        LockfileAction, SyncDocument, SyncEnvironment, SyncHarness, SyncLockfile, SyncSources,
        SyncTool, SyncVm,
    },
    system::{PrunedCounts, SessionsKept, SystemPruneDocument},
};

/// A package that was built, and where it went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PackageResult {
    /// The digest of the package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The manifest's `name`.
    pub name: String,
    /// The manifest's `version`, or `null`.
    pub version: Option<String>,
    /// The absolute path of the package file written, or `null` when it went to the store.
    pub file: Option<String>,
    /// The local name the package is stored under, or `null`.
    pub local_name: Option<String>,
    /// The digest the local name referred to before, or `null`.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub previous_digest: Option<Digest>,
    /// Whether the package the name held before was deleted, since nothing else held it.
    pub previous_deleted: bool,
    /// Whether the local name referred to this package already.
    pub unchanged: bool,
    /// The name the agent had before `--name` or a changed manifest `name` gave it this one, or
    /// `null`.
    pub previous_name: Option<String>,
    /// The keys of the user's configuration that apply to the local name, sorted.
    pub settings: Vec<String>,
    /// The names of the logical secrets the agent's settings use, sorted; never their values.
    pub secrets: Vec<String>,
}

/// What a session's workspace is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionWorkspaceKind {
    /// An empty directory Pandra created for the session, removed with it.
    Generated,
    /// A directory the user named, never removed.
    External,
    /// A Git worktree Pandra created for the session, removed with it unless it holds work.
    Worktree,
}

/// `text`, the value of a schema example, parsed as a `T`.
#[cfg(feature = "schema")]
pub(crate) fn parsed<T: std::str::FromStr<Err: std::fmt::Debug>>(text: &str) -> T {
    text.parse().expect("a schema example parses")
}

/// The digest the examples use.
#[cfg(feature = "schema")]
fn example_digest() -> Digest {
    parsed("sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67")
}

/// A destination a VM run's network refused, as its `destination_refused` warning's details
/// give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RefusedDestination {
    /// A name, or an address in dotted form.
    pub host: String,
    /// The port; `null` for a name refused at lookup.
    pub port: Option<u16>,
    /// The command that allows the destination for the session, or `null` when allowing it
    /// would not help.
    pub allow_command: Option<String>,
}

/// Where a value was set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ValueOrigin {
    /// The kind of place.
    pub kind: ValueOriginKind,
    /// The key that set it, when a key of the file did.
    pub key: Option<String>,
    /// The file that set it.
    pub file: Option<String>,
    /// The line of its key, from 1.
    pub line: Option<u32>,
}

impl ValueOrigin {
    /// The short word a dry run shows for where a value was set; nothing for a default.
    pub fn word(&self) -> String {
        match self.kind {
            ValueOriginKind::Flag => self.key.clone().unwrap_or_default(),
            ValueOriginKind::Target => format!(
                "target {}",
                Untrusted(self.key.as_deref().unwrap_or_default())
            ),
            ValueOriginKind::Agent => "agent settings".to_owned(),
            ValueOriginKind::Harness => "harness settings".to_owned(),
            ValueOriginKind::Defaults => "defaults".to_owned(),
            ValueOriginKind::Package => "package".to_owned(),
            ValueOriginKind::Session => "kept from the session".to_owned(),
            ValueOriginKind::File => {
                let file = self.file_name().unwrap_or_default();
                match self.line {
                    Some(line) => format!("{file}:{line}"),
                    None => file,
                }
            }
            ValueOriginKind::HarnessDefault => match self.file_name() {
                Some(file) => format!("harness default in {file}"),
                None => "harness default".to_owned(),
            },
            ValueOriginKind::Shell => "shell".to_owned(),
            ValueOriginKind::Profile => format!("profile {}", Untrusted(self.guild_name())),
            ValueOriginKind::Member => format!("member {}", Untrusted(self.guild_name())),
            ValueOriginKind::Default => String::new(),
        }
    }

    /// The name a guild key names after its table, the profile's or the member's:
    /// `profiles.<name>...` or `members.<name>...`.
    fn guild_name(&self) -> &str {
        self.key
            .as_deref()
            .and_then(|key| key.split('.').nth(1))
            .unwrap_or_default()
    }

    /// The name of the file the origin names, escaped.
    fn file_name(&self) -> Option<String> {
        self.file
            .as_deref()
            .map(Path::new)
            .and_then(Path::file_name)
            .map(|name| Escaped(name.to_string_lossy()).to_string())
    }
}

/// The kinds of place a value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ValueOriginKind {
    /// A key of the configuration file.
    File,
    /// Pandra's default.
    Default,
    /// A command-line option.
    Flag,
    /// The selected target.
    Target,
    /// The agent's table.
    Agent,
    /// The harness's table.
    Harness,
    /// `[defaults]`.
    Defaults,
    /// The package.
    Package,
    /// The session recorded the value when it was created; it has no key, file, or line.
    Session,
    /// The harness's default provider or model: `key` is the setting, under
    /// `harnesses.<kind>.settings` of the configuration when `file` is absent, or in the
    /// harness's own settings file `file`.
    HarnessDefault,
    /// The shell Pandra runs in.
    Shell,
    /// A key of a guild profile; key is the profile's dotted key and file the guild file.
    Profile,
    /// A key of a guild member's table; key is the member's dotted key and file the guild file.
    Member,
}

/// An MCP server of a plan: what it is, where it runs or connects, and where each input's value
/// comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedMcpServer {
    /// The agent's name for the server.
    pub name: String,
    /// What the server is.
    pub identity: McpIdentityDocument,
    /// The selected method's identifier.
    pub method: String,
    /// Where it runs or connects.
    pub destination: McpDestination,
    /// Whether the run fails when it does not connect.
    pub required: bool,
    /// The MCP configuration assigned to it, or `null` when it runs as packaged.
    #[serde(default)]
    pub configuration: Option<String>,
    /// Its inputs, by name.
    pub inputs: Vec<PlannedInput>,
    /// For the human layout: whether an MCP configuration replaces the package's server, which
    /// `identity` cannot say for a remote; `false` in a document read back from JSON.
    #[serde(skip)]
    pub replaced: bool,
}

/// What an MCP server is: an MCP Registry entry, or a package, remote, or bundled server the
/// agent's package defines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpIdentityDocument {
    /// Where the server comes from.
    pub kind: McpIdentityKind,
    /// The registry name or the package name; `null` for a remote and a bundled server.
    pub name: Option<String>,
    /// The registry's base URL; `null` unless `kind` is `registry`.
    pub registry: Option<String>,
    /// The registry or package version; `null` for a remote and a bundled server.
    pub version: Option<String>,
    /// The runtime a bundled server's code runs on; `null` unless `kind` is `bundle`.
    pub runtime: Option<McpRuntime>,
    /// The digest of a bundled server's code; `null` unless `kind` is `bundle`.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub digest: Option<Digest>,
}

/// The runtime a bundled MCP server's code runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum McpRuntime {
    /// Node.js runs the entry point.
    Node,
    /// uv runs the entry point in the project's locked environment.
    Uv,
    /// The entry point is the program.
    Binary,
}

impl From<Runtime> for McpRuntime {
    fn from(runtime: Runtime) -> Self {
        match runtime {
            Runtime::Node => Self::Node,
            Runtime::Uv => Self::Uv,
            Runtime::Binary => Self::Binary,
        }
    }
}

/// Where an MCP server comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum McpIdentityKind {
    /// An MCP Registry entry.
    Registry,
    /// An npm package the agent's package defines.
    Npm,
    /// A `PyPI` package the agent's package defines.
    Pypi,
    /// An OCI image the agent's package defines.
    Oci,
    /// A remote endpoint the agent's package defines.
    Remote,
    /// A command the user's MCP configuration runs in the server's place.
    Command,
    /// A server whose code the agent's package carries.
    Bundle,
}

/// Where an MCP server runs or connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpDestination {
    /// Whether it is a remote endpoint or a local program.
    pub kind: McpDestinationKind,
    /// The URL of a remote, expanded with the values Pandra has; a URL they cannot expand keeps
    /// its placeholders. `null` for a local program.
    pub url: Option<String>,
    /// The scheme, host, and port of a remote; `null` for a local program and for a URL that has
    /// none, such as one with placeholders left.
    pub origin: Option<String>,
    /// The command line of a local program, its runner first; `null` for a remote and for a
    /// local method Pandra cannot run.
    pub command: Option<Vec<String>>,
}

/// Whether an MCP server is a remote endpoint or a local program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum McpDestinationKind {
    /// A remote endpoint the harness connects to.
    Remote,
    /// A local program the harness starts.
    Local,
}

/// An input of a planned MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedInput {
    /// The input's name, as the server declares it.
    pub name: String,
    /// Whether its value is a secret.
    pub secret: bool,
    /// Whether the server needs a value; an optional input without one is left out.
    pub required: bool,
    /// Where its value comes from.
    pub source: InputSourceDocument,
    /// For a frontend's form: whether the input is a whole header value, which may take a header
    /// template; `false` in a document read back from JSON.
    #[serde(skip)]
    pub whole_header: bool,
    /// For a frontend's form: what the package declares about the input, which its question is
    /// built from; `None` in a document read back from JSON.
    #[serde(skip)]
    pub declared: Option<pandra_package::InputDecl>,
}

/// Where an input's value comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InputSourceDocument {
    /// The source.
    pub kind: InputSourceKind,
    /// The value of a fixed, default, or literal value that is not secret; `null` otherwise.
    pub value: Option<String>,
    /// The logical secret of a `secret` source.
    #[serde(default)]
    pub secret: Option<String>,
    /// The store the logical secret's value comes from, such as `1password`.
    #[serde(default)]
    pub store: Option<String>,
    /// Where in that store, such as `op://Work/Slack/token`; never a value.
    #[serde(default)]
    pub reference: Option<String>,
    /// The whole-header template the secret's value is sent with, such as `Bearer {}`.
    #[serde(default)]
    pub format: Option<String>,
    /// How a secret's value reaches the server: through Pandra's proxy or in an environment variable;
    /// `null` for a value that is not secret, or where no run decided it.
    #[serde(default)]
    pub delivery: Option<CredentialDelivery>,
    /// Where the configuration sets a literal or a logical secret; `null` otherwise.
    #[serde(default)]
    pub origin: Option<ValueOrigin>,
}

/// The source of an input's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InputSourceKind {
    /// The package fixes it.
    Fixed,
    /// The input's default.
    Default,
    /// A literal of the agent's MCP configuration.
    Literal,
    /// A logical secret of the agent's MCP configuration.
    Secret,
    /// Nowhere.
    Missing,
}

/// Whether an MCP server's registry name was checked against the registry when its package was
/// fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RegistryNameState {
    /// The registry serves the same entry the package carries.
    Verified,
    /// The registry serves another entry, or none, for the claimed name and version.
    Differs,
    /// The registry could not be asked.
    NotVerified {
        /// Why it could not be asked.
        reason: NotVerifiedReason,
    },
}

/// Why a registry name was not checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NotVerifiedReason {
    /// The check gave no usable result, for another reason than credentials (`authentication`) or
    /// a missing entry (`differs`): the registry could not be reached, answered with a status
    /// other than 200, 401, 403, or 404, or gave an answer that could not be read; the registry
    /// URL is not one Pandra sends requests to; or the name or version cannot be requested.
    Unreachable,
    /// The registry asked for credentials.
    Authentication,
}

/// What a user reads before approving a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApprovalSummary {
    /// The manifest's `name`.
    pub name: String,
    /// The manifest's `version`, or `null`.
    pub version: Option<String>,
    /// The reference, identity, or file the package came from.
    pub source: String,
    /// The digest of the package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The manifest's `description`, or `null`.
    pub description: Option<String>,
    /// The package's skills, in name order.
    pub skills: Vec<SkillSummary>,
    /// What Pandra removes from the skills before a run.
    pub removed: Vec<RemovedItem>,
    /// The package's hooks, in the manifest's order.
    pub hooks: Vec<HookSummary>,
    /// The package's MCP servers, in name order.
    pub servers: Vec<ServerSummary>,
    /// The secrets the package asks for.
    pub secrets: Vec<RequestedSecret>,
}

/// A skill of a package and the tools it pre-approves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillSummary {
    /// The skill's name.
    pub name: String,
    /// The namespace the skill is shown under, or `null`.
    pub namespace: Option<String>,
    /// Its `allowed-tools` entries, or `null` when its front matter cannot be read.
    pub allowed_tools: Option<Vec<String>>,
}

/// Something Pandra removes from a skill before a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum RemovedItem {
    /// The `hooks` of the skill's front matter.
    Hooks {
        /// The skill.
        skill: String,
    },
    /// The skill's `agents/openai.yaml`.
    OpenAiYaml {
        /// The skill.
        skill: String,
    },
    /// The skill's plugin manifest directories (`.claude-plugin`, `.codex-plugin`,
    /// `.cursor-plugin`).
    PluginManifest {
        /// The skill.
        skill: String,
    },
}

/// An MCP server of a package, as the approval summary shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerSummary {
    /// The agent's name for the server.
    pub name: String,
    /// What the server is, for its default method, as `agent inspect` and the dry run show it.
    pub identity: McpIdentityDocument,
    /// The MCP Registry entry the package claims, or `null`.
    pub registry: Option<RegistryClaim>,
    /// The identifier of the author's default method.
    pub method: String,
    /// Where the author's default method runs or connects, as the approval summary shows it: a
    /// URL the package's values cannot expand is its template followed by the values its
    /// placeholders have, such as `https://{host}.example/mcp{suffix} (host=acme)`.
    pub destination: McpDestination,
    /// Whether Pandra supports the author's default method; a URL that the package's values
    /// cannot expand does not make it unsupported.
    pub supported: bool,
}

/// An MCP Registry entry a package claims for a server, and whether it was checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RegistryClaim {
    /// The registry name.
    pub name: String,
    /// The registry version.
    pub version: String,
    /// The registry's URL.
    pub url: String,
    /// What the fetch's check of the entry found, or `null` when no fetch checked it, as for a
    /// package file.
    pub state: Option<RegistryNameState>,
}

/// A secret a package asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RequestedSecret {
    /// The MCP server whose input it is, or `null` for an environment variable of the agent.
    pub server: Option<String>,
    /// The input or variable name.
    pub name: String,
    /// The author's description, or `null`.
    pub description: Option<String>,
}

/// Whether a stored package may run without a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    /// This revision was approved.
    Approved,
    /// An earlier revision of the same source was approved, and this one adds nothing that
    /// needs approval.
    Covered,
    /// An earlier revision of the same source was approved, and this one needs approval.
    NeedsApproval,
    /// Nothing was approved.
    NotApproved,
    /// The package was built from a local project and needs no approval.
    NotApplicable,
}

/// What kind of change needs approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// An MCP server was added.
    ServerAdded,
    /// An MCP server runs something else or connects elsewhere.
    ServerChanged,
    /// A skill pre-approves a new tool.
    ToolAdded,
    /// A skill's `allowed-tools` cannot be read.
    ToolsUnknown,
    /// A hook was added, or one changed its event, matcher, file or command, or timeout.
    HookAdded,
    /// A directory of the package's `hooks/` holds other files.
    HookFilesChanged,
}

/// One change since the approved revision that needs approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApprovalChange {
    /// What changed.
    pub kind: ChangeKind,
    /// The MCP server, or `null`.
    pub server: Option<String>,
    /// The skill, or `null`.
    pub skill: Option<String>,
    /// The `allowed-tools` entry, or `null`.
    pub entry: Option<String>,
    /// The change in words.
    pub detail: String,
    /// A local server's arguments before and after, when only they changed, or `null`.
    pub arguments: Option<ArgumentChange>,
    /// The added hook, as `<event> <matcher> runs <file or command>`, or `null`.
    pub hook: Option<String>,
    /// The directory of `hooks/` whose files changed, such as `hooks/agents/reviewer`, or `null`.
    pub directory: Option<String>,
}

/// A hook of a package, as the approval summary and `agent inspect` show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HookSummary {
    /// The event it runs on, such as `PreToolUse`.
    pub event: String,
    /// Its matcher, or `null` when it runs for every value.
    pub matcher: Option<String>,
    /// The file it runs, for an agent's own hook, or the command, for a plugin's.
    pub runs: String,
    /// The plugin a plugin's hook comes from, or `null`.
    pub plugin: Option<String>,
}

impl HookSummary {
    /// The hook in words, unescaped: `<event> <matcher> runs <file or command>`, without the
    /// matcher when it has none, with ` (plugin <name>)` after a plugin's.
    pub fn line(&self) -> String {
        let mut line = self.event.clone();
        if let Some(matcher) = &self.matcher {
            line.push(' ');
            line.push_str(matcher);
        }
        line.push_str(" runs ");
        line.push_str(&self.runs);
        if let Some(plugin) = &self.plugin {
            line.push_str(" (plugin ");
            line.push_str(plugin);
            line.push(')');
        }
        line
    }
}

/// A local server's arguments before and after, when only they changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ArgumentChange {
    /// The arguments of the approved revision.
    pub before: Vec<String>,
    /// The arguments of this revision.
    pub after: Vec<String>,
}

/// The approval of a stored package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApprovalDetail {
    /// Whether the package may run without a question.
    pub state: ApprovalState,
    /// The digest that was approved, or `null`.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub approved_digest: Option<Digest>,
    /// When it was approved, or `null`.
    pub approved_at: Option<Timestamp>,
    /// What needs approval since then; empty unless `state` is `needs_approval`.
    pub changes: Vec<ApprovalChange>,
}

#[cfg(feature = "schema")]
fn example_hook() -> HookSummary {
    HookSummary {
        event: "PreToolUse".to_owned(),
        matcher: Some("Bash".to_owned()),
        runs: "hooks/agents/reviewer/deny-force-push.sh".to_owned(),
        plugin: None,
    }
}

#[cfg(feature = "schema")]
fn example_summary() -> ApprovalSummary {
    ApprovalSummary {
        name: "reviewer".to_owned(),
        version: Some("1.2.0".to_owned()),
        source: "ghcr.io/acme/reviewer:1.2.0".to_owned(),
        package_digest: example_digest(),
        description: Some("Reviews pull requests".to_owned()),
        skills: vec![SkillSummary {
            name: "review".to_owned(),
            namespace: None,
            allowed_tools: Some(vec!["Bash(git diff:*)".to_owned()]),
        }],
        removed: vec![RemovedItem::Hooks {
            skill: "review".to_owned(),
        }],
        hooks: vec![example_hook()],
        servers: vec![ServerSummary {
            name: "github".to_owned(),
            identity: McpIdentityDocument {
                kind: McpIdentityKind::Registry,
                name: Some("io.github.github/github-mcp-server".to_owned()),
                registry: Some("https://registry.modelcontextprotocol.io".to_owned()),
                version: Some("1.4.0".to_owned()),
                runtime: None,
                digest: None,
            },
            registry: Some(RegistryClaim {
                name: "io.github.github/github-mcp-server".to_owned(),
                version: "1.4.0".to_owned(),
                url: "https://registry.modelcontextprotocol.io".to_owned(),
                state: Some(RegistryNameState::NotVerified {
                    reason: NotVerifiedReason::Unreachable,
                }),
            }),
            method: "remote:https://api.githubcopilot.com/mcp/".to_owned(),
            destination: McpDestination {
                kind: McpDestinationKind::Remote,
                url: Some("https://api.githubcopilot.com/mcp/".to_owned()),
                origin: Some("https://api.githubcopilot.com".to_owned()),
                command: None,
            },
            supported: true,
        }],
        secrets: vec![RequestedSecret {
            server: Some("github".to_owned()),
            name: "token".to_owned(),
            description: Some("GitHub token with repo read access".to_owned()),
        }],
    }
}

/// Where an installation of a harness comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InstallationSource {
    /// A version Pandra downloaded and verified.
    Managed,
    /// The program of the harness's name on `PATH`.
    SearchPath,
    /// The program a `path` setting names.
    PinnedPath,
}
