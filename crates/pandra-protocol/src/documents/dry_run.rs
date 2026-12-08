//! The documents of `pandra run --dry-run` and `pandra resume --dry-run`.

use pandra_package::Digest;
use serde::{Deserialize, Serialize};

use super::{
    ApprovalDetail, HookSummary, InstallationSource, PlannedMcpServer, RecordedInstructions,
    RemovedItem, SessionWorkspaceKind, ValueOrigin,
};
use crate::{
    AddedSource, Effort, HarnessKind, InstructionsMode, InteractionMode, Issue, LoginMethod,
    MemorySize, NetworkPreset, PermissionMode, PublishSpec, RemediationStep,
};

/// What `pandra run --dry-run --json` and `pandra resume --dry-run --json` print: how the run
/// would start, what stops it, and what only a start can check. Nothing was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DryRunDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The run as it would start.
    pub plan: RunPlanDocument,
    /// What stops the run, each with the steps that fix it; empty when it would start.
    pub problems: Vec<PlannedProblem>,
    /// What only a start can check.
    pub checked_at_start: Vec<String>,
    /// The exit code: 0 when the run would start, else the code the run would exit with.
    pub exit_code: u8,
    /// Problems that do not stop the run.
    pub warnings: Vec<Issue>,
}

/// A problem of a dry run: the issue and the steps that fix it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedProblem {
    /// The issue.
    #[serde(flatten)]
    pub issue: Issue,
    /// The steps that fix it, in order.
    pub remediation: Vec<RemediationStep>,
}

/// The run a dry run plans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunPlanDocument {
    /// The agent and its package.
    pub agent: PlannedAgentDocument,
    /// The harness.
    pub harness: PlannedHarness,
    /// The selected target.
    pub target: Option<Planned<String>>,
    /// A configured target that a differing flag or a guild profile's harness left out.
    pub dropped_target: Option<DroppedTarget>,
    /// The model provider.
    pub provider: Option<Planned<String>>,
    /// The model.
    pub model: Option<Planned<String>>,
    /// The effort level.
    pub effort: Option<Planned<Effort>>,
    /// The permission mode.
    pub permission_mode: Planned<PermissionMode>,
    /// Whether the agent's hooks run, with the package's hooks.
    pub hooks: Planned<PlannedHooks>,
    /// How the agent's instructions reach the harness, or `null` when it has none.
    pub instructions_mode: Option<Planned<InstructionsMode>>,
    /// How the run talks to the harness.
    pub mode: InteractionMode,
    /// Where the agent works.
    pub workspace: PlannedWorkspaceDocument,
    /// Where the prompt comes from.
    pub prompt: PromptSource,
    /// How many `--prompt-append` parts follow the prompt; their text is not shown.
    pub prompt_append: u32,
    /// The variables the configuration's layers give the harness, after they are merged.
    pub environment: Vec<PlannedVar>,
    /// The target's credential, apart from the environment variables.
    pub credentials: Vec<PlannedCredential>,
    /// The harness arguments: the target's, then the command line's.
    pub harness_args: Vec<Planned<String>>,
    /// The agent's MCP servers whose method can run, in name order; their problems are in the
    /// document's `problems`, each with `details.server`.
    pub mcp_servers: Vec<PlannedMcpServer>,
    /// The instructions and skills that Pandra adds to the run.
    pub added: PlannedAdded,
    /// Where the harness runs: on the host, or in a VM of the run's own.
    pub backend: BackendPlanDocument,
    /// That the backend does not enforce the configured policy: set on a host run whose agent
    /// has a policy configured, else `null`.
    pub policy: Option<PolicyPlanDocument>,
    /// The network rules of a VM run; `null` on the host.
    pub network: Option<NetworkSection>,
}

/// The network rules of a VM run: the preset, each destination with what put it there, and the
/// ports published on the host's loopback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkSection {
    /// The preset the rules start from.
    pub preset: NetworkPreset,
    /// Every destination, in order, each once.
    pub destinations: Vec<NetworkDestination>,
    /// The published ports, `HOST:GUEST`.
    pub publish: Vec<PublishSpec>,
}

/// One destination of a VM run's rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkDestination {
    /// `HOST:PORT`.
    pub destination: String,
    /// What put it there: `model`, `mcp server NAME`, `runner of NAME`, `balanced`, `config`, or
    /// `--allow-host`.
    pub source: String,
    /// Where the configuration writes it; `null` for every other source.
    pub origin: Option<ValueOrigin>,
}

/// Whether a run enforces the policy the configuration sets for its agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PolicyPlanDocument {
    /// Whether the backend enforces it; `false` on the host.
    pub enforced: bool,
}

/// Where a planned run's harness runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackendPlanDocument {
    /// On the host, as the user.
    Host,
    /// In a VM of the run's own.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<VmPlanDocument>")
    )]
    Vm(Box<VmPlanDocument>),
}

