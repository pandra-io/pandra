//! A step's checks: once the step's turn ends, each check starts as soon as the checks it needs
//! approve, and a check that asks for changes sends the step back to its own session, until every
//! check approves or the step's `max-retries` is spent.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use futures_util::stream::{FuturesUnordered, StreamExt};
use pandra_fs::CancelToken;
use pandra_package::AgentName;
use pandra_project::{Bounded, Check, Doer, Step};
use pandra_protocol::{
    ErrorCode, Event, FinalAnswer, Outcome, QuestNotice, Rerun, RunResult, SessionId, Verdict,
};
use pandra_state::{RecordProblem, SessionError};
use serde_json::{Value, json};

use super::ask::ask_user;
use super::command::{CommandRun, command_check};
use super::input::ScriptInput;
use super::runs::Runs;
use super::{
    MemberRun, Runner, Start, Stop, Subject, completed, cut_short, interrupted, output_of,
    succeeded, too_large,
};
use crate::OpError;
use crate::run::RunOutcome;

/// The first line of the message that sends a step back, before each block of a check that did
/// not approve.
const SENT_BACK: &str = "These checks asked for changes. Fix each finding, or say why you will not fix it, then report what you changed.";

/// What one check of a step has done so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct CheckState {
    /// Its session, once it ran.
    pub(super) session: Option<SessionId>,
    /// How many times it ran in this attempt.
    pub(super) turns: u32,
    /// Its last output, while it does not approve.
    pub(super) refused: Option<Value>,
    /// Whether it ran in an earlier attempt.
    pub(super) ran: bool,
    /// What it gave in the current round before the quest was resumed, which the round keeps.
    pub(super) round: Option<RoundState>,
}

impl CheckState {
    /// Whether it never ran, in this attempt or an earlier one.
    fn never_ran(&self) -> bool {
        !self.ran && self.turns == 0
    }
}

/// A step's turns in the current attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rounds {
    /// Its latest turn's number.
    pub(super) turns: u32,
    /// How many of its turns were send-backs that count against `max-retries`.
    pub(super) sent_back: u32,
}

/// What a check gave in the current round before the quest was resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RoundState {
    /// It approved.
    Approved,
    /// It asked for changes.
    Refused,
    /// Its turn was cut short, so it continues in its session.
    CutShort,
}

/// The number of the turn after `turns`, the turn a step or check took last in the attempt; a
/// turn no turn could follow fails the quest with `record_invalid` naming `events`, the quest's
/// output, whose replay would refuse it.
pub(super) fn next_turn(turns: u32, events: &Path) -> Result<u32, Stop> {
    turns
        .checked_add(1)
        .filter(|&turn| turn != u32::MAX)
        .ok_or_else(|| {
            Stop::Error(
                SessionError::Invalid {
                    path: events.to_owned(),
                    problem: RecordProblem::NotJson(format!(
                        "it numbers a turn {turns}, after which the quest can number no turn"
                    )),
                }
                .into(),
            )
        })
}

/// The step's turn its checks first judge.
pub(super) enum StepTurn {
    /// A turn of this attempt, after `rounds` in it.
    ThisAttempt {
        answer: FinalAnswer,
        session: SessionId,
        rounds: Rounds,
    },
    /// A turn of an earlier attempt: when its checks ask for changes, the send-back is the
    /// step's first turn in this attempt and does not count against `max-retries`.
    Earlier(FinalAnswer, SessionId),
}

impl StepTurn {
    /// The turn's answer.
    pub(super) fn answer(&self) -> &FinalAnswer {
        match self {
            Self::ThisAttempt { answer, .. } | Self::Earlier(answer, _) => answer,
        }
    }

    /// The turn's answer, taken.
    pub(super) fn into_answer(self) -> FinalAnswer {
        match self {
            Self::ThisAttempt { answer, .. } | Self::Earlier(answer, _) => answer,
        }
    }
}

