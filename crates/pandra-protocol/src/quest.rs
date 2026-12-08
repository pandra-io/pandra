//! What `pandra quest run` reports: the verdict of a check, the quest's own events, and the
//! event stream it prints with `--json`.

use std::path::PathBuf;

use pandra_package::Untrusted;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    ActivityEvent, ErrorObject, Event, EventDetail, FinalAnswer, HarnessKind, Issue, Outcome,
    Phase, QuestId, RunResult, SessionStarted, Timestamp, Usage,
};

/// The fields Pandra reads from a check's output, whose schema is [`verdict_schema`] or the
/// check's own; the output's other fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    /// Whether nothing must change before the work is accepted.
    pub approved: bool,
    /// What the check found.
    pub findings: Vec<Finding>,
}

/// The fields Pandra reads from one finding of a check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// 0: must be fixed before anything else, 1: urgent, 2: normal, 3: nice to have.
    #[serde(deserialize_with = "whole_number")]
    pub priority: u8,
    /// What the check found.
    pub message: String,
}

/// Reads a JSON number that is a whole number from 0 to 255, also when it is written `1.0`, which
/// JSON Schema counts an integer.
fn whole_number<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let number = serde_json::Number::deserialize(deserializer)?;
    // Only a whole number equals one of the 256 values, and it equals it exactly.
    #[expect(clippy::float_cmp, reason = "an exact match is the point")]
    let whole = number
        .as_f64()
        .and_then(|float| (0..=u8::MAX).find(|&whole| f64::from(whole) == float));
    match whole {
        Some(whole) => Ok(whole),
        None => Err(serde::de::Error::custom(format!(
            "a priority must be a whole number from 0 to 255, not {number}"
        ))),
    }
}

/// The JSON Schema that every check's output must match, passed to its harness as with
/// `--output-schema`.
pub fn verdict_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["approved", "findings", "notes"],
        "properties": {
            "approved": {"type": "boolean", "description": "true when nothing must change before the work is accepted"},
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["priority", "message"],
                    "properties": {
                        "priority": {"type": "integer", "enum": [0, 1, 2, 3], "description": "0: must be fixed before anything else, 1: urgent, 2: normal, 3: nice to have"},
                        "message": {"type": "string"}
                    }
                }
            },
            "notes": {"type": "string", "description": "anything else to say; empty when unused"}
        }
    })
}

/// How a quest ended: a run's outcome, or `input_required` for a quest that stopped to ask the
/// user, which no run ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum QuestOutcome {
    /// Every step that ran finished the work.
    Completed,
    /// A step, a check, or Pandra failed.
    Failed,
    /// The quest was interrupted.
    Interrupted,
    /// A step's `ask-user` matched, and the quest waits for the user's answer.
    InputRequired,
}

impl QuestOutcome {
    /// Returns the outcome's name, as JSON writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::InputRequired => "input_required",
        }
    }
}

impl From<Outcome> for QuestOutcome {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Completed => Self::Completed,
            Outcome::Failed => Self::Failed,
            Outcome::Interrupted => Self::Interrupted,
        }
    }
}

impl TryFrom<QuestOutcome> for Outcome {
    /// `input_required`, which no run ends with.
    type Error = QuestOutcome;

    fn try_from(outcome: QuestOutcome) -> Result<Self, QuestOutcome> {
        match outcome {
            QuestOutcome::Completed => Ok(Self::Completed),
            QuestOutcome::Failed => Ok(Self::Failed),
            QuestOutcome::Interrupted => Ok(Self::Interrupted),
            QuestOutcome::InputRequired => Err(outcome),
        }
    }
}

/// How a quest ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QuestResult {
    /// The quest's ID, or `null` when it failed before it got one.
    pub quest_id: Option<QuestId>,
    /// How the quest ended.
    pub outcome: QuestOutcome,
    /// The exit code of the `pandra` process.
    pub exit_code: i32,
    /// The sum over every run of each field, `null` when a run did not report it.
    pub usage: Usage,
}

/// A quest that has its ID: the fields of its `quest` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QuestStarted {
    /// The quest's name.
    pub name: String,
    /// The ID of this carrying-out of the quest.
    pub id: QuestId,
    /// The attempt of that ID, from 1.
    pub attempt: u32,
    /// The full path of the directory every step works in.
    pub workspace: String,
}

