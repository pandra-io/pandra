//! Where a quest got to, replayed from the events of its attempts one at a time: each step's latest
//! output, and the position its next attempt goes on from.

use std::collections::BTreeMap;

use pandra_package::{AgentName, Untrusted};
use pandra_project::{Doer, Next, Quest, Step, asks_user, decide};
use pandra_protocol::{
    FinalAnswer, QuestEvent, QuestOutcome, RunResult, SessionId, StepResult, Tagged, Verdict,
};
use serde_json::Value;

use super::attempt::{Asked, Attempt, Mark, WaitingFor};
use super::checks::{CheckState, RoundState, Rounds, Slot, opening_slots, turn_ended};
use super::output_of;

/// Where a quest got to, from its events.
#[derive(Debug)]
pub(super) struct Progress {
    /// The outcome of the latest attempt, when it wrote its `result`.
    pub(super) latest: Option<QuestOutcome>,
    /// The next attempt: the latest `quest` event's attempt plus 1, or 2 when the events hold
    /// none, since an attempt that died before its `quest` event labeled nothing.
    pub(super) attempt: u32,
    /// The latest `quest` event's attempt, which an answer goes on in.
    pub(super) current: Option<u32>,
    /// The turn the quest waits for the user after, while it waits and its events name it.
    pub(super) waiting: Option<Asked>,
    /// Each step's latest session and its checks' sessions, in order, which the next attempt
    /// goes on in; none for a step the position starts over, and for a step the position tells,
    /// those it had before a turn that started it over and reached no session.
    pub(super) sessions: Vec<StepSessions>,
    /// Each step's latest output, for the templates.
    pub(super) outputs: BTreeMap<AgentName, Value>,
    /// Where the next attempt goes on.
    pub(super) position: Position,
}

/// A step's latest session and its checks' sessions, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct StepSessions {
    pub(super) step: Option<SessionId>,
    pub(super) checks: Vec<Option<SessionId>>,
}

/// The step that ran before the one a position names, with its output.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Previous {
    pub(super) name: AgentName,
    pub(super) output: Value,
}

/// Where an attempt goes on: a step's index, with what the loop needs to go on from there.
#[derive(Debug, PartialEq)]
pub(super) enum Position {
    /// The step at `index` starts from its first turn, with checks that never ran.
    Fresh {
        index: usize,
        previous: Option<Previous>,
    },
    /// The member's turn of the step at `index` was cut short and continues in `session`.
    Continue {
        index: usize,
        previous: Option<Previous>,
        session: SessionId,
        checks: Vec<CheckState>,
    },
    /// The step at `index` gave `answer` in `session`, and its checks go on.
    Checking {
        index: usize,
        previous: Option<Previous>,
        answer: FinalAnswer,
        session: SessionId,
        checks: Vec<CheckState>,
    },
    /// The member's step at `index` asked the user in `session` and waits for an answer, after
    /// `rounds` in the attempt, with its checks as they were; `session` is `None` once it cannot
    /// be resumed.
    Waiting {
        index: usize,
        previous: Option<Previous>,
        session: Option<SessionId>,
        checks: Vec<CheckState>,
        rounds: Rounds,
    },
    /// The member's step at `index`, whose output failed the quest, continues in `session` with
    /// the resume's message as its first turn of the attempt, and its checks, which never ran in
    /// it, in their sessions.
    Told {
        index: usize,
        previous: Option<Previous>,
        session: SessionId,
        checks: Vec<CheckState>,
    },
    /// The step that ended the quest finished with `answer` before its owner died.
    Complete { answer: FinalAnswer },
}

/// What the next attempt does with a member's step whose output failed the quest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailedStep {
    /// It starts over in a new session, with its checks, as a resume without a message does.
    StartsOver,
    /// It continues its session, told the resume's message.
    GoesOn,
}

/// Events that give no position, such as a step the quest does not declare.
#[derive(Debug)]
pub(super) struct ProgressError(pub(super) String);

/// What one step did in the events so far.
#[derive(Default)]
struct StepState {
    session: Option<SessionId>,
    /// The answer of its latest turn that ended.
    answer: Option<FinalAnswer>,
    /// Whether its latest turn ended with `answer`; false while a turn is open or was cut short.
    ended: bool,
    /// The answer of its open turn so far.
    pending: Option<FinalAnswer>,
    checks: Vec<CheckState>,
    /// The answer of each check's open turn so far.
    check_pending: Vec<Option<FinalAnswer>>,
    /// Its latest turn's number in the latest attempt.
    turns: u32,
    /// How many of its turns in the latest attempt answered the user.
    answers: u32,
    /// The attempt `turns` and `answers` count in; they count from 0 in any other.
    attempt: Option<u32>,
    /// The attempt each check's turns count in, as `attempt` is for the step's.
    check_attempts: Vec<Option<u32>>,
    /// Whether its latest turn goes on in the sessions of an earlier attempt, so a new session of
    /// the step, one that was removed, leaves its checks their own.
    continued: bool,
    /// The sessions it and its checks had before its latest turn started it over, until that
    /// turn reaches a session or ends.
    before_restart: Option<StepSessions>,
}