/// The VM a run would start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VmPlanDocument {
    /// The image the session's disk is made from; `null` on a resume, which keeps the session's
    /// disk.
    pub image: Option<Planned<String>>,
    /// The version of the kernel this build pins; `null` with `[vm] kernel`, a local file.
    pub kernel: Option<String>,
    /// The virtual CPUs.
    pub cpus: Planned<u32>,
    /// The memory.
    pub memory: Planned<MemorySize>,
    /// The harness's Linux build that runs in the VM.
    pub harness: VmHarnessDocument,
    /// The host's login the guest uses through a placeholder; `null` with a target credential,
    /// or when the host has no login the guest can use.
    pub login: Option<PlannedLogin>,
    /// The tokens for named hosts, in name order, each injected on the host.
    pub tokens: Vec<PlannedToken>,
}

/// A token for named hosts of a VM run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedToken {
    /// The token's name in the configuration.
    pub name: String,
    /// The secret that holds it.
    pub secret: SecretRef,
    /// The host names it goes to, on port 443.
    pub hosts: Vec<String>,
    /// The guest's variable that holds its placeholder, if any.
    pub env: Option<String>,
    /// Where the configuration sets it.
    pub origin: ValueOrigin,
}

/// The host's login a VM run uses, injected on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedLogin {
    /// The hosts it is injected on, `HOST` or `HOST:PORT` as the network's destinations write
    /// them.
    pub hosts: Vec<String>,
}

/// The harness of a VM plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VmHarnessDocument {
    /// The harness.
    pub name: HarnessKind,
    /// Its version; `null` when the run reads it at start from the host's program.
    pub version: Option<String>,
}

/// The instructions and skills that Pandra adds to a run, and the sources that chose them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedAdded {
    /// The sources of the added instructions.
    pub instruction_sources: Planned<Vec<AddedSource>>,
    /// The sources of the added skills.
    pub skill_sources: Planned<Vec<AddedSource>>,
    /// The added instructions the run gets, one entry per source that gives text, in the order
    /// the run joins them.
    pub instructions: Vec<RecordedInstructions>,
    /// The names of the Pandra-level skills the run gets, in order.
    pub skills: Vec<String>,
    /// What Pandra removes from those skills before the run.
    pub removed: Vec<RemovedItem>,
    /// The files each source finds, whether or not the run gets them.
    pub files: AddedFiles,
    /// The files the chosen instruction sources leave out, each with the reason, warned or not.
    pub left_out: Vec<LeftOutFile>,
    /// The skills the run preloads, in the order of their names, then the entries it does not
    /// install, as written; with the key that chose the list.
    pub preload_skills: Planned<Vec<PlannedPreload>>,
}

/// A skill a run preloads, or an entry of `preload-skills` it does not install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedPreload {
    /// The skill, with its namespace, or the entry as written.
    pub name: String,
    /// The size of the `SKILL.md` the run passes, or `null` for an entry the run does not
    /// install.
    pub bytes: Option<u64>,
}

/// The files the sources find, as a dry run lists them: a chosen source's files the run reads,
/// and a source not chosen, the files it would read, found without opening them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AddedFiles {
    /// The instruction files, one entry per source that finds any, in the order the run joins
    /// them.
    pub instructions: Vec<FoundFiles>,
    /// The names of the skills in the Pandra-level `skills/`, in byte order, valid or not.
    pub pandra_skills: Vec<String>,
    /// The directory of the user's skills the `home` skill source keeps enabled, or `null` for a
    /// harness without one.
    pub home_skills: Option<String>,
}

/// The instruction files a source finds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FoundFiles {
    /// The source.
    pub source: AddedSource,
    /// The files, as the harness names them, in the order they are read.
    pub paths: Vec<String>,
}

/// An instruction file a chosen source leaves out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LeftOutFile {
    /// The source.
    pub source: AddedSource,
    /// The file, as the harness names it.
    pub path: String,
    /// Why it is left out.
    pub reason: LeftOutReason,
}

/// The agent's hooks in a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedHooks {
    /// Whether they run; `false` when a setting or `--no-hooks` turned them off.
    pub on: bool,
    /// The package's hooks, in the manifest's order, as the approval summary lists them.
    pub hooks: Vec<HookSummary>,
}

/// A value of a plan and where it was set; the values it overrides are not shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Planned<T> {
    /// The value that applies.
    pub value: T,
    /// Where it was set.
    pub origin: ValueOrigin,
}

/// The agent of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedAgentDocument {
    /// The reference as given.
    pub reference: String,
    /// The agent's configuration identity.
    pub agent: String,
    /// The package's digest, when the package could be read.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub package_digest: Option<Digest>,
    /// Whether the package is approved to run; `not_applicable` for a local project.
    pub approval: ApprovalDetail,
}

