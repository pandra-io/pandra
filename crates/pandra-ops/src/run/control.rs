//! The control socket: how other processes of the user, agents included, reach the runs of an
//! owner to ask for their status or to stop them, and how the hooks of a TUI run's harness report
//! its conversations and ask whether a turn may reach the model.
//!
//! The owner serves newline-delimited JSON-RPC 2.0 on a Unix socket in a directory only the user
//! can enter. Every byte read from it is untrusted, so the server bounds what one client can make
//! it hold: the size of a message, the number of connections, and how long a connection may wait
//! between messages. A connection starts with `hello`, which agrees on a protocol version before
//! anything else is answered.

use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pandra_fs::{Dirs, FsError};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    CONTROL_PROTOCOL, ControlErrorCode, ControlFailure, ControlMethod, ControlRequest,
    ControlResponse, ErrorCode, MAX_CONTROL_MESSAGE_BYTES, MESSAGE_MAX, ProtocolRange,
    RequestEnvelope, RequestKey, ResponseEnvelope, RunId, RunState, RunStatus,
};
use pandra_state::{fallback_socket_dir, is_socket_path, socket_dir};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{self, Instant, timeout, timeout_at};

use super::children::Reservation;
use super::link::{self, LINK_LOCK_WAIT, serve_link};
use super::message::{ANSWER_WAIT, MessageWaits, SEND_WAIT, deliver};
use super::ownership::PANDRA_VERSION;
use super::registry::RunRegistry;
use super::sandbox::{into_error, sandboxed};
use crate::{Context, OpError};

pub(crate) mod error;
mod policy;
pub(crate) mod tui;

use error::ControlError;
use policy::{POLICY_METHODS, call_policy, echoed};
use tui::{TUI_METHODS, TuiRequest, call_tui};

/// The longest control socket path under the data directory, in bytes. A Unix socket's path must
/// fit in `sun_path`, 104 bytes on macOS and 108 on Linux with its final NUL; 100 leaves room.
const MAX_SOCKET_PATH_BYTES: usize = 100;

/// The mode of the fallback socket directory, which [`is_socket_path`] requires.
const FALLBACK_DIR_MODE: u32 = 0o700;

/// The random bytes that name a socket, written as 12 hex digits.
const SOCKET_NAME_BYTES: usize = 6;

/// The most connections one socket serves at once, apart from the links it admitted; one more is
/// closed as soon as it is accepted.
pub(in crate::run) const MAX_CONNECTIONS: usize = 64;

/// How long the server waits for a client's next message, or for a client to take an answer,
/// before it closes the connection.
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a client waits for the connection to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a client waits for the answer to each request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the server pauses after accepting failed, such as when the process has no file
/// descriptors left, so it does not spin while the failure lasts.
pub(in crate::run) const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// The protocol versions this Pandra speaks, as a server and as a client.
const PROTOCOLS: ProtocolRange = ProtocolRange {
    min: CONTROL_PROTOCOL,
    max: CONTROL_PROTOCOL,
};

/// The methods a server answers after `hello`.
const METHODS: [ControlMethod; 4] = [
    ControlMethod::Status,
    ControlMethod::Stop,
    ControlMethod::Send,
    ControlMethod::LinkReserve,
];

/// How much longer than the owner's own waits a client waits for the answer to `send`.
const SEND_SLACK: Duration = Duration::from_secs(5);

/// The variable that names the run owner's control socket in a TUI harness's environment, which
/// its hooks reach the run through.
pub const TUI_SOCKET_VAR: &str = "PANDRA_TUI_SOCKET";

