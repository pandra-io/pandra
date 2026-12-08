//! The messages a headless run's turn loop takes from its inbox: one at a time, marked, checked,
//! written to the harness through its codec, and followed until the harness read, refused, or
//! left them, so that the run ends only once a turn ends with no message waiting. The outcomes of
//! the run's detached children take the same path, as one message the agent's voice speaks.

use pandra_fs::CancelToken;
use pandra_harness::{CodecEvent, CodecIo, LiteralPrompts, SubmissionId, TurnEnd, Voice};
use pandra_protocol::{Outcome, Usage};
use tokio::sync::{OwnedSemaphorePermit, oneshot};

use super::{Controller, Next, Soft, refuse_listed_command};
use crate::run::add_usage;
use crate::run::children::DETACHED_CHILDREN_MAX;
use crate::run::children::{Delivery, outcome_message};
use crate::run::message::{Inbound, Inbox, MessageCall, MessageRefusal, Outcomes, mark};

/// What a headless run's turn loop knows of its messages.
#[derive(Debug)]
pub(super) struct Messages {
    inbox: Inbox,
    literal: LiteralPrompts,
    /// The messages handed to the codec whose end the codec has not reported.
    outstanding: Vec<Outstanding>,
    /// Whether the prompt's turn ended.
    prompt_ended: bool,
    /// The latest turn that ended, with the usage of every turn of the loop.
    last: Option<TurnEnd>,
    /// How many messages the codec reported the harness will not read; after one, the loop takes
    /// no more, since a later message could start a turn that reads it.
    left_unread: usize,
    /// Whether the codec reported that the harness will not read an outcome message, which ends
    /// the loop's taking as an unread message does, but is not counted among the messages.
    outcomes_unread: bool,
}

/// A message handed to the codec.
#[derive(Debug)]
struct Outstanding {
    id: SubmissionId,
    /// Whether the harness took it.
    accepted: bool,
    /// Whether the harness answered it: took, read, left, or refused it.
    answered: bool,
    /// The sender's answer, until it is given; `None` for an outcome message.
    answer: Option<oneshot::Sender<Result<(), MessageRefusal>>>,
    /// Its place among the run's pending messages, which it holds until it leaves; `None` for an
    /// outcome message, which takes none.
    permit: Option<OwnedSemaphorePermit>,
    /// The outcomes an outcome message hands over, whose children count until the harness
    /// answered it, as it took, read, left, or refused it.
    delivery: Option<Delivery>,
}

impl Messages {
    /// Whether the loop takes a call now: none was left unread, and the harness answered every
    /// message before.
    fn takes_calls(&self) -> bool {
        !self.left_any_unread() && self.outstanding.iter().all(|message| message.answered)
    }

    /// Whether the inbox gives the outcomes kept: not while the harness holds
    /// [`DETACHED_CHILDREN_MAX`] outcome messages it has not read, so the outcome messages it
    /// holds stay bounded once the children's places are free.
    fn outcomes(&self) -> Outcomes {
        let held = self
            .outstanding
            .iter()
            .filter(|message| message.permit.is_none())
            .count();
        if held >= DETACHED_CHILDREN_MAX {
            Outcomes::Wait
        } else {
            Outcomes::Take
        }
    }

    /// Whether the harness will not read a message or an outcome it took.
    fn left_any_unread(&self) -> bool {
        self.left_unread > 0 || self.outcomes_unread
    }

    /// Whether the turn that ended with `submission` is the prompt's or a message's of this loop.
    fn owns(&self, prompt: SubmissionId, submission: Option<SubmissionId>) -> bool {
        submission.is_none_or(|id| {
            id == prompt || self.outstanding.iter().any(|message| message.id == id)
        })
    }

