//! A quest's latest attempt, read from its events: a `quest` event starts an attempt, and what
//! the attempts before it gave is no longer the quest's, except while the quest waits for the
//! user: from its `input_required` `result` until the step's next turn starts, whatever a resume
//! that stopped before that turn wrote after it.

use std::collections::HashMap;
use std::mem;

use pandra_protocol::{
    ErrorObject, FinalAnswer, QuestEvent, QuestId, QuestOutcome, QuestResult, RecordedQuestEvent,
    SessionId, Tagged,
};
use pandra_state::{RecordProblem, SessionError, Sessions};
use serde::Deserialize;

/// The number of a quest's latest attempt and what its `result` gave (`R`), from the quest's
/// `quest` and `result` events taken in order.
#[derive(Debug)]
pub(crate) struct Attempt<R> {
    /// The attempt the latest `quest` event started, or `None` while the events hold none.
    pub(crate) number: Option<u32>,
    /// What its `result` gave, once it wrote one.
    pub(crate) result: Option<R>,
}

impl<R> Default for Attempt<R> {
    fn default() -> Self {
        Self {
            number: None,
            result: None,
        }
    }
}

impl<R> Attempt<R> {
    /// A `quest` event started the attempt `number`, which has no result yet. `number` is `None`
    /// for an event without it, which a read that skips the rest of each event lets through, so
    /// that a broken event leaves no result of the attempt before it.
    pub(crate) fn start(&mut self, number: Option<u32>) {
        *self = Self {
            number,
            result: None,
        };
    }

    /// The attempt wrote its `result`; `None` for one without what the reader takes from it, as
    /// for [`Attempt::start`].
    pub(crate) fn end(&mut self, result: Option<R>) {
        self.result = result;
    }

    /// The attempt that follows it: its number plus 1, or 2 when the events hold no `quest`
    /// event, since an attempt that died before it wrote one labeled nothing.
    pub(crate) fn next(&self) -> u32 {
        self.number.map_or(2, |number| number.saturating_add(1))
    }
}

/// The turn of a step that asked the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    /// The step.
    pub(crate) step: String,
    /// The turn whose output asked.
    pub(crate) turn: u32,
}

/// What [`WaitingFor`] takes from an event of a quest's output.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Mark<'a> {
    /// An `ask_user` event of this step.
    Ask(&'a str),
    /// A `step` event: a step or check starts a turn.
    Step {
        /// The step or check.
        step: &'a str,
        /// The step a check checks, or `None` for a step.
        check_of: Option<&'a str>,
        /// The turn.
        turn: u32,
    },
    /// A `result` event.
    Result(QuestOutcome),
    /// Any other event.
    Other,
}

impl<'a> Mark<'a> {
    /// What `event` marks.
    pub(super) fn of(event: &'a QuestEvent) -> Self {
        match event {
            QuestEvent::AskUser { step } => Self::Ask(step),
            QuestEvent::Step {
                step,
                check_of,
                turn,
                ..
            } => Self::Step {
                step,
                check_of: check_of.as_deref(),
                turn: *turn,
            },
            QuestEvent::Result(result) => Self::Result(result.outcome),
            _ => Self::Other,
        }
    }
}

/// Whether a quest waits for the user, and for which turn, from its events taken in order: an
/// `input_required` `result` makes it wait for the turn the `ask_user` event before it noted, and
/// only a `step` event ends the wait, so the `quest`, `error`, and `result` events of a resume
/// that stopped before the answer's turn leave it waiting.
#[derive(Debug, Default)]
pub(crate) struct WaitingFor {
    /// The latest `step` event of a step, which an `ask_user` event of the same step follows.
    last: Option<Asked>,
    /// The turn an `ask_user` event noted since the latest `step` event.
    noted: Option<Asked>,
    /// Whether the quest waits.
    waiting: bool,
    /// The turn it waits for, when the events read noted one before the `result`.
    asked: Option<Asked>,
}

impl WaitingFor {
    /// Takes the next event of the quest's output.
    pub(crate) fn mark(&mut self, mark: Mark<'_>) {
        match mark {
            Mark::Ask(step) => {
                self.noted = self.last.clone().filter(|last| last.step == step);
            }
            Mark::Step {
                step,
                check_of,
                turn,
            } => {
                self.waiting = false;
                self.asked = None;
                self.noted = None;
                self.last = check_of.is_none().then(|| Asked {
                    step: step.to_owned(),
                    turn,
                });
            }
            Mark::Result(QuestOutcome::InputRequired) => {
                self.waiting = true;
                self.asked = self.noted.take();
            }
            Mark::Result(_) => self.noted = None,
            Mark::Other => {}
        }
    }

    /// Whether the quest waits for the user.
    pub(crate) fn waits(&self) -> bool {
        self.waiting
    }

    /// The turn the quest waits for, when it waits and the events named it.
    pub(crate) fn asked(&self) -> Option<&Asked> {
        self.asked.as_ref().filter(|_| self.waiting)
    }
}

