//! A headless run's detached children: the places its nested `--detach` invocations reserve, the
//! outcomes their owners report, and the one message that hands those outcomes to the agent.
//!
//! A child counts from its reservation until the harness has answered the message that hands its
//! outcome over, as it took, read, left, or refused it,
//! so the run cannot end, and a fifth child cannot come in, while an outcome waits.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard};

use pandra_fs::CancelToken;
use pandra_protocol::{Outcome, RunId, SessionId, SessionName};
use tokio::sync::watch;

/// The most detached children one run has at once. It also bounds the
/// outcomes that wait for the agent.
pub(crate) const DETACHED_CHILDREN_MAX: usize = 4;

/// The most bytes of a child's answer, or error message, that its outcome quotes.
pub(crate) const OUTCOME_TEXT_MAX: usize = 2000;

/// The first line of the message that hands outcomes to the agent.
const HEADER: &str = "[Pandra] Detached runs that you started have ended. `pandra session wait SESSION` prints a run's whole answer.";

/// How a detached child ended, as its owner reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChildEnding {
    pub(crate) outcome: Outcome,
    pub(crate) exit_code: Option<i32>,
    /// The start of the child's answer, or of its error's message, which is untrusted text.
    pub(crate) text: Option<String>,
    /// The length in bytes of the whole text `text` was cut from.
    pub(crate) text_bytes: u64,
}

impl ChildEnding {
    /// The ending of a child whose link ended before its outcome came.
    pub(crate) fn interrupted() -> Self {
        Self {
            outcome: Outcome::Interrupted,
            exit_code: None,
            text: None,
            text_bytes: 0,
        }
    }
}

/// A child's outcome, ready for the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChildOutcome {
    pub(crate) session: SessionId,
    pub(crate) name: Option<SessionName>,
    pub(crate) ending: ChildEnding,
}

/// Why a run refused a reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The run has begun to end.
    Ending,
    /// The run has [`DETACHED_CHILDREN_MAX`] children.
    Full,
}

/// The detached children of one headless run.
#[derive(Debug)]
pub(crate) struct Children {
    state: Mutex<State>,
    /// Counts the changes of `state`, so a waiter wakes at each.
    changes: watch::Sender<u64>,
    /// Cancelled when the run closes its children's links.
    links: CancelToken,
}

#[derive(Debug, Default)]
struct State {
    ending: bool,
    next_key: u64,
    /// Counts the outcomes kept, which orders them.
    kept: u64,
    children: Vec<Child>,
}

#[derive(Debug)]
struct Child {
    key: u64,
    session: Option<(SessionId, Option<SessionName>)>,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    /// The child has not ended, or its link has not said so.
    Running,
    /// The child's outcome waits for the agent; the number orders the outcomes kept.
    Kept(u64, ChildEnding),
    /// The outcome is being handed to the harness.
    Taken,
}

impl Children {
    /// Makes the children of a run whose links end when `links` is cancelled.
    pub(crate) fn new(links: CancelToken) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            changes: watch::Sender::new(0),
            links,
        })
    }

    /// Reserves a place for the child whose run is `child_run`.
    pub(crate) fn reserve(self: &Arc<Self>, child_run: RunId) -> Result<Reservation, Refusal> {
        let key = self.change(|state| {
            if state.ending {
                return Err(Refusal::Ending);
            }
            if state.children.len() >= DETACHED_CHILDREN_MAX {
                return Err(Refusal::Full);
            }
            let key = state.next_key;
            state.next_key += 1;
            state.children.push(Child {
                key,
                session: None,
                stage: Stage::Running,
            });
            Ok(key)
        })?;
        Ok(Reservation {
            children: Arc::clone(self),
            key,
            child_run,
            session: None,
            committed: false,
        })
    }

    /// Whether a child counts, its outcome kept or not.
    pub(crate) fn holds(&self) -> bool {
        !self.lock().children.is_empty()
    }

    /// Marks the run ending when no child counts, and says whether it did. Once the run is
    /// ending, every reservation is refused.
    pub(crate) fn try_end(&self) -> bool {
        self.change(|state| {
            let empty = state.children.is_empty();
            state.ending |= empty;
            empty
        })
    }

    /// Marks the run ending and closes its children's links.
    pub(crate) fn close(&self) {
        self.change(|state| state.ending = true);
        self.links.cancel();
    }

    /// The token that closes the children's links.
    pub(crate) fn links(&self) -> &CancelToken {
        &self.links
    }

    /// Takes the outcomes kept, in the order kept. Their children count until the delivery is
    /// dropped, which the caller does once the harness answered the message that hands them over.
    pub(crate) fn take_outcomes(self: &Arc<Self>) -> Delivery {
        let mut taken: Vec<(u64, u64, ChildOutcome)> = Vec::new();
        for child in &mut self.lock().children {
            match std::mem::replace(&mut child.stage, Stage::Taken) {
                Stage::Kept(order, ending) => {
                    let (session, name) = child
                        .session
                        .clone()
                        .expect("a kept outcome's child is bound");
                    let outcome = ChildOutcome {
                        session,
                        name,
                        ending,
                    };
                    taken.push((order, child.key, outcome));
                }
                other => child.stage = other,
            }
        }
        // Only a take that took something changes the children, so a waiter that takes at each
        // change does not wake itself.
        if !taken.is_empty() {
            self.notify();
        }
        taken.sort_by_key(|(order, ..)| *order);
        let (keys, outcomes) = taken
            .into_iter()
            .map(|(_, key, outcome)| (key, outcome))
            .unzip();
        Delivery {
            children: Arc::clone(self),
            keys,
            outcomes,
        }
    }

    /// A receiver whose value changes at every change of the children.
    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("the children's lock is not poisoned")
    }

    /// Applies `f` to the state and tells the waiters.
    fn change<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let value = f(&mut self.lock());
        self.notify();
        value
    }

    /// Tells the waiters that the state changed.
    fn notify(&self) {
        self.changes
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    fn remove(&self, keys: &[u64]) {
        self.change(|state| state.children.retain(|child| !keys.contains(&child.key)));
    }
}

