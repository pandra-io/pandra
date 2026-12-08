//! The turn loop: the events of a prompt's turns and its messages', and what it does with the
//! end of a wait that is not an event of the harness: a stop, a message to hand over, an answer
//! to a relayed request, the end of an interrupted turn's grace, or the end of the harness.

use pandra_fs::CancelToken;
use pandra_harness::{CodecEvent, RetryCause, SubmissionId, TurnEnd, headless_answer};
use pandra_protocol::{Event, Outcome, SessionId, Usage};
use tokio::time::Instant;

use super::{
    Controller, DriveError, DriveErrorKind, Interrupting, Next, Soft, Stop, refused, stopped,
    summed,
};
use crate::Context;
use crate::run::Run;

/// What the turn loop does next.
#[derive(Debug)]
pub(super) enum Handled {
    /// It handles this event of the harness.
    Event(CodecEvent),
    /// It waits again, for `next` first when it is set.
    Again,
    /// It returns this turn, the last.
    Done(TurnEnd),
}

impl Controller {
    /// Reads the answer file at the end of a call of the answer tool, and interrupts the turn,
    /// as Ctrl-C does, when the read gives the error that fails the run and the turn is not
    /// already interrupting; the run fails with that error once the turn ends.
    async fn answer_ended(
        &mut self,
        hard: &CancelToken,
        interrupting: &mut Option<Interrupting>,
    ) -> Result<(), DriveError> {
        if let Some(error) = self.tool_call_ended()
            && interrupting.is_none()
        {
            *interrupting = Some(self.interrupt(hard, DriveErrorKind::Answer(error)).await?);
        }
        Ok(())
    }

    /// Whether the end of a turn waits among the events read with the one being handled.
    fn turn_end_waits(&self) -> bool {
        self.backlog.iter().any(|event| {
            matches!(
                event,
                CodecEvent::TurnEnded(_) | CodecEvent::FollowUpEnded(_)
            )
        })
    }

    /// Ends the loop with `turn`, its last: as a failure when `interrupting` stopped it, unless
    /// the turn's own cancellation keeps the harness.
    async fn last_turn(
        &mut self,
        hard: &CancelToken,
        interrupting: Option<Interrupting>,
        turn: TurnEnd,
    ) -> Result<TurnEnd, DriveError> {
        match interrupting {
            None | Some(Interrupting { keep: true, .. }) => Ok(turn),
            Some(interrupted) => Err(self.interrupted(hard, interrupted, turn).await),
        }
    }

    /// Takes the end of a turn the harness took by itself during the loop: once a turn of the
    /// loop ended, it becomes the loop's last, with every turn's usage, and is returned; before,
    /// its usage goes to `follow_ups` for the next turn's end.
    fn follow_up_ended(
        &mut self,
        turn: TurnEnd,
        follow_ups: &mut Option<Usage>,
    ) -> Option<TurnEnd> {
        self.note_answer(&turn);
        let usage = turn.usage;
        let last = self
            .messages
            .as_mut()
            .and_then(|messages| messages.follow_up_ended(turn));
        if last.is_none() {
            *follow_ups = Some(summed(usage, *follow_ups));
        }
        last
    }