/// One line of a quest's output with only what the readers of a waiting quest take from it: its
/// type, the step it names, and the fields of the events [`WaitingFor`] reads; the rest is
/// skipped unread.
#[derive(Debug, Deserialize)]
pub(super) struct AttemptLine {
    /// The event's type.
    pub(super) r#type: String,
    /// The attempt of a `quest` event.
    pub(super) attempt: Option<u32>,
    /// The outcome of a `result` event, or of a run's `step_result`.
    pub(super) outcome: Option<QuestOutcome>,
    /// The step or check the event names; `None` for the quest's own.
    step: Option<String>,
    /// The step a check's `step` event checks.
    check_of: Option<String>,
    /// The turn of a `step` event.
    turn: Option<u32>,
}

impl AttemptLine {
    /// What the line marks; a line without the fields its type needs marks nothing.
    pub(super) fn mark(&self) -> Mark<'_> {
        match (self.r#type.as_str(), self.step.as_deref()) {
            ("ask_user", Some(step)) => Mark::Ask(step),
            ("step", Some(step)) => self.turn.map_or(Mark::Other, |turn| Mark::Step {
                step,
                check_of: self.check_of.as_deref(),
                turn,
            }),
            ("result", _) => self.outcome.map_or(Mark::Other, Mark::Result),
            _ => Mark::Other,
        }
    }
}

/// What `event` tells of whether the quest waits, read from the end of its output back: an
/// `input_required` `result` that it waits; a `completed` `result`, an event of a step or check,
/// or the quest's answer that it does not, since a turn ran or the quest ended after any wait
/// before it; `None` for what a resume that stopped before the answer's turn also writes, its
/// `quest` event, its own errors and warnings, and a `failed` or `interrupted` `result`.
fn tells(event: &QuestEvent) -> Option<Tail> {
    let step = match event {
        QuestEvent::Result(result) => {
            return match result.outcome {
                QuestOutcome::InputRequired => Some(Tail::Waits),
                QuestOutcome::Completed => Some(Tail::Ended),
                QuestOutcome::Failed | QuestOutcome::Interrupted => None,
            };
        }
        QuestEvent::Answer(_)
        | QuestEvent::Step { .. }
        | QuestEvent::StepResult(_)
        | QuestEvent::Next { .. }
        | QuestEvent::AskUser { .. } => return Some(Tail::Ended),
        QuestEvent::Session(Tagged { step, .. })
        | QuestEvent::Warning(Tagged { step, .. })
        | QuestEvent::Activity(Tagged { step, .. })
        | QuestEvent::Error(Tagged { step, .. })
        | QuestEvent::Progress { step, .. } => step.as_ref(),
        _ => None,
    };
    step.map(|_| Tail::Ended)
}

/// What the end of a quest's output tells of whether it waits for the user.
#[derive(Debug)]
pub(crate) enum Tail {
    /// It waits.
    Waits,
    /// It does not wait.
    Ended,
    /// It cannot be told.
    Unknown(Untold),
}

/// Why the end of a quest's output cannot tell whether it waits.
#[derive(Debug)]
pub(crate) enum Untold {
    /// The budget of the operation has less than the read takes.
    Spent,
    /// The output cannot be read, or holds a line that is not an event.
    Unreadable(SessionError),
    /// What the end holds is what both a waiting quest and one that does not wait can end with.
    Undecided,
}

/// Whether the quest `id` waits for the user, from at most the last 64 KiB of its output, read
/// under `budget` from the last line back: the first line that tells decides; reaching the first
/// line read, the quest does not wait when that line is the output's first, and cannot be told
/// otherwise, since what came before can be the `input_required` `result` of a wait that a
/// stopped resume's lines followed.
pub(crate) fn tail_waits(sessions: &Sessions, id: &QuestId, budget: &mut u64) -> Tail {
    let (bytes, from_start) = match sessions.quest_tail(id, budget) {
        Ok(Some(tail)) => tail,
        Ok(None) => return Tail::Unknown(Untold::Spent),
        Err(error) => return Tail::Unknown(Untold::Unreadable(error)),
    };
    for line in bytes.split(|byte| *byte == b'\n').rev() {
        if line.is_empty() {
            continue;
        }
        // Decoded whole, as every reader of the whole output decodes it, so a line that reader
        // refuses cannot decide here.
        let kept: RecordedQuestEvent = match serde_json::from_slice(line) {
            Ok(kept) => kept,
            Err(error) => {
                return Tail::Unknown(Untold::Unreadable(SessionError::Invalid {
                    path: sessions.quest_events_file(id),
                    problem: RecordProblem::NotJson(format!(
                        "a line near its end is not an event: {error}"
                    )),
                }));
            }
        };
        if let Some(tail) = tells(&kept.event) {
            return tail;
        }
    }
    if from_start {
        Tail::Ended
    } else {
        Tail::Unknown(Untold::Undecided)
    }
}