    /// Ends the turn `turn` of the prompt, or of a message: its sender, when it still waits, is
    /// answered, since the turn shows the harness took the message. Returns the turn with every
    /// turn's usage, and keeps it as the last.
    pub(super) fn turn_ended(&mut self, mut turn: TurnEnd) -> TurnEnd {
        let owner = match turn.submission {
            // A message's ID is never the prompt's, so the prompt's turn finds no message.
            Some(id) => self.outstanding.iter().position(|message| message.id == id),
            // A harness that does not say ends the prompt's turn first, then the oldest message's.
            None if !self.prompt_ended => None,
            None => (!self.outstanding.is_empty()).then_some(0),
        };
        match owner {
            Some(index) => {
                let message = self.outstanding.remove(index);
                answer(message.answer, Ok(()));
            }
            None => self.prompt_ended = true,
        }
        if let Some(last) = &self.last {
            turn.usage = add_usage(last.usage, turn.usage);
        }
        self.last = Some(turn.clone());
        turn
    }

    /// Ends `turn`, one the harness took by itself, once a turn of the loop ended: it becomes the
    /// loop's last, with every turn's usage, and is returned; `None` before.
    pub(super) fn follow_up_ended(&mut self, mut turn: TurnEnd) -> Option<TurnEnd> {
        let last = self.last.as_mut()?;
        turn.usage = add_usage(last.usage, turn.usage);
        *last = turn.clone();
        Some(turn)
    }

    /// Follows a codec event about a message: `true` when it was one of this loop's.
    pub(super) fn dispose(&mut self, event: &CodecEvent) -> bool {
        let (id, outcome, leaves) = match event {
            CodecEvent::Accepted { submission } => (submission, Ok(()), false),
            CodecEvent::Read { submission } | CodecEvent::Unread { submission } => {
                (submission, Ok(()), true)
            }
            CodecEvent::Rejected { submission, reason } => (
                submission,
                Err(MessageRefusal::Refused(reason.clone())),
                true,
            ),
            _ => return false,
        };
        let Some(index) = self
            .outstanding
            .iter()
            .position(|message| message.id == *id)
        else {
            return false;
        };
        let message = &mut self.outstanding[index];
        message.accepted |= matches!(event, CodecEvent::Accepted { .. });
        message.answered = true;
        // The harness has the outcomes now, so their children stop counting.
        message.delivery = None;
        answer(message.answer.take(), outcome);
        if matches!(event, CodecEvent::Unread { .. }) {
            if message.permit.is_some() {
                self.left_unread += 1;
            } else {
                self.outcomes_unread = true;
            }
        }
        if leaves {
            self.outstanding.remove(index);
        }
        true
    }

    /// The turn the loop returns when it is complete: the last turn completed, the prompt's
    /// included, and no message is outstanding. `None` while it goes on.
    fn complete(&self) -> Option<TurnEnd> {
        let last = self.last.as_ref()?;
        let done =
            self.prompt_ended && last.outcome == Outcome::Completed && self.outstanding.is_empty();
        done.then(|| last.clone())
    }
}

impl Controller {
    /// Takes the messages of `inbox` into the next prompt's turns, checked against the harness's
    /// commands as `literal` says.
    pub(crate) fn set_inbox(&mut self, inbox: Inbox, literal: LiteralPrompts) {
        self.messages = Some(Box::new(Messages {
            inbox,
            literal,
            outstanding: Vec::new(),
            prompt_ended: false,
            last: None,
            left_unread: 0,
            outcomes_unread: false,
        }));
    }

    /// How many messages the harness took that were not read: those it held when a turn failed,
    /// was interrupted, or the harness ended, and those it said it would not read.
    pub(crate) fn unread(&self) -> usize {
        self.unread
    }

    /// Whether a detached child of the run counts, so the run waits for it: never without an
    /// inbox, nor once the loop takes no more calls, since the harness would not read the outcome.
    pub(crate) fn children_hold(&self) -> bool {
        self.messages.as_ref().is_some_and(|messages| {
            !messages.left_any_unread() && messages.inbox.children().holds()
        })
    }

    /// Whether the loop takes no more calls, since the harness will not read a message or an
    /// outcome it took.
    pub(crate) fn takes_no_more(&self) -> bool {
        self.messages
            .as_ref()
            .is_some_and(|messages| messages.left_any_unread())
    }