/// Where an owner's control socket goes: `<data>/run/sock/<name>`, or, when that path is longer
/// than 100 bytes, `<fallback_root>/pandra-<uid>/<name>`. The fallback directory is created with
/// mode 0700 when it is missing and is refused unless it is a directory, not a link, owned by the
/// data directory's owner, with mode 0700. `name` is 12 lowercase hex digits and `.sock`.
///
/// Production passes [`SOCKET_FALLBACK_ROOT`](pandra_state::SOCKET_FALLBACK_ROOT); tests pass a
/// directory of their own.
///
/// # Errors
///
/// `path_invalid` when the directory cannot hold sockets or `name` is not a socket's name, and
/// `io_error` when the fallback directory cannot be created or the data directory read.
pub fn socket_path(data_dir: &Path, fallback_root: &Path, name: &str) -> Result<PathBuf, OpError> {
    let mut path = socket_dir(data_dir).join(name);
    if path.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        let dir = fallback_socket_dir(data_dir, fallback_root)?;
        match DirBuilder::new().mode(FALLBACK_DIR_MODE).create(&dir) {
            Ok(()) => {}
            // Checked below like a directory created now.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(FsError::Io {
                    operation: "create the directory",
                    path: dir,
                    source,
                }
                .into());
            }
        }
        path = dir.join(name);
    }
    if !is_socket_path(data_dir, fallback_root, &path) {
        return Err(OpError::new(
            ErrorCode::PathInvalid,
            format!(
                "{} cannot be a control socket: its directory must be a directory, not a link, owned by the data directory's owner, with mode 0700",
                Escaped(path.display())
            ),
        ));
    }
    Ok(path)
}

/// An owner's control socket, served on a task of the tokio runtime it was started in until it is
/// dropped, which also removes the socket file.
#[derive(Debug)]
pub(crate) struct ControlServer {
    path: PathBuf,
    task: AbortHandle,
}

impl ControlServer {
    /// Listens on a new socket of the data directory `data_dir` (see [`socket_path`]) and serves
    /// the runs of `registry` on it.
    ///
    /// # Errors
    ///
    /// The errors of [`socket_path`], `io_error` when the random name cannot be made or the
    /// socket cannot be bound, and `harness_sandboxed` when a sandbox refuses the bind.
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub(crate) fn start(
        cx: &Context,
        data_dir: &Path,
        fallback_root: &Path,
        registry: Arc<RunRegistry>,
        waits: MessageWaits,
    ) -> Result<Self, OpError> {
        let digits = pandra_fs::to_hex(&pandra_fs::random_bytes::<SOCKET_NAME_BYTES>()?);
        let path = socket_path(data_dir, fallback_root, &format!("{digits}.sock"))?;
        // A sandbox's seccomp filter refuses a run's socket with `EPERM`.
        let listener = UnixListener::bind(&path).map_err(|source| {
            sandboxed(cx, &source, &path, Some("bind")).map_or_else(
                || {
                    OpError::from(FsError::Io {
                        operation: "listen on the control socket",
                        path: path.clone(),
                        source,
                    })
                },
                into_error,
            )
        })?;
        let links = Links {
            dirs: cx.dirs().clone(),
            lock_wait: link_lock_wait(cx),
        };
        let task = tokio::spawn(serve(listener, registry, waits, links)).abort_handle();
        Ok(Self { path, task })
    }

    /// The socket's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// Stops serving, which closes every connection, and removes the socket file.
impl Drop for ControlServer {
    fn drop(&mut self) {
        self.task.abort();
        // Best effort: a socket left behind only takes up a name, and owners choose new names at
        // random.
        let _ = fs::remove_file(&self.path);
    }
}

/// What the server needs to serve the links it admits.
#[derive(Debug, Clone)]
struct Links {
    dirs: Dirs,
    /// How long a link that ended tries its child's session lock.
    lock_wait: Duration,
}

/// The wait for a dead child's session lock: 5 seconds, or what a test set.
fn link_lock_wait(cx: &Context) -> Duration {
    #[cfg(feature = "failpoints")]
    if let Some(wait) = cx.link_lock_wait() {
        return wait;
    }
    let _ = cx;
    LINK_LOCK_WAIT
}

/// Accepts connections and serves each on a task of its own, at most [`MAX_CONNECTIONS`] at once
/// apart from the links admitted, which give up their permits. The connection tasks belong to
/// this one, so they end with it.
async fn serve(
    listener: UnixListener,
    registry: Arc<RunRegistry>,
    waits: MessageWaits,
    links: Links,
) -> ! {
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
                    connections.spawn(serve_connection(
                        stream,
                        permit,
                        Arc::clone(&registry),
                        waits,
                        links.clone(),
                    ));
                }
            }
            Err(_) => time::sleep(ACCEPT_RETRY_DELAY).await,
        }
    }
}

/// What the server does after it answers a message.
#[derive(Debug)]
enum After {
    /// Waits for the next message.
    Continue,
    /// Closes the connection.
    Close,
    /// Serves the connection as the link that holds this place.
    Link(Reservation),
}

