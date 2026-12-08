//! The host's end of a TUI run's hook socket in a VM: the guest's hooks reach their run through a
//! forward of the run's SSH connection, from the guest's control socket path to this socket.
//!
//! The guest is not trusted, so the socket serves only what the hooks need: `hello`, then the two
//! reports of conversation switches, `tui_session_start` and `tui_turn_check`, and only for the
//! run it was made for. Everything else is refused and the run goes on. It bounds what a client
//! can make the owner hold as the control socket does: the size of a message, the number of
//! connections, and how long a connection may wait.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_fs::FsError;
use pandra_protocol::{
    ControlErrorCode, ControlRequest, ControlResponse, MAX_CONTROL_MESSAGE_BYTES, RequestEnvelope,
    ResponseEnvelope, RunId,
};
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{self, timeout};

use crate::OpError;
use crate::run::RunOwner;
use crate::run::control::tui::{TUI_METHODS, TuiRequest, call_tui};
use crate::run::control::{
    ACCEPT_RETRY_DELAY, IDLE_TIMEOUT, MAX_CONNECTIONS, Message, choose, failed, read_message,
    unsupported,
};
use crate::run::ownership::PANDRA_VERSION;
use crate::run::registry::RunRegistry;

/// The extension of the hook socket, which replaces the owner's control socket's `.sock`.
pub(crate) const HOOKS_EXTENSION: &str = "hooks";

/// The host's end of a TUI run's forwarded hook socket, served on a task until dropped, which
/// ends every connection and removes the file.
#[derive(Debug)]
pub(crate) struct HookSocket {
    path: PathBuf,
    task: AbortHandle,
}

impl Drop for HookSocket {
    fn drop(&mut self) {
        self.task.abort();
        // Best effort: a socket left behind only takes up a name beside a control socket whose
        // name is chosen at random.
        let _ = fs::remove_file(&self.path);
    }
}

/// The control socket's path with `.hooks` for `.sock`: it fits a socket path's limit, as `.tui`
/// does.
pub(crate) fn hook_socket_path(control: &Path) -> PathBuf {
    control.with_extension(HOOKS_EXTENSION)
}

/// Binds `hook_socket_path(owner.socket_path())` and serves the run `run` of `owner` on it.
///
/// # Errors
///
/// `io_error` when the socket cannot be bound.
///
/// # Panics
///
/// When `owner` has no run `run`, or outside a tokio runtime.
pub(crate) fn hook_socket(owner: &RunOwner, run: &RunId) -> Result<HookSocket, OpError> {
    let control = owner.registry().get(run).expect("the owner serves the run");
    // A registry of this one run, so another run's ID is not found by the code that answers it
    // on the control socket.
    let registry = RunRegistry::new();
    registry.insert(control);
    let path = hook_socket_path(owner.socket_path());
    let listener = UnixListener::bind(&path).map_err(|source| FsError::Io {
        operation: "listen on the hook socket",
        path: path.clone(),
        source,
    })?;
    let task = tokio::spawn(serve(listener, registry)).abort_handle();
    Ok(HookSocket { path, task })
}

/// Accepts connections and serves each on a task of its own, at most [`MAX_CONNECTIONS`] at
/// once; the connection tasks belong to this one, so they end with it.
async fn serve(listener: UnixListener, registry: Arc<RunRegistry>) -> ! {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        let accepted = listener.accept().await;
        while connections.try_join_next().is_some() {}
        match accepted {
            Ok((stream, _)) => {
                // Refused without a permit: dropping it closes it, so the client reads the end of
                // the stream.
                if let Ok(permit) = Arc::clone(&permits).try_acquire_owned() {
                    connections.spawn(serve_connection(stream, permit, Arc::clone(&registry)));
                }
            }
            Err(_) => time::sleep(ACCEPT_RETRY_DELAY).await,
        }
    }
}

/// Answers the messages of one connection until it ends, fails, waits too long, or breaks a rule
/// that closes it.
async fn serve_connection(
    stream: UnixStream,
    _permit: OwnedSemaphorePermit,
    registry: Arc<RunRegistry>,
) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut greeted = false;
    loop {
        let Ok(Ok(message)) = timeout(IDLE_TIMEOUT, read_message(&mut reader)).await else {
            return;
        };
        let (response, close) = match message {
            Message::Line(line) => answer(&line, &mut greeted, &registry).await,
            Message::TooLong => (
                failed(
                    None,
                    ControlErrorCode::InvalidRequest,
                    format!("a message is longer than {MAX_CONTROL_MESSAGE_BYTES} bytes"),
                ),
                true,
            ),
            Message::End => return,
        };
        let mut line = response.to_line();
        let mut close = close;
        // An answer echoes its request's ID, which can make it longer than a client reads.
        if line.len() > MAX_CONTROL_MESSAGE_BYTES {
            let message = "the answer would not fit one message with its ID".to_owned();
            line = failed(None, ControlErrorCode::InvalidRequest, message).to_line();
            close = true;
        }
        let sent = matches!(
            timeout(IDLE_TIMEOUT, write.write_all(&line)).await,
            Ok(Ok(()))
        );
        if !sent || close {
            return;
        }
    }
}

/// Answers the message `line` of a connection that is `greeted` or not, and says whether the
/// connection closes: before `hello` succeeds, any other message, or a `hello` with no common
/// version, closes it.
async fn answer(
    line: &[u8],
    greeted: &mut bool,
    registry: &RunRegistry,
) -> (ResponseEnvelope, bool) {
    let envelope = match RequestEnvelope::parse(line) {
        Ok(envelope) => envelope,
        Err(error) => {
            let response = ResponseEnvelope {
                id: error.id,
                outcome: Err(error.failure),
            };
            return (response, !*greeted);
        }
    };
    let id = Some(envelope.id);
    if !*greeted {
        let ControlRequest::Hello { protocol, .. } = envelope.request else {
            let message = "the first request must be hello".to_owned();
            return (failed(id, ControlErrorCode::InvalidRequest, message), true);
        };
        let Some(version) = choose(protocol) else {
            return (unsupported(id, protocol), true);
        };
        *greeted = true;
        let response = ResponseEnvelope {
            id,
            outcome: Ok(ControlResponse::Hello {
                protocol: version,
                pandra_version: PANDRA_VERSION.to_owned(),
                methods: TUI_METHODS
                    .iter()
                    .map(|method| method.as_str().to_owned())
                    .collect(),
            }),
        };
        return (response, false);
    }
    let response = match envelope.request {
        ControlRequest::TuiSessionStart {
            run_id,
            native_id,
            source,
            transcript_path,
        } => {
            let request = TuiRequest::SessionStart {
                native_id,
                source,
                transcript_path,
            };
            call_tui(id, &run_id, request, registry).await
        }
        ControlRequest::TuiTurnCheck { run_id, native_id } => {
            let request = TuiRequest::TurnCheck { native_id };
            call_tui(id, &run_id, request, registry).await
        }
        ControlRequest::Hello { .. } => failed(
            id,
            ControlErrorCode::InvalidRequest,
            "the connection already said hello".to_owned(),
        ),
        // Every other method, also one added later, until it is placed above.
        other => failed(
            id,
            ControlErrorCode::MethodNotFound,
            format!(
                "{} is not served on a run's hook socket",
                other.method().as_str()
            ),
        ),
    };
    (response, false)
}

#[cfg(test)]
mod tests;