/// The guild profile the first line of `guild run` and `quest run` names after the guild file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileInUse {
    /// The guild declares no profiles, so the line names none.
    Undeclared,
    /// The guild declares profiles and none applies: `no profile`.
    NoProfile,
    /// This profile applies: `profile NAME`.
    Named(String),
}

impl ProfileInUse {
    /// What the line adds after the guild file: nothing, `, no profile`, or `, profile NAME`, the
    /// name escaped.
    pub fn suffix(&self) -> String {
        match self {
            Self::Undeclared => String::new(),
            Self::NoProfile => ", no profile".to_owned(),
            Self::Named(name) => format!(", profile {}", Untrusted(name)),
        }
    }
}

/// What a quest reports of its own, beside the events of its runs.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum QuestNotice {
    /// The quest was found and checked, and its first step is about to start.
    Started {
        /// The quest's name.
        quest: String,
        /// How many steps it has.
        steps: usize,
        /// How many checks its steps have together.
        checks: usize,
        /// The guild file.
        guild: PathBuf,
        /// The guild profile that applies.
        profile: ProfileInUse,
    },
    /// The preflight passed: every member the quest uses, once each, in the order the quest
    /// first names them.
    Members(Vec<QuestMember>),
    /// The quest got its ID, after [`QuestNotice::Members`] and before its first run.
    Identified(QuestStarted),
    /// A resumed attempt goes on at a step: after [`QuestNotice::Identified`] and before the
    /// attempt's first run, when it has a step to run.
    Resumed {
        /// The attempt.
        attempt: u32,
        /// The step whose turn or checks run first.
        step: String,
    },
    /// A step or check starts a turn.
    RunStarted {
        /// The name of the step or check.
        step: String,
        /// The step a check checks, or `None` for a step.
        check_of: Option<String>,
        /// The member that runs it, or `None` for a command.
        member: Option<String>,
        /// A command's script, or `None` for a member.
        run: Option<String>,
        /// 1, then 2 and up each time the step is sent back or the check runs again.
        turn: u32,
    },
    /// A check ended with a verdict.
    Verdict {
        /// The step it checks.
        step: String,
        /// The check.
        check: String,
        /// Its verdict.
        verdict: Verdict,
        /// A command check's exit status, or `None` for a member's check.
        exit_status: Option<i32>,
    },
    /// A step was sent back to its member.
    SentBack {
        /// The step.
        step: String,
        /// How many times it has been sent back in this attempt, this time included; 0 for the
        /// send-back of a turn from before a resume, which does not count.
        count: u32,
        /// Its `max-retries`.
        max: u32,
    },
    /// A case of a step's `next` matched.
    Next {
        /// The step.
        step: String,
        /// The later step's name, `end`, or `fail`.
        to: String,
    },
    /// A case of a step's `ask-user` matched: the quest stops to ask the user.
    AskedUser {
        /// The step.
        step: String,
    },
    /// The quest ended; always its last event.
    Ended(QuestResult),
}

/// A member a quest uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestMember {
    /// Its name in the guild.
    pub name: String,
    /// The harness its runs use.
    pub harness: HarnessKind,
    /// The model its runs request, or `None` when the harness chooses its own.
    pub model: Option<String>,
    /// What its name stands for: its pinned package, or its project's directory.
    pub reference: String,
}