/// Answers the messages of one connection until it ends, fails, waits too long, or breaks a rule
/// that closes it, or until it is admitted as a link, which gives up `permit` and the idle
/// timeout.
async fn serve_connection(
    stream: UnixStream,
    permit: OwnedSemaphorePermit,
    registry: Arc<RunRegistry>,
    waits: MessageWaits,
    links: Links,
) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut greeted = Greeted::No;
    loop {
        let Ok(Ok(message)) = timeout(IDLE_TIMEOUT, read_message(&mut reader)).await else {
            return;
        };
        let (response, after) = match message {
            Message::Line(line) => answer(&line, &mut greeted, &registry, waits).await,
            Message::TooLong => (
                failed(
                    None,
                    ControlErrorCode::InvalidRequest,
                    format!("a message is longer than {MAX_CONTROL_MESSAGE_BYTES} bytes"),
                ),
                After::Close,
            ),
            Message::End => return,
        };
        let line = response.to_line();
        let sent = match &after {
            // A link's answer gives way to the run closing its links.
            After::Link(reservation) => link::reply(reservation.links(), &mut write, &line).await,
            After::Continue | After::Close => {
                matches!(
                    timeout(IDLE_TIMEOUT, write.write_all(&line)).await,
                    Ok(Ok(()))
                )
            }
        };
        if !sent {
            return;
        }
        match after {
            After::Continue => {}
            After::Close => return,
            After::Link(reservation) => {
                drop(permit);
                return serve_link(reader, write, reservation, links.dirs, links.lock_wait).await;
            }
        }
    }
}

/// Whether a connection agreed on a protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Greeted {
    /// Not yet: only `hello` is answered.
    No,
    /// Yes: every method is answered.
    Yes,
}

/// Answers the message `line` of a connection that is `greeted` or not, and says what comes next.
/// Before `hello` succeeds, any other message, or a `hello` with no common version, closes the
/// connection. A TUI method waits for the answer of the run it names, and `send` as `waits` says.
async fn answer(
    line: &[u8],
    greeted: &mut Greeted,
    registry: &RunRegistry,
    waits: MessageWaits,
) -> (ResponseEnvelope, After) {
    let envelope = match RequestEnvelope::parse(line) {
        Ok(envelope) => envelope,
        Err(error) => {
            let response = ResponseEnvelope {
                id: echoed(error.id),
                outcome: Err(error.failure),
            };
            let after = match greeted {
                Greeted::No => After::Close,
                Greeted::Yes => After::Continue,
            };
            return (response, after);
        }
    };
    let id = Some(envelope.id);
    if *greeted == Greeted::No {
        return greet(id, &envelope.request, greeted, registry);
    }
    let reply = |response| ResponseEnvelope {
        id: id.clone(),
        outcome: Ok(response),
    };
    let response = match envelope.request {
        ControlRequest::Hello { .. } => failed(
            id,
            ControlErrorCode::InvalidRequest,
            "the connection already said hello".to_owned(),
        ),
        ControlRequest::Status { run_id } => match registry.get(&run_id) {
            Some(control) => reply(ControlResponse::Status(control.status())),
            None => run_not_found(id, &run_id),
        },
        ControlRequest::Stop { run_id } => match registry.get(&run_id) {
            Some(control) => reply(ControlResponse::Stop {
                state: control.request_stop(),
            }),
            None => run_not_found(id, &run_id),
        },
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
        ControlRequest::Send {
            run_id,
            text,
            from_run,
        } => call_send(id, &run_id, text, from_run, registry, waits).await,
        ControlRequest::LinkReserve {
            run_id,
            child_run_id,
        } => {
            return match link::admit(registry, &run_id, child_run_id) {
                Ok(reservation) => (
                    reply(ControlResponse::LinkReserved {}),
                    After::Link(reservation),
                ),
                Err(failure) => (
                    ResponseEnvelope {
                        id,
                        outcome: Err(failure),
                    },
                    After::Continue,
                ),
            };
        }
        request @ (ControlRequest::AllowHosts { .. }
        | ControlRequest::RemoveHosts { .. }
        | ControlRequest::SetNetwork { .. }
        | ControlRequest::Policy { .. }) => call_policy(id, request, registry).await,
        ControlRequest::LinkBind { .. } | ControlRequest::LinkOutcome { .. } => failed(
            id,
            ControlErrorCode::InvalidRequest,
            "the connection is not a link".to_owned(),
        ),
    };
    (response, After::Continue)
}

