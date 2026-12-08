//! The wait for the harness's background work after the turns of the prompt and its messages:
//! the turns the harness takes by itself, a message taken during the wait, the limit without a
//! turn, and the settle after a task ended, after a turn of the harness's own, or after work of
//! the main conversation ended beside tasks that subagents started; and the answer an output
//! schema accepts over every turn.

use std::sync::Arc;

use pandra_harness::{BackgroundTasks, BackgroundWork, CodecEvent, RetryCause, TurnEnd};
use pandra_protocol::{Event, Outcome, SessionId};
use serde_json::Value;
use tokio::time::Instant;

use super::{Controller, DriveError, DriveErrorKind, DriverLimits, Next, Soft, Stop, stopped};
use crate::Context;
use crate::OpError;
use crate::run::Run;
use crate::run::answer::{AnswerFile, ToolAnswer};
use crate::run::message::Inbound;
use crate::run::schema::AnswerValidator;

/// What ended a wait for background work.
#[derive(Debug)]
pub(crate) enum Waited {
    /// A turn the harness took by itself ended.
    Turn(TurnEnd),
    /// The turns of a message taken during the wait ended, with no message left waiting; the
    /// usage is that of every turn of the prompt and its messages.
    Turns(TurnEnd),
    /// The limit passed without a turn while background work ran.
    Elapsed,
    /// No turn started within the settle after a turn during which a task ended, one the
    /// harness took by itself, or the end of work of the main conversation.
    Settled,
    /// The harness exited while no turn ran.
    Exited,
    /// The run's children changed without an outcome to hand over.
    Children,
}

/// The latest structured answer an output schema accepted, over every turn of a run.
#[derive(Debug)]
pub(crate) struct Answers {
    validator: Arc<AnswerValidator>,
    accepted: Option<Value>,
    /// The answer file of a run that answers through the answer tool.
    tool: Option<AnswerFile>,
}

/// Which deadline a wait has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expiry {
    /// The limit without a turn.
    Limit,
    /// The settle after a turn during which a task ended, one the harness took by itself, or
    /// the end of work of the main conversation.
    Settle,
}

/// When the wait for background work ends without a turn: the limit counts from the end of the
/// last turn, or from the end of a hold after it, and the settle from the end of the last turn,
/// or from the end of work of the main conversation after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaitClock {
    /// Where the limit counts from.
    idle_since: Instant,
    /// When the last turn ended.
    last_turn_end: Instant,
    /// When work of the main conversation last ended, while the turn the harness takes for it
    /// has not started.
    main_ended: Option<Instant>,
}

impl WaitClock {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            idle_since: now,
            last_turn_end: now,
            main_ended: None,
        }
    }

    /// Takes the end of the turn of a prompt.
    pub(crate) fn turn_ended(&mut self, now: Instant) {
        self.idle_since = now;
        self.last_turn_end = now;
    }

    /// Takes a change of the background work from `before` to `after`: a turn of the harness's
    /// own that ends is a turn's end, and a hold that ends outside a turn starts the limit again.
    pub(crate) fn observe(&mut self, before: BackgroundWork, after: BackgroundWork, now: Instant) {
        if before.in_turn && !after.in_turn {
            self.turn_ended(now);
        } else if before.tasks == BackgroundTasks::Holding
            && after.tasks != BackgroundTasks::Holding
            && !after.in_turn
        {
            self.idle_since = now;
        }
    }

    /// Takes a change of the harness's own report from `before` to `after`: work of the main
    /// conversation that leaves the list while tasks that subagents started stay listed ended at
    /// `now`, until a turn of the harness's own starts or work of the main conversation is
    /// listed again.
    pub(crate) fn observe_main_work(
        &mut self,
        before: BackgroundWork,
        after: BackgroundWork,
        now: Instant,
    ) {
        let main = |tasks| matches!(tasks, BackgroundTasks::Running | BackgroundTasks::Holding);
        if (!before.in_turn && after.in_turn) || main(after.tasks) {
            self.main_ended = None;
        } else if main(before.tasks) && after.tasks == BackgroundTasks::Subagents {
            self.main_ended = Some(now);
        }
    }

    /// The settle after work of the main conversation that ended while the turn the harness
    /// takes for it has not started: from the last turn's end when the work ended during that
    /// turn, and from the work's end when it ended after it; none when no such work ended.
    pub(crate) fn main_settle(&self, limits: &DriverLimits) -> Option<(Instant, Expiry)> {
        let ended = self.main_ended?;
        Some((
            self.last_turn_end.max(ended) + limits.follow_settle,
            Expiry::Settle,
        ))
    }

    /// The deadline of a wait while the background work is `work`: none during a turn or a hold,
    /// the settle while a task just ended, and the limit otherwise.
    pub(crate) fn deadline(
        &self,
        work: BackgroundWork,
        limits: &DriverLimits,
    ) -> Option<(Instant, Expiry)> {
        if work.in_turn {
            return None;
        }
        match work.tasks {
            BackgroundTasks::Holding => None,
            BackgroundTasks::JustEnded => {
                Some((self.last_turn_end + limits.follow_settle, Expiry::Settle))
            }
            BackgroundTasks::None | BackgroundTasks::Subagents | BackgroundTasks::Running => {
                Some((self.idle_since + limits.background_idle, Expiry::Limit))
            }
        }
    }
}