/// One line of the event stream of `pandra quest run`, told apart by its `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = QuestEvent::example()))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QuestEvent {
    /// Always first.
    Version {
        /// The `MAJOR.MINOR` version of the JSON output.
        schema_version: String,
    },
    /// The quest got its ID, once the preflight has passed and before the first `step`.
    Quest {
        /// The quest's name.
        name: String,
        /// The ID of this carrying-out of the quest.
        id: QuestId,
        /// The attempt of that ID, from 1.
        attempt: u32,
        /// The full path of the directory every step works in.
        workspace: String,
    },
    /// A step or check starts a turn.
    Step {
        /// The name of the step or check.
        step: String,
        /// The step a check checks, or `null` for a step.
        check_of: Option<String>,
        /// The member that runs it, or `null` for a command.
        member: Option<String>,
        /// A command's script, or `null` for a member.
        run: Option<String>,
        /// 1, then 2 and up each time the step is sent back or the check runs again.
        turn: u32,
    },
    /// A run's session exists, before its harness starts.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<Tagged<SessionStarted>>")
    )]
    Session(Tagged<SessionStarted>),
    /// A coarse phase started.
    Progress {
        /// The step or check the phase belongs to, or `null` for the quest's own.
        step: Option<String>,
        /// The phase.
        phase: Phase,
    },
    /// Something needs attention, and the quest continues.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<Tagged<Issue>>")
    )]
    Warning(Tagged<Issue>),
    /// A step of a harness's work, only with `--events activity`.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<Tagged<ActivityEvent>>")
    )]
    Activity(Tagged<ActivityEvent>),
    /// A run's final answer, or the quest's output with `step: null`.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<Tagged<FinalAnswer>>")
    )]
    Answer(Tagged<FinalAnswer>),
    /// A run or the quest failed.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<Tagged<ErrorObject>>")
    )]
    Error(Tagged<ErrorObject>),
    /// A step's or check's turn ended.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<StepResult>")
    )]
    StepResult(StepResult),
    /// A case of a step's `next` matched.
    Next {
        /// The step.
        step: String,
        /// The later step's name, `end`, or `fail`.
        to: String,
    },
    /// A case of a step's `ask-user` matched: the quest stops to ask the user.
    AskUser {
        /// The step.
        step: String,
    },
    /// How the quest ended; always last.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "crate::schema::Inline<QuestResult>")
    )]
    Result(QuestResult),
}

/// An event a quest kept in its output, with the time it kept it.
///
/// A quest keeps every event but `version`, which only a stream prints, so a kept line that is
/// `version` or has no time is no kept event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(transform = kept_variants))]
#[cfg_attr(feature = "schema", schemars(example = RecordedQuestEvent::example()))]
#[serde(try_from = "KeptLine")]
pub struct RecordedQuestEvent {
    /// The event.
    #[serde(flatten)]
    pub event: QuestEvent,
    /// When the quest wrote the event to its output.
    pub recorded_at: Timestamp,
}

/// The fields of a [`RecordedQuestEvent`] before the `version` event is refused.
#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct KeptLine {
    #[serde(flatten)]
    event: QuestEvent,
    recorded_at: Timestamp,
}

impl TryFrom<KeptLine> for RecordedQuestEvent {
    type Error = &'static str;

    fn try_from(line: KeptLine) -> Result<Self, Self::Error> {
        if matches!(line.event, QuestEvent::Version { .. }) {
            return Err("a quest keeps no version event");
        }
        Ok(Self {
            event: line.event,
            recorded_at: line.recorded_at,
        })
    }
}

/// The schema of a kept line: each event but `version`, which its deserializer refuses, with
/// `recorded_at` among the event's own fields, so that every closed variant admits it.
#[cfg(feature = "schema")]
fn kept_variants(schema: &mut schemars::Schema) {
    let object = schema.ensure_object();
    let time = object
        .remove("properties")
        .and_then(|mut properties| {
            properties
                .get_mut("recorded_at")
                .map(serde_json::Value::take)
        })
        .expect("a kept line has a recorded_at property");
    object.remove("required");
    object.remove("additionalProperties");
    let Some(serde_json::Value::Array(variants)) = object.get_mut("oneOf") else {
        panic!("a kept line is one of the events");
    };
    variants.retain(|variant| variant["properties"]["type"]["const"] != "version");
    for variant in variants {
        variant["properties"]["recorded_at"] = time.clone();
        if let Some(serde_json::Value::Array(required)) = variant.get_mut("required") {
            required.push("recorded_at".into());
        }
    }
}

#[cfg(feature = "schema")]
impl RecordedQuestEvent {
    fn example() -> Self {
        Self {
            event: QuestEvent::example(),
            recorded_at: "2026-11-19T06:10:03Z".parse().expect("a valid time"),
        }
    }
}

