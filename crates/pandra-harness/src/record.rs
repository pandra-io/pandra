//! The entries of a harness's own record of a conversation, which its adapter reads line by line
//! for a session's log.

use std::time::SystemTime;

use pandra_protocol::{PlanEntry, ToolKind, parse_rfc3339};
use serde::Deserialize;
use serde_json::Value;

/// What an image in a prompt or a result shows as.
pub const IMAGE_TEXT: &str = "[image]";

/// One entry of a conversation, as one line of the harness's record gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordEntry {
    /// The time the harness recorded for the entry, or `None` when it recorded none.
    pub recorded_at: Option<SystemTime>,
    /// What the entry is.
    pub body: EntryBody,
}

/// What an entry of the record is.
///
/// A reader keeps no state between lines, so a tool call's start and its result are two entries,
/// paired by the call's ID by whoever reads them in order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryBody {
    /// A prompt a run sent, or a message the user typed.
    UserMessage {
        /// The prompt.
        text: String,
    },
    /// A message of the agent.
    AgentMessage {
        /// The message.
        text: String,
    },
    /// Thinking the harness recorded, which belongs to the entry after it.
    Thought {
        /// The thinking, as text.
        text: String,
    },
    /// The agent started a tool call.
    ToolCall {
        /// The harness's ID for the call.
        id: String,
        /// What the call does, from [`tool_title`](crate::tool_title).
        title: String,
        /// The kind of tool.
        kind: ToolKind,
        /// The call's input as the harness recorded it.
        input: Option<Value>,
        /// The skills the call loads, from [`SkillRead`](crate::SkillRead) or Claude Code's
        /// Skill tool, each once, in the order the call names them; empty for any other call.
        skills: Vec<String>,
    },
    /// A tool call ended.
    ToolResult {
        /// The harness's ID for the call.
        id: String,
        /// Whether the call failed.
        failed: bool,
        /// The text of the result, each image in it as `[image]`.
        output: String,
    },
    /// The agent's plan changed.
    Plan {
        /// Every entry of the plan.
        entries: Vec<PlanEntry>,
    },
}

impl EntryBody {
    /// The agent's message `text`, or `None` when it holds only whitespace.
    #[must_use]
    pub fn agent_text(text: String) -> Option<Self> {
        (!text.trim().is_empty()).then_some(Self::AgentMessage { text })
    }

    /// The thinking `text`, or `None` when it holds only whitespace.
    #[must_use]
    pub fn thought(text: String) -> Option<Self> {
        (!text.trim().is_empty()).then_some(Self::Thought { text })
    }
}

/// The entries of a line whose time the harness wrote as `time`, each at that time; a time that
/// does not read as RFC 3339 leaves them without one, so they still show.
#[must_use]
pub fn stamped(time: Option<&str>, bodies: Vec<EntryBody>) -> Vec<RecordEntry> {
    let recorded_at = time.and_then(parse_rfc3339);
    bodies
        .into_iter()
        .map(|body| RecordEntry { recorded_at, body })
        .collect()
}

/// A line that is not an entry of the harness's record: not a JSON object, or one whose fields
/// have other types than the record gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the line is not an entry of the harness's record")]
pub struct Unreadable;

/// The type of a line, read before the rest so that a line of another type, which can be long, is
/// only scanned.
#[derive(Deserialize)]
struct Head {
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// The `type` of the record's line `line`, or `None` when it has none or it is `null`.
///
/// # Errors
///
/// [`Unreadable`] when the line is not a JSON object, or its `type` is neither a string nor
/// `null`.
pub fn record_type(line: &[u8]) -> Result<Option<String>, Unreadable> {
    // serde reads a struct from an array too, so an array line would read as an unknown type.
    if line.trim_ascii_start().first() != Some(&b'{') {
        return Err(Unreadable);
    }
    let head: Head = serde_json::from_slice(line).map_err(|_| Unreadable)?;
    Ok(head.kind)
}