/// Outcomes taken to be handed to the harness; their children count until it is dropped.
#[derive(Debug)]
pub(crate) struct Delivery {
    children: Arc<Children>,
    keys: Vec<u64>,
    outcomes: Vec<ChildOutcome>,
}

impl Delivery {
    /// The outcomes, in the order kept.
    pub(crate) fn outcomes(&self) -> &[ChildOutcome] {
        &self.outcomes
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if !self.keys.is_empty() {
            self.children.remove(&self.keys);
        }
    }
}

/// A child's place among a run's children, held by the child's link.
#[derive(Debug)]
pub(crate) struct Reservation {
    children: Arc<Children>,
    key: u64,
    child_run: RunId,
    session: Option<SessionId>,
    committed: bool,
}

impl Reservation {
    /// The child's run, whose harness the parent's owner may stop when the link ends.
    pub(crate) fn child_run(&self) -> RunId {
        self.child_run
    }

    /// The token that closes the link.
    pub(crate) fn links(&self) -> &CancelToken {
        self.children.links()
    }

    /// Names the child's session.
    pub(crate) fn bind(&mut self, session: SessionId, name: Option<SessionName>) {
        let key = self.key;
        self.children.change(|state| {
            if let Some(child) = state.children.iter_mut().find(|child| child.key == key) {
                child.session = Some((session, name));
            }
        });
        self.session = Some(session);
    }

    /// The child's session, once bound.
    pub(crate) fn bound(&self) -> Option<SessionId> {
        self.session
    }

    /// Keeps the child's ending for the agent; the child counts until its outcome is handed over.
    ///
    /// # Panics
    ///
    /// When the reservation is not bound, since only a bound child is reported.
    pub(crate) fn commit(mut self, ending: ChildEnding) {
        assert!(
            self.session.is_some(),
            "the child {} committed an outcome before its bind",
            self.child_run
        );
        let key = self.key;
        self.children.change(|state| {
            let order = state.kept;
            state.kept += 1;
            if let Some(child) = state.children.iter_mut().find(|child| child.key == key) {
                child.stage = Stage::Kept(order, ending);
            }
        });
        self.committed = true;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.committed {
            self.children.remove(&[self.key]);
        }
    }
}

/// Cuts `text` to at most [`OUTCOME_TEXT_MAX`] bytes at the last character boundary within them,
/// and gives the whole text's length in bytes.
pub(crate) fn cut_text(text: &str) -> (String, u64) {
    let cut = text.floor_char_boundary(OUTCOME_TEXT_MAX);
    (text[..cut].to_owned(), byte_len(text))
}

/// The length of `text` in bytes, as the link carries it.
fn byte_len(text: &str) -> u64 {
    u64::try_from(text.len()).unwrap_or(u64::MAX)
}

/// The message that hands `outcomes` to the agent, in the order given.
pub(crate) fn outcome_message(outcomes: &[ChildOutcome]) -> String {
    let mut message = format!("{HEADER}\n");
    for outcome in outcomes {
        let ending = &outcome.ending;
        let _ = write!(message, "\n- {}", outcome.session);
        if let Some(name) = &outcome.name {
            let _ = write!(message, " ({name})");
        }
        let _ = write!(message, ": {}, ", ending.outcome.as_str());
        match ending.exit_code {
            Some(code) => {
                let _ = write!(message, "exit code {code}");
            }
            None => message.push_str("no exit code"),
        }
        let text = ending.text.as_deref().unwrap_or_default();
        for line in text.lines() {
            let _ = write!(message, "\n  > {line}");
        }
        if ending.text_bytes > byte_len(text) {
            let _ = write!(
                message,
                "\n  > [cut after {} of {} bytes]",
                text.len(),
                ending.text_bytes
            );
        }
    }
    message
}

#[cfg(test)]
mod tests;
