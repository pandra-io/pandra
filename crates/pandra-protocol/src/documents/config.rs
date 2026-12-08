//! The documents of `pandra config`.

use serde::{Deserialize, Serialize};

use super::{
    InputSourceDocument, Planned, PlannedMcpServer, PlannedToken, PlannedVar, ValueOrigin,
    ValueOriginKind,
};
use crate::{
    Backend, Effort, HarnessKind, InstructionsMode, Issue, LoginMethod, MemorySize, RemediationStep,
};

/// What `pandra config show --json` prints: the values the configuration file writes, in file
/// order, then the defaults of the keys it leaves out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigShowDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configuration file, or `null` with `--no-config`.
    pub file: Option<String>,
    /// Each value with where it was set.
    pub values: Vec<ShownValue>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// One value of the configuration and where it was set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShownValue {
    /// The dotted key from the root of the file.
    pub key: String,
    /// The value; an inline table is one object.
    pub value: serde_json::Value,
    /// The value as TOML writes it, for the human layout.
    #[serde(skip)]
    pub text: String,
    /// Where it was set.
    pub origin: ValueOrigin,
}

/// A summary of a target: its provider, model, and effort as the file writes them, and what its
/// other keys hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShownTarget {
    /// The target's name.
    pub name: String,
    /// The harness it runs.
    pub harness: HarnessKind,
    /// The model provider, when set.
    pub provider: Option<String>,
    /// The model, when set.
    pub model: Option<String>,
    /// The effort, when set.
    pub effort: Option<Effort>,
    /// The credential, when set.
    pub credential: Option<ShownCredential>,
    /// The names of the variables it sets.
    pub env: Vec<String>,
    /// Its `harness-features`.
    pub harness_features: Vec<String>,
    /// How many arguments it adds.
    pub args: u32,
    /// The line of its table, from 1.
    pub line: u32,
}

/// A target's credential, by the secret that holds it; never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShownCredential {
    /// How it logs in.
    pub login: LoginMethod,
    /// The provider it logs in to.
    pub provider: String,
    /// The variable it is written under, as `env.<variable>`.
    pub variable: String,
    /// The logical secret.
    pub secret: String,
}

/// A logical secret as `pandra config secret list` lists it; never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShownSecret {
    /// The secret's name.
    pub name: String,
    /// The store: `keychain`, `env`, `file`, `command`, `1password`, `bitwarden`, or
    /// `aws-secrets-manager`.
    pub store: String,
    /// The reference in the store: a variable, a path, a command, or an item.
    pub reference: String,
    /// Whether `PANDRA_SECRET_<NAME>` is set, which overrides the store.
    pub override_set: bool,
    /// The line of its table, from 1.
    pub line: u32,
}

/// What a command that writes one key of the configuration prints with `--json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigWriteDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configuration file written.
    pub file: String,
    /// The dotted key from the root of the file.
    pub key: String,
    /// What happened to the key.
    pub action: WriteAction,
    /// The value before, or `null` when the key was not set.
    pub previous: Option<serde_json::Value>,
    /// The value now, or `null` when the key is not set.
    pub value: Option<serde_json::Value>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What a write did to a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WriteAction {
    /// The key was set to a new value.
    Set,
    /// The key was removed.
    Unset,
    /// The file already had it so.
    Unchanged,
}

/// What an MCP configuration changes besides its input values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum McpKindDocument {
    /// Values only.
    Values,
    /// Another of the server's methods.
    Method,
    /// A replacement of the server.
    Replacement,
}

/// One MCP configuration as `pandra config mcp set` and `list` show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShownMcp {
    /// The configuration's name.
    pub name: String,
    /// What it changes.
    pub kind: McpKindDocument,
    /// The method it switches to, as written.
    pub method: Option<String>,
    /// What replaces the server, such as `the npm package @acme/slack-mcp 2.1.0`.
    pub replacement: Option<String>,
    /// Its inputs, by name.
    pub inputs: Vec<ShownInput>,
    /// The agents' servers that use it, each `<identity>:<server>`.
    pub used_by: Vec<String>,
    /// The line of its table, from 1.
    pub line: u32,
}

