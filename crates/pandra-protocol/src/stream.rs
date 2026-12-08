//! The event stream `run` and `resume` print with `--json`: one JSON object per line.

use serde::{Deserialize, Serialize};

#[cfg(feature = "schema")]
use crate::documents::parsed;
use crate::{
    ConversationUpdate, ErrorObject, Event, FinalAnswer, Issue, Phase, PlanEntry, RunResult,
    SessionStarted, ToolKind, ToolStatus,
};

/// One line of the event stream, told apart by its `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = StreamEvent::example()))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamEvent {
    /// Always first.
    Version {
        /// The `MAJOR.MINOR` version of the JSON output.
        schema_version: String,
    },
    /// The session exists, before the harness starts.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<SessionStarted>")
    )]
    Session(SessionStarted),
    /// A coarse phase started.
    Progress {
        /// The phase.
        phase: Phase,
    },
    /// Something needs attention, and the run continues.
    #[cfg_attr(feature = "schema", schemars(with = "crate::schema::Inline<Issue>"))]
    Warning(Issue),
    /// A step of the harness's work, only with `--events activity`.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<ActivityEvent>")
    )]
    Activity(ActivityEvent),
    /// The harness's final answer.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<FinalAnswer>")
    )]
    Answer(FinalAnswer),
    /// Pandra or the harness failed.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<ErrorObject>")
    )]
    Error(ErrorObject),
    /// How the run ended; always last.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<RunResult>")
    )]
    Result(RunResult),
}

/// A step of the harness's work as the stream shows it: titles, kinds, and states, never tool
/// inputs or outputs.
///
/// Every field is present in every event; those that do not apply to the update are `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityEvent {
    /// What kind of step it is.
    pub update: ActivityKind,
    /// The message, for `agent_message` and `user_message`, or a command's line, for `output`.
    pub text: Option<String>,
    /// The harness's ID for the tool call, for `tool_call` and `tool_call_update`.
    pub tool_call_id: Option<String>,
    /// What the tool call does, for `tool_call`.
    pub title: Option<String>,
    /// The kind of tool, for `tool_call`.
    pub kind: Option<ToolKind>,
    /// Where the tool call is, for `tool_call` and `tool_call_update`.
    pub status: Option<ToolStatus>,
    /// Every entry of the plan, for `plan`.
    pub entries: Option<Vec<PlanEntry>>,
}

impl ActivityEvent {
    /// The event that shows `update`, without its tool input or output.
    pub(crate) fn from_update(update: &ConversationUpdate) -> Self {
        let empty = |update| Self {
            update,
            text: None,
            tool_call_id: None,
            title: None,
            kind: None,
            status: None,
            entries: None,
        };
        match update {
            ConversationUpdate::AgentMessage { text } => Self {
                text: Some(text.clone()),
                ..empty(ActivityKind::AgentMessage)
            },
            ConversationUpdate::ToolCall {
                id,
                title,
                kind,
                status,
                input: _,
            } => Self {
                tool_call_id: Some(id.clone()),
                title: Some(title.clone()),
                kind: Some(*kind),
                status: Some(*status),
                ..empty(ActivityKind::ToolCall)
            },
            ConversationUpdate::ToolCallUpdate {
                id,
                status,
                output: _,
            } => Self {
                tool_call_id: Some(id.clone()),
                status: Some(*status),
                ..empty(ActivityKind::ToolCallUpdate)
            },
            ConversationUpdate::Plan { entries } => Self {
                entries: Some(entries.clone()),
                ..empty(ActivityKind::Plan)
            },
            ConversationUpdate::Output { text } => Self {
                text: Some(text.clone()),
                ..empty(ActivityKind::Output)
            },
        }
    }
}

/// The kinds of step an [`ActivityEvent`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A prompt a run sent, or a message the user typed; only a session's log has it.
    UserMessage,
    /// A complete message of the agent.
    AgentMessage,
    /// The agent started a tool call.
    ToolCall,
    /// A tool call progressed or ended.
    ToolCallUpdate,
    /// The agent's plan changed.
    Plan,
    /// A quest's command wrote a line.
    Output,
}

/// How much of the harness's activity the stream carries, chosen with `--events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventDetail {
    /// No activity, so a calling agent's context receives a handful of lines.
    Default,
    /// Activity events too.
    Activity,
}

impl StreamEvent {
    /// The line of the stream that shows `event`, or `None` when the stream has no line for it at
    /// `detail`.
    pub fn project(event: &Event, detail: EventDetail) -> Option<Self> {
        Some(match event {
            Event::Progress { phase, .. } => Self::Progress { phase: *phase },
            Event::Warning(issue) => Self::Warning(issue.clone()),
            Event::Session { started, .. } => Self::Session(started.clone()),
            Event::Activity(update) => match detail {
                EventDetail::Default => return None,
                EventDetail::Activity => Self::Activity(ActivityEvent::from_update(update)),
            },
            Event::Answer(answer) => Self::Answer(answer.clone()),
            Event::Error(error) => Self::Error(error.clone()),
            Event::Result(result) => Self::Result(result.clone()),
            Event::LockWait { .. }
            | Event::PhaseEnded
            | Event::BackgroundWait
            | Event::HarnessTakesTerminal
            | Event::VmStarted { .. }
            | Event::HooksOff { .. }
            | Event::Transfer { .. }
            | Event::HarnessStderr(_)
            | Event::Notice(_)
            | Event::Step { .. }
            | Event::Quest(_) => {
                return None;
            }
        })
    }