    /// Drives the turn of the prompt written as `submission` to its end.
    pub(super) async fn turn(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: &SessionId,
        submission: SubmissionId,
    ) -> Result<TurnEnd, DriveError> {
        let hard = cx.hard_cancel();
        let mut interrupting: Option<Interrupting> = None;
        let mut next = None;
        // The turns the harness took by itself while the prompt waited.
        let mut follow_ups: Option<Usage> = None;
        loop {
            let (soft, deadline) = match &interrupting {
                None => (Soft::Watch, None),
                Some(interrupting) => (Soft::Ignore, Some(interrupting.until)),
            };
            let found = self
                .next_answering((cx, run), (hard, soft, deadline), &mut next)
                .await;
            let event = match self
                .on_wait(hard, found, soft, &mut interrupting, &mut next)
                .await?
            {
                Handled::Event(event) => event,
                Handled::Again => continue,
                Handled::Done(turn) => return Ok(turn),
            };
            match event {
                CodecEvent::TurnEnded(mut turn) if self.ends(submission, &turn) => {
                    turn.usage = summed(turn.usage, follow_ups.take());
                    self.clock.turn_ended(Instant::now());
                    self.note_answer(&turn);
                    if let Some(messages) = &mut self.messages {
                        turn = messages.turn_ended(turn);
                    }
                    // Without messages, and for a turn that did not complete, the turn is the last.
                    if self.messages.is_none()
                        || interrupting.is_some()
                        || turn.outcome != Outcome::Completed
                    {
                        return self.last_turn(hard, interrupting, turn).await;
                    }
                    if let Some(turn) = self.settle(hard, soft, &mut next).await {
                        return Ok(turn);
                    }
                }
                CodecEvent::Accepted { .. }
                | CodecEvent::Read { .. }
                | CodecEvent::Rejected { .. }
                | CodecEvent::Unread { .. }
                    if self.messages.as_mut().is_some_and(|m| m.dispose(&event)) =>
                {
                    // The end of a turn read with this event settles the loop itself, so no
                    // message is written before a failed turn is seen.
                    if interrupting.is_none()
                        && !self.turn_end_waits()
                        && let Some(turn) = self.settle(hard, soft, &mut next).await
                    {
                        return Ok(turn);
                    }
                }
                CodecEvent::Rejected {
                    submission: id,
                    reason,
                } if id == submission => {
                    return Err(self.fail(hard, refused(reason), Stop::Close).await);
                }
                CodecEvent::Activity(update) => cx.emit(Event::Activity(update)),
                CodecEvent::Request { id, request } => {
                    // A turn being interrupted asks nobody any more.
                    next = if interrupting.is_none() {
                        self.take_request(hard, id, request, soft).await
                    } else {
                        self.answer_unattended(hard, &id, &request, soft).await
                    };
                }
                CodecEvent::RequestWithdrawn { id } => {
                    self.relayed.retain(|relayed| relayed.id != id);
                }
                CodecEvent::FollowUpEnded(turn) => {
                    let Some(turn) = self.follow_up_ended(turn, &mut follow_ups) else {
                        continue;
                    };
                    // A turn that failed, or that ended while an interrupt runs, ends the run, as
                    // the prompt's own turn would.
                    if turn.outcome != Outcome::Completed || interrupting.is_some() {
                        return self.last_turn(hard, interrupting.take(), turn).await;
                    }
                    if let Some(turn) = self.settle(hard, soft, &mut next).await {
                        return Ok(turn);
                    }
                }
                CodecEvent::PermissionDenied { tool, .. } => self.denials.push(&tool),
                CodecEvent::AnswerToolEnded => self.answer_ended(hard, &mut interrupting).await?,
                CodecEvent::Retrying {
                    cause: RetryCause::Authentication,
                } if interrupting.is_none() && !self.login_kept => {
                    let cause = DriveErrorKind::AuthenticationFailed;
                    interrupting = Some(self.interrupt(hard, cause).await?);
                }
                CodecEvent::Conversation { .. } | CodecEvent::Persisted => {
                    self.record_conversation(cx, run, session, &event).await?;
                }
                CodecEvent::HarnessFailed(failure) => {
                    return Err(self
                        .fail(hard, DriveErrorKind::Failed(failure), Stop::Close)
                        .await);
                }
                _ => {}
            }
        }
    }

    /// Acts on `found`, the end of the turn loop's wait, which `interrupting` and `next` carry
    /// over to the next wait.
    ///
    /// # Errors
    ///
    /// The failure that ends the turn, after which the harness is stopped.
    pub(super) async fn on_wait(
        &mut self,
        hard: &CancelToken,
        found: Next,
        soft: Soft,
        interrupting: &mut Option<Interrupting>,
        next: &mut Option<Next>,
    ) -> Result<Handled, DriveError> {
        match found {
            Next::Event(event) => Ok(Handled::Event(event)),
            // In the wait for background work, and in a turn of the harness's own, a stop stops
            // the harness at once, also while another interrupt runs.
            Next::Cancelled if self.stops_at_once() => Err(self
                .fail(hard, DriveErrorKind::Interrupted, Stop::Now)
                .await),
            Next::Cancelled | Next::TurnCancelled => {
                // The waiting requests are answered first: the turn may need them to end.
                if let Some(stopped) = self.withdraw_relayed(hard).await {
                    *next = Some(stopped);
                    return Ok(Handled::Again);
                }
                let keep = matches!(found, Next::TurnCancelled);
                let mut interrupt = self.interrupt(hard, DriveErrorKind::Interrupted).await?;
                interrupt.keep = keep;
                *interrupting = Some(interrupt);
                Ok(Handled::Again)
            }
            Next::Message(inbound) => {
                *next = self.take_inbound(hard, inbound, soft).await;
                if next.is_none()
                    && let Some(turn) = self.settle(hard, soft, next).await
                {
                    return Ok(Handled::Done(turn));
                }
                Ok(Handled::Again)
            }
            Next::Answered { index, answer } => {
                let relayed = self.relayed.swap_remove(index);
                let headless = headless_answer(&relayed.request);
                // An answer that does not fit the request would leave the harness waiting.
                let answer = answer.unwrap_or_else(|| headless.clone());
                *next = self
                    .answer_or(hard, &relayed.id, answer, headless, soft)
                    .await;
                Ok(Handled::Again)
            }
            Next::Elapsed => {
                let interrupting = interrupting
                    .take()
                    .expect("only an interrupted turn has a deadline");
                Err(self.fail(hard, interrupting.cause, Stop::Now).await)
            }
            // A completed turn that a failed write left with no message to wait for is the last,
            // also when the harness exits before another event checks it.
            Next::Ended
                if interrupting.is_none()
                    && self.stdin.is_none()
                    && let Some(turn) = self.settle(hard, soft, next).await =>
            {
                Ok(Handled::Done(turn))
            }
            // The harness ending is no surprise once the turn was interrupted.
            Next::Ended => {
                let cause = interrupting
                    .take()
                    .map_or(DriveErrorKind::Exited, |i| i.cause);
                Err(self.fail(hard, cause, Stop::Close).await)
            }
            other => {
                let (kind, stop) = stopped(other);
                Err(self.fail(hard, kind, stop).await)
            }
        }
    }
}