impl StepState {
    /// Its session and its checks' sessions now.
    fn sessions(&self) -> StepSessions {
        StepSessions {
            step: self.session,
            checks: self.checks.iter().map(|check| check.session).collect(),
        }
    }
}

/// What a name in the events stands for.
#[derive(Clone, Copy)]
enum Named {
    Step(usize),
    /// A check: its step's index, then its position.
    Check(usize, usize),
}

/// Replays a quest's events, in order, into its [`Progress`].
pub(super) struct Replay<'q> {
    quest: &'q Quest,
    names: BTreeMap<&'q str, Named>,
    attempt: Attempt<QuestOutcome>,
    /// Whether the quest waits for the user, and for which turn.
    waiting: WaitingFor,
    steps: Vec<StepState>,
    /// The step of the latest step turn, and the step that ran before it.
    current: Option<usize>,
    previous: Option<usize>,
    /// The first problem found; the events after it are not read.
    error: Option<ProgressError>,
}

impl<'q> Replay<'q> {
    pub(super) fn new(quest: &'q Quest) -> Self {
        let mut names = BTreeMap::new();
        for (index, step) in quest.steps.iter().enumerate() {
            names.insert(step.name.as_str(), Named::Step(index));
            for (at, check) in step.checks.iter().enumerate() {
                names.insert(check.name.as_str(), Named::Check(index, at));
            }
        }
        let steps = quest
            .steps
            .iter()
            .map(|step| StepState {
                checks: vec![CheckState::default(); step.checks.len()],
                check_pending: vec![None; step.checks.len()],
                check_attempts: vec![None; step.checks.len()],
                ..StepState::default()
            })
            .collect();
        Self {
            quest,
            names,
            attempt: Attempt::default(),
            waiting: WaitingFor::default(),
            steps,
            current: None,
            previous: None,
            error: None,
        }
    }

    /// Takes the next event of the quest's output.
    pub(super) fn visit(&mut self, event: QuestEvent) {
        if self.error.is_some() {
            return;
        }
        // A step's turn that starts while the quest waits for that step answers the user.
        let answers = matches!(
            &event,
            QuestEvent::Step { step, check_of: None, .. }
                if self.waiting.asked().is_some_and(|asked| asked.step == *step)
        );
        self.waiting.mark(Mark::of(&event));
        let found = match event {
            QuestEvent::Quest { attempt, .. } => {
                self.attempt_started(attempt);
                Ok(())
            }
            QuestEvent::Result(result) => {
                self.attempt.end(Some(result.outcome));
                Ok(())
            }
            QuestEvent::Step { step, turn, .. } => self.named(&step).and_then(|named| {
                self.turn_started(named, &step, turn)?;
                if answers && let Named::Step(index) = named {
                    let step = &mut self.steps[index];
                    step.answers = step.answers.saturating_add(1);
                }
                Ok(())
            }),
            QuestEvent::AskUser { step } => match self.named(&step) {
                Ok(Named::Step(_)) => Ok(()),
                Ok(Named::Check(..)) => Err(ProgressError(format!(
                    "the check {} asks the user, which only a step does",
                    Untrusted(&step)
                ))),
                Err(error) => Err(error),
            },
            QuestEvent::Session(Tagged {
                step: Some(step),
                event,
            }) => self
                .named(&step)
                .map(|named| self.session(named, event.session_id)),
            QuestEvent::Answer(Tagged {
                step: Some(step),
                event,
            }) => self.named(&step).map(|named| match named {
                Named::Step(index) => self.steps[index].pending = Some(event),
                Named::Check(index, at) => self.steps[index].check_pending[at] = Some(event),
            }),
            QuestEvent::StepResult(StepResult { step, result }) => self
                .named(&step)
                .map(|named| self.turn_ended(named, &result)),
            _ => Ok(()),
        };
        if let Err(error) = found {
            self.error = Some(error);
        }
    }

    /// What `name` stands for in the quest.
    fn named(&self, name: &str) -> Result<Named, ProgressError> {
        self.names.get(name).copied().ok_or_else(|| {
            ProgressError(format!(
                "it names {}, which the quest does not declare",
                Untrusted(name)
            ))
        })
    }

