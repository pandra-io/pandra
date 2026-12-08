//! The control socket's methods for a TUI run: its harness's hooks report the conversations it
//! starts and ask whether a turn may reach the model, and the run's task answers.

use pandra_protocol::{
    ControlFailure, ControlMethod, ControlRequest, ControlResponse, RequestKey, ResponseEnvelope,
    RunId, SessionId, TuiSource, TuiTurn,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::{ControlClient, ControlError, REQUEST_TIMEOUT, mismatched, run_not_found};
use crate::run::registry::RunRegistry;

/// The methods a server answers after `hello` while one of its runs is a TUI's.
pub(in crate::run) const TUI_METHODS: [ControlMethod; 2] =
    [ControlMethod::TuiSessionStart, ControlMethod::TuiTurnCheck];

/// The parameters of a TUI method, for the run it named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiRequest {
    /// `tui_session_start`: the harness started or switched to a conversation.
    SessionStart {
        /// The harness's ID of the conversation, which is untrusted text.
        native_id: String,
        /// How the conversation began.
        source: TuiSource,
        /// Where the harness says it keeps the conversation, which is untrusted text.
        transcript_path: Option<String>,
    },
    /// `tui_turn_check`: the harness asks whether a turn of a conversation may reach the model.
    TurnCheck {
        /// The harness's ID of the conversation, which is untrusted text.
        native_id: String,
    },
}

/// A TUI method on its way to the run's task, with where its answer goes.
#[derive(Debug)]
pub struct TuiCall {
    /// What the hook asked.
    pub request: TuiRequest,
    /// The answer, which the server sends back to the hook.
    pub answer: oneshot::Sender<Result<ControlResponse, ControlFailure>>,
}

/// Where the server sends a TUI run's methods: the run's task reads them one at a time, so it
/// alone changes the run.
pub type TuiHandler = mpsc::Sender<TuiCall>;

/// Hands `request` to the task of the TUI run `run` and waits at most [`REQUEST_TIMEOUT`] for
/// its answer, so a run that does not answer holds no connection longer than a client waits:
/// `run_not_found` when this owner has no such run, the run is not a TUI's, or it does not
/// answer.
pub(in crate::run) async fn call_tui(
    id: Option<RequestKey>,
    run: &RunId,
    request: TuiRequest,
    registry: &RunRegistry,
) -> ResponseEnvelope {
    let Some(handler) = registry.get(run).and_then(|control| control.tui_handler()) else {
        return run_not_found(id, run);
    };
    let asked = async {
        let (answer, answered) = oneshot::channel();
        handler.send(TuiCall { request, answer }).await.ok()?;
        answered.await.ok()
    };
    match timeout(REQUEST_TIMEOUT, asked).await {
        Ok(Some(outcome)) => ResponseEnvelope { id, outcome },
        Ok(None) | Err(_) => run_not_found(id, run),
    }
}

impl ControlClient {
    /// Reports to the owner of the TUI run `run` that its harness started or switched to the
    /// conversation `native_id`, which began as `source`, waiting at most 10 seconds for the
    /// session the owner made it.
    ///
    /// # Errors
    ///
    /// [`ControlError::RunNotFound`] when the owner has no such TUI run, [`ControlError::Protocol`]
    /// when it refuses the report, and the errors of a request as for [`connect`](Self::connect).
    pub async fn tui_session_start(
        &mut self,
        run: &RunId,
        native_id: &str,
        source: TuiSource,
        transcript_path: Option<&str>,
    ) -> Result<SessionId, ControlError> {
        let request = ControlRequest::TuiSessionStart {
            run_id: *run,
            native_id: native_id.to_owned(),
            source,
            transcript_path: transcript_path.map(str::to_owned),
        };
        match self.request(request).await? {
            ControlResponse::TuiSessionStarted { session_id } => Ok(session_id),
            _ => Err(mismatched()),
        }
    }

    /// Asks the owner of the TUI run `run` whether a turn of the conversation `native_id` may
    /// reach the model, waiting at most 10 seconds.
    ///
    /// # Errors
    ///
    /// As for [`tui_session_start`](Self::tui_session_start).
    pub async fn tui_turn_check(
        &mut self,
        run: &RunId,
        native_id: &str,
    ) -> Result<TuiTurn, ControlError> {
        let request = ControlRequest::TuiTurnCheck {
            run_id: *run,
            native_id: native_id.to_owned(),
        };
        match self.request(request).await? {
            ControlResponse::TuiTurn(turn) => Ok(turn),
            _ => Err(mismatched()),
        }
    }
}