/// A line of `pandra quest logs --json`: the `version` line, then each event the quest kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum QuestLogLine {
    /// An event the quest kept, with its time.
    Recorded(RecordedQuestEvent),
    /// The first line.
    Version(QuestLogVersion),
}

/// The `version` line of `pandra quest logs --json`, which no quest keeps and so has no time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum QuestLogVersion {
    /// Always first.
    Version {
        /// The `MAJOR.MINOR` version of the JSON output.
        schema_version: String,
    },
}

/// A line of a run's event stream with the step or check it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Tagged<T> {
    /// The name of the step or check, or `null` for the quest's own.
    pub step: Option<String>,
    /// The line's own fields.
    #[serde(flatten)]
    pub event: T,
}

/// The result of a step's or check's run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StepResult {
    /// The name of the step or check.
    pub step: String,
    /// The run's result.
    #[serde(flatten)]
    pub result: RunResult,
}

impl QuestEvent {
    /// The line of the stream that shows `event`, or `None` when the stream has no line for it at
    /// `detail`.
    pub fn project(event: &Event, detail: EventDetail) -> Option<Self> {
        match event {
            Event::Step { step, event } => Self::run(Some(step.as_str()), event, detail),
            Event::Quest(notice) => Self::notice(notice),
            event => Self::run(None, event, detail),
        }
    }

    /// The line of a run's `event`, for the step or check `step`, or for the quest's own.
    fn run(step: Option<&str>, event: &Event, detail: EventDetail) -> Option<Self> {
        fn tagged<T>(step: Option<&str>, event: T) -> Tagged<T> {
            Tagged {
                step: step.map(str::to_owned),
                event,
            }
        }
        Some(match event {
            Event::Progress { phase, .. } => Self::Progress {
                step: step.map(str::to_owned),
                phase: *phase,
            },
            Event::Warning(issue) => Self::Warning(tagged(step, issue.clone())),
            Event::Session { started, .. } => Self::Session(tagged(step, started.clone())),
            Event::Activity(update) => match detail {
                EventDetail::Default => return None,
                EventDetail::Activity => {
                    Self::Activity(tagged(step, ActivityEvent::from_update(update)))
                }
            },
            Event::Answer(answer) => Self::Answer(tagged(step, answer.clone())),
            Event::Error(error) => Self::Error(tagged(step, error.clone())),
            Event::Result(result) => Self::StepResult(StepResult {
                step: step?.to_owned(),
                result: result.clone(),
            }),
            Event::Transfer { .. }
            | Event::PhaseEnded
            | Event::LockWait { .. }
            | Event::BackgroundWait
            | Event::HarnessTakesTerminal
            | Event::VmStarted { .. }
            | Event::HooksOff { .. }
            | Event::HarnessStderr(_)
            | Event::Notice(_)
            | Event::Step { .. }
            | Event::Quest(_) => return None,
        })
    }

    /// The line of a quest's own `notice`.
    fn notice(notice: &QuestNotice) -> Option<Self> {
        Some(match notice {
            QuestNotice::RunStarted {
                step,
                check_of,
                member,
                run,
                turn,
            } => Self::Step {
                step: step.clone(),
                check_of: check_of.clone(),
                member: member.clone(),
                run: run.clone(),
                turn: *turn,
            },
            QuestNotice::Identified(started) => Self::Quest {
                name: started.name.clone(),
                id: started.id,
                attempt: started.attempt,
                workspace: started.workspace.clone(),
            },
            QuestNotice::Next { step, to } => Self::Next {
                step: step.clone(),
                to: to.clone(),
            },
            QuestNotice::AskedUser { step } => Self::AskUser { step: step.clone() },
            QuestNotice::Ended(result) => Self::Result(result.clone()),
            QuestNotice::Started { .. }
            | QuestNotice::Members(_)
            | QuestNotice::Resumed { .. }
            | QuestNotice::Verdict { .. }
            | QuestNotice::SentBack { .. } => return None,
        })
    }

    #[cfg(feature = "schema")]
    fn example() -> Self {
        Self::Step {
            step: "code".to_owned(),
            check_of: Some("implement".to_owned()),
            member: Some("code-reviewer".to_owned()),
            run: None,
            turn: 2,
        }
    }
}