/// One input of an MCP configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShownInput {
    /// The input's name.
    pub name: String,
    /// Where its value comes from; a secret shows its name and store, never a value.
    pub source: InputSourceDocument,
}

/// What `pandra config mcp set --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpSetDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configuration as the file now has it.
    pub configuration: ShownMcp,
    /// The agent's identity.
    pub agent: String,
    /// The server as runs will use it.
    pub server: PlannedMcpServer,
    /// The lines the command printed under its first: the server's `Server:`, destination, and
    /// `Inputs:` rows, each input with its source, then a replacement's line, their text already
    /// escaped.
    pub lines: Vec<String>,
    /// Whether the server is allowed to receive the configuration's values.
    pub allowed: bool,
    /// Whether the file changed.
    pub action: WriteAction,
    /// The other agents' servers that use the configuration, each `<identity>:<server>`, which
    /// must allow it again.
    pub affected: Vec<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config mcp use --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpUseDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configuration now used.
    pub configuration: String,
    /// The agent's identity.
    pub agent: String,
    /// The server as runs will use it.
    pub server: PlannedMcpServer,
    /// The lines the command printed under its first: the server's `Server:`, destination, and
    /// `Inputs:` rows, each input with its source, then a replacement's line, their text already
    /// escaped.
    pub lines: Vec<String>,
    /// Whether the server is allowed to receive the configuration's values.
    pub allowed: bool,
    /// The configuration the server used before, if any.
    pub previous: Option<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config mcp unuse --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpUnuseDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The agent's identity.
    pub agent: String,
    /// The name of the MCP configuration the server was assigned, or `null` when it had none.
    pub removed: Option<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config mcp list --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configurations, by name.
    pub mcp_configurations: Vec<ShownMcp>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config mcp remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configuration removed.
    pub removed: String,
    /// The keys removed with it because they named it, from the root of the file as
    /// `config unset` writes them, in the order the refusal names them; empty when nothing named
    /// it.
    pub unset: Vec<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config target set --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetSetDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The target as the file now has it.
    pub target: ShownTarget,
    /// Whether the file changed.
    pub action: WriteAction,
    /// Whether the target was created.
    pub created: bool,
    /// Whether the command wrote the target's credential, the one `target.credential` shows.
    pub wrote_credential: bool,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config target use --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetUseDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The target now used.
    pub target: String,
    /// The agent's identity, or `null` for the default of every run.
    pub agent: Option<String>,
    /// The target used before, if any.
    pub previous: Option<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config target unuse --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetUnuseDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The agent's identity, or `null` without `--agent`.
    pub agent: Option<String>,
    /// The name of the target the key named, or `null` when the key was not set.
    pub removed: Option<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config target list --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The targets, by name.
    pub targets: Vec<ListedTarget>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A target as `pandra config target list` lists it: its summary, and whether it is the default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ListedTarget {
    /// The target's summary.
    #[serde(flatten)]
    pub target: ShownTarget,
    /// Whether `defaults.target` names it.
    pub default: bool,
    /// What refers to it, one level: `default` first when `defaults.target` names it, then the
    /// identities of the agents whose `target` names it.
    pub used_by: Vec<String>,
    /// The harness's only provider, which the human layout shows when neither the target nor
    /// its credential names one; `None` for a harness with several.
    #[serde(skip)]
    pub harness_provider: Option<String>,
}

/// What `pandra config target remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The target removed.
    pub removed: String,
    /// The keys removed with it because they named it, from the root of the file as
    /// `config unset` writes them, in the order the refusal names them; empty when nothing named
    /// it.
    pub unset: Vec<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config secret set --json` prints. It never holds a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SecretSetDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The secret as the file now has it.
    pub secret: ShownSecret,
    /// Whether the file changed.
    pub action: WriteAction,
    /// What was written to the store, when a value was.
    pub stored: Option<StoredValue>,
    /// How many characters a registration check read, when it read one.
    pub read_length: Option<u32>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A value written to a store, by its length only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StoredValue {
    /// The store, as the file names it.
    pub store: String,
    /// The value's length in characters.
    pub length_chars: u32,
}

/// A logical secret as `pandra config secret list` lists it: its summary, and what refers to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ListedSecret {
    /// The secret's summary.
    #[serde(flatten)]
    pub secret: ShownSecret,
    /// What refers to it, one level, each part once: `mcp NAME`, then `target NAME`, then
    /// `agent IDENTITY`, each by name.
    pub used_by: Vec<String>,
}

/// What `pandra config secret list --json` prints. It never holds a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SecretListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The logical secrets, by name.
    pub secrets: Vec<ListedSecret>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config secret check --json` prints: that the secret's value resolves, never the
