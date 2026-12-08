//! Whose turn a `result` ends, and the prompts and messages of ours that wait: which one a turn
//! ends, which a turn's start accepts, and which the agent read in another submission's turn.

use pandra_harness::{CodecEvent, CodecIo};

use super::background::Prompts;
use super::{ClaudeCodec, Owner, Prompt, TASK_NOTIFICATION, remember};
use crate::messages::TurnResult;

impl ClaudeCodec {
    /// Finds whose turn `result` ends, forgets the prompts of ours it ends, and reports as read
    /// the other messages of ours it lists.
    ///
    /// A result that names one of ours ends that one's turn whatever started it, the active
    /// submission's when it names that one; one that a task notification started and that names
    /// none of ours is Claude Code's own; one that names nothing ends the active submission's
    /// turn, else the oldest pending one's, or is Claude Code's own when none is pending; one
    /// that names only others' is ignored.
    pub(super) fn take_turn(&mut self, result: &TurnResult, io: &mut CodecIo) -> Owner {
        let notification = result
            .origin
            .as_ref()
            .is_some_and(|origin| origin.kind == TASK_NOTIFICATION);
        if self.background.in_turn() && self.ends_its_own_turn(result, io) {
            return Owner::FollowUp;
        }
        if result.user_message_uuid.is_none() && result.user_message_uuids.is_none() {
            if notification || self.pending.is_empty() {
                return Owner::FollowUp;
            }
            let index = self
                .active
                .and_then(|active| self.pending.iter().position(|prompt| prompt.id == active));
            let prompt = self.pending.remove(index.unwrap_or(0));
            let known = index.map(|_| prompt.id);
            if known.is_some() {
                self.active = None;
            }
            return Owner::Unnamed(known);
        }
        let named: Vec<&str> = result
            .user_message_uuid
            .iter()
            .chain(result.user_message_uuids.iter().flatten())
            .map(String::as_str)
            .collect();
        let is_named = |prompt: &Prompt| named.contains(&prompt.uuid.as_str());
        let owner = self
            .pending
            .iter()
            .filter(|prompt| is_named(prompt))
            .find(|prompt| Some(prompt.id) == self.active)
            .or_else(|| {
                named.iter().find_map(|uuid| {
                    self.pending
                        .iter()
                        .find(|prompt| prompt.uuid.as_str() == *uuid)
                })
            });
        let Some(owner) = owner.map(|prompt| prompt.id) else {
            return if notification {
                Owner::FollowUp
            } else {
                Owner::Other
            };
        };
        let (ended, waiting): (Vec<Prompt>, Vec<Prompt>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|prompt| is_named(prompt));
        self.pending = waiting;
        for prompt in ended {
            if prompt.message && prompt.id != owner {
                io.emit(CodecEvent::Read {
                    submission: prompt.id,
                });
            }
        }
        if self.active == Some(owner) {
            self.active = None;
        }
        Owner::Named(owner)
    }

    /// Follows a `started` of `uuid`: the submission whose turn runs, or a message the agent
    /// took into another submission's running turn, which it then read.
    pub(super) fn on_started(&mut self, uuid: &str, io: &mut CodecIo) {
        let Some(index) = self.pending.iter().position(|prompt| prompt.uuid == uuid) else {
            return;
        };
        let id = self.pending[index].id;
        match self.active {
            // A turn Claude Code took by itself runs, and the agent took the message into it.
            None if self.pending[index].message && self.background.in_turn() => {
                self.pending.remove(index);
                remember(&mut self.read_in_own_turn, uuid);
                io.emit(CodecEvent::Read { submission: id });
            }
            None => self.active = Some(id),
            Some(active) if active != id && self.pending[index].message => {
                self.pending.remove(index);
                io.emit(CodecEvent::Read { submission: id });
            }
            Some(_) => {}
        }
    }

    /// Whether a prompt of ours waits for its turn: a message counts only once its `started`
    /// made it the active submission, since its own turn begins with that `started`.
    pub(super) fn prompts(&self) -> Prompts {
        let waits = self
            .pending
            .iter()
            .any(|prompt| !prompt.message || Some(prompt.id) == self.active);
        if !self.prompted {
            Prompts::NoneYet
        } else if waits {
            Prompts::Pending
        } else {
            Prompts::Answered
        }
    }

    /// Takes `result` while Claude Code is in a turn of its own: the messages of ours it lists
    /// were read in that turn. It ends that turn when it names nothing, comes from a task
    /// notification, or lists a message of ours, and lists no prompt of ours that is no message;
    /// a result that names only others' is no end of it.
    fn ends_its_own_turn(&mut self, result: &TurnResult, io: &mut CodecIo) -> bool {
        let notification = result
            .origin
            .as_ref()
            .is_some_and(|origin| origin.kind == TASK_NOTIFICATION);
        let listed: Vec<&str> = result
            .user_message_uuid
            .iter()
            .chain(result.user_message_uuids.iter().flatten())
            .map(String::as_str)
            .collect();
        let (read, kept): (Vec<Prompt>, Vec<Prompt>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|prompt| prompt.message && listed.contains(&prompt.uuid.as_str()));
        self.pending = kept;
        let ours = !read.is_empty()
            || listed
                .iter()
                .any(|uuid| self.read_in_own_turn.contains(*uuid));
        for prompt in read {
            io.emit(CodecEvent::Read {
                submission: prompt.id,
            });
        }
        (listed.is_empty() || notification || ours)
            && !self
                .pending
                .iter()
                .any(|prompt| listed.contains(&prompt.uuid.as_str()))
    }

    /// Reports the oldest prompt not yet accepted that `matches` as accepted.
    pub(super) fn accept(&mut self, io: &mut CodecIo, matches: impl Fn(&Prompt) -> bool) {
        if let Some(prompt) = self
            .pending
            .iter_mut()
            .find(|prompt| !prompt.accepted && matches(prompt))
        {
            prompt.accepted = true;
            io.emit(CodecEvent::Accepted {
                submission: prompt.id,
            });
        }
    }
}