/// What `quest list`, and with [`LatestAttempt::with_details`] `quest wait`, read from the latest
/// attempt of a quest, from the quest's events taken in order.
#[derive(Debug, Default)]
pub(crate) struct LatestAttempt {
    /// Its number and `result`.
    pub(crate) attempt: Attempt<QuestResult>,
    /// Whether the quest waits for the user.
    pub(crate) waiting: WaitingFor,
    /// The step it is on: that of its latest turn, the step a check checks for a check's turn,
    /// and until its first turn the step the attempt before stopped at, where it goes on.
    pub(crate) step: Option<String>,
    /// What only `quest wait` reads, kept only when asked for, so a listing keeps no more of a
    /// quest's events than its step and result.
    pub(crate) details: Option<Details>,
}

/// What `quest wait` reads from the latest attempt besides its result.
#[derive(Debug, Default)]
pub(crate) struct Details {
    /// The quest's output: its answer without a step.
    pub(crate) answer: Option<FinalAnswer>,
    /// Its errors, in the order they came.
    pub(crate) errors: Vec<Tagged<ErrorObject>>,
    /// Each step's or check's latest turn in it, by name.
    pub(crate) turns: HashMap<String, Turn>,
    /// Every session the quest's runs had, those of the attempts before it included, since an
    /// attempt goes on in their work.
    pub(crate) sessions: Vec<SessionId>,
    /// The turn the quest waits for, while it waits and its events name it.
    pub(crate) asked: Option<Asked>,
}

/// A turn of a step or check in the latest attempt.
#[derive(Debug, Default)]
pub(crate) struct Turn {
    /// The step a check checks, or `None` for a step.
    pub(crate) check_of: Option<String>,
    /// The turn's session, once it had one.
    pub(crate) session: Option<SessionId>,
}

impl LatestAttempt {
    /// A reader that also keeps the [`Details`].
    pub(crate) fn with_details() -> Self {
        Self {
            details: Some(Details::default()),
            ..Self::default()
        }
    }

    /// Takes the next event of the quest's output. While the quest waits, every event but the
    /// `step` event that ends the wait only goes to [`WaitingFor`], so the attempt keeps the
    /// `input_required` result and its output; that `step` event first starts what the
    /// `quest` event held back would have.
    pub(crate) fn visit(&mut self, event: QuestEvent) {
        let was_waiting = self.waiting.waits();
        self.waiting.mark(Mark::of(&event));
        if was_waiting {
            if self.waiting.waits() {
                return;
            }
            self.attempt.start(self.attempt.number);
            self.reset_details();
        }
        match event {
            QuestEvent::Quest { attempt, .. } => {
                self.attempt.start(Some(attempt));
                self.reset_details();
            }
            QuestEvent::Result(result) => self.attempt.end(Some(result)),
            QuestEvent::Step { step, check_of, .. } => match &mut self.details {
                Some(details) => {
                    self.step = Some(check_of.clone().unwrap_or_else(|| step.clone()));
                    details.turns.insert(
                        step,
                        Turn {
                            check_of,
                            session: None,
                        },
                    );
                }
                None => self.step = Some(check_of.unwrap_or(step)),
            },
            event => {
                if let Some(details) = &mut self.details {
                    details.visit(event);
                }
            }
        }
        if let Some(details) = &mut self.details {
            details.asked = self.waiting.asked().cloned();
        }
    }

    /// Forgets the details of the attempt before, but its sessions, whose work it goes on in.
    fn reset_details(&mut self) {
        if let Some(details) = &mut self.details {
            *details = Details {
                sessions: mem::take(&mut details.sessions),
                ..Details::default()
            };
        }
    }

    /// How a quest whose lock is free ended: `input_required` and 0 while it waits for the user,
    /// else the outcome and exit code of its `result`, or `interrupted` and no exit code without
    /// one, since its owner died before it wrote one.
    pub(crate) fn concluded(&self) -> (QuestOutcome, Option<i32>) {
        if self.waiting.waits() {
            return (QuestOutcome::InputRequired, Some(0));
        }
        self.attempt
            .result
            .as_ref()
            .map_or((QuestOutcome::Interrupted, None), |result| {
                (result.outcome, Some(result.exit_code))
            })
    }
}

impl Details {
    /// Takes an event of the attempt other than its `quest`, `result`, and `step` events.
    fn visit(&mut self, event: QuestEvent) {
        match event {
            QuestEvent::Answer(Tagged { step: None, event }) => self.answer = Some(event),
            QuestEvent::Session(Tagged { step, event }) => {
                self.sessions.push(event.session_id);
                if let Some(turn) = step.and_then(|step| self.turns.get_mut(&step)) {
                    turn.session = Some(event.session_id);
                }
            }
            QuestEvent::Error(error) => self.errors.push(error),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
