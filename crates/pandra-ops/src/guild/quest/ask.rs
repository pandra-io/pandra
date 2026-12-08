//! A member's step that asks the user: the cases of its `ask-user`, tried on the output of each of
//! its turns before its checks, and the command that answers a quest that waits.

use std::path::PathBuf;

use pandra_project::{Step, asks_user};
use pandra_protocol::{CommandLine, ErrorCode, Event, FinalAnswer, QuestNotice};
use pandra_state::QuestRecord;
use serde_json::{Value, json};

use super::{Runner, Stop, resume};
use crate::remedy::pandra_command;
use crate::{Context, OpError};

/// A quest that waits for the user: the step it asked in, and the command that answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestWaiting {
    /// The step that asked.
    pub step: String,
    /// The command that answers the quest, with `TEXT` where the answer goes.
    pub resume: CommandLine,
    /// The directory to run `resume` in, when the current directory does not find the quest's
    /// guild file.
    pub resume_in: Option<PathBuf>,
}

/// Stops the quest when a case of the `ask-user` of `step` matches `output`, the output of
/// `answer`, the step's turn that just ended; a field a case names that the output lacks fails
/// the quest.
pub(super) fn ask_user(
    runner: &Runner<'_>,
    step: &Step,
    answer: &FinalAnswer,
    output: &Value,
) -> Result<(), Stop> {
    let asks = asks_user(&step.ask_user, output).map_err(|missing| {
        Stop::Error(
            OpError::new(
                ErrorCode::QuestFieldMissing,
                format!("the `ask-user` of step {}: {missing}", step.name),
            )
            .with_details(json!({ "step": step.name, "field": missing.expression })),
        )
    })?;
    if !asks {
        return Ok(());
    }
    runner.cx.emit(Event::Quest(QuestNotice::AskedUser {
        step: step.name.to_string(),
    }));
    Err(Stop::AskUser {
        step: step.name.clone(),
        answer: answer.clone(),
    })
}

/// The quest `record` waits for the user to answer `step`.
pub(crate) fn quest_waiting(cx: &Context, record: &QuestRecord, step: &str) -> QuestWaiting {
    let short = record.id.short();
    QuestWaiting {
        step: step.to_owned(),
        resume: pandra_command(cx, ["quest", "resume", short.as_str(), "--prompt", "TEXT"]),
        resume_in: resume::guild_elsewhere(cx, record),
    }
}