    /// Ends the run's children when none counts, and says whether it did; a run without an inbox
    /// has none to wait for.
    pub(crate) fn end_children(&mut self) -> bool {
        self.messages
            .as_ref()
            .is_none_or(|messages| messages.inbox.children().try_end())
    }

    /// Closes the links of the run's children, which ends them.
    pub(crate) fn close_children(&self) {
        if let Some(messages) = &self.messages {
            messages.inbox.children().close();
        }
    }

    /// Ends the turn loop's messages: the run's children's links are closed, the calls left in
    /// the inbox are dropped with it, and the messages the harness took and did not read are
    /// counted.
    pub(crate) fn settle_unread(&mut self) {
        self.close_children();
        if let Some(messages) = self.messages.take() {
            // The messages and outcomes the harness took and did not read; it must stop before it
            // starts a turn for one of them. Every sender still waiting is answered by dropping
            // its answer, as `unconfirmed`. Only a sender's messages are counted as unread.
            let accepted = messages
                .outstanding
                .iter()
                .filter(|message| message.accepted);
            let sent = accepted
                .clone()
                .filter(|message| message.permit.is_some())
                .count();
            self.unread += sent + messages.left_unread;
            self.stop_now |= accepted.count() > 0;
            self.ended_usage = messages.last.map(|turn| turn.usage);
        }
    }

    /// The usage of the turns that ended before the loop failed without a turn of its own, as
    /// when the harness exits while the next message is handed over.
    pub(crate) fn ended_usage(&self) -> Option<Usage> {
        self.ended_usage
    }

    /// Whether `turn` ends a turn of the loop of the prompt `prompt`: the prompt's, or a
    /// message's; without messages, one the harness did not say whose it is.
    pub(super) fn ends(&self, prompt: SubmissionId, turn: &TurnEnd) -> bool {
        match &self.messages {
            Some(messages) => messages.owns(prompt, turn.submission),
            None => turn.submission.is_none_or(|id| id == prompt),
        }
    }

    /// Hands the message `call` to the harness: marks it, refuses it when the harness would read
    /// it as one of its commands, then takes it over and starts writing it at once. What stopped
    /// the writing, when something did.
    pub(super) async fn take_message(
        &mut self,
        hard: &CancelToken,
        call: MessageCall,
        soft: Soft,
    ) -> Option<Next> {
        let messages = self.messages.as_mut().expect("a call comes from the inbox");
        let (text, voice) = mark(&call.text, call.from_run, messages.inbox.parent_run());
        if let Err(error) = refuse_listed_command(&self.commands, messages.literal, &text) {
            answer(
                Some(call.answer),
                Err(MessageRefusal::IsCommand(error.message().to_owned())),
            );
            return None;
        }
        let Ok(bytes) = pandra_fs::random_bytes() else {
            let refusal = "the run could not make an ID for the message".to_owned();
            answer(Some(call.answer), Err(MessageRefusal::Refused(refusal)));
            return None;
        };
        let id = SubmissionId::from_random_bytes(bytes);
        // The socket gave up on the call, which is dropped unwritten.
        if call.taken.send(()).is_err() {
            return None;
        }
        let mut io = CodecIo::default();
        if let Err(error) = self.codec.steer(&id, &text, voice, &mut io) {
            answer(
                Some(call.answer),
                Err(MessageRefusal::Refused(error.to_string())),
            );
            return None;
        }
        messages.outstanding.push(Outstanding {
            id,
            accepted: false,
            answered: false,
            answer: Some(call.answer),
            permit: Some(call.permit),
            delivery: None,
        });
        self.backlog.extend(io.take_events());
        self.send(hard, io.take_lines(), soft).await
    }

