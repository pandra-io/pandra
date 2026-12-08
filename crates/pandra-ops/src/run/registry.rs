//! The live runs of one process, which its control socket serves.
//!
//! A run's control is what other processes reach through the socket while the run lives: its
//! status, a way to ask it to stop, and, for a TUI run, the channel its harness's reports reach it
//! by. The run itself stays with the operation that drives it; the control shares only what the
//! socket needs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pandra_fs::CancelToken;
use pandra_protocol::{RunId, RunState, RunStatus, SessionId};

use super::children::Children;
use super::control::tui::TuiHandler;
use super::message::MessageSender;
use crate::policy::PolicyHandler;

/// The live runs of this process, by run ID.
#[derive(Debug, Default)]
pub struct RunRegistry {
    runs: Mutex<HashMap<RunId, Arc<RunControl>>>,
}

impl RunRegistry {
    /// An empty registry, shared by the owner of the runs and their control socket.
    pub fn new() -> Arc<RunRegistry> {
        Arc::new(Self::default())
    }

    /// The control of the live run `id`, or `None` when this process has no such run.
    pub fn get(&self, id: &RunId) -> Option<Arc<RunControl>> {
        lock(&self.runs).get(id).map(Arc::clone)
    }

    /// Adds the control of a run that started.
    pub(crate) fn insert(&self, control: Arc<RunControl>) {
        lock(&self.runs).insert(control.id, control);
    }

    /// Removes the run `id`, which ended.
    pub(crate) fn remove(&self, id: &RunId) {
        lock(&self.runs).remove(id);
    }

    /// Whether a run of this process answers the TUI methods.
    pub(crate) fn serves_tui(&self) -> bool {
        lock(&self.runs)
            .values()
            .any(|control| lock(&control.tui).is_some())
    }

    /// Whether a run of this process answers the policy methods: a run whose VM booted.
    pub(crate) fn serves_policy(&self) -> bool {
        lock(&self.runs)
            .values()
            .any(|control| lock(&control.policy).is_some())
    }
}

/// What other processes can see of a live run and ask of it.
#[derive(Debug)]
pub struct RunControl {
    id: RunId,
    stop: CancelToken,
    sessions: Mutex<TakenSessions>,
    /// Where the TUI methods for the run go; `None` for a run that is not a TUI's.
    tui: Mutex<Option<TuiHandler>>,
    /// Where the policy methods for the run go; `None` for a run without a VM, or whose VM has
    /// not booted.
    policy: Mutex<Option<PolicyHandler>>,
    /// Where messages for the run go, with their permits; `None` for a run that is not headless.
    messages: Option<MessageSender>,
    /// The run's detached children; `None` for a run that is not headless.
    children: Option<Arc<Children>>,
}

/// The sessions a live run works with.
#[derive(Debug, Default)]
struct TakenSessions {
    /// The session it works on now.
    active: Option<SessionId>,
    /// The sessions it created or activated, in the order it took them.
    taken: Vec<SessionId>,
}

impl RunControl {
    /// The control of the run `id`, which `stop` stops.
    pub(crate) fn new(id: RunId, stop: CancelToken) -> Self {
        Self {
            id,
            stop,
            sessions: Mutex::default(),
            tui: Mutex::default(),
            policy: Mutex::default(),
            messages: None,
            children: None,
        }
    }

    /// The control of a headless run, whose messages go to `messages` and whose detached children
    /// are `children`.
    pub(crate) fn with_messages(self, messages: MessageSender, children: Arc<Children>) -> Self {
        Self {
            messages: Some(messages),
            children: Some(children),
            ..self
        }
    }

    /// The run's detached children; `None` for a run that is not headless, which has none.
    pub(crate) fn children(&self) -> Option<&Arc<Children>> {
        self.children.as_ref()
    }

    /// Where messages for the run go, and the permits each one takes; `None` for a run that is
    /// not headless, which takes no message.
    pub(crate) fn messages(&self) -> Option<MessageSender> {
        self.messages.clone()
    }

    /// The run.
    pub fn id(&self) -> &RunId {
        &self.id
    }

    /// Whether the run is working or stopping, and its sessions.
    pub fn status(&self) -> RunStatus {
        let sessions = lock(&self.sessions);
        RunStatus {
            run_id: self.id,
            state: self.state(),
            active_session: sessions.active,
            sessions: sessions.taken.clone(),
        }
    }

    /// Asks the run to stop by cancelling its [`stop_token`](Self::stop_token); asking again
    /// changes nothing. The run is stopping from then on.
    pub fn request_stop(&self) -> RunState {
        self.stop.cancel();
        RunState::Stopping
    }

    /// The token the run's driver watches. It is a child of the operation's token, so an
    /// interrupt of the process stops the run as a request through the socket does.
    pub fn stop_token(&self) -> &CancelToken {
        &self.stop
    }

    /// Records the session the run works on now.
    pub fn set_active(&self, session: Option<SessionId>) {
        lock(&self.sessions).active = session;
    }

    /// Sends the TUI methods that name this run to `handler`, whose receiver the run's task reads:
    /// the run alone changes the run.
    pub fn set_tui_handler(&self, handler: TuiHandler) {
        *lock(&self.tui) = Some(handler);
    }

    /// Where the TUI methods for the run go, when it is a TUI's.
    pub(crate) fn tui_handler(&self) -> Option<TuiHandler> {
        lock(&self.tui).clone()
    }

    /// Sends the policy methods that name this run to `handler`, whose receiver the run's task
    /// reads: the run alone changes its VM's rules.
    pub(crate) fn set_policy_handler(&self, handler: PolicyHandler) {
        *lock(&self.policy) = Some(handler);
    }

    /// Where the policy methods for the run go, once its VM booted.
    pub(crate) fn policy_handler(&self) -> Option<PolicyHandler> {
        lock(&self.policy).clone()
    }

    /// Records a session the run took, by creating or activating it.
    pub(crate) fn add_session(&self, session: SessionId) {
        lock(&self.sessions).taken.push(session);
    }

    /// Whether the run is working or stopping.
    pub(crate) fn state(&self) -> RunState {
        if self.stop.is_cancelled() {
            RunState::Stopping
        } else {
            RunState::Running
        }
    }
}

/// Locks a mutex whose data stays valid even if a holder panicked: each change is one assignment
/// or push.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
