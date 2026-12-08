//! The link between a detached child's owner and the owner of its parent run: a connection to the
//! parent's control socket that reserves the child's place, names its session, and reports how it
//! ended.
//!
//! What the parent's owner reads from a link is untrusted, like every line of its socket: a link
//! holds at most one place, takes one bind and one outcome, and its text is cut to
//! [`OUTCOME_TEXT_MAX`](super::children::OUTCOME_TEXT_MAX) bytes before it is kept.

use std::path::Path;
use std::time::Duration;

use pandra_fs::{CancelToken, Dirs};
use pandra_protocol::{
    ControlErrorCode, ControlFailure, ControlRequest, ControlResponse, ErrorCode,
    MAX_CONTROL_MESSAGE_BYTES, RequestEnvelope, RequestKey, ResponseEnvelope, RunId, RunState,
    SessionId, SessionName,
};
use pandra_state::Sessions;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::children::{ChildEnding, DETACHED_CHILDREN_MAX, Refusal, Reservation, cut_text};
use super::control::error::ControlError;
use super::control::{ControlClient, IDLE_TIMEOUT, Message, failed, mismatched, read_message};
use super::registry::RunRegistry;
use super::sandbox::{into_error, sandboxed};
use crate::session::{owner_socket, stop_reserved_leftover};
use crate::{Context, OpError};

/// How long the parent's owner tries a dead child's session lock before it leaves the child's
/// harness alone.
pub(super) const LINK_LOCK_WAIT: Duration = Duration::from_secs(5);

/// Reserves a place for the child run `child_run` among the children of the run `parent`, from
/// what this owner knows of the run itself.
///
/// # Errors
///
/// `run_not_found` when this owner has no such run, or it is stopping or ending; `not_headless`
/// for a TUI run or an ACP endpoint, which has no children; `limit_reached` when the run has
/// [`DETACHED_CHILDREN_MAX`] children.
pub(super) fn admit(
    registry: &RunRegistry,
    parent: &RunId,
    child_run: RunId,
) -> Result<Reservation, ControlFailure> {
    let refuse = |code, message| Err(ControlFailure::new(code, message));
    let Some(control) = registry.get(parent) else {
        return refuse(
            ControlErrorCode::RunNotFound,
            format!("this owner has no run {parent}"),
        );
    };
    if control.state() == RunState::Stopping {
        return refuse(
            ControlErrorCode::RunNotFound,
            format!("the run {parent} is stopping"),
        );
    }
    let Some(children) = control.children() else {
        return refuse(
            ControlErrorCode::NotHeadless,
            format!("the run {parent} is not headless, so it can have no detached children"),
        );
    };
    children.reserve(child_run).or_else(|refusal| match refusal {
        Refusal::Ending => refuse(
            ControlErrorCode::RunNotFound,
            format!("the run {parent} is ending"),
        ),
        Refusal::Full => refuse(
            ControlErrorCode::LimitReached,
            format!(
                "the run {parent} already has {DETACHED_CHILDREN_MAX} detached children, the most it can have at once"
            ),
        ),
    })
}

/// What a link sent next.
enum Next {
    /// A request of the link.
    Request(RequestEnvelope),
    /// Something the link may not send, answered with `invalid_request` before the link closes.
    Invalid(Option<RequestKey>, String),
    /// The child's side ended the link.
    Ended,
    /// The run closed its children's links.
    Closed,
}