/// value or its length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SecretCheckDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The logical secret.
    pub secret: String,
    /// Always true: a value that cannot be read is the error document instead.
    pub resolves: bool,
    /// The store and reference the human line names; never serialized.
    #[serde(skip)]
    pub shown: Option<ShownSecret>,
}

/// What `pandra config secret remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SecretRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The secret removed from the file.
    pub removed: String,
    /// The keys removed with it because they named it, from the root of the file as
    /// `config unset` writes them, in the order the refusal names them; empty when nothing named
    /// it.
    pub unset: Vec<String>,
    /// Problems that do not stop the command, such as a value the OS keychain still holds.
    pub warnings: Vec<Issue>,
    /// What happened to the secret's value in the OS keychain, which the human line says; never
    /// serialized.
    #[serde(skip)]
    pub value: RemovedValue,
}

/// What `config secret remove` did with the secret's value in the OS keychain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RemovedValue {
    /// Nothing was deleted: the source is another store, the keychain no longer held the item,
    /// or the deletion failed and a warning says why.
    #[default]
    Untouched,
    /// The item was deleted.
    Deleted,
    /// The item stays, since this other secret of the file names it too.
    KeptFor(String),
}

/// What `pandra config path --json` and `pandra config validate --json` print: the file in use,
/// and for `validate`, that it holds no problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigFileDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The absolute path of the configuration file, a link not resolved.
    pub file: String,
    /// Whether the file exists; without it, every value takes its default.
    pub exists: bool,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config edit --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigEditDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The configuration file.
    pub file: String,
    /// What happened to the edit.
    pub action: EditAction,
    /// The edited copy, kept when the save was refused.
    pub copy: Option<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra config edit` did with the edited copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EditAction {
    /// The copy replaced the file.
    Saved,
    /// The copy was not changed.
    Unchanged,
    /// The changes were discarded.
    Discarded,
}

/// What `pandra config show --agent REF --json` prints: what the agent needs next to what the
/// configuration sets and allows, and the commands that fill each gap. No value is resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigShowAgentDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The agent's identity, which its settings are keyed by.
    pub agent: String,
    /// The digest of the package that `REF` selects.
    pub package: String,
    /// How the agent's instructions reach the harness in a new session, with the key that says
    /// so, or `null` when the agent has none.
    pub instructions: Option<Planned<InstructionsMode>>,
    /// The target a run of the agent uses when no flag names one, its own `target` or else
    /// `defaults.target`, or `null` when neither is set.
    pub target: Option<AgentTarget>,
    /// The backend a new run of the agent uses without `--backend`, with the key that sets it.
    pub backend: Planned<Backend>,
    /// What the `vm` tables set for the agent's VM runs, `[vm]` merged with the agent's own.
    pub vm: AgentVmSettings,
    /// Each MCP server of the agent, in name order.
    pub servers: Vec<AgentServerStatus>,
    /// Each environment variable the agent declares, in name order.
    pub variables: Vec<AgentVariable>,
    /// The commands that fill each gap, in the order of the servers, the instructions, and then
    /// the variables.
    pub gaps: Vec<RemediationStep>,
    /// Whether nothing is missing: every server has its values and is allowed, every required
    /// variable is set, and the instructions have no problem.
    pub complete: bool,
    /// What a run would refuse besides missing inputs: a Pandra-level `AGENTS.md` that cannot be
    /// used, `replace` without instructions, and, in the plan's order, what the servers lack,
    /// such as a method the server does not have; their fixes are among `gaps`.
    pub problems: Vec<Issue>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The target the configuration selects for an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentTarget {
    /// The target's name.
    pub name: String,
    /// The table that selects it.
    pub selected_by: TargetSelection,
    /// The target as `pandra config target list --json` shows it.
    pub target: ListedTarget,
}

/// The table that selects an agent's target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TargetSelection {
    /// The agent's own `target`.
    Agent,
    /// `defaults.target`.
    Default,
}

/// What the `vm` tables set for an agent, each value with the key that sets it; a value the
/// tables leave out is `null`, and a run then takes its default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentVmSettings {
    /// The image the agent's new sessions start from.
    pub image: Option<Planned<String>>,
    /// The virtual CPUs.
    pub cpus: Option<Planned<u32>>,
    /// The memory.
    pub memory: Option<Planned<MemorySize>>,
    /// `[vm] kernel`, a local kernel image in place of the pinned one.
    pub kernel: Option<Planned<String>>,
    /// `[vm] guest`, a local Linux build of Pandra in place of the pinned one.
    pub guest: Option<Planned<String>>,
    /// The published ports, `HOST:GUEST`, those of `[vm]` first.
    pub ports: Vec<Planned<String>>,
    /// The tokens for named hosts, in name order.
    pub tokens: Vec<PlannedToken>,
}

/// One MCP server of an agent, as a run would use it, and whether it may receive its values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentServerStatus {
    /// The server, in the dry run's shape.
    pub server: PlannedMcpServer,
    /// Whether it may receive the values of its MCP configuration.
    pub state: GrantStateDocument,
    /// What differs from what was allowed; empty unless `state` is `changed`.
    pub changes: Vec<ChangeDocument>,
}

/// Whether an MCP server may receive the values of the MCP configuration assigned to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GrantStateDocument {
    /// The record matches the server as a run would use it.
    Allowed,
    /// No record allows the assigned configuration yet.
    NotAllowed,
    /// The server changed since it was allowed.
    Changed,
    /// No MCP configuration is assigned: the server gets only what its package gives.
    NotAssigned,
}

/// One difference between an allowed server and the server as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChangeDocument {
    /// `destination`, `arguments`, or `inputs.<name>`.
    pub field: String,
    /// What was allowed, or `null` when nothing was.
    pub allowed: Option<ChangeValue>,
    /// What a run would use now, or `null` when nothing.
    pub current: Option<ChangeValue>,
}

/// One side of a change: a text, or a local server's fixed arguments, each its own string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum ChangeValue {
    /// A URL, a method id, or an input's source.
    Text(String),
    /// The fixed arguments, in order.
    Arguments(Vec<String>),
}

/// An environment variable an agent declares, and whether a run would have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentVariable {
    /// The variable's name.
    pub name: String,
    /// Whether the agent needs it.
    pub required: bool,
    /// Whether its value is a secret.
    pub secret: bool,
    /// Whether a run would set it, from the configuration or the environment variables Pandra runs with.
    pub set: bool,
    /// What the configuration sets for it and where, as a dry run's environment variables show it; `null`
    /// when it does not.
    pub configured: Option<PlannedVar>,
}

/// What `pandra config setup AGENT --json` prints: what the interactive setup wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetupDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The agent's identity.
    pub agent: String,
    /// Whether the agent has an MCP server or declares a variable; `false` when it needs
    /// nothing that setup asks for.
    pub needs_values: bool,
    /// The agent's servers that were assigned a configuration and allowed.
    pub servers_allowed: Vec<String>,
    /// The agent's servers the user chose to skip.
    pub servers_skipped: Vec<String>,
    /// The logical secrets the answers defined.
    pub secrets_written: Vec<String>,
    /// The MCP configurations the answers defined.
    pub configurations_written: Vec<String>,
    /// The target the configuration selects for the agent's runs, or `null` when neither the
    /// agent nor `[defaults]` names one and Pandra picks the harness.
    pub target: Option<SetupTarget>,
    /// The commands for what a setup that created a target did not do, in order: making the
    /// target every run's default when the file sets none, then installing its harness.
    pub next_steps: Vec<RemediationStep>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The target `config setup` reports for an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetupTarget {
    /// The target's name.
    pub name: String,
    /// The table that names it: `agent` or `defaults`.
    pub origin: ValueOriginKind,
}