/// Answers the first request `request` of a connection, whose ID is `id`: a `hello` with a common
/// version greets it, and anything else closes it.
fn greet(
    id: Option<RequestKey>,
    request: &ControlRequest,
    greeted: &mut Greeted,
    registry: &RunRegistry,
) -> (ResponseEnvelope, After) {
    // A refusal echoes no long ID; an answer to `hello` echoes its ID, when it fits.
    let &ControlRequest::Hello { protocol, .. } = request else {
        let response = failed(
            echoed(id),
            ControlErrorCode::InvalidRequest,
            "the first request must be hello".to_owned(),
        );
        return (response, After::Close);
    };
    let Some(version) = choose(protocol) else {
        return (unsupported(echoed(id), protocol), After::Close);
    };
    let response = ResponseEnvelope {
        id,
        outcome: Ok(hello(version, registry)),
    };
    if response.to_line().len() > MAX_CONTROL_MESSAGE_BYTES {
        let message = "the answer to this hello would not fit one message with its ID".to_owned();
        return (
            failed(None, ControlErrorCode::InvalidRequest, message),
            After::Close,
        );
    }
    *greeted = Greeted::Yes;
    (response, After::Continue)
}

/// The answer to a `hello` that agreed on `version`: the methods this owner serves, the TUI ones
/// while one of its runs is a TUI's, and the policy ones while one of its runs has a VM that
/// takes them.
fn hello(version: u32, registry: &RunRegistry) -> ControlResponse {
    let tui: &[ControlMethod] = if registry.serves_tui() {
        &TUI_METHODS
    } else {
        &[]
    };
    let policy: &[ControlMethod] = if registry.serves_policy() {
        &POLICY_METHODS
    } else {
        &[]
    };
    let methods = METHODS.iter().chain(tui).chain(policy);
    ControlResponse::Hello {
        protocol: version,
        pandra_version: PANDRA_VERSION.to_owned(),
        methods: methods.map(|method| method.as_str().to_owned()).collect(),
    }
}

/// Hands the message `text` from `from_run` to the headless run `run` and waits for it as
/// `waits` says: `run_not_found` when this owner has no such run or it is stopping,
/// `not_headless` when it is a TUI run or an ACP endpoint, and the failures of [`deliver`].
async fn call_send(
    id: Option<RequestKey>,
    run: &RunId,
    text: String,
    from_run: Option<RunId>,
    registry: &RunRegistry,
    waits: MessageWaits,
) -> ResponseEnvelope {
    // Any process of the user can write to the socket, so the run holds no longer message.
    if text.is_empty() || text.len() > MESSAGE_MAX {
        let message = format!("a message must have 1 to {MESSAGE_MAX} bytes");
        return failed(id, ControlErrorCode::InvalidRequest, message);
    }
    let Some(control) = registry.get(run) else {
        return run_not_found(id, run);
    };
    if control.state() == RunState::Stopping {
        return failed(
            id,
            ControlErrorCode::RunNotFound,
            format!("the run {run} is stopping"),
        );
    }
    let Some(messages) = control.messages() else {
        let message = format!("the run {run} is not headless, so it takes no message");
        return failed(id, ControlErrorCode::NotHeadless, message);
    };
    drop(control);
    match deliver(messages, text, from_run, waits).await {
        Ok(()) => ResponseEnvelope {
            id,
            outcome: Ok(ControlResponse::Sent {}),
        },
        Err((code, message)) => failed(id, code, message),
    }
}

/// The newest version both this Pandra and a client speaking `client` speak, if any.
pub(in crate::run) fn choose(client: ProtocolRange) -> Option<u32> {
    let version = client.max.min(PROTOCOLS.max);
    (version >= client.min.max(PROTOCOLS.min)).then_some(version)
}

