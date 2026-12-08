//! Messages given during a run: `turn/steer` into the turn that runs, or `turn/start` when none
//! runs, and a steer Codex refused because its turn had ended, which becomes the next turn.

use pandra_harness::{CodecError, CodecEvent, CodecIo, SubmissionId};
use pandra_protocol::Outcome;
use serde_json::{Value, json};

use super::{CodexCodec, Waiting};
use crate::protocol::RpcError;

/// The texts of Codex's refusal of a `turn/steer` whose turn is no longer the active one.
const ENDED_TURN: [&str; 2] = ["no active turn to steer", "expected active turn id"];

/// A message whose `turn/steer` Codex has not taken.
#[derive(Debug)]
pub(super) struct Steering {
    submission: SubmissionId,
    text: String,
    /// Whether Codex refused the steer because its turn had ended, so the message waits for that
    /// turn's end to start the next one.
    held: Held,
    /// Whether the turn recorded the message's item before Codex answered the steer.
    recorded: bool,
}

/// A message Codex took into the running turn, until the model reads it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Taken {
    submission: SubmissionId,
    /// Whether the turn recorded the message's item, which a later model item of the turn shows
    /// the model read.
    recorded: bool,
}

/// Where a steered message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// The `turn/steer` waits for its answer.
    Sent,
    /// Codex refused it as too late for the turn, whose end has not been read yet.
    ForTurnEnd,
}

impl CodexCodec {
    /// Whether a message can be written now: once the handshake is done, while no turn runs or
    /// the running one has its ID, and while no earlier message waits for Codex.
    pub(super) fn steerable(&self) -> bool {
        self.handshake.is_none()
            && self.thread.is_some()
            && self.steering.is_none()
            && self.turn.as_ref().is_none_or(|turn| turn.id.is_some())
    }

    /// Writes the message `submission`: `turn/steer` into the turn that runs, or `turn/start` when
    /// none runs.
    pub(super) fn write_steer(
        &mut self,
        submission: &SubmissionId,
        text: &str,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        if !self.steerable() {
            return Err(CodecError::OutOfOrder);
        }
        let Some(turn) = self.turn.as_ref().and_then(|turn| turn.id.clone()) else {
            self.start_message_turn(*submission, text, io);
            return Ok(());
        };
        let params = json!({
            "threadId": self.thread,
            "input": input(text),
            "clientUserMessageId": submission.as_uuid(),
            "expectedTurnId": turn,
        });
        self.request("turn/steer", &params, Waiting::Steer, io);
        self.steering = Some(Steering {
            submission: *submission,
            text: text.to_owned(),
            held: Held::Sent,
            recorded: false,
        });
        Ok(())
    }

    /// Reads the answer to `turn/steer`: the agent takes the message into the running turn, or
    /// Codex refused it, as too late for the turn or for another reason.
    pub(super) fn on_steer_answer(&mut self, outcome: Result<Value, RpcError>, io: &mut CodecIo) {
        let Some(steering) = self.steering.take() else {
            return;
        };
        let submission = steering.submission;
        match outcome {
            // Codex queued it for the turn; the model reads it after the turn records its item.
            Ok(_) => {
                io.emit(CodecEvent::Accepted { submission });
                let taken = Taken {
                    submission,
                    recorded: steering.recorded,
                };
                match self.ended.filter(|_| self.turn.is_none()) {
                    // The turn ended before Codex answered.
                    Some(ended) => settle_at_turn_end(taken, ended, io),
                    None => self.taken.push(taken),
                }
            }
            Err(error) if ENDED_TURN.iter().any(|text| error.message.contains(text)) => {
                if self.turn.is_some() {
                    self.steering = Some(Steering {
                        held: Held::ForTurnEnd,
                        ..steering
                    });
                } else {
                    self.after_turn_end(&steering, io);
                }
            }
            Err(error) => io.emit(CodecEvent::Rejected {
                submission,
                reason: error.message,
            }),
        }
    }

    /// Notes that the turn recorded the item of the message `client_id`, which a steer Codex has
    /// not answered yet may name too; `false` when it is none of ours.
    pub(super) fn on_message_item(&mut self, client_id: &str) -> bool {
        if let Some(steering) = self
            .steering
            .as_mut()
            .filter(|steering| steering.submission.as_uuid() == client_id)
        {
            steering.recorded = true;
            return true;
        }
        let Some(taken) = self
            .taken
            .iter_mut()
            .find(|taken| taken.submission.as_uuid() == client_id)
        else {
            return false;
        };
        taken.recorded = true;
        true
    }

    /// Reports as read the recorded messages, once a later model item of the turn shows the model
    /// went on after them.
    pub(super) fn on_model_item(&mut self, io: &mut CodecIo) {
        self.taken.retain(|taken| {
            if taken.recorded {
                io.emit(CodecEvent::Read {
                    submission: taken.submission,
                });
            }
            !taken.recorded
        });
    }

    /// Settles the taken messages at the end of the turn that ended as `ended`.
    pub(super) fn taken_at_turn_end(&mut self, ended: Outcome, io: &mut CodecIo) {
        for taken in std::mem::take(&mut self.taken) {
            settle_at_turn_end(taken, ended, io);
        }
    }

    /// Takes a message held for the end of the turn that ended as `ended`, before that turn's
    /// `TurnEnded`: a failed or interrupted turn refuses it, since Codex never took it, and a
    /// completed one returns it, to start the next turn after the end.
    pub(super) fn before_turn_end(&mut self, ended: Outcome, io: &mut CodecIo) -> Option<Steering> {
        let held = self
            .steering
            .take_if(|steering| steering.held == Held::ForTurnEnd)?;
        if ended == Outcome::Completed {
            return Some(held);
        }
        io.emit(CodecEvent::Rejected {
            submission: held.submission,
            reason: refused_after(ended),
        });
        None
    }

    /// Starts the next turn with `held`, a message Codex refused as too late for the turn that
    /// completed.
    pub(super) fn after_turn_end(&mut self, held: &Steering, io: &mut CodecIo) {
        self.start_message_turn(held.submission, &held.text, io);
    }

    /// Writes `turn/start` for the message `submission`, which owns the turn; refuses the message
    /// when the last turn did not complete, since a turn starts only after a completed one.
    fn start_message_turn(&mut self, submission: SubmissionId, text: &str, io: &mut CodecIo) {
        if let Some(ended) = self.ended.filter(|ended| *ended != Outcome::Completed) {
            io.emit(CodecEvent::Rejected {
                submission,
                reason: refused_after(ended),
            });
            return;
        }
        self.start_turn(submission, text, io);
    }
}

/// Settles a message Codex took into a turn that ended as `ended`: a completed turn read a
/// recorded one, since Codex samples again while input is pending, and an unrecorded one was
/// dropped, as by an input hook; a failed or interrupted turn leaves it to the run, which counts
/// it as taken and not read.
fn settle_at_turn_end(taken: Taken, ended: Outcome, io: &mut CodecIo) {
    if ended != Outcome::Completed {
        return;
    }
    let submission = taken.submission;
    io.emit(if taken.recorded {
        CodecEvent::Read { submission }
    } else {
        CodecEvent::Unread { submission }
    });
}

/// The `input` of a turn that takes `text`.
pub(super) fn input(text: &str) -> Value {
    json!([{ "type": "text", "text": text, "text_elements": [] }])
}

/// Why a message is refused when the turn it was steered into ended as `ended` first.
fn refused_after(ended: Outcome) -> String {
    format!(
        "the turn ended as {} before Codex took the message",
        ended.as_str()
    )
}