/// Serves the link of `reservation` until it ends: one `link_bind`, then one `link_outcome`,
/// which keeps the child's ending for the run's agent. Reads wait without a time limit, since a
/// child may run for hours, and each line is held to the socket's bound; each answer is written
/// within [`IDLE_TIMEOUT`]. When the run closes its links, the connection is dropped at once.
///
/// When the child's side ends the link after its bind and before its outcome, the child's owner
/// died, so the harness its run `child_run` left in the bound session is stopped once that
/// session's lock is free, trying it for `lock_wait`, and the child is reported `interrupted`.
/// A link that ends before its bind gives up its place unreported.
pub(super) async fn serve_link(
    mut reader: BufReader<OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
    mut reservation: Reservation,
    dirs: Dirs,
    lock_wait: Duration,
) {
    let links = reservation.links().clone();
    let id = loop {
        let (id, response) = match next(&links, &mut reader).await {
            Next::Request(RequestEnvelope {
                id,
                request: ControlRequest::LinkBind { session_id, name },
            }) if reservation.bound().is_none() => {
                reservation.bind(session_id, name);
                (id, ControlResponse::LinkBound {})
            }
            Next::Request(RequestEnvelope {
                id,
                request:
                    ControlRequest::LinkOutcome {
                        outcome,
                        exit_code,
                        text,
                        text_bytes,
                    },
            }) if reservation.bound().is_some() => {
                let (text, received) = text.as_deref().map(cut_text).unzip();
                let ending = ChildEnding {
                    outcome,
                    exit_code,
                    text,
                    text_bytes: text_bytes.max(received.unwrap_or_default()),
                };
                reservation.commit(ending);
                break id;
            }
            Next::Request(envelope) => {
                let message = format!(
                    "a link takes one link_bind, then one link_outcome, not {}",
                    envelope.request.method().as_str()
                );
                let refusal = failed(Some(envelope.id), ControlErrorCode::InvalidRequest, message);
                reply(&links, &mut writer, &refusal.to_line()).await;
                return ended((reader, writer), reservation, &dirs, lock_wait).await;
            }
            Next::Invalid(id, message) => {
                let refusal = failed(id, ControlErrorCode::InvalidRequest, message);
                reply(&links, &mut writer, &refusal.to_line()).await;
                return ended((reader, writer), reservation, &dirs, lock_wait).await;
            }
            Next::Ended => return ended((reader, writer), reservation, &dirs, lock_wait).await,
            Next::Closed => return,
        };
        let answer = ResponseEnvelope {
            id: Some(id),
            outcome: Ok(response),
        };
        if !reply(&links, &mut writer, &answer.to_line()).await {
            return ended((reader, writer), reservation, &dirs, lock_wait).await;
        }
    };
    let kept = ResponseEnvelope {
        id: Some(id),
        outcome: Ok(ControlResponse::LinkKept {}),
    };
    reply(&links, &mut writer, &kept.to_line()).await;
}

/// Writes `line` to a link within [`IDLE_TIMEOUT`], unless the run closes its links first, and
/// says whether it was written.
pub(super) async fn reply(links: &CancelToken, writer: &mut OwnedWriteHalf, line: &[u8]) -> bool {
    tokio::select! {
        biased;
        () = links.cancelled() => false,
        sent = timeout(IDLE_TIMEOUT, writer.write_all(line)) => matches!(sent, Ok(Ok(()))),
    }
}

/// Reads the next message of a link, unless the run closes its links first.
async fn next(links: &CancelToken, reader: &mut BufReader<OwnedReadHalf>) -> Next {
    let message = tokio::select! {
        biased;
        () = links.cancelled() => return Next::Closed,
        message = read_message(reader) => message,
    };
    // A message read as the links closed is not handled.
    if links.is_cancelled() {
        return Next::Closed;
    }
    match message {
        Ok(Message::Line(line)) => match RequestEnvelope::parse(&line) {
            Ok(envelope) => Next::Request(envelope),
            Err(error) => Next::Invalid(error.id, error.failure.message),
        },
        Ok(Message::TooLong) => Next::Invalid(
            None,
            format!("a message is longer than {MAX_CONTROL_MESSAGE_BYTES} bytes"),
        ),
        Ok(Message::End) | Err(_) => Next::Ended,
    }
}

/// Ends a link whose outcome never came: unless the run closed its links, as it does when it
/// ends, a bound child is reported `interrupted` after the harness its dead owner left is
/// stopped. The connection closes once that is done, so the other side learns that the owner
/// handled the end, or at once when the run closes its links meanwhile, while a stop already
/// begun goes on.
async fn ended(
    connection: (BufReader<OwnedReadHalf>, OwnedWriteHalf),
    reservation: Reservation,
    dirs: &Dirs,
    lock_wait: Duration,
) {
    let links = reservation.links().clone();
    let Some(session) = reservation.bound().filter(|_| !links.is_cancelled()) else {
        return;
    };
    let child_run = reservation.child_run();
    let stop = stop_reserved_leftover(dirs, &session, &child_run, lock_wait);
    tokio::pin!(stop);
    tokio::select! {
        biased;
        _ = &mut stop => {}
        () = links.cancelled() => {
            drop(connection);
            stop.await;
            return;
        }
    }
    reservation.commit(ChildEnding::interrupted());
    drop(connection);
}