/// Runs the checks of `step`, the step at `index` that `member` carries out, whose turn `first`
/// they judge first, from `states`, sending the step back while a check asks for changes, and
/// returns the step's final answer; `outputs` holds the step's latest output throughout.
#[expect(
    clippy::too_many_arguments,
    reason = "the step, its first turn, and the quest's state"
)]
pub(super) async fn checked(
    runner: &Runner<'_>,
    step: &Step,
    member: &AgentName,
    index: usize,
    first: StepTurn,
    mut states: Vec<CheckState>,
    outputs: &mut BTreeMap<AgentName, Value>,
    runs: &mut Runs,
) -> Result<FinalAnswer, Stop> {
    // The step's turns in this attempt so far, its send-backs that count, and whether the next
    // send-back is free.
    let (mut answer, session, mut turns, mut sent_back, mut free) = match first {
        StepTurn::ThisAttempt {
            answer,
            session,
            rounds,
        } => (answer, session, rounds.turns, rounds.sent_back, false),
        StepTurn::Earlier(answer, session) => (answer, session, 0, 0, true),
    };
    let events = runner.sessions.quest_events_file(&runner.id);
    loop {
        interrupted(runner.cx)?;
        let slots = round(runner, step, index, &mut states, outputs, runs).await?;
        // An interrupt can leave checks unstarted while every running one still gave a verdict.
        interrupted(runner.cx)?;
        if !slots.contains(&Slot::Refused) {
            return Ok(answer);
        }
        if !free && sent_back >= step.max_retries {
            return Err(Stop::Error(checks_failed(step, &states)));
        }
        // The resume's message goes before the findings of the send-back it makes free.
        let head = runner.prepared.message.as_deref().filter(|_| free);
        let max = runner.cx.limits().message_bytes;
        let message = send_back(step, &states, &slots, head, max)?;
        turns = next_turn(turns, &events)?;
        if !std::mem::take(&mut free) {
            sent_back += 1;
        }
        runner.cx.emit(Event::Quest(QuestNotice::SentBack {
            step: step.name.to_string(),
            count: sent_back,
            max: step.max_retries,
        }));
        let outcome = runner
            .run(
                MemberRun {
                    label: &step.name,
                    check_of: None,
                    member,
                    turn: turns,
                    message,
                    schema: runner.prepared.schemas[index].as_deref().cloned(),
                    start: Start::Resume(session),
                },
                None,
            )
            .await;
        runs.record(&outcome);
        answer = completed(outcome)?.0;
        let output = output_of(&answer);
        ask_user(runner, step, &answer, &output)?;
        outputs.insert(step.name.clone(), output);
        // What the checks gave before the resume was about the earlier answer.
        for state in &mut states {
            state.round = None;
        }
    }
}

/// One run of a check.
enum CheckRun<'a> {
    Member(MemberRun<'a>),
    Command(CommandRun<'a>),
}

/// Where a check of a step is in a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Slot {
    /// It does not run in this round: it approved in an earlier one.
    Out,
    /// It runs in this round once the checks it needs approve.
    Waiting,
    Running,
    Approved,
    Refused,
}

/// Runs a round of the checks of `step`: those that never ran, those whose last verdict asked
/// for changes, and those with `rerun = "always"`. Each starts once the checks it needs approve,
/// a member's new session or its own again, or a command's script from its start, and each run
/// is recorded as it ends. The first check that ends without a verdict, or the first run that
/// cannot be built, interrupts the others and stops the quest; otherwise the round returns where
/// each check ended. Once the quest is interrupted it starts nothing more, and the checks it did
/// not start stay waiting.
async fn round(
    runner: &Runner<'_>,
    step: &Step,
    index: usize,
    states: &mut [CheckState],
    outputs: &BTreeMap<AgentName, Value>,
    runs: &mut Runs,
) -> Result<Vec<Slot>, Stop> {
    let mut slots = opening_slots(step, states);
    let group = runner.cx.cancel().child();
    let mut running = FuturesUnordered::new();
    let mut failure = None;
    loop {
        // An interrupt, a check without a verdict, and a run that cannot be built all cancel
        // the group, so nothing more starts after any of them.
        if !group.is_cancelled() {
            // Every run of the wave is built before one starts, so a failure starts none.
            let built: Result<Vec<_>, Stop> = startable(step, &slots)
                .into_iter()
                .map(|at| {
                    let run = check_run(runner, step, index, at, &states[at], outputs)?;
                    Ok((at, run))
                })
                .collect();
            match built {
                Ok(wave) => {
                    for (at, run) in wave {
                        slots[at] = Slot::Running;
                        let cancel = group.child();
                        // The runs of a wave start one by one as they are polled, and an
                        // interrupt can come while an earlier one starts: a run not yet started
                        // then never starts.
                        running.push(async move {
                            if cancel.is_cancelled() {
                                return (at, None);
                            }
                            (at, Some(run_check(runner, run, cancel).await))
                        });
                    }
                }
                Err(error) => {
                    failure = Some(error);
                    group.cancel();
                }
            }
        }
        let Some((at, ran)) = running.next().await else {
            break;
        };
        let Some((outcome, exit_status)) = ran else {
            slots[at] = Slot::Waiting;
            continue;
        };
        let check = &step.checks[at];
        // Every member's run is the quest's, the interrupted ones too, for `--rm` and the
        // usage; a command has neither a session nor usage.
        if check.doer.member().is_some() {
            runs.record(&outcome);
        }
        let state = &mut states[at];
        state.turns += 1;
        state.session = state.session.or(outcome.result.session_id);
        let Some((verdict, output)) = verdict(check, &outcome) else {
            // The others end `interrupted`; the quest reports this one.
            failure.get_or_insert_with(|| stop_of(&outcome, &check.name));
            group.cancel();
            continue;
        };
        slots[at] = if verdict.approved {
            Slot::Approved
        } else {
            Slot::Refused
        };
        state.refused = (!verdict.approved).then_some(output);
        runner.cx.emit(Event::Quest(QuestNotice::Verdict {
            step: step.name.to_string(),
            check: check.name.to_string(),
            verdict,
            exit_status,
        }));
    }
    failure.map_or(Ok(slots), Err)
}

