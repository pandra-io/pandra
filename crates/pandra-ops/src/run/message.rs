//! Messages sent to a running headless run with `session send`: the call that carries one from
//! the control socket to the run's turn loop, the run's inbox and the permits that bound what it
//! holds, how long the socket waits, and the mark of a message another run's agent sent.

use std::sync::Arc;
use std::time::Duration;

use pandra_harness::Voice;
use pandra_protocol::{ControlErrorCode, RunId};

use super::children::{Children, Delivery};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

/// How many messages wait in one run at most, from the socket's taking a permit for one to the
/// message's being read, refused, or dropped; with [`MESSAGE_MAX`](pandra_protocol::MESSAGE_MAX)
/// bytes each, a run holds at most 2 MiB of messages.
pub(crate) const PENDING_MESSAGES: usize = 16;

/// How long the control socket waits for a run to begin handing a message to its harness.
pub(crate) const SEND_WAIT: Duration = Duration::from_secs(60);

/// How long the control socket waits for the harness's answer once the hand-over began.
pub(crate) const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// How long the control socket waits for a message: until the run begins handing it to its
/// harness, then for the harness's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MessageWaits {
    /// From the request until the hand-over begins.
    pub(crate) send: Duration,
    /// From the hand-over until the harness answers.
    pub(crate) answer: Duration,
}

impl MessageWaits {
    /// The waits of a real owner: [`SEND_WAIT`] and [`ANSWER_WAIT`].
    pub(crate) const PRODUCTION: MessageWaits = MessageWaits {
        send: SEND_WAIT,
        answer: ANSWER_WAIT,
    };
}

/// A message on its way from the control socket to the run's turn loop.
#[derive(Debug)]
pub(crate) struct MessageCall {
    /// The message as sent, which is untrusted text.
    pub(crate) text: String,
    /// The run whose agent sent it, or `None` from outside every run.
    pub(crate) from_run: Option<RunId>,
    /// Sent on when the run begins writing the message to its harness; the socket then no longer
    /// withdraws it. A send that fails means the socket gave up, and the run drops the call.
    pub(crate) taken: oneshot::Sender<()>,
    /// Whether the harness took the message.
    pub(crate) answer: oneshot::Sender<Result<(), MessageRefusal>>,
    /// The call's place among the run's [`PENDING_MESSAGES`].
    pub(crate) permit: OwnedSemaphorePermit,
}

/// Why a run did not hand a message over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MessageRefusal {
    /// The harness refused it, for this reason, which is untrusted text.
    Refused(String),
    /// The harness would read it as one of its commands; the text says which.
    IsCommand(String),
}

/// A headless run's inbox: the calls the control socket hands it, the run's detached children
/// and their outcomes, and the parent run, whose messages are not marked.
#[derive(Debug)]
pub(crate) struct Inbox {
    calls: mpsc::Receiver<MessageCall>,
    parent_run: Option<RunId>,
    children: Arc<Children>,
    changes: watch::Receiver<u64>,
}

/// Whether the inbox gives the outcomes kept to the turn loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcomes {
    /// The outcomes kept are taken.
    Take,
    /// They wait in the children, which still count, because the harness holds the most outcome
    /// messages unread that it may.
    Wait,
}

/// What reached a run's inbox.
#[derive(Debug)]
pub(crate) enum Inbound {
    /// A message `session send` sent.
    Message(MessageCall),
    /// The outcomes of children that ended, taken to be written to the harness.
    Outcomes(Delivery),
    /// The children changed, and no outcome waits.
    Changed,
}

/// Where the control socket sends a run's messages, and the permits it takes for each.
#[derive(Debug, Clone)]
pub(crate) struct MessageSender {
    /// The run's inbox.
    pub(crate) calls: mpsc::Sender<MessageCall>,
    /// The permits its messages take, one for each.
    pub(crate) permits: Arc<Semaphore>,
}

impl Inbox {
    /// A new inbox for a run whose parent is `parent_run` and whose detached children are
    /// `children`, and the sender the control socket reaches it through.
    pub(crate) fn new(
        parent_run: Option<RunId>,
        children: Arc<Children>,
    ) -> (Inbox, MessageSender) {
        let (sender, calls) = mpsc::channel(PENDING_MESSAGES);
        let permits = Arc::new(Semaphore::new(PENDING_MESSAGES));
        let changes = children.changes();
        (
            Inbox {
                calls,
                parent_run,
                children,
                changes,
            },
            MessageSender {
                calls: sender,
                permits,
            },
        )
    }