    /// A `quest` event started the attempt `attempt`. One after a completed attempt carries the
    /// quest out again from its first step.
    fn attempt_started(&mut self, attempt: u32) {
        if self.attempt.result == Some(QuestOutcome::Completed) {
            self.current = None;
            self.previous = None;
        }
        self.attempt.start(Some(attempt));
    }

    /// Makes the counts of the step at `index` those of the latest attempt, from 0 when they were
    /// of another.
    fn count_in_latest(&mut self, index: usize) {
        let number = self.attempt.number;
        let step = &mut self.steps[index];
        if step.attempt != number {
            step.attempt = number;
            step.turns = 0;
            step.answers = 0;
        }
    }

    /// The turn `turn` of the step or check `named` started. A step's turn opens a new round:
    /// what its checks gave was about the output before it.
    fn turn_started(&mut self, named: Named, name: &str, turn: u32) -> Result<(), ProgressError> {
        // The quest never numbers a turn so: no turn could follow it.
        if turn == u32::MAX {
            return Err(ProgressError(format!(
                "{} starts turn {turn}, which no turn can follow",
                Untrusted(name)
            )));
        }
        if let Named::Step(index) = named {
            self.count_in_latest(index);
        }
        let number = self.attempt.number;
        match named {
            Named::Step(index) => {
                if self.current != Some(index) {
                    // A quest only goes on to later steps, so a turn of its first step after
                    // another step carries it out again, after no step.
                    self.previous = if index == 0 { None } else { self.current };
                    self.current = Some(index);
                }
                let quest_step = &self.quest.steps[index];
                let step = &mut self.steps[index];
                // A new turn of a step that had finished starts it over, in a new session and
                // with its checks, when its output failed the quest; otherwise, as in a repeated
                // attempt, it goes on in its sessions, and its checks run again. An `ask-user`
                // that failed the quest did so before the checks ran.
                step.continued = false;
                // Only a turn after one that ended reads its output, once.
                let output = step.answer.as_ref().filter(|_| step.ended).map(output_of);
                let ask_failed = output
                    .as_ref()
                    .is_some_and(|output| asks_user(&quest_step.ask_user, output).is_err());
                if step.ended && (ask_failed || checks_done(quest_step, &step.checks)) {
                    if output
                        .as_ref()
                        .is_some_and(|output| starts_over(quest_step, output))
                    {
                        step.before_restart = Some(step.sessions());
                        step.session = None;
                        step.checks.fill(CheckState::default());
                    } else {
                        step.continued = true;
                        for check in &mut step.checks {
                            *check = CheckState {
                                session: check.session,
                                ..CheckState::default()
                            };
                        }
                    }
                }
                step.turns = turn;
                step.ended = false;
                step.pending = None;
                for check in &mut step.checks {
                    check.round = None;
                }
            }
            Named::Check(index, at) => {
                let step = &mut self.steps[index];
                if !step.ended {
                    return Err(ProgressError(format!(
                        "the check {} starts before its step answered",
                        Untrusted(name)
                    )));
                }
                step.check_pending[at] = None;
                let check = &mut step.checks[at];
                check.ran = true;
                check.turns = turn;
                step.check_attempts[at] = number;
                check.round = Some(RoundState::CutShort);
            }
        }
        Ok(())
    }

    /// The step or check `named` has `session`; a step in another session than the one it had
    /// started over, and so did its checks, unless the step's turn goes on from an earlier
    /// attempt, whose checks keep their own sessions. A step that started over and goes on in the
    /// session it had before gets its checks' sessions back.
    fn session(&mut self, named: Named, session: SessionId) {
        match named {
            Named::Step(index) => {
                let step = &mut self.steps[index];
                if step.session.is_some_and(|known| known != session) && !step.continued {
                    step.checks.fill(CheckState::default());
                }
                if let Some(earlier) = step.before_restart.take()
                    && step.session.is_none()
                    && earlier.step == Some(session)
                {
                    for (check, session) in step.checks.iter_mut().zip(earlier.checks) {
                        *check = CheckState {
                            session,
                            ..CheckState::default()
                        };
                    }
                }
                step.session = Some(session);
            }
            Named::Check(index, at) => self.steps[index].checks[at].session = Some(session),
        }
    }