/// The answer to a `hello` from a client that speaks only the versions `client`.
pub(in crate::run) fn unsupported(
    id: Option<RequestKey>,
    client: ProtocolRange,
) -> ResponseEnvelope {
    ResponseEnvelope {
        id,
        outcome: Err(ControlFailure {
            code: ControlErrorCode::ProtocolUnsupported,
            message: format!(
                "no common control protocol version: this owner speaks {} to {}, the client {} to {}",
                PROTOCOLS.min, PROTOCOLS.max, client.min, client.max
            ),
            server_range: Some(PROTOCOLS),
            client_range: Some(client),
            error: None,
        }),
    }
}

/// The answer to a request about `run`, which this owner does not have.
fn run_not_found(id: Option<RequestKey>, run: &RunId) -> ResponseEnvelope {
    failed(
        id,
        ControlErrorCode::RunNotFound,
        format!("this owner has no run {run}"),
    )
}

/// A failed answer with `code` and `message`, which carries no protocol ranges.
pub(super) fn failed(
    id: Option<RequestKey>,
    code: ControlErrorCode,
    message: String,
) -> ResponseEnvelope {
    ResponseEnvelope {
        id,
        outcome: Err(ControlFailure::new(code, message)),
    }
}

/// One message read from a stream.
#[derive(Debug)]
pub(super) enum Message {
    /// A complete line, without its newline.
    Line(Vec<u8>),
    /// A line longer than [`MAX_CONTROL_MESSAGE_BYTES`]; the rest of it is left unread.
    TooLong,
    /// The stream ended. A partial line before the end is dropped.
    End,
}

/// Reads the next message from `reader`, holding at most [`MAX_CONTROL_MESSAGE_BYTES`] of it.
pub(super) async fn read_message(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Message> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return Ok(Message::End);
        }
        let newline = buffer.iter().position(|&byte| byte == b'\n');
        let chunk = &buffer[..newline.unwrap_or(buffer.len())];
        if line.len() + chunk.len() > MAX_CONTROL_MESSAGE_BYTES {
            return Ok(Message::TooLong);
        }
        line.extend_from_slice(chunk);
        let used = chunk.len() + usize::from(newline.is_some());
        reader.consume(used);
        if newline.is_some() {
            return Ok(Message::Line(line));
        }
    }
}

/// A connection to a run's owner that agreed on a protocol version.
///
/// After any error the connection's state is unknown, so the client should be dropped.
#[derive(Debug)]
pub struct ControlClient {
    pub(super) reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    next_id: u64,
    /// The latest a wait of this connection ends, whatever its own limit.
    deadline: Option<Instant>,
    /// The methods the owner listed in its answer to `hello`.
    methods: Vec<String>,
}

impl ControlClient {
    /// Connects to the control socket at `path`, waiting at most 2 seconds, and says `hello`,
    /// waiting at most 10 seconds for the answer.
    ///
    /// A path read from a run record is untrusted: check it with
    /// [`is_socket_path`](pandra_state::is_socket_path) before connecting.
    ///
    /// # Errors
    ///
    /// [`ControlError::Unreachable`] when nothing listens or the owner closes the connection,
    /// [`ControlError::ProtocolUnsupported`] when it speaks no version in common,
    /// [`ControlError::Timeout`] when it does not answer in time, and [`ControlError::Protocol`]
    /// for an answer that breaks the protocol.
    pub async fn connect(path: &Path) -> Result<ControlClient, ControlError> {
        Self::open(path, None).await
    }

    /// Connects as [`connect`](Self::connect) does, and ends every wait of the connection at
    /// `deadline` at the latest: the connect, the `hello`, and each later request, which then
    /// fails with [`ControlError::Timeout`]. A caller that a harness stops after a time of its own
    /// gives up first this way, whatever the steps' own limits add up to.
    ///
    /// # Errors
    ///
    /// As for [`connect`](Self::connect).
    pub async fn connect_until(
        path: &Path,
        deadline: Instant,
    ) -> Result<ControlClient, ControlError> {
        Self::open(path, Some(deadline)).await
    }