    /// The outcomes kept already, when `outcomes` lets the caller take them, else the next call
    /// or the next change of the children, waiting for one: a change with outcomes kept takes
    /// them when `outcomes` lets it.
    pub(crate) async fn next(&mut self, outcomes: Outcomes) -> Inbound {
        if let Some(kept) = self.take_outcomes(outcomes) {
            return kept;
        }
        tokio::select! {
            Some(call) = self.calls.recv() => Inbound::Message(call),
            // The children cannot be dropped while the inbox holds them, so this never fails.
            Ok(()) = self.changes.changed() => {
                self.take_outcomes(outcomes).unwrap_or(Inbound::Changed)
            }
            else => std::future::pending().await,
        }
    }

    /// What already waits in the inbox: a call first, then the outcomes kept when `outcomes`
    /// lets the caller take them; never [`Inbound::Changed`].
    pub(crate) fn try_next(&mut self, outcomes: Outcomes) -> Option<Inbound> {
        if let Ok(call) = self.calls.try_recv() {
            return Some(Inbound::Message(call));
        }
        self.take_outcomes(outcomes)
    }

    /// The outcomes kept, when `outcomes` lets the caller take them and there are any.
    fn take_outcomes(&self, outcomes: Outcomes) -> Option<Inbound> {
        if outcomes == Outcomes::Wait {
            return None;
        }
        let delivery = self.children.take_outcomes();
        (!delivery.outcomes().is_empty()).then_some(Inbound::Outcomes(delivery))
    }

    /// The run's detached children.
    pub(crate) fn children(&self) -> &Arc<Children> {
        &self.children
    }

    /// The parent run, whose messages are the user's.
    pub(crate) fn parent_run(&self) -> Option<RunId> {
        self.parent_run
    }
}

/// The text and voice of a message sent from `from_run` to a run whose parent is `parent_run`:
/// a message from another run's agent gets a line that says so, and the agent's voice; one from
/// outside every run, or from the parent run, which started the run and is its user, is the
/// user's as sent.
pub(crate) fn mark(
    text: &str,
    from_run: Option<RunId>,
    parent_run: Option<RunId>,
) -> (String, Voice) {
    match from_run {
        Some(sender) if Some(sender) != parent_run => (
            format!(
                "[Pandra] This message was sent by the agent of run {sender}, not by the user.\n\n{text}"
            ),
            Voice::Agent,
        ),
        _ => (text.to_owned(), Voice::User),
    }
}

/// Hands `text` from `from_run` to the run whose messages go to `messages`, and waits as `waits`
/// says: for a permit, room in the inbox, and the run's beginning to write it, until `waits.send`
/// after the call; then `waits.answer` for the harness's answer.
///
/// # Errors
///
/// The failure the socket answers with: `not_taken` when the run did not begin writing the
/// message in time, which then drops it unsent; `run_not_found` when the run dropped the call
/// before writing it, as when it ended; `prompt_is_command` and `harness_refused` for a message
/// refused before or after the hand-over; `unconfirmed` when the run began writing it and no
/// answer came in time, or the run ended first.
pub(crate) async fn deliver(
    messages: MessageSender,
    text: String,
    from_run: Option<RunId>,
    waits: MessageWaits,
) -> Result<(), (ControlErrorCode, String)> {
    let deadline = Instant::now() + waits.send;
    let MessageSender {
        calls: sender,
        permits,
    } = messages;
    let not_taken = || {
        let message = format!(
            "the run did not begin handing the message to its harness within {} seconds; it was dropped unsent",
            waits.send.as_secs()
        );
        (ControlErrorCode::NotTaken, message)
    };
    let ended = || {
        let message = "the run ended before it handed the message to its harness".to_owned();
        (ControlErrorCode::RunNotFound, message)
    };
    let permit = match timeout_at(deadline, permits.acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => return Err(ended()),
        Err(_) => return Err(not_taken()),
    };
    let (taken, mut was_taken) = oneshot::channel();
    let (answer, mut answered) = oneshot::channel();
    let call = MessageCall {
        text,
        from_run,
        taken,
        answer,
        permit,
    };
    match timeout_at(deadline, sender.send(call)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err(ended()),
        Err(_) => return Err(not_taken()),
    }
    // Before the hand-over a refusal comes as it is; a call dropped unanswered was never written.
    let unconfirmed = |why: &str| {
        let message = format!(
            "the run began handing the message to its harness, and {why}; the harness may hold it"
        );
        (ControlErrorCode::Unconfirmed, message)
    };
    let ended_unanswered = || unconfirmed("the run ended before the harness answered");
    tokio::select! {
        biased;
        taken = &mut was_taken => {
            if taken.is_err() {
                // Dropped unwritten, after a refusal of its own or as the run ended.
                return match answered.try_recv() {
                    Ok(outcome) => outcome.map_err(refusal),
                    Err(_) => Err(ended()),
                };
            }
        }
        refused = &mut answered => {
            return match refused {
                Ok(outcome) => outcome.map_err(refusal),
                Err(_) if was_taken.try_recv().is_ok() => Err(ended_unanswered()),
                Err(_) => Err(ended()),
            };
        }
        () = sleep_until(deadline) => {
            // The run cannot take the call over from here on, but may have done so just now;
            // otherwise it drops the call when it reaches it.
            was_taken.close();
            if was_taken.try_recv().is_err() {
                return Err(not_taken());
            }
        }
    }
    match timeout(waits.answer, answered).await {
        Ok(Ok(outcome)) => outcome.map_err(refusal),
        Ok(Err(_)) => Err(ended_unanswered()),
        Err(_) => Err(unconfirmed(&format!(
            "the harness did not answer within {} seconds",
            waits.answer.as_secs()
        ))),
    }
}