    /// The open turn of the step or check `named` ended with `result`: a step's gives its output
    /// and opens a round, and a check's its verdict, when the turn gave what the quest takes from
    /// it; otherwise it was cut short.
    fn turn_ended(&mut self, named: Named, result: &RunResult) {
        match named {
            Named::Step(index) => {
                let doer = &self.quest.steps[index].doer;
                let step = &mut self.steps[index];
                if let Some(answer) = step.pending.take()
                    && turn_ended(doer, result)
                {
                    step.answer = Some(answer);
                    step.ended = true;
                    step.before_restart = None;
                    for check in &mut step.checks {
                        check.round = None;
                    }
                }
            }
            Named::Check(index, at) => {
                let doer = &self.quest.steps[index].checks[at].doer;
                let step = &mut self.steps[index];
                let output = step.check_pending[at].take().and_then(|answer| answer.data);
                let Some((verdict, output)) =
                    output
                        .filter(|_| turn_ended(doer, result))
                        .and_then(|output| {
                            Some((
                                serde_json::from_value::<Verdict>(output.clone()).ok()?,
                                output,
                            ))
                        })
                else {
                    return;
                };
                let check = &mut step.checks[at];
                check.round = Some(if verdict.approved {
                    RoundState::Approved
                } else {
                    RoundState::Refused
                });
                check.refused = (!verdict.approved).then_some(output);
            }
        }
    }

