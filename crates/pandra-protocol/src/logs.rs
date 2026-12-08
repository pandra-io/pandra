//! The lines `pandra session logs` prints with `--json`: one JSON object per line.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ActivityEvent, ErrorObject, InteractionMode, Issue, Outcome, RunId, Timestamp, Usage};

/// One line of a session's log, told apart by its `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum LogEvent {
    /// Always first.
    Version {
        /// The `MAJOR.MINOR` version of the JSON output.
        schema_version: String,
    },
    /// A run of the session, before its entries.
    #[cfg_attr(feature = "schema", schemars(with = "crate::schema::Inline<LogRun>"))]
    Run(LogRun),
    /// One entry of the conversation.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<LogActivity>")
    )]
    Activity(LogActivity),
    /// Something needs attention, and the command continues.
    #[cfg_attr(feature = "schema", schemars(with = "crate::schema::Inline<Issue>"))]
    Warning(Issue),
    /// The command failed; the last line.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<ErrorObject>")
    )]
    Error(ErrorObject),
}

/// A run's header in the log, with the fields `pandra session inspect` gives a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LogRun {
    /// The run's full ID.
    pub run_id: RunId,
    /// How the harness was driven.
    pub mode: InteractionMode,
    /// When the run started.
    pub started_at: Timestamp,
    /// When it ended, or `null` while it runs.
    pub ended_at: Option<Timestamp>,
    /// How it ended, or `null` while it runs.
    pub outcome: Option<Outcome>,
    /// What the run used, with `null` for what the harness does not report.
    pub usage: Usage,
}

/// An entry of the log: the event stream's activity fields, and what the log adds to them.
///
/// `input`, `output`, and `thought` are `null` unless the entry is shown in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LogActivity {
    /// The fields of the event stream's `activity` event.
    #[serde(flatten)]
    pub activity: ActivityEvent,
    /// The entry's number, from 1 across the whole session.
    pub seq: u64,
    /// The time the harness recorded for the entry, or `null` when it recorded none.
    pub recorded_at: Option<Timestamp>,
    /// The last 3 lines of a failed tool call's output that are not blank, or `null`.
    pub error: Option<String>,
    /// The tool's input as the harness recorded it, for a tool call in full.
    pub input: Option<Value>,
    /// The text of the tool's result, each image in it as `[image]`, for a tool call in full.
    pub output: Option<String>,
    /// The thinking the harness recorded before the entry, for an entry in full.
    pub thought: Option<String>,
}