    /// Connects to `path` and says `hello`, ending every wait at `deadline` when there is one.
    async fn open(path: &Path, deadline: Option<Instant>) -> Result<ControlClient, ControlError> {
        let stream = timeout_at(
            wait_end(CONNECT_TIMEOUT, deadline),
            UnixStream::connect(path),
        )
        .await
        .map_err(|_| ControlError::Timeout)?
        .map_err(|source| ControlError::Unreachable { source })?;
        let (read, writer) = stream.into_split();
        let mut client = Self {
            reader: BufReader::new(read),
            writer,
            next_id: 1,
            deadline,
            methods: Vec::new(),
        };
        let hello = ControlRequest::Hello {
            protocol: PROTOCOLS,
            pandra_version: PANDRA_VERSION.to_owned(),
        };
        match client.request(hello).await? {
            ControlResponse::Hello {
                protocol: CONTROL_PROTOCOL,
                methods,
                ..
            } => {
                client.methods = methods;
                Ok(client)
            }
            ControlResponse::Hello { protocol, .. } => Err(ControlError::Protocol(format!(
                "the run's owner chose control protocol {protocol}, which was not offered"
            ))),
            _ => Err(mismatched()),
        }
    }

    /// Asks the owner for the state and sessions of `run`, waiting at most 10 seconds.
    ///
    /// # Errors
    ///
    /// [`ControlError::RunNotFound`] when the owner has no such run, and the errors of a request
    /// as for [`connect`](Self::connect).
    pub async fn status(&mut self, run: &RunId) -> Result<RunStatus, ControlError> {
        match self
            .request(ControlRequest::Status { run_id: *run })
            .await?
        {
            ControlResponse::Status(status) => Ok(status),
            _ => Err(mismatched()),
        }
    }

    /// Asks the owner to stop `run`, waiting at most 10 seconds for the answer, which is the
    /// run's state after the request; the run itself stops afterwards.
    ///
    /// # Errors
    ///
    /// [`ControlError::RunNotFound`] when the owner has no such run, and the errors of a request
    /// as for [`connect`](Self::connect).
    pub async fn stop(&mut self, run: &RunId) -> Result<RunState, ControlError> {
        match self.request(ControlRequest::Stop { run_id: *run }).await? {
            ControlResponse::Stop { state } => Ok(state),
            _ => Err(mismatched()),
        }
    }

    /// Hands the message `text`, sent from inside the run `from_run` when there is one, to the
    /// headless run `run`, and waits for the harness to take it: the owner's 60 seconds for the
    /// hand-over to begin and its 60 seconds for the harness's answer, and 5 more seconds.
    ///
    /// # Errors
    ///
    /// [`ControlError::RunNotFound`] when the owner has no such run, the run is stopping, or it
    /// ended before it began the hand-over; [`ControlError::NotHeadless`],
    /// [`ControlError::HarnessRefused`], [`ControlError::PromptIsCommand`], and
    /// [`ControlError::NotTaken`] as their names say; [`ControlError::Unconfirmed`] when the
    /// hand-over began and no answer came, or the connection ended or the wait passed after the
    /// request was written; [`ControlError::Unreachable`] when the request could not be written;
    /// and [`ControlError::Protocol`] for an answer that breaks the protocol.
    pub async fn send(
        &mut self,
        run: &RunId,
        text: &str,
        from_run: Option<RunId>,
    ) -> Result<(), ControlError> {
        let request = ControlRequest::Send {
            run_id: *run,
            text: text.to_owned(),
            from_run,
        };
        let (id, line) = self.envelope(request);
        let end = wait_end(SEND_WAIT + ANSWER_WAIT + SEND_SLACK, self.deadline);
        timeout_at(end, self.writer.write_all(&line))
            .await
            .map_err(|_| ControlError::Timeout)?
            .map_err(|source| ControlError::Unreachable { source })?;
        // From here the owner may have handed the message over: a lost answer is unconfirmed.
        let response = match timeout_at(end, read_message(&mut self.reader)).await {
            Ok(Ok(message)) => read_answer(message, ControlMethod::Send)?,
            Ok(Err(_)) | Err(_) => None,
        };
        let Some(response) = response else {
            return Err(ControlError::Unconfirmed);
        };
        if response.id.as_ref().is_some_and(|answered| *answered != id) {
            return Err(mismatched());
        }
        match response.outcome.map_err(refused)? {
            ControlResponse::Sent {} => Ok(()),
            _ => Err(mismatched()),
        }
    }

    /// Sends `request` and reads its answer, waiting at most [`REQUEST_TIMEOUT`] and never past the
    /// connection's deadline.
    pub(super) async fn request(
        &mut self,
        request: ControlRequest,
    ) -> Result<ControlResponse, ControlError> {
        self.call(request, Some(REQUEST_TIMEOUT)).await
    }