/// The message of a child refused because its parent run is not running.
const PARENT_GONE: &str = "the run that started this command is not running, so it cannot be told when a detached run ends; run it without --detach";

/// The message of a child refused because its parent run is a TUI run or an ACP endpoint.
const PARENT_NOT_HEADLESS: &str = "the run that started this command is a TUI run or an ACP endpoint, which cannot be told when a detached run ends; run it without --detach";

/// The message of a child refused because its parent run has the most children it can have.
const PARENT_FULL: &str = "the run that started this command already has 4 detached children, the most it can have at once; its agent is told when each of them ends";

impl ControlClient {
    /// Reserves a place for the child run `child` among the children of `parent`, waiting at most
    /// 10 seconds; the connection is the child's link from then on.
    ///
    /// # Errors
    ///
    /// [`ControlError::RunNotFound`], [`ControlError::NotHeadless`], and
    /// [`ControlError::LimitReached`] for the owner's refusals, and the errors of a request.
    pub(crate) async fn reserve(
        &mut self,
        parent: &RunId,
        child: &RunId,
    ) -> Result<(), ControlError> {
        let request = ControlRequest::LinkReserve {
            run_id: *parent,
            child_run_id: *child,
        };
        match self.request(request).await? {
            ControlResponse::LinkReserved {} => Ok(()),
            _ => Err(mismatched()),
        }
    }

    /// Names the child's session to the parent's owner, waiting at most 10 seconds.
    ///
    /// # Errors
    ///
    /// The errors of a request.
    pub(crate) async fn bind(
        &mut self,
        session: &SessionId,
        name: Option<&SessionName>,
    ) -> Result<(), ControlError> {
        let request = ControlRequest::LinkBind {
            session_id: *session,
            name: name.cloned(),
        };
        match self.request(request).await? {
            ControlResponse::LinkBound {} => Ok(()),
            _ => Err(mismatched()),
        }
    }

    /// Reports how the child ended, and waits without a time limit until the parent's owner keeps
    /// it, since that owner may be busy.
    ///
    /// # Errors
    ///
    /// [`ControlError::Unreachable`] at the end of the connection, and the errors of a request.
    pub(crate) async fn keep_outcome(&mut self, ending: &ChildEnding) -> Result<(), ControlError> {
        let request = ControlRequest::LinkOutcome {
            outcome: ending.outcome,
            exit_code: ending.exit_code,
            text: ending.text.clone(),
            text_bytes: ending.text_bytes,
        };
        match self.call(request, None).await? {
            ControlResponse::LinkKept {} => Ok(()),
            _ => Err(mismatched()),
        }
    }

    /// Returns once the parent's owner closes the connection, or sends anything it was not asked.
    pub(crate) async fn closed(&mut self) {
        let _ = read_message(&mut self.reader).await;
    }
}

/// The child's link to the owner of its parent run, served by a task of its own, which interrupts
/// the child's run when the link ends before the child's outcome is sent.
#[derive(Debug)]
pub(super) struct ParentLink {
    commands: mpsc::Sender<LinkCommand>,
    task: JoinHandle<()>,
}

/// What the child's run asks of its link.
#[derive(Debug)]
enum LinkCommand {
    /// Names the child's session; the answer says whether the parent's owner took it.
    Bind {
        session: SessionId,
        name: Option<SessionName>,
        answer: oneshot::Sender<bool>,
    },
    /// Sends the child's outcome, after a bind that succeeded, and ends the link once the
    /// parent's owner kept it.
    Finish(ChildEnding),
}