    #[cfg(feature = "schema")]
    fn example() -> Self {
        Self::Result(RunResult {
            refused_beyond_limit: 0,
            session_id: Some(parsed("9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6")),
            outcome: crate::Outcome::Completed,
            exit_code: 0,
            usage: crate::Usage {
                input_tokens: Some(18_432),
                output_tokens: Some(912),
                cached_input_tokens: Some(15_360),
                cost_usd: Some(0.0421),
            },
            skills: Some(crate::RunSkills::example()),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{ErrorCode, IssueCode, Origin, Outcome, RunSkills, Usage};

    fn session_id() -> crate::SessionId {
        "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6"
            .parse()
            .expect("a valid ID")
    }

    fn tool_call() -> Event {
        Event::Activity(ConversationUpdate::ToolCall {
            id: "toolu_01".to_owned(),
            title: "Bash".to_owned(),
            kind: ToolKind::Execute,
            status: ToolStatus::Pending,
            input: Some(json!({ "command": "rm -rf x" })),
        })
    }

    /// The line of each event, written by hand from the event stream of the CLI specification;
    /// `None` when the stream has no line for it.
    #[test]
    fn events_project_to_their_lines() {
        let result = Event::Result(RunResult {
            refused_beyond_limit: 0,
            session_id: Some(session_id()),
            outcome: Outcome::Completed,
            exit_code: 0,
            usage: Usage {
                input_tokens: Some(18_432),
                output_tokens: Some(912),
                cached_input_tokens: Some(15_360),
                cost_usd: Some(0.0421),
            },
            skills: Some(RunSkills {
                loaded: vec!["review".to_owned()],
                preloaded: Vec::new(),
                not_loaded: vec!["simplify".to_owned()],
                loaded_in_run: vec!["review".to_owned()],
            }),
        });
        let result_line = r#"{"type":"result","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","outcome":"completed","exit_code":0,"usage":{"input_tokens":18432,"output_tokens":912,"cached_input_tokens":15360,"cost_usd":0.0421},"skills":{"loaded":["review"],"preloaded":[],"not_loaded":["simplify"],"loaded_in_run":["review"]},"refused_beyond_limit":0}"#;
        let tool_call_line = r#"{"type":"activity","update":"tool_call","text":null,"tool_call_id":"toolu_01","title":"Bash","kind":"execute","status":"pending","entries":null}"#;
        let answer = Event::Answer(FinalAnswer {
            text: None,
            data: Some(json!({ "a": 1 })),
        });
        let answer_line = r#"{"type":"answer","text":null,"data":{"a":1}}"#;
        let progress = Event::Progress {
            phase: Phase::Running,
            subject: Some("reviewer".to_owned()),
        };
        let warning = Event::Warning(Issue {
            code: IssueCode::PermissionDenied,
            message: "1 permission request was denied: Bash".to_owned(),
            details: None,
        });
        let warning_line = r#"{"type":"warning","code":"permission_denied","message":"1 permission request was denied: Bash","details":null}"#;
        let error = Event::Error(ErrorObject {
            code: ErrorCode::HarnessExited,
            origin: Origin::Harness,
            message: "m".to_owned(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        });
        let error_line = r#"{"type":"error","code":"harness_exited","origin":"harness","message":"m","issues":[],"details":null,"remediation":[]}"#;
        let rows: [(&str, Event, Option<&str>, Option<&str>); _] = [
            ("result", result, Some(result_line), Some(result_line)),
            ("tool call", tool_call(), None, Some(tool_call_line)),
            ("stderr", Event::HarnessStderr(b"x".to_vec()), None, None),
            ("background wait", Event::BackgroundWait, None, None),
            ("answer", answer, Some(answer_line), Some(answer_line)),
            (
                "progress drops the subject",
                progress,
                Some(r#"{"type":"progress","phase":"running"}"#),
                Some(r#"{"type":"progress","phase":"running"}"#),
            ),
            ("warning", warning, Some(warning_line), Some(warning_line)),
            ("error", error, Some(error_line), Some(error_line)),
        ];
        for (name, event, default, activity) in rows {
            for (detail, want) in [
                (EventDetail::Default, default),
                (EventDetail::Activity, activity),
            ] {
                let got = StreamEvent::project(&event, detail)
                    .map(|line| serde_json::to_string(&line).expect("an event serializes"));
                assert_eq!(got.as_deref(), want, "{name} at {detail:?}");
            }
        }
    }
}
