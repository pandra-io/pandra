//! The harness vocabulary: the harness kinds, the permission modes and effort levels a run asks a
//! harness for, and the rules each harness's adapter states for the configuration.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use pandra_package::Untrusted;
use serde::{Deserialize, Serialize};

use crate::{CredentialMethod, OwnedArg};

/// How much the harness may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// The harness's own automatic mode.
    Auto,
    /// Every permission check is skipped.
    Bypass,
    /// Only what the harness counts as changing nothing runs; anything else is denied without
    /// asking.
    ReadOnly,
}

impl PermissionMode {
    /// Every mode, in the order the configuration lists them.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Bypass, Self::ReadOnly];

    /// Returns the name used in the configuration, in JSON, and in records.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bypass => "bypass",
            Self::ReadOnly => "read-only",
        }
    }
}

/// How an agent's instructions reach the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InstructionsMode {
    /// Added to the harness's built-in instructions.
    Append,
    /// In place of the harness's built-in instructions.
    Replace,
}

impl InstructionsMode {
    /// Returns the name used in the configuration, in JSON, and in records.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Append => "append",
            Self::Replace => "replace",
        }
    }
}

/// A source of the instructions or skills Pandra adds to an agent's runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AddedSource {
    /// The `AGENTS.md` and `skills/` beside the configuration file.
    Pandra,
    /// The harness's own files in the user's home: its user-level instructions or skills.
    Home,
    /// The instruction files of the repository the workspace is in.
    Repo,
    /// Pandra's built-in text on when to load skills; an instruction source only.
    #[serde(rename = "skill-guide")]
    SkillGuide,
}

impl AddedSource {
    /// The sources `instruction-sources` takes.
    pub const INSTRUCTION: [Self; 4] = [Self::Pandra, Self::Home, Self::Repo, Self::SkillGuide];

    /// The sources `skill-sources` takes: a repository's skills are not a source.
    pub const SKILL: [Self; 2] = [Self::Pandra, Self::Home];

    /// Returns the name used in the configuration, on the command line, in JSON, and in records.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pandra => "pandra",
            Self::Home => "home",
            Self::Repo => "repo",
            Self::SkillGuide => "skill-guide",
        }
    }
}

/// Text that is not an effort level.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{}\" is not an effort level: use low, medium, high, xhigh, or max", Untrusted(.text))]
pub struct EffortError {
    /// The rejected text.
    pub text: String,
}

/// How much reasoning a run asks the model for, in the levels every harness maps its own onto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    /// The least reasoning.
    Low,
    /// A moderate amount.
    Medium,
    /// More than the harness's default.
    High,
    /// Nearly the most.
    Xhigh,
    /// The most the model offers.
    Max,
}

impl Effort {
    /// Every level, lowest first.
    pub const ALL: [Self; 5] = [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max];

    /// Returns the name used in JSON, on the command line, and in records.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Effort {
    type Err = EffortError;

    fn from_str(s: &str) -> Result<Self, EffortError> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str() == s)
            .ok_or_else(|| EffortError { text: s.to_owned() })
    }
}

/// Text that is not the name of a harness.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{}\" is not a harness: use claude-code, codex, pi, or antigravity", Untrusted(.text))]
pub struct HarnessKindError {
    /// The rejected text.
    pub text: String,
}

/// The harnesses Pandra can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum HarnessKind {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
    /// Pi.
    Pi,
    /// Antigravity CLI.
    Antigravity,
}

impl HarnessKind {
    /// Every harness, in the order listings show them.
    pub const ALL: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::Pi, Self::Antigravity];

    /// Returns the name used in JSON, on the command line, and in records.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HarnessKind {
    type Err = HarnessKindError;

    fn from_str(s: &str) -> Result<Self, HarnessKindError> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| HarnessKindError { text: s.to_owned() })
    }
}

/// A harness feature that reaches outside the run, by Pandra's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessFeature {
    /// Pandra's name, the same on every harness.
    pub name: &'static str,
    /// What it allows, as an error lists it.
    pub description: &'static str,
}