    /// Hands the outcomes of `delivery` to the harness as one message in the agent's voice under
    /// a new submission, and starts writing it at once; their children count until the harness
    /// answered it. A codec that refuses the message drops
    /// the outcomes. What stopped the writing, when something did.
    pub(super) async fn take_outcomes(
        &mut self,
        hard: &CancelToken,
        delivery: Delivery,
        soft: Soft,
    ) -> Option<Next> {
        let messages = self
            .messages
            .as_mut()
            .expect("outcomes come from the inbox");
        let Ok(bytes) = pandra_fs::random_bytes() else {
            return None;
        };
        let id = SubmissionId::from_random_bytes(bytes);
        let text = outcome_message(delivery.outcomes());
        let mut io = CodecIo::default();
        if self.codec.steer(&id, &text, Voice::Agent, &mut io).is_err() {
            return None;
        }
        messages.outstanding.push(Outstanding {
            id,
            accepted: false,
            answered: false,
            answer: None,
            permit: None,
            delivery: Some(delivery),
        });
        self.backlog.extend(io.take_events());
        self.send(hard, io.take_lines(), soft).await
    }

    /// Hands what reached the inbox to the harness: a message or outcomes. A change of the
    /// children alone writes nothing. What stopped the writing, when something did.
    pub(super) async fn take_inbound(
        &mut self,
        hard: &CancelToken,
        inbound: Inbound,
        soft: Soft,
    ) -> Option<Next> {
        match inbound {
            Inbound::Message(call) => self.take_message(hard, call, soft).await,
            Inbound::Outcomes(delivery) => self.take_outcomes(hard, delivery, soft).await,
            Inbound::Changed => None,
        }
    }

    /// Stops waiting for the messages the harness has not answered, once a failed write closed
    /// its input: it can no longer be sent what it needs to answer them, such as the message's
    /// own line or Codex's `turn/start` for a message it refused as too late. Their senders,
    /// whose messages may have partly arrived, are told that they are unconfirmed.
    pub(super) fn input_closed(&mut self) {
        if let Some(messages) = self.messages.as_mut() {
            messages.outstanding.retain(|message| message.answered);
        }
    }

    /// Checks whether the loop is complete, after a completed turn or a message's disposition,
    /// and returns the turn to return when it is: a run that left a message unread returns at
    /// once; otherwise the calls already in the inbox are taken one at a time until one is handed
    /// to the harness, and the loop returns only when none is. What stopped a write goes to
    /// `next`, and ends the loop as the harness's failure.
    pub(super) async fn settle(
        &mut self,
        hard: &CancelToken,
        soft: Soft,
        next: &mut Option<Next>,
    ) -> Option<TurnEnd> {
        loop {
            let messages = self.messages.as_mut()?;
            let done = messages.complete()?;
            if messages.left_any_unread() || !self.codec.can_steer() || self.stdin.is_none() {
                return Some(done);
            }
            let Some(inbound) = messages.inbox.try_next(messages.outcomes()) else {
                return Some(done);
            };
            if let Some(stopped) = self.take_inbound(hard, inbound, soft).await {
                *next = Some(stopped);
                return None;
            }
        }
    }

    /// Whether the turn loop takes a call from the inbox now: it has one, the turn is not being
    /// interrupted, the harness's input is open, the codec can write a message, and the harness
    /// answered the one before.
    pub(super) fn takes_message(&self, soft: Soft) -> bool {
        soft == Soft::Watch
            && self.stdin.is_some()
            && self.codec.can_steer()
            && self
                .messages
                .as_ref()
                .is_some_and(|messages| messages.takes_calls())
    }
}

/// Gives a waiting sender its answer; one that stopped waiting is no longer asked.
fn answer(
    sender: Option<oneshot::Sender<Result<(), MessageRefusal>>>,
    outcome: Result<(), MessageRefusal>,
) {
    if let Some(sender) = sender {
        let _ = sender.send(outcome);
    }
}

/// What next reaches the turn loop's inbox; forever without an inbox.
pub(super) async fn next_call(messages: Option<&mut Messages>) -> Inbound {
    match messages {
        Some(messages) => {
            let outcomes = messages.outcomes();
            messages.inbox.next(outcomes).await
        }
        None => std::future::pending().await,
    }
}