/// Reserves a place for the run `child_run` among the children of the run `parent`, when the
/// context detaches its run and `parent` is set: the parent's owner is reached through the
/// socket its run record names, and its answer decides. A context that does not detach, or has
/// no parent, gets `None`.
///
/// # Errors
///
/// `harness_sandboxed` when a sandbox refuses the socket; `parent_run_not_found` when the parent's
/// owner cannot be reached, its record names no socket, or it has no such running run;
/// `nested_mode_unsupported` for a TUI run or an ACP endpoint; and `detached_children_exceeded`
/// when the parent has the most children it can have.
pub(super) async fn reserve_place(
    cx: &Context,
    parent: Option<RunId>,
    child_run: &RunId,
    fallback_root: &Path,
) -> Result<Option<ParentLink>, OpError> {
    let (Some(_), Some(parent)) = (cx.detacher(), parent) else {
        return Ok(None);
    };
    let gone = || OpError::new(ErrorCode::ParentRunNotFound, PARENT_GONE);
    let sessions = Sessions::open(cx.dirs())?;
    let socket = owner_socket(&sessions, &parent, fallback_root).map_err(|_| gone())?;
    let mut client = match ControlClient::connect(&socket).await {
        Ok(client) => client,
        Err(ControlError::Unreachable { source }) => {
            return Err(
                sandboxed(cx, &source, &socket, Some("connect")).map_or_else(gone, into_error)
            );
        }
        Err(_) => return Err(gone()),
    };
    match client.reserve(&parent, child_run).await {
        Ok(()) => Ok(Some(ParentLink::start(client, cx.cancel().clone()))),
        Err(ControlError::NotHeadless) => Err(OpError::new(
            ErrorCode::NestedModeUnsupported,
            PARENT_NOT_HEADLESS,
        )),
        Err(ControlError::LimitReached) => Err(OpError::new(
            ErrorCode::DetachedChildrenExceeded,
            PARENT_FULL,
        )),
        Err(_) => Err(gone()),
    }
}

impl ParentLink {
    /// Serves the link of `client` on a task of its own, which cancels `run` when the link ends
    /// before the child's outcome is sent.
    fn start(client: ControlClient, run: CancelToken) -> Self {
        let (commands, received) = mpsc::channel(1);
        let task = tokio::spawn(own_link(client, received, run));
        Self { commands, task }
    }

    /// Names the child's session to the parent's owner.
    ///
    /// # Errors
    ///
    /// `interrupted` when the link has ended, which has interrupted the run too.
    pub(super) async fn bind(
        &self,
        session: &SessionId,
        name: Option<&SessionName>,
    ) -> Result<(), OpError> {
        let (answer, answered) = oneshot::channel();
        let command = LinkCommand::Bind {
            session: *session,
            name: name.cloned(),
            answer,
        };
        if self.commands.send(command).await.is_ok() && answered.await == Ok(true) {
            return Ok(());
        }
        Err(OpError::new(
            ErrorCode::Interrupted,
            "the run that started this command has ended",
        ))
    }

    /// Sends the child's outcome when the bind succeeded, and returns once the parent's owner kept
    /// it or the link ended.
    pub(super) async fn finish(self, ending: ChildEnding) {
        // A link that ended has no task left to take it.
        let _ = self.commands.send(LinkCommand::Finish(ending)).await;
        let _ = self.task.await;
    }
}

/// Serves the child's side of a link: the commands of its run, and the end of the connection,
/// which cancels `run` until the outcome is being sent.
async fn own_link(
    mut client: ControlClient,
    mut commands: mpsc::Receiver<LinkCommand>,
    run: CancelToken,
) {
    let mut bound = false;
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(LinkCommand::Bind { session, name, answer }) => {
                    bound = client.bind(&session, name.as_ref()).await.is_ok();
                    let _ = answer.send(bound);
                    if !bound {
                        run.cancel();
                        return;
                    }
                }
                Some(LinkCommand::Finish(ending)) => {
                    if bound {
                        let _ = client.keep_outcome(&ending).await;
                    }
                    return;
                }
                // The run ended without finishing, so the link ends with it.
                None => return,
            },
            () = client.closed() => {
                run.cancel();
                return;
            }
        }
    }
}