/// The slots a round of the checks of `step` starts from: the verdict a check gave in the round
/// before the quest was resumed; otherwise `Waiting` for a check that never ran, asked for changes,
/// has `rerun = "always"`, or was cut short, and `Out` for the others.
pub(super) fn opening_slots(step: &Step, states: &[CheckState]) -> Vec<Slot> {
    step.checks
        .iter()
        .zip(states)
        .map(|(check, state)| match state.round {
            Some(RoundState::Approved) => Slot::Approved,
            Some(RoundState::Refused) => Slot::Refused,
            Some(RoundState::CutShort) => Slot::Waiting,
            None if state.never_ran()
                || state.refused.is_some()
                || check.rerun == Rerun::Always =>
            {
                Slot::Waiting
            }
            None => Slot::Out,
        })
        .collect()
}

/// Whether a turn of `doer` that ended with `result` gave what the quest takes from it: a
/// command's script exited, and a member's run completed and exited 0.
pub(super) fn turn_ended(doer: &Doer, result: &RunResult) -> bool {
    match doer {
        Doer::Command { .. } => result.outcome == Outcome::Completed,
        Doer::Member { .. } => succeeded(result),
    }
}

/// The checks of the round that can start: each `Waiting` one whose needs approved, in this
/// round when they run in it, otherwise earlier, and through their own needs when they do not.
fn startable(step: &Step, slots: &[Slot]) -> Vec<usize> {
    let mut approved = vec![false; slots.len()];
    let mut ready = Vec::new();
    for (at, check) in step.checks.iter().enumerate() {
        let needs_approved = check.needs.iter().all(|&need| approved[need]);
        approved[at] = match slots[at] {
            Slot::Out => needs_approved,
            Slot::Approved => true,
            Slot::Waiting | Slot::Running | Slot::Refused => false,
        };
        if slots[at] == Slot::Waiting && needs_approved {
            ready.push(at);
        }
    }
    ready
}

/// The run of the check at `at` of `step`, the step at `index`, as it starts: its message is built
/// now, from the outputs so far.
fn check_run<'a>(
    runner: &'a Runner<'_>,
    step: &'a Step,
    index: usize,
    at: usize,
    state: &CheckState,
    outputs: &'a BTreeMap<AgentName, Value>,
) -> Result<CheckRun<'a>, Stop> {
    let check = &step.checks[at];
    let turn = next_turn(state.turns, &runner.sessions.quest_events_file(&runner.id))?;
    Ok(match &check.doer {
        Doer::Command { run } => CheckRun::Command(CommandRun {
            label: &check.name,
            check_of: Some(&step.name),
            script: run,
            turn,
            dir: runner.dir.clone(),
            input: ScriptInput {
                request: &runner.request,
                previous: &outputs[&step.name],
                outputs,
            },
        }),
        Doer::Member { member, prompt } => {
            // A member's turn cut short before the resume continues in its session.
            let message = if state.round == Some(RoundState::CutShort) && state.session.is_some() {
                cut_short(runner.prepared)
            } else {
                let subject = Subject::Check(&check.name, &step.name);
                runner
                    .message(subject, prompt.as_ref(), outputs.get(&step.name), outputs)
                    .map_err(Stop::Error)?
            };
            CheckRun::Member(MemberRun {
                label: &check.name,
                check_of: Some(&step.name),
                member,
                turn,
                message,
                schema: Some(Value::clone(&runner.prepared.check_schemas[index][at])),
                start: match state.session {
                    Some(session) => Start::Resume(session),
                    None => Start::New(runner.workspace.clone()),
                },
            })
        }
    })
}