impl Controller {
    /// Whether a stop stops the harness at once instead of interrupting a turn through the
    /// protocol: once the run waits for background work, the turns of messages taken during the
    /// wait included, and while the harness is in a turn of its own, which no interrupt ends.
    pub(super) fn stops_at_once(&self) -> bool {
        self.waiting || self.background.in_turn
    }

    /// The work the wait's clock reads: the harness's, held while a child counts, so no limit
    /// runs then.
    fn wait_work(&self) -> BackgroundWork {
        if self.children_hold() {
            BackgroundWork {
                tasks: BackgroundTasks::Holding,
                ..self.background
            }
        } else {
            self.background
        }
    }

    /// Takes the background work `work` that the harness reported.
    pub(super) fn take_background(&mut self, work: BackgroundWork) {
        let now = Instant::now();
        self.clock.observe(self.background, work, now);
        self.clock.observe_main_work(self.background, work, now);
        self.background = work;
    }

    /// Whether the harness may still give an answer that a turn without one leaves due: while
    /// work of the main conversation is listed, whose answer is refused, when a task just ended,
    /// or when work of the main conversation ended while tasks that subagents started are still
    /// listed, since the harness takes the turn for that work just after.
    pub(crate) fn answer_may_follow(&self) -> bool {
        match self.background.tasks {
            BackgroundTasks::Running | BackgroundTasks::Holding | BackgroundTasks::JustEnded => {
                true
            }
            BackgroundTasks::Subagents => self.clock.main_ended.is_some(),
            BackgroundTasks::None => false,
        }
    }

    /// The settle after work of the main conversation that ended beside tasks that subagents
    /// started, which replaces the limit while those tasks, or none, are listed outside a turn
    /// and the run's schema accepted no answer yet.
    fn main_work_settle(&self, work: BackgroundWork) -> Option<(Instant, Expiry)> {
        let others = matches!(
            work.tasks,
            BackgroundTasks::Subagents | BackgroundTasks::None
        );
        if work.in_turn || !others || self.answers.is_none() || self.accepted().is_some() {
            return None;
        }
        self.clock.main_settle(&self.limits)
    }

    /// Whether the harness reports background work, or is in a turn of its own.
    pub(crate) fn waits(&self) -> bool {
        self.background.tasks != BackgroundTasks::None || self.background.in_turn
    }

    /// Checks the answer of every completed turn from now on against `validator`, and keeps the
    /// latest it accepts.
    pub(crate) fn check_answers(&mut self, validator: Arc<AnswerValidator>) {
        self.answers = Some(Box::new(Answers {
            validator,
            accepted: None,
            tool: None,
        }));
    }

    /// Reads the answers of the answer tool from `file` too, after the checks
    /// [`check_answers`](Self::check_answers) starts.
    pub(crate) fn read_tool_answers(&mut self, file: AnswerFile) {
        if let Some(answers) = &mut self.answers {
            answers.tool = Some(file);
        }
    }