    /// Where the quest got to, with `failed` saying what the next attempt does with a member's
    /// step whose output failed the quest.
    ///
    /// # Errors
    ///
    /// The first problem the events had, and a position that needs an output the events do not
    /// hold.
    pub(super) fn finish(self, failed: FailedStep) -> Result<Progress, ProgressError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let outputs = self
            .quest
            .steps
            .iter()
            .zip(&self.steps)
            .filter_map(|(step, state)| {
                Some((step.name.clone(), output_of(state.answer.as_ref()?)))
            })
            .collect();
        let (position, started_over) = self.position(failed)?;
        let told = match &position {
            Position::Told { index, .. } => Some(*index),
            _ => None,
        };
        let sessions = self
            .steps
            .iter()
            .enumerate()
            .map(|(index, state)| {
                if started_over == Some(index) {
                    return StepSessions {
                        step: None,
                        checks: vec![None; state.checks.len()],
                    };
                }
                // A told step whose turn reached no session goes on in those it had before.
                match &state.before_restart {
                    Some(earlier) if told == Some(index) => earlier.clone(),
                    _ => state.sessions(),
                }
            })
            .collect();
        Ok(Progress {
            latest: self.attempt.result,
            attempt: self.attempt.next(),
            current: self.attempt.number,
            waiting: self.waiting.asked().cloned(),
            sessions,
            outputs,
            position,
        })
    }

    /// The position the next attempt goes on from, and the step it starts over, whose sessions
    /// the attempt does not go on in; a member's step whose output failed the quest is told, or
    /// started over, as `failed` says. A step whose turn started it over and reached no session
    /// is read as it was before that turn, at its failed output.
    fn position(&self, failed: FailedStep) -> Result<(Position, Option<usize>), ProgressError> {
        let Some(index) = self.current else {
            let first = Position::Fresh {
                index: 0,
                previous: None,
            };
            return Ok((first, None));
        };
        let previous = self.previous.map(|at| self.previous_of(at)).transpose()?;
        let step = &self.quest.steps[index];
        let state = &self.steps[index];
        // Every position but a wait starts a new attempt, whose turns count from 1.
        let checks = || -> Vec<CheckState> {
            state
                .checks
                .iter()
                .map(|check| CheckState {
                    turns: 0,
                    ..check.clone()
                })
                .collect()
        };
        let session = || {
            state
                .session
                .ok_or_else(|| ProgressError(format!("step {} has no session", step.name)))
        };
        if let Some(earlier) = &state.before_restart {
            return Ok(self.failed_at(index, previous, earlier, failed));
        }
        let Some(answer) = state.answer.as_ref().filter(|_| state.ended) else {
            let position = match (&step.doer, state.session) {
                (Doer::Member { .. }, Some(session)) => Position::Continue {
                    index,
                    previous,
                    session,
                    checks: checks(),
                },
                _ => Position::Fresh { index, previous },
            };
            return Ok((position, None));
        };
        if self
            .waiting
            .asked()
            .is_some_and(|asked| asked.step == step.name.as_str())
        {
            // Counts of an attempt before the latest count from 0.
            let latest = |attempt: &Option<u32>| *attempt == self.attempt.number;
            let (turns, answers) = if latest(&state.attempt) {
                (state.turns, state.answers)
            } else {
                (0, 0)
            };
            let checks = state
                .checks
                .iter()
                .zip(&state.check_attempts)
                .map(|(check, attempt)| CheckState {
                    turns: if latest(attempt) { check.turns } else { 0 },
                    ..check.clone()
                })
                .collect();
            let waiting = Position::Waiting {
                index,
                previous,
                session: Some(session()?),
                checks,
                rounds: Rounds {
                    turns,
                    sent_back: turns.saturating_sub(1).saturating_sub(answers),
                },
            };
            return Ok((waiting, None));
        }
        let output = output_of(answer);
        match asks_user(&step.ask_user, &output) {
            // As a step whose `next` failed the quest.
            Err(_) => return Ok(self.failed_at(index, previous, &state.sessions(), failed)),
            // Only an owner that died before its `result` leaves a turn that asked: the turn
            // continues, so the step asks again.
            Ok(true) => {
                let position = Position::Continue {
                    index,
                    previous,
                    session: session()?,
                    checks: checks(),
                };
                return Ok((position, None));
            }
            Ok(false) => {}
        }
        if !checks_done(step, &state.checks) {
            let position = Position::Checking {
                index,
                previous,
                answer: answer.clone(),
                session: session()?,
                checks: checks(),
            };
            return Ok((position, None));
        }
        Ok(self.after(index, previous, answer, &output, failed))
    }

    /// Where the quest goes once the step at `index`, whose checks are done, gave `answer` and
    /// so `output`, as its `next` says, and the step it starts over; a step whose `next` failed
    /// the quest is told or started over as `failed` says.
    fn after(
        &self,
        index: usize,
        previous: Option<Previous>,
        answer: &FinalAnswer,
        output: &Value,
        failed: FailedStep,
    ) -> (Position, Option<usize>) {
        let step = &self.quest.steps[index];
        let after = |index| Position::Fresh {
            index,
            previous: Some(Previous {
                name: step.name.clone(),
                output: output.clone(),
            }),
        };
        match decide(&step.next, output) {
            Err(_) | Ok(Some(Next::Fail)) => {
                self.failed_at(index, previous, &self.steps[index].sessions(), failed)
            }
            Ok(Some(Next::End)) => (
                Position::Complete {
                    answer: answer.clone(),
                },
                None,
            ),
            Ok(Some(Next::Step(at))) => (after(*at), None),
            Ok(None) if index + 1 == self.quest.steps.len() => (
                Position::Complete {
                    answer: answer.clone(),
                },
                None,
            ),
            Ok(None) => (after(index + 1), None),
        }
    }

    /// Where the next attempt goes on with the step at `index`, whose output failed the quest and
    /// which had `sessions`: a member's step with a session is told when `failed` says it goes on,
    /// and any other starts over.
    fn failed_at(
        &self,
        index: usize,
        previous: Option<Previous>,
        sessions: &StepSessions,
        failed: FailedStep,
    ) -> (Position, Option<usize>) {
        match (failed, &self.quest.steps[index].doer, sessions.step) {
            (FailedStep::GoesOn, Doer::Member { .. }, Some(session)) => {
                let checks = sessions
                    .checks
                    .iter()
                    .map(|&session| CheckState {
                        session,
                        ..CheckState::default()
                    })
                    .collect();
                let told = Position::Told {
                    index,
                    previous,
                    session,
                    checks,
                };
                (told, None)
            }
            _ => (Position::Fresh { index, previous }, Some(index)),
        }
    }

    /// The step at `index` as a position's previous step, with its latest output.
    fn previous_of(&self, index: usize) -> Result<Previous, ProgressError> {
        let step = &self.quest.steps[index];
        let answer = self.steps[index].answer.as_ref().ok_or_else(|| {
            ProgressError(format!("the events hold no output of step {}", step.name))
        })?;
        Ok(Previous {
            name: step.name.clone(),
            output: output_of(answer),
        })
    }
}

/// Whether `step`, whose output is `output`, starts over on its next turn: its `ask-user` names a
/// field the output lacks, or, when it does not ask the user, its `next` failed the quest or
/// names a field the output lacks; as in the quest's loop, a turn that asked never reached its
/// `next`.
fn starts_over(step: &Step, output: &Value) -> bool {
    match asks_user(&step.ask_user, output) {
        Ok(true) => false,
        Err(_) => true,
        Ok(false) => matches!(decide(&step.next, output), Err(_) | Ok(Some(Next::Fail))),
    }
}

/// Whether the checks of `step`, in `states`, are done with its latest answer: none still has to
/// run or asked for changes.
fn checks_done(step: &Step, states: &[CheckState]) -> bool {
    !opening_slots(step, states)
        .iter()
        .any(|slot| matches!(slot, Slot::Waiting | Slot::Refused))
}

#[cfg(test)]
mod tests;