/// The failure the socket answers a refused message with.
fn refusal(refused: MessageRefusal) -> (ControlErrorCode, String) {
    match refused {
        MessageRefusal::Refused(reason) => (ControlErrorCode::HarnessRefused, reason),
        MessageRefusal::IsCommand(message) => (ControlErrorCode::PromptIsCommand, message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(byte: u8) -> RunId {
        RunId::from_random_bytes([byte; 16])
    }

    #[test]
    fn only_another_runs_message_is_marked() {
        let parent = run(1);
        let other = run(2);
        let rows = [
            (
                "outside every run",
                None,
                Some(parent),
                "Use v2.",
                Voice::User,
            ),
            (
                "the parent run",
                Some(parent),
                Some(parent),
                "Use v2.",
                Voice::User,
            ),
            (
                "another run",
                Some(other),
                Some(parent),
                "[Pandra] This message was sent by the agent of run 02020202020242028202020202020202, not by the user.\n\nUse v2.",
                Voice::Agent,
            ),
            (
                "another run, to a root run",
                Some(other),
                None,
                "[Pandra] This message was sent by the agent of run 02020202020242028202020202020202, not by the user.\n\nUse v2.",
                Voice::Agent,
            ),
        ];
        for (name, from, parent, text, voice) in rows {
            assert_eq!(
                mark("Use v2.", from, parent),
                (text.to_owned(), voice),
                "{name}"
            );
        }
    }
}

#[cfg(test)]
mod delivery {
    //! How long the control socket waits for a message, and what each way a run handles the call
    //! answers, with the run's side played by hand.

    use std::time::Duration;

    use super::*;

    /// The production waits, which these tests pass with tokio's time paused.
    const WAITS: MessageWaits = MessageWaits::PRODUCTION;

    /// What `deliver` answered.
    type Delivered = Result<(), (ControlErrorCode, String)>;

    /// Hands `text` to the inbox of `sender` on a task of its own, and returns when it ends.
    fn deliver_on_task(
        sender: &MessageSender,
        text: &str,
    ) -> tokio::task::JoinHandle<(Delivered, Duration)> {
        let (sender, text) = (sender.clone(), text.to_owned());
        tokio::spawn(async move {
            let start = Instant::now();
            let outcome = deliver(sender, text, None, WAITS).await;
            (outcome, start.elapsed())
        })
    }

    /// An inbox of a run without children.
    fn inbox() -> (Inbox, MessageSender) {
        Inbox::new(None, Children::new(pandra_fs::CancelToken::new()))
    }

    /// The next call of `inbox`.
    async fn next_call(inbox: &mut Inbox) -> MessageCall {
        match inbox.next(Outcomes::Take).await {
            Inbound::Message(call) => call,
            other => panic!("not a call: {other:?}"),
        }
    }

    /// The call already in `inbox`, if any.
    fn try_call(inbox: &mut Inbox) -> Option<MessageCall> {
        match inbox.try_next(Outcomes::Take)? {
            Inbound::Message(call) => Some(call),
            other => panic!("not a call: {other:?}"),
        }
    }

    fn code(outcome: &Delivered) -> Option<ControlErrorCode> {
        outcome.as_ref().err().map(|(code, _)| *code)
    }

    /// Asserts that `waited` is `seconds` and less than a second more.
    fn assert_waited(waited: Duration, seconds: u64) {
        assert!(
            (Duration::from_secs(seconds)..Duration::from_secs(seconds + 1)).contains(&waited),
            "answered after {waited:?}, not {seconds} seconds"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_taken_over_and_answered_is_sent() {
        let (mut inbox, sender) = inbox();
        let delivered = deliver_on_task(&sender, "Use v2.");
        let call = next_call(&mut inbox).await;
        assert_eq!(call.text, "Use v2.", "the message as sent");
        call.taken.send(()).expect("the socket waits");
        let _ = call.answer.send(Ok(()));
        let (outcome, _) = delivered.await.expect("delivered");
        assert_eq!(outcome, Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_before_the_take_over_comes_at_once() {
        let (mut inbox, sender) = inbox();
        let delivered = deliver_on_task(&sender, "/mcp");
        let call = next_call(&mut inbox).await;
        let refusal = MessageRefusal::IsCommand("the harness would run /mcp".to_owned());
        let _ = call.answer.send(Err(refusal));
        let (outcome, waited) = delivered.await.expect("delivered");
        assert_eq!(
            outcome,
            Err((
                ControlErrorCode::PromptIsCommand,
                "the harness would run /mcp".to_owned()
            ))
        );
        assert_eq!(waited, Duration::ZERO, "at once");
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_the_run_drops_or_never_reaches_is_not_running() {
        let (mut inbox, sender) = inbox();
        let delivered = deliver_on_task(&sender, "hi");
        drop(next_call(&mut inbox).await);
        let (outcome, _) = delivered.await.expect("delivered");
        assert_eq!(
            code(&outcome),
            Some(ControlErrorCode::RunNotFound),
            "dropped"
        );

        drop(inbox);
        let (outcome, _) = deliver_on_task(&sender, "hi").await.expect("delivered");
        assert_eq!(
            code(&outcome),
            Some(ControlErrorCode::RunNotFound),
            "an ended run"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_nobody_takes_over_is_withdrawn_at_the_send_wait() {
        let (mut inbox, sender) = inbox();
        let (outcome, waited) = deliver_on_task(&sender, "hi").await.expect("delivered");
        assert_eq!(code(&outcome), Some(ControlErrorCode::NotTaken));
        assert_waited(waited, 60);
        let call = try_call(&mut inbox).expect("the call is still in the inbox");
        assert!(
            call.taken.send(()).is_err(),
            "a withdrawn call cannot be taken over"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_answer_wait_counts_from_the_take_over() {
        let (mut inbox, sender) = inbox();
        // Taken over at 30 seconds and answered at 89: past the send wait, within the answer
        // wait that started with the take-over.
        let delivered = deliver_on_task(&sender, "first");
        let call = next_call(&mut inbox).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        call.taken.send(()).expect("the socket waits");
        tokio::time::sleep(Duration::from_secs(59)).await;
        let _ = call.answer.send(Ok(()));
        let (outcome, _) = delivered.await.expect("delivered");
        assert_eq!(outcome, Ok(()), "answered 59 seconds after the take-over");

        let delivered = deliver_on_task(&sender, "second");
        let MessageCall { taken, answer, .. } = next_call(&mut inbox).await;
        taken.send(()).expect("the socket waits");
        let (outcome, waited) = delivered.await.expect("delivered");
        assert_eq!(code(&outcome), Some(ControlErrorCode::Unconfirmed));
        assert_waited(waited, 60);
        drop(answer);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_answer_is_unconfirmed_only_after_the_take_over() {
        let (mut inbox, sender) = inbox();
        let delivered = deliver_on_task(&sender, "hi");
        let call = next_call(&mut inbox).await;
        call.taken.send(()).expect("the socket waits");
        drop(call.answer);
        let (outcome, _) = delivered.await.expect("delivered");
        assert_eq!(
            code(&outcome),
            Some(ControlErrorCode::Unconfirmed),
            "taken over"
        );

        let delivered = deliver_on_task(&sender, "hi");
        drop(next_call(&mut inbox).await.answer);
        let (outcome, _) = delivered.await.expect("delivered");
        assert_eq!(
            code(&outcome),
            Some(ControlErrorCode::RunNotFound),
            "never taken"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_seventeenth_message_waits_for_a_permit() {
        let (mut inbox, sender) = inbox();
        let mut held = Vec::new();
        // The spec's bound: 16 messages wait in one run.
        for _ in 0..16 {
            let _task = deliver_on_task(&sender, "hi");
            let MessageCall {
                taken,
                answer,
                permit,
                ..
            } = next_call(&mut inbox).await;
            taken.send(()).expect("the socket waits");
            held.push((answer, permit));
        }
        let (outcome, waited) = deliver_on_task(&sender, "one more")
            .await
            .expect("delivered");
        assert_eq!(code(&outcome), Some(ControlErrorCode::NotTaken));
        assert_waited(waited, 60);
        assert!(
            try_call(&mut inbox).is_none(),
            "the 17th never reached the inbox"
        );
        drop(held);
    }
}