    /// Reads the answer file at the end of a call of the answer tool: keeps an accepted answer
    /// the output schema accepts, and returns the error that fails the run when the tool's
    /// answers ended, the file cannot be read, or the calls passed the tool's limit.
    pub(super) fn tool_call_ended(&mut self) -> Option<OpError> {
        let read = self.answers.as_mut()?.tool.as_mut()?.read_at_call();
        self.note_tool_answer(read)
    }

    /// Reads the answer file at the run's end, as [`tool_call_ended`](Self::tool_call_ended)
    /// does, without counting a call.
    pub(crate) fn read_tool_answer(&mut self) -> Option<OpError> {
        let read = self.answers.as_ref()?.tool.as_ref()?.read();
        self.note_tool_answer(read)
    }

    /// Keeps the accepted answer of `read` when the output schema accepts it, as
    /// [`note_answer`](Self::note_answer) keeps a harness's own, or returns its error.
    fn note_tool_answer(&mut self, read: Result<ToolAnswer, OpError>) -> Option<OpError> {
        match read {
            Ok(ToolAnswer::Nothing) => None,
            Ok(ToolAnswer::Accepted(value)) => {
                let answers = self.answers.as_mut()?;
                if answers.validator.accepts(&value) {
                    answers.accepted = Some(value);
                }
                None
            }
            Ok(ToolAnswer::Exhausted(error)) | Err(error) => Some(error),
        }
    }

    /// The latest structured answer the output schema accepted, when one did.
    pub(crate) fn accepted(&self) -> Option<&Value> {
        self.answers.as_ref()?.accepted.as_ref()
    }

    /// Keeps `turn`'s answer when it completed and the output schema accepts it; in a run that
    /// answers through the answer tool, only the tool's calls answer, never a turn's text.
    pub(super) fn note_answer(&mut self, turn: &TurnEnd) {
        if turn.outcome != Outcome::Completed {
            return;
        }
        if let Some(answers) = &mut self.answers
            && answers.tool.is_none()
            && let Ok(value) = answers
                .validator
                .check(turn.structured.as_ref(), turn.answer.as_deref())
        {
            answers.accepted = Some(value);
        }
    }

    /// Reads the harness's output after a turn until a turn the harness takes by itself ends, a
    /// message sent during the wait has its turns, the wait's limit or settle passes, or the
    /// harness exits while no turn runs. It reads as a turn
    /// does: activity as events, requests answered as in a headless run, and denials counted.
    ///
    /// # Errors
    ///
    /// `interrupted` when the run is stopping, which stops the harness at once whether or not it
    /// is in a turn, `harness_exited` when it exits during a turn, and as
    /// [`submit`](Self::submit) for a failure, a rejected credential, a broken protocol, or a
    /// record that cannot be written; the harness is stopped in each case.
    pub(crate) async fn wait_background(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: &SessionId,
    ) -> Result<Waited, DriveError> {
        self.waiting = true;
        let hard = cx.hard_cancel();
        let mut next = None;
        loop {
            let work = self.wait_work();
            let deadline = self
                .main_work_settle(work)
                .or_else(|| self.clock.deadline(work, &self.limits));
            let found = self
                .next_answering(
                    (cx, run),
                    (hard, Soft::Watch, deadline.map(|(at, _)| at)),
                    &mut next,
                )
                .await;
            let event = match found {
                Next::Event(event) => event,
                Next::Elapsed => {
                    return Ok(match deadline.map(|(_, expiry)| expiry) {
                        Some(Expiry::Settle) => Waited::Settled,
                        _ => Waited::Elapsed,
                    });
                }
                Next::Ended if !self.background.in_turn => return Ok(Waited::Exited),
                // A child came or went: the limit starts again once none counts.
                Next::Message(Inbound::Changed) => {
                    self.clock.observe(work, self.wait_work(), Instant::now());
                    return Ok(Waited::Children);
                }
                // A message sent during the wait starts another turn of the prompt's loop, which
                // then runs until no message waits.
                Next::Message(inbound) => {
                    next = self.take_inbound(hard, inbound, Soft::Watch).await;
                    if next.is_none() && self.settle(hard, Soft::Watch, &mut next).await.is_none() {
                        if let Some(found) = next {
                            let (kind, stop) = stopped(found);
                            return Err(self.fail(hard, kind, stop).await);
                        }
                        let prompt = self.prompt.expect("a wait follows a prompt's turns");
                        return self.turn(cx, run, session, prompt).await.map(Waited::Turns);
                    }
                    continue;
                }
                other => {
                    let (kind, stop) = stopped(other);
                    return Err(self.fail(hard, kind, stop).await);
                }
            };
            match event {
                CodecEvent::FollowUpEnded(turn) => {
                    self.note_answer(&turn);
                    return Ok(Waited::Turn(turn));
                }
                // Nothing of Pandra's interrupts a turn the harness took by itself, so a failed
                // answer stops the harness.
                CodecEvent::AnswerToolEnded => {
                    if let Some(error) = self.tool_call_ended() {
                        let kind = DriveErrorKind::Answer(error);
                        return Err(self.fail(hard, kind, Stop::Now).await);
                    }
                }
                CodecEvent::Activity(update) => cx.emit(Event::Activity(update)),
                CodecEvent::Request { id, request } => {
                    next = self
                        .answer_unattended(hard, &id, &request, Soft::Watch)
                        .await;
                }
                CodecEvent::PermissionDenied { tool, .. } => self.denials.push(&tool),
                // Nothing of Pandra's interrupts a turn the harness took by itself.
                CodecEvent::Retrying {
                    cause: RetryCause::Authentication,
                } if !self.login_kept => {
                    let kind = DriveErrorKind::AuthenticationFailed;
                    return Err(self.fail(hard, kind, Stop::Now).await);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const L: Duration = Duration::from_mins(10);

    const SETTLE: Duration = Duration::from_secs(2);

    const NONE: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::None,
        in_turn: false,
    };

    const NONE_IN_TURN: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::None,
        in_turn: true,
    };

    const JUST_ENDED: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::JustEnded,
        in_turn: false,
    };

    const RUNNING: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::Running,
        in_turn: false,
    };