/// The harness of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedHarness {
    /// The harness.
    pub kind: HarnessKind,
    /// The version the configuration pins, or `null`: a dry run does not start the harness.
    pub version: Option<String>,
    /// The program the configuration pins, or `null`.
    pub path: Option<String>,
    /// Where the harness was chosen.
    pub origin: ValueOrigin,
    /// Whether Pandra's proxy replaces the target's credential.
    pub secret_proxy: bool,
    /// The installation the run would use, or `null` when none is installed (a pinned version
    /// that the run downloads at its start, or a problem).
    pub installation: Option<PlannedInstallation>,
}

/// The installation of the harness a plan would run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedInstallation {
    /// Where the installation comes from.
    pub source: InstallationSource,
    /// The program a run starts.
    pub path: String,
    /// The managed version, or `null` for a program a dry run does not start.
    pub version: Option<String>,
}

/// A configured target that a differing flag or a guild profile's harness left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DroppedTarget {
    /// The target.
    pub name: String,
    /// What dropped it: a flag, or a guild profile's key.
    pub by: ValueOrigin,
    /// Where the target was selected.
    pub origin: ValueOrigin,
}

/// Where the agent of a plan works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedWorkspaceDocument {
    /// The kind of workspace.
    pub kind: SessionWorkspaceKind,
    /// The directory, when it is known before the run.
    pub path: Option<String>,
}

/// Why a harness's instruction file was left out of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LeftOutReason {
    /// A repository file larger than 1 MiB.
    TooLarge,
    /// A repository file or rules directory whose link leads outside the repository root.
    OutsideRoot,
    /// The repository's files would pass 4 MiB together with this one.
    TotalPassed,
    /// The paths of the repository's files would pass 256 KiB together with this one's, as JSON
    /// writes them in the run's record.
    PathsPassed,
    /// Finding the file passed a bound: a rules walk's entries or levels, or the lookups that
    /// follow links.
    WalkBounds,
    /// A rule whose front matter has `paths`, which applies only to some files.
    PathsRule,
    /// A rule whose front matter does not make the harness read it in every run, such as one
    /// without `trigger: always_on` on Antigravity CLI.
    NotTriggered,
    /// A file whose text the harness would not take as written in this run, such as one with a
    /// form it replaces with another file's contents.
    Undeliverable,
}

impl LeftOutReason {
    /// Whether leaving the file out warns: a rule for some paths only, and one the harness does
    /// not read in every run, are left out quietly.
    #[must_use]
    pub fn warns(self) -> bool {
        !matches!(self, Self::PathsRule | Self::NotTriggered)
    }
}

impl std::fmt::Display for LeftOutReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "it is larger than 1 MiB",
            Self::OutsideRoot => "its link leads outside the repository root",
            Self::TotalPassed => "the repository's instructions pass 4 MiB",
            Self::PathsPassed => "the paths of the repository's instructions pass 256 KiB",
            Self::WalkBounds => "finding it passes 1000 entries, 6 levels, or 10000 link lookups",
            Self::PathsRule => "its front matter has paths",
            Self::NotTriggered => "its front matter does not make the harness read it in every run",
            Self::Undeliverable => "the harness would not take its text as written in this run",
        })
    }
}

/// Where the prompt of a plan comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PromptSource {
    /// The package's prompt.
    Package,
    /// `--prompt TEXT`.
    Text,
    /// `--prompt -`, which a dry run does not read.
    Stdin,
    /// None.
    None,
}

/// A variable a plan gives the harness: a literal, or a secret by name and store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlannedVar {
    /// A value written in the configuration.
    Literal {
        /// The variable.
        name: String,
        /// Its value.
        value: String,
        /// Where it was set.
        origin: ValueOrigin,
    },
    /// A logical secret, whose value is read when the run starts.
    Secret {
        /// The variable.
        name: String,
        /// The secret.
        secret: SecretRef,
        /// Where it was set.
        origin: ValueOrigin,
    },
    /// A variable the package declares that the shell provides, without its value: the shell's
    /// value can be any credential.
    Inherited {
        /// The variable.
        name: String,
        /// Where it comes from, the shell.
        origin: ValueOrigin,
    },
}

/// A logical secret by name and store, never by value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SecretRef {
    /// The secret's name.
    pub name: String,
    /// The store its value comes from, as `config secret list` names it.
    pub store: String,
}

/// A target credential of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlannedCredential {
    /// The variable the harness reads it from.
    pub variable: String,
    /// How it logs in.
    pub login: LoginMethod,
    /// The provider it logs in to.
    pub provider: String,
    /// The secret that holds it.
    pub secret: SecretRef,
    /// How it reaches the harness.
    pub delivery: CredentialDelivery,
    /// The origin the proxy sends it to, when the proxy does, without its user information;
    /// `null` too when the base URL does not parse, since a token can be anywhere in it.
    pub origin_url: Option<String>,
    /// Where the target names it.
    pub origin: ValueOrigin,
}

/// How a target credential reaches the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CredentialDelivery {
    /// A placeholder that Pandra's proxy replaces.
    Proxy,
    /// The value in the variable (`secret-proxy = false`).
    Environment,
}