/// A harness settings key Pandra sets itself, with why and what to use instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsReservation {
    /// The settings key, as a dotted path into nested tables.
    pub key: &'static str,
    /// Why Pandra sets it.
    pub reason: &'static str,
    /// What to use instead, when there is something.
    pub alternative: Option<&'static str>,
}

impl SettingsReservation {
    /// A key that Pandra sets from the run's `permission-mode`.
    #[must_use]
    pub const fn for_permission(key: &'static str) -> Self {
        Self {
            key,
            reason: "set by Pandra from permission-mode",
            alternative: Some("set permission-mode to auto, bypass, or read-only"),
        }
    }
}

/// What an adapter knows that the configuration file's validity depends on.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact of a harness, not a state"
)]
pub struct HarnessRules {
    /// The harness the rules are for.
    pub kind: HarnessKind,
    /// Variables the adapter sets in every run.
    pub reserved_env: &'static [&'static str],
    /// The ways a target's credential logs the harness in, one per provider and login method:
    /// the variable that holds it, which only a target of this harness may set, and how it
    /// travels to its provider.
    pub credential_methods: &'static [CredentialMethod],
    /// Variables removed from a run whose target has a credential, so that one credential reaches
    /// the harness.
    pub credential_removals: &'static [&'static str],
    /// Settings keys Pandra sets itself.
    pub settings_reserved: &'static [SettingsReservation],
    /// The `harness-features` names the harness has, in the order an error lists them.
    pub features: &'static [HarnessFeature],
    /// The arguments the adapter passes itself.
    pub owned_args: &'static [OwnedArg],
    /// Whether a run that selects a provider, or whose target has a credential, must also select
    /// a model.
    pub provider_requires_model: bool,
    /// The harness's own settings keys of its default provider and model, which a run without a
    /// model may take its model from, such as Pi's `defaultProvider` and `defaultModel`.
    pub default_model_keys: Option<(&'static str, &'static str)>,
    /// The permission modes the harness can run in, whatever its version.
    pub permission_modes: &'static [PermissionMode],
    /// Whether the harness drops a remote MCP server's header whose value is empty or only
    /// whitespace, without a message.
    pub blank_headers_dropped: bool,
    /// Whether a local MCP server's variables reach it only under their own names, so two
    /// servers cannot read one name from different secrets.
    pub server_env_by_name: bool,
    /// The variables the harness copies from its own environment into every local MCP server,
    /// which a server's variable passed by name must not take: every other server would receive
    /// it too.
    pub server_env_baseline: &'static [&'static str],
    /// Whether the harness gives each local MCP server all of its own environment variables
    /// rather than a baseline.
    pub server_env_whole: bool,
    /// Whether the harness writes a remote MCP server's headers to a file it keeps, so a header
    /// that holds a secret would reach the disk unless the secret proxy replaces it.
    pub secret_headers_in_file: bool,
    /// Whether the harness connects to a remote MCP server over SSE.
    pub sse_servers: bool,
    /// Whether the harness replaces an argument `~`, or a leading `~/`, of a local MCP server
    /// with the home directory, so such an argument cannot reach the server as written.
    pub tilde_args_expanded: bool,
    /// Whether a target may name a provider outside the ones a target's credential logs in to,
    /// which the harness then reaches with its own login.
    pub other_providers: bool,
}

/// The provider and model a harness uses when a run names neither, from the harness's own
/// settings: one pair from one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultModel {
    /// The harness.
    pub kind: HarnessKind,
    /// The default provider.
    pub provider: String,
    /// The default model.
    pub model: String,
    /// Where the pair is set.
    pub origin: DefaultOrigin,
}

/// Where a harness's default provider and model are set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultOrigin {
    /// `[harnesses.<kind>.settings]` in Pandra's configuration.
    Configuration,
    /// The harness's own settings file on the host, at this path.
    HostSettings(PathBuf),
}

impl HarnessRules {
    /// Whether `variable` holds a target's credential for this harness.
    pub fn is_credential_variable(&self, variable: &str) -> bool {
        self.credential_methods
            .iter()
            .any(|method| method.variable == variable)
    }
}