    const RUNNING_IN_TURN: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::Running,
        in_turn: true,
    };

    const SUBAGENTS: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::Subagents,
        in_turn: false,
    };

    const SUBAGENTS_IN_TURN: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::Subagents,
        in_turn: true,
    };

    const HOLDING: BackgroundWork = BackgroundWork {
        tasks: BackgroundTasks::Holding,
        in_turn: false,
    };

    fn limits() -> DriverLimits {
        DriverLimits {
            background_idle: L,
            follow_settle: SETTLE,
            ..DriverLimits::PRODUCTION
        }
    }

    /// Turns end at `t` and `t + 0.6 L`: the limit counts from the second.
    #[test]
    fn the_limit_counts_from_the_last_turn_s_end() {
        let t = Instant::now();
        let mut clock = WaitClock::new(t);
        clock.turn_ended(t);
        clock.observe(RUNNING, RUNNING_IN_TURN, t + Duration::from_mins(5));
        clock.observe(RUNNING_IN_TURN, RUNNING, t + Duration::from_mins(6));
        for (name, work) in [("running", RUNNING), ("subagents", SUBAGENTS)] {
            assert_eq!(
                clock.deadline(work, &limits()),
                Some((t + Duration::from_mins(16), Expiry::Limit)),
                "{name}"
            );
        }
    }

    /// The last turn ends at `t`: main work that ended beside a subagent's task during it settles
    /// from the turn's end, and after the turn's settle had passed from its own end; a turn of the
    /// harness's own that starts after it, main work listed again, and main work that leaves no
    /// task listed leave no settle.
    #[test]
    fn the_settle_after_main_work_counts_from_its_end() {
        type Clocked = fn(Instant) -> WaitClock;
        let rows: [(&str, Clocked, Option<Duration>); 5] = [
            (
                "nothing left listed",
                |t| {
                    let mut clock = WaitClock::new(t);
                    clock.turn_ended(t);
                    clock.observe_main_work(HOLDING, NONE, t + Duration::from_secs(5));
                    clock
                },
                None,
            ),
            (
                "main work listed again",
                |t| {
                    let mut clock = WaitClock::new(t);
                    clock.turn_ended(t);
                    clock.observe_main_work(RUNNING, SUBAGENTS, t + Duration::from_secs(5));
                    clock.observe_main_work(SUBAGENTS, RUNNING, t + Duration::from_secs(6));
                    clock.observe_main_work(RUNNING, NONE, t + Duration::from_secs(7));
                    clock
                },
                None,
            ),
            (
                "during the turn",
                |t| {
                    let mut clock = WaitClock::new(t - Duration::from_secs(2));
                    clock.observe_main_work(HOLDING, SUBAGENTS, t - Duration::from_secs(1));
                    clock.turn_ended(t);
                    clock
                },
                Some(SETTLE),
            ),
            (
                "after the turn",
                |t| {
                    let mut clock = WaitClock::new(t);
                    clock.turn_ended(t);
                    clock.observe_main_work(RUNNING, SUBAGENTS, t + Duration::from_secs(5));
                    clock
                },
                Some(Duration::from_secs(7)),
            ),
            (
                "a turn of its own started",
                |t| {
                    let mut clock = WaitClock::new(t);
                    clock.turn_ended(t);
                    clock.observe_main_work(RUNNING, SUBAGENTS, t + Duration::from_secs(5));
                    clock.observe_main_work(
                        SUBAGENTS,
                        SUBAGENTS_IN_TURN,
                        t + Duration::from_secs(6),
                    );
                    clock
                },
                None,
            ),
        ];
        let t = Instant::now();
        for (name, clocked, after_t) in rows {
            assert_eq!(
                clocked(t).main_settle(&limits()),
                after_t.map(|after| (t + after, Expiry::Settle)),
                "{name}"
            );
        }
    }

    #[test]
    fn holding_and_turns_have_no_deadline() {
        let clock = WaitClock::new(Instant::now());
        let just_ended_in_turn = BackgroundWork {
            tasks: BackgroundTasks::JustEnded,
            in_turn: true,
        };
        for (name, work) in [
            ("holding", HOLDING),
            ("in a turn", RUNNING_IN_TURN),
            ("just ended, in a turn", just_ended_in_turn),
        ] {
            assert_eq!(clock.deadline(work, &limits()), None, "{name}");
        }
    }

    /// A hold that ends at `t + 2 L`, long after the last turn: the limit counts from its end.
    #[test]
    fn the_idle_start_moves_when_a_hold_ends() {
        let t = Instant::now();
        let mut clock = WaitClock::new(t);
        clock.turn_ended(t);
        clock.observe(HOLDING, RUNNING, t + Duration::from_mins(20));
        assert_eq!(
            clock.deadline(RUNNING, &limits()),
            Some((t + Duration::from_mins(30), Expiry::Limit))
        );
    }

    /// The prompt's turn ends at `t`, and the list changes between turns, a running task listed
    /// again or an ambient list after a task just ended: neither the limit nor the settle moves.
    #[test]
    fn a_list_change_between_turns_moves_no_deadline() {
        let t = Instant::now();
        for (name, work, at, deadline) in [
            (
                "running",
                RUNNING,
                t + Duration::from_mins(5),
                (t + L, Expiry::Limit),
            ),
            (
                "just ended",
                JUST_ENDED,
                t + Duration::from_secs(1),
                (t + SETTLE, Expiry::Settle),
            ),
        ] {
            let mut clock = WaitClock::new(t);
            clock.turn_ended(t);
            clock.observe(work, work, at);
            assert_eq!(clock.deadline(work, &limits()), Some(deadline), "{name}");
        }
    }

    #[test]
    fn a_task_that_just_ended_gives_the_settle() {
        let t = Instant::now();
        let mut clock = WaitClock::new(t);
        clock.turn_ended(t);
        assert_eq!(
            clock.deadline(JUST_ENDED, &limits()),
            Some((t + SETTLE, Expiry::Settle))
        );
    }

    /// The prompt's turn ends at `t`, a follow-up runs from `t + 1 s` to `t + 5 s` and leaves a
    /// task just ended: the settle counts from the follow-up's end.
    #[test]
    fn a_follow_up_s_end_restarts_the_settle() {
        let t = Instant::now();
        let mut clock = WaitClock::new(t);
        clock.turn_ended(t);
        clock.observe(NONE, NONE_IN_TURN, t + Duration::from_secs(1));
        clock.observe(NONE_IN_TURN, JUST_ENDED, t + Duration::from_secs(5));
        assert_eq!(
            clock.deadline(JUST_ENDED, &limits()),
            Some((t + Duration::from_secs(7), Expiry::Settle))
        );
    }
}