    /// Sends `request` and reads its answer, waiting at most `limit` when there is one and never
    /// past the connection's deadline.
    pub(super) async fn call(
        &mut self,
        request: ControlRequest,
        limit: Option<Duration>,
    ) -> Result<ControlResponse, ControlError> {
        let method = request.method();
        let (id, line) = self.envelope(request);
        let end = match limit {
            Some(limit) => Some(wait_end(limit, self.deadline)),
            None => self.deadline,
        };
        let exchange = self.exchange(&line, method);
        let response = match end {
            Some(end) => timeout_at(end, exchange)
                .await
                .map_err(|_| ControlError::Timeout)??,
            None => exchange.await?,
        };
        // An owner that could not read the request's id answers with none, which only a failure
        // may do.
        let answers_request = match &response.id {
            Some(answered) => *answered == id,
            None => response.outcome.is_err(),
        };
        if !answers_request {
            return Err(mismatched());
        }
        response.outcome.map_err(refused)
    }

    /// `request` as a line under the connection's next request ID, and that ID.
    fn envelope(&mut self, request: ControlRequest) -> (RequestKey, Vec<u8>) {
        let id = RequestKey::Number(self.next_id.into());
        self.next_id += 1;
        let line = RequestEnvelope {
            id: id.clone(),
            request,
        }
        .to_line();
        (id, line)
    }

    /// Writes `line` and reads the response to it as the answer to `method`.
    async fn exchange(
        &mut self,
        line: &[u8],
        method: ControlMethod,
    ) -> Result<ResponseEnvelope, ControlError> {
        let unreachable = |source| ControlError::Unreachable { source };
        self.writer.write_all(line).await.map_err(unreachable)?;
        let message = read_message(&mut self.reader).await.map_err(unreachable)?;
        read_answer(message, method)?.ok_or_else(|| {
            unreachable(io::Error::new(
                ErrorKind::UnexpectedEof,
                "the connection was closed",
            ))
        })
    }
}

/// `message` read as the answer to `method`; `None` when the connection ended.
fn read_answer(
    message: Message,
    method: ControlMethod,
) -> Result<Option<ResponseEnvelope>, ControlError> {
    match message {
        Message::Line(line) => ResponseEnvelope::parse(&line, method)
            .map(Some)
            .map_err(|error| {
                ControlError::Protocol(format!("the run's owner sent an invalid answer: {error}"))
            }),
        Message::TooLong => Err(ControlError::Protocol(format!(
            "the run's owner sent a message longer than {MAX_CONTROL_MESSAGE_BYTES} bytes"
        ))),
        Message::End => Ok(None),
    }
}

/// When a wait that may take `limit` from now ends: at `limit`, or at `deadline` if that comes
/// first.
fn wait_end(limit: Duration, deadline: Option<Instant>) -> Instant {
    let end = Instant::now() + limit;
    deadline.map_or(end, |deadline| end.min(deadline))
}

/// The error for a response that answers another request than the one sent.
pub(super) fn mismatched() -> ControlError {
    ControlError::Protocol("the run's owner answered another request".to_owned())
}

/// The error for a request the owner refused with `failure`.
fn refused(failure: ControlFailure) -> ControlError {
    match (failure.code, failure.server_range) {
        (ControlErrorCode::RunNotFound, _) => ControlError::RunNotFound,
        (ControlErrorCode::NotHeadless, _) => ControlError::NotHeadless,
        (ControlErrorCode::HarnessRefused, _) => ControlError::HarnessRefused(failure.message),
        (ControlErrorCode::PromptIsCommand, _) => ControlError::PromptIsCommand(failure.message),
        (ControlErrorCode::NotTaken, _) => ControlError::NotTaken,
        (ControlErrorCode::Unconfirmed, _) => ControlError::Unconfirmed,
        (ControlErrorCode::LimitReached, _) => ControlError::LimitReached,
        (ControlErrorCode::ProtocolUnsupported, Some(server)) => {
            ControlError::ProtocolUnsupported { server }
        }
        (ControlErrorCode::Failed, _) if let Some(error) = failure.error => {
            ControlError::Failed(error)
        }
        _ => ControlError::Protocol(format!(
            "the run's owner refused the request: {}",
            Untrusted(&failure.message)
        )),
    }
}
