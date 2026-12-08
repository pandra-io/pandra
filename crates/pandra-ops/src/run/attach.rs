//! Attached launches: a harness's server on pipes and its client on the terminal, which attaches
//! through a Unix socket the run serves.
//!
//! The run accepts one connection on the socket, removes the socket, answers the connection's
//! WebSocket handshake, and relays: each text message of the client goes through the adapter's
//! [`Relay`] to the server's standard input as one line, and each line of the server's output
//! goes back as one text message. The server's input stays open until the launch is finished, so
//! a client that closes its connection before it exits is not taken for a server that ended
//! first.

mod websocket;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pandra_backend::{
    BackendError, ExitInfo, HarnessProcess, ProcessSpec, StopSignal, TerminalSession,
    launch_attached,
};
use pandra_fs::CancelToken;
use pandra_harness::{LineTooLong, Relay};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::timeout;

use super::driver::{
    DriveError, DriveErrorKind, DriverLimits, LINES_AHEAD, ProcessEnd, READ_CHUNK, Tail, lock,
    read_lines, read_tail,
};
use websocket::FrameReader;

/// The server's lines, as the driver's reader passes them on.
type Lines = mpsc::Receiver<Result<Vec<u8>, LineTooLong>>;

/// Which process of an attached launch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachedEnd {
    /// The client exited, as this says.
    Client(ExitInfo),
    /// The server ended while the client runs.
    Server,
}

/// A started attached launch: its client on the terminal, its server on pipes, and the relay
/// between them.
#[derive(Debug)]
pub(crate) struct Attached {
    client: TerminalSession,
    server: HarnessProcess,
    /// How the server ended, when it ended before the client.
    server_exit: Option<ExitInfo>,
    /// The relay, which holds the server's input.
    relay: JoinHandle<()>,
    /// The reader of the server's output.
    reader: AbortHandle,
    /// The end of the server's error output.
    tail: Arc<Mutex<Tail>>,
    stderr: JoinHandle<()>,
    /// The run's stop, which cuts the server's grace short.
    stop: CancelToken,
    socket: PathBuf,
}

/// An attached launch ends its tasks, which hold the server's input and pipes, and removes its
/// socket, however it ends.
impl Drop for Attached {
    fn drop(&mut self) {
        self.relay.abort();
        self.reader.abort();
        self.stderr.abort();
        // Gone once accepted; still there when nothing connected.
        let _ = fs::remove_file(&self.socket);
    }
}

/// The limits of an attached launch's server: the driver's.
const LIMITS: DriverLimits = DriverLimits::PRODUCTION;

impl Attached {
    /// Starts the launch of `server` and `client` with the socket at `socket` (see
    /// [`launch_attached`]) and relays its client's messages through `relay`.
    ///
    /// # Errors
    ///
    /// The errors of [`launch_attached`].
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime, or when `server` was not made for pipes.
    pub(crate) fn start(
        server: &ProcessSpec,
        client: &ProcessSpec,
        socket: &Path,
        relay: Box<dyn Relay>,
        stop: CancelToken,
    ) -> Result<Attached, BackendError> {
        let (mut process, terminal, listener) = launch_attached(server, client, socket)?;
        let piped = "a server on pipes has its standard streams";
        let stdin = process.take_stdin().expect(piped);
        let stdout = process.take_stdout().expect(piped);
        let stderr = process.take_stderr().expect(piped);
        let tail = Arc::new(Mutex::new(Tail::new(LIMITS.stderr_tail)));
        let (sender, lines) = mpsc::channel(LINES_AHEAD);
        let reader = tokio::spawn(read_lines(stdout, LIMITS.max_line, sender));
        let stderr = tokio::spawn(read_tail(stderr, Arc::clone(&tail), None));
        let relay = tokio::spawn(serve(listener, socket.to_owned(), stdin, lines, relay));
        Ok(Attached {
            client: terminal,
            server: process,
            server_exit: None,
            relay,
            reader: reader.abort_handle(),
            tail,
            stderr,
            stop,
            socket: socket.to_owned(),
        })
    }

    /// The client's process ID, which the run record names.
    pub(crate) fn pid(&self) -> u32 {
        self.client.pid()
    }

    /// The client's start time, as [`TerminalSession::started_at`] gives it.
    pub(crate) fn started_at(&self) -> &str {
        self.client.started_at()
    }

    /// Sends `signal` to the client.
    pub(crate) fn forward(&mut self, signal: StopSignal) {
        self.client.forward(signal);
    }

    /// Waits for the client's exit, or for the server's end while the client runs, which is
    /// reported once. Dropping the future and waiting again loses nothing.
    ///
    /// # Errors
    ///
    /// [`BackendError::Io`] when a process cannot be waited for.
    pub(crate) async fn wait(&mut self) -> Result<AttachedEnd, BackendError> {
        tokio::select! {
            // A client and a server that both ended count as the client's end.
            biased;
            exit = self.client.wait() => exit.map(AttachedEnd::Client),
            exit = self.server.wait(), if self.server_exit.is_none() => {
                self.server_exit = Some(exit?);
                Ok(AttachedEnd::Server)
            }
        }
    }