/// Runs `run` under `cancel` and returns its outcome, with a command's exit status.
async fn run_check(
    runner: &Runner<'_>,
    run: CheckRun<'_>,
    cancel: CancelToken,
) -> (RunOutcome, Option<i32>) {
    match run {
        CheckRun::Member(run) => (Box::pin(runner.run(run, Some(cancel))).await, None),
        CheckRun::Command(run) => {
            let outcome = command_check(runner, run, cancel).await;
            let exit_code = outcome.result.exit_code;
            (outcome, Some(exit_code))
        }
    }
}

/// The verdict of `check` and its output, when its run completed with one: a member's run that
/// succeeded, or a command's run whose script exited, whatever its status.
fn verdict(check: &Check, outcome: &RunOutcome) -> Option<(Verdict, Value)> {
    if !turn_ended(&check.doer, &outcome.result) {
        return None;
    }
    let output = outcome.answer.as_ref()?.data.clone()?;
    let verdict = serde_json::from_value(output.clone()).ok()?;
    Some((verdict, output))
}

/// How the quest stops for the check `name`, whose run ended without a verdict: with its run's
/// result, or, when its run completed with an answer that is no verdict, with an error of the
/// quest's own.
fn stop_of(outcome: &RunOutcome, name: &AgentName) -> Stop {
    if !succeeded(&outcome.result) {
        return Stop::Run(Box::new(outcome.result.clone()));
    }
    Stop::Error(OpError::new(
        ErrorCode::OutputSchemaMismatch,
        format!("check {name} answered without a verdict"),
    ))
}

/// The message that sends `step` back: `head` and an empty line when given, then the output of
/// each check that asked for changes in this round, under its name, in the order the checks are
/// written; at most `max` bytes, `head` included.
fn send_back(
    step: &Step,
    states: &[CheckState],
    slots: &[Slot],
    head: Option<&str>,
    max: usize,
) -> Result<String, Stop> {
    // Built up to `max` bytes and no further, so a large output is never copied past them.
    let mut message = Bounded::new(max);
    let past_max = |std::fmt::Error| Stop::Error(too_large(Subject::Step(&step.name), max));
    match head {
        Some(head) => write!(message, "{head}\n\n{SENT_BACK}"),
        None => message.write_str(SENT_BACK),
    }
    .map_err(past_max)?;
    for ((check, state), slot) in step.checks.iter().zip(states).zip(slots) {
        if let (Slot::Refused, Some(output)) = (slot, &state.refused) {
            write!(message, "\n\n## {}\n{output}", check.name).map_err(past_max)?;
        }
    }
    Ok(message.into_string())
}

/// `quest_checks_failed`: the checks of `step` still do not approve once it was sent back
/// `max-retries` times; `details` holds the last output of each, and the checks that never
/// started behind them.
fn checks_failed(step: &Step, states: &[CheckState]) -> OpError {
    let refused: Vec<(&AgentName, &Value)> = step
        .checks
        .iter()
        .zip(states)
        .filter_map(|(check, state)| Some((&check.name, state.refused.as_ref()?)))
        .collect();
    let not_started: Vec<&str> = step
        .checks
        .iter()
        .zip(states)
        .filter(|(_, state)| state.never_ran())
        .map(|(check, _)| check.name.as_str())
        .collect();
    let names: Vec<&str> = refused.iter().map(|(name, _)| name.as_str()).collect();
    let mut message = format!(
        "the checks of step {} did not approve: {}",
        step.name,
        names.join(", ")
    );
    if !not_started.is_empty() {
        write!(message, "; {} never started", not_started.join(", ")).expect("a string takes text");
    }
    OpError::new(ErrorCode::QuestChecksFailed, message).with_details(json!({
        "checks": refused
            .iter()
            .map(|(name, output)| json!({ "name": name, "output": output }))
            .collect::<Vec<_>>(),
        "not_started": not_started,
    }))
}
