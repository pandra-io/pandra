//! What a run reports: its session, the harness's activity, the final answer, and the result.

use pandra_package::Digest;
use serde::{Deserialize, Serialize};

use crate::{Backend, HarnessKind, Outcome, RunId, SessionId, SessionName, SessionNetwork, Usage};

/// The session a run works on, reported once it exists and before the harness starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionStarted {
    /// The session's full ID.
    pub session_id: SessionId,
    /// The ID of the run that emits the event, which `pandra session inspect --run` takes; `null`
    /// only in a quest's `session` line that an earlier Pandra kept.
    #[serde(default)]
    pub run_id: Option<RunId>,
    /// The name given with `--name`, or `null`.
    pub name: Option<SessionName>,
    /// The agent's identity, as `pandra ps` shows it.
    pub agent: String,
    /// The digest of the package the session runs.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The harness.
    pub harness: HarnessKind,
    /// The absolute path of the workspace.
    pub workspace: String,
    /// Where the harness runs: `host`, or `vm` in a VM of the run's own.
    // A quest's record from a Pandra without the VM backend lacks it.
    #[serde(default)]
    pub backend: Backend,
    /// The network of a VM run; `null` on the host.
    pub network: Option<SessionNetwork>,
}

/// The harness's final answer to the run's prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FinalAnswer {
    /// The answer as the harness returned it, or `null` with `--output-schema`.
    pub text: Option<String>,
    /// The parsed value with `--output-schema`, otherwise `null`.
    pub data: Option<serde_json::Value>,
}

/// How a run ended, which is always its last event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunResult {
    /// The session created or resumed, or `null` when none was.
    pub session_id: Option<SessionId>,
    /// How the run ended.
    pub outcome: Outcome,
    /// The exit code of the `pandra` process.
    pub exit_code: i32,
    /// What the run used, with `null` for what the harness does not report.
    pub usage: Usage,
    /// The skills of the conversation active at the run's end, or `null` when they are unknown.
    pub skills: Option<RunSkills>,
    /// How many refusals of a VM run were of destinations past the 1,000 its record keeps; 0 on
    /// the host.
    // A quest's record from a Pandra without the VM backend lacks it.
    #[serde(default)]
    pub refused_beyond_limit: u64,
}

/// The skills a session's conversation loaded by the end of a run, and those it did not.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunSkills {
    /// The skills the conversation loaded by the end of the run, each once, in the order of its
    /// first load.
    pub loaded: Vec<String>,
    /// The session's preloaded skills, in the order of their names.
    pub preloaded: Vec<String>,
    /// The skills installed for the run that are in neither `loaded` nor `preloaded`, in the
    /// order of their names.
    pub not_loaded: Vec<String>,
    /// The skills the run itself loaded, each once, in the order of its first load in the run.
    pub loaded_in_run: Vec<String>,
}

#[cfg(feature = "schema")]
impl RunSkills {
    /// The lists the examples use, as in the CLI specification's `result` event.
    pub(crate) fn example() -> Self {
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Self {
            loaded: names(&["review"]),
            preloaded: Vec::new(),
            not_loaded: names(&["simplify"]),
            loaded_in_run: names(&["review"]),
        }
    }
}

/// A step of the harness's work, in the vocabulary of the Agent Client Protocol's
/// `session/update`.
///
/// It holds tool inputs and outputs, which may contain anything the agent saw, so it is not
/// serialized: the JSON stream keeps only [`ActivityEvent`](crate::ActivityEvent)'s fields.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ConversationUpdate {
    /// A complete message of the agent.
    AgentMessage {
        /// The message.
        text: String,
    },
    /// The agent started a tool call.
    ToolCall {
        /// The harness's ID for the call.
        id: String,
        /// What the call does, for people, such as the tool's name; it comes from the model.
        title: String,
        /// The kind of tool.
        kind: ToolKind,
        /// Where the call is.
        status: ToolStatus,
        /// The call's input, which never reaches the JSON stream.
        input: Option<serde_json::Value>,
    },
    /// A tool call progressed or ended.
    ToolCallUpdate {
        /// The harness's ID for the call.
        id: String,
        /// Where the call is now.
        status: ToolStatus,
        /// The call's output, which never reaches the JSON stream.
        output: Option<serde_json::Value>,
    },
    /// The agent's plan changed; the entries replace the earlier ones.
    Plan {
        /// Every entry of the plan, in order.
        entries: Vec<PlanEntry>,
    },
    /// A line a quest's command wrote on stdout or stderr.
    Output {
        /// The line, without its newline.
        text: String,
    },
}

/// The kinds of tool, as the Agent Client Protocol names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Reading files or data.
    Read,
    /// Changing files or content.
    Edit,
    /// Deleting files or data.
    Delete,
    /// Moving or renaming files.
    Move,
    /// Searching for information.
    Search,
    /// Running a command or code.
    Execute,
    /// Internal reasoning.
    Think,
    /// Fetching data from the network.
    Fetch,
    /// Anything else.
    Other,
}

/// Where a tool call is, as the Agent Client Protocol names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Not started, such as while it waits for input or approval.
    Pending,
    /// Running.
    InProgress,
    /// Finished.
    Completed,
    /// Failed.
    Failed,
}

/// One entry of an agent's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanEntry {
    /// What the entry is about; it comes from the model.
    pub content: String,
    /// How important it is.
    pub priority: PlanPriority,
    /// How far it got.
    pub status: PlanStatus,
}

/// How important a plan entry is, as the Agent Client Protocol names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanPriority {
    /// High.
    High,
    /// Medium.
    Medium,
    /// Low.
    Low,
}

/// How far a plan entry got, as the Agent Client Protocol names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// Not started.
    Pending,
    /// Being worked on.
    InProgress,
    /// Done.
    Completed,
}