    /// Ends the launch once the client exited: closes the server's input, gives the server the
    /// close grace (cut short by the run's stop) to exit, then stops it as the driver does.
    ///
    /// # Errors
    ///
    /// [`DriveErrorKind::ServerExited`], with how the server ended and the end of its error
    /// output, when the server ended before the client; [`DriveErrorKind::Wait`] when it cannot
    /// be waited for.
    pub(crate) async fn finish(mut self) -> Result<(), DriveError> {
        // The relay holds the server's input: ending it, at whatever write it waits on, closes the
        // input, which ends an app server.
        self.relay.abort();
        let _ = (&mut self.relay).await;
        let Some(exit) = self.server_exit else {
            return stop_server(&mut self.server, &self.stop)
                .await
                .map(drop)
                .map_err(|error| DriveError::ended(DriveErrorKind::Wait(error), None));
        };
        // The pipe closes once the server's group is gone; the tail read so far is kept.
        let _ = timeout(LIMITS.term_grace, &mut self.stderr).await;
        let stderr_tail = lock(&self.tail).lossy_text();
        Err(DriveError::ended(
            DriveErrorKind::ServerExited,
            Some(ProcessEnd { exit, stderr_tail }),
        ))
    }

    /// Stops the client and the server at once and waits for both, for a launch that fails after
    /// it started: the terminal's modes come back with the client's end, and the drop removes
    /// the socket and ends the relay.
    pub(crate) async fn abort(mut self) {
        self.client.forward(StopSignal::Kill);
        self.server.signal(StopSignal::Kill);
        let _ = self.client.wait().await;
        let _ = self.server.wait().await;
    }
}

/// Stops `server`, whose input was closed: the close grace, or until `stop`, then SIGTERM to its
/// group, the term grace, and SIGKILL, as the driver's shut-down does.
async fn stop_server(
    server: &mut HarnessProcess,
    stop: &CancelToken,
) -> Result<ExitInfo, BackendError> {
    tokio::select! {
        exit = server.wait() => return exit,
        () = tokio::time::sleep(LIMITS.close_grace) => {}
        () = stop.cancelled() => {}
    }
    server.signal(StopSignal::Term);
    if let Ok(exit) = timeout(LIMITS.term_grace, server.wait()).await {
        return exit;
    }
    server.signal(StopSignal::Kill);
    server.wait().await
}

/// Serves the socket's one client: accepts the first connection, removes the socket, answers the
/// handshake, and relays until either side ends. Then it drops the server's lines, so the server
/// never waits on its pipe, and keeps the server's input open until the task is aborted.
async fn serve(
    listener: UnixListener,
    path: PathBuf,
    mut stdin: ChildStdin,
    mut lines: Lines,
    mut relay: Box<dyn Relay>,
) {
    let accepted = listener.accept().await;
    // One client: nobody else connects once the first one did.
    drop(listener);
    let _ = fs::remove_file(&path);
    if let Ok((mut stream, _)) = accepted
        && let Some(rest) = answer(&mut stream).await
    {
        let (reader, writer) = stream.into_split();
        tokio::select! {
            () = client_to_server(reader, &rest, &mut stdin, relay.as_mut()) => {}
            () = server_to_client(writer, &mut lines) => {}
        }
    }
    while lines.recv().await.is_some() {}
    std::future::pending::<()>().await;
}

/// Reads the client's request head and answers its WebSocket handshake; the bytes after the head,
/// the client's first frames, or `None` when the client sent no handshake Pandra answers.
async fn answer(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0; websocket::MAX_HEAD];
    loop {
        if let Some(len) = websocket::head_len(&buffer).ok()? {
            let response = websocket::handshake(&buffer[..len]).ok()?;
            stream.write_all(&response).await.ok()?;
            return Some(buffer.split_off(len));
        }
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// Passes the client's messages, starting with those in `rest`, through `relay` to the server's
/// input, one line each, until the client's side ends or breaks the protocol, or the server's
/// input is gone.
async fn client_to_server(
    mut reader: OwnedReadHalf,
    rest: &[u8],
    stdin: &mut ChildStdin,
    relay: &mut dyn Relay,
) {
    // A client message is bounded as a server line is, unless the relay holds its client to a
    // bound of its own.
    let mut frames = FrameReader::new(relay.max_message().unwrap_or(LIMITS.max_line));
    let mut chunk = vec![0; READ_CHUNK];
    let mut input = rest;
    loop {
        let Ok(messages) = frames.push(input) else {
            return;
        };
        for message in messages {
            let Ok(mut line) = relay.client_message(&message) else {
                return;
            };
            line.push(b'\n');
            if stdin.write_all(&line).await.is_err() {
                return;
            }
        }
        let read = match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        input = &chunk[..read];
    }
}

/// Sends the server's lines to the client, one text frame each, until the server's output ends
/// or breaks its bound, or the client's connection is gone.
async fn server_to_client(mut writer: OwnedWriteHalf, lines: &mut Lines) {
    while let Some(Ok(line)) = lines.recv().await {
        if writer
            .write_all(&websocket::text_frame(&line))
            .await
            .is_err()
        {
            return;
        }
    }
}
