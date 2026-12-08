//! The JSON-RPC connection: newline-delimited messages over a reader and a writer.
//!
//! One task reads the client's lines and one task alone writes the endpoint's, so nothing else
//! ever reaches the output. The connection answers what is not the endpoint's to answer itself: a
//! line that is not JSON, a request before `initialize`, an unknown method, and invalid
//! parameters. Responses to the requests the endpoint sends go to whoever waits for them; a
//! response nobody waits for is ignored.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_harness::LineFramer;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::message::{
    ElicitationCreate, ElicitationResponse, Incoming, Method, Notification, PermissionOutcome,
    Rejected, RequestId, RequestPermission, RpcError, SessionNotification,
};

/// The longest line a client may send, as long as the longest a harness may.
const MAX_LINE: usize = 64 * 1024 * 1024;

/// How many bytes are read from the client at a time.
const READ_CHUNK: usize = 64 * 1024;

/// How long closing waits for the client to take what is still queued for it.
const FLUSH_LIMIT: Duration = Duration::from_secs(5);

/// How many messages the reader keeps before the endpoint takes them.
const INCOMING_AHEAD: usize = 16;

/// A connection to an ACP client.
#[derive(Debug)]
pub struct Connection {
    incoming: mpsc::Receiver<Incoming>,
    sender: Sender,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl Connection {
    /// Starts reading `input` and writing `output`.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub fn new(
        input: impl AsyncRead + Unpin + Send + 'static,
        output: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Self {
        let (lines, outgoing) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            waiting: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            ended: CancelToken::new(),
            output_failed: CancelToken::new(),
        });
        let writer = tokio::spawn(write_lines(output, outgoing, Arc::clone(&shared)));
        let sender = Sender { shared, lines };
        let (forward, incoming) = mpsc::channel(INCOMING_AHEAD);
        let reader = tokio::spawn(read_messages(input, forward, sender.clone()));
        Self {
            incoming,
            sender,
            reader,
            writer,
        }
    }

    /// The next request or notification for the endpoint; `None` once the client is gone: its
    /// input ended and every message read before was taken, it sent a line over the limit, or a
    /// write to it failed. The reader routes responses only while it can pass messages on, so
    /// the endpoint keeps taking them.
    pub async fn next(&mut self) -> Option<Incoming> {
        tokio::select! {
            biased;
            () = self.sender.shared.output_failed.cancelled() => None,
            message = self.incoming.recv() => message,
        }
    }

    /// Stops reading and waits until everything written so far reached the output, once every
    /// [`Sender`] the endpoint took from this connection is dropped; a write that fails ends the
    /// wait.
    pub async fn close(self) {
        let Self {
            sender,
            reader,
            mut writer,
            ..
        } = self;
        // The reader answers on its own, so it holds a sender too.
        reader.abort();
        let _ = reader.await;
        drop(sender);
        // A writer that panicked wrote what it could; one the client stopped reading from is
        // given up after a while, so the endpoint still ends.
        if tokio::time::timeout(FLUSH_LIMIT, &mut writer)
            .await
            .is_err()
        {
            writer.abort();
        }
    }

    /// A handle that writes to the client.
    pub fn sender(&self) -> Sender {
        self.sender.clone()
    }
}

/// Writes to the client: responses, notifications, and requests whose answers it waits for.
/// The output closes once every sender is dropped.
#[derive(Debug, Clone)]
pub struct Sender {
    shared: Arc<Shared>,
    /// The writer's queue. It has no bound, because a notification cannot wait; a client that
    /// stops reading grows it until it disconnects.
    lines: mpsc::UnboundedSender<Vec<u8>>,
}

#[derive(Debug)]
struct Shared {
    /// The requests sent to the client that wait for a response, by ID.
    waiting: Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>,
    next_id: AtomicU64,
    /// Cancelled when no response can come any more: the input ended or the output failed.
    ended: CancelToken,
    /// Cancelled when a write to the client failed.
    output_failed: CancelToken,
}

impl Sender {
    /// Answers the request `id`.
    pub fn respond(&self, id: &RequestId, result: Result<Value, RpcError>) {
        let line = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        };
        self.write(&line);
    }

    /// Sends a `session/update` notification.
    pub fn notify(&self, notification: &SessionNotification) {
        self.write(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": notification,
        }));
    }

    /// Asks the client to allow a tool call; [`PermissionOutcome::Cancelled`] when the client
    /// answers with an error or is gone before it answers. Dropping the future forgets the
    /// request, and a later response to it is ignored.
    pub async fn request_permission(&self, request: RequestPermission) -> PermissionOutcome {
        match self.request("session/request_permission", request).await {
            Some(Ok(result)) => PermissionOutcome::from_result(&result),
            _ => PermissionOutcome::Cancelled,
        }
    }

    /// Asks the client to fill a form; [`ElicitationResponse::Cancel`] when the client answers
    /// with an error or is gone before it answers. Dropping the future forgets the request.
    pub async fn elicit(&self, request: ElicitationCreate) -> ElicitationResponse {
        match self.request("elicitation/create", request).await {
            Some(Ok(result)) => ElicitationResponse::from_result(&result),
            _ => ElicitationResponse::Cancel,
        }
    }

    /// Sends the request `method` and waits for its response; `None` when the client is gone.
    async fn request(
        &self,
        method: &str,
        params: impl Serialize,
    ) -> Option<Result<Value, RpcError>> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, response) = oneshot::channel();
        waiting(&self.shared).insert(id, answer);
        let forget = Forget {
            shared: &self.shared,
            id,
        };
        // Checked after the request waits, so a client that leaves meanwhile cannot be missed:
        // `end` cancels before it forgets the waiting requests.
        if self.shared.ended.is_cancelled() {
            return None;
        }
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = response.await.ok();
        drop(forget);
        response
    }

    fn write(&self, message: &Value) {
        let mut line = serde_json::to_vec(message).expect("a JSON value serializes");
        line.push(b'\n');
        // Once the writer is gone, nobody reads what the endpoint writes.
        let _ = self.lines.send(line);
    }

    /// Routes a response to whoever waits for it.
    fn deliver(&self, id: &RequestId, result: Result<Value, RpcError>) {
        let Some(id) = id.as_value().as_u64() else {
            return;
        };
        if let Some(answer) = waiting(&self.shared).remove(&id) {
            let _ = answer.send(result);
        }
    }
}

/// Marks the client gone: no response can come, so every waiting request is answered as if it
/// never will be. The token is cancelled first, so a request that starts to wait meanwhile sees it.
fn end(shared: &Shared) {
    shared.ended.cancel();
    waiting(shared).clear();
}

/// Removes a request from the waiting ones when its future is dropped.
struct Forget<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        waiting(self.shared).remove(&self.id);
    }
}

fn waiting(
    shared: &Shared,
) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>> {
    shared
        .waiting
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Writes the queued lines until the queue closes or a write fails, which ends the connection.
async fn write_lines(
    mut output: impl AsyncWrite + Unpin,
    mut lines: mpsc::UnboundedReceiver<Vec<u8>>,
    shared: Arc<Shared>,
) {
    while let Some(line) = lines.recv().await {
        let written = async {
            output.write_all(&line).await?;
            output.flush().await
        };
        if written.await.is_err() {
            shared.output_failed.cancel();
            end(&shared);
            return;
        }
    }
    // Every sender is gone: the client sees the end of the output.
    let _ = output.shutdown().await;
}

/// Reads the client's messages, answers what the connection answers itself, routes responses,
/// and passes the rest on, until the input ends or a line is over the limit.
async fn read_messages(
    mut input: impl AsyncRead + Unpin,
    forward: mpsc::Sender<Incoming>,
    sender: Sender,
) {
    let mut framer = LineFramer::new(MAX_LINE);
    let mut chunk = vec![0; READ_CHUNK];
    let mut initialized = false;
    'reading: loop {
        let read = match input.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let Ok(lines) = framer.push(&chunk[..read]) else {
            break;
        };
        for line in lines {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Some(message) = triage(&sender, &line, &mut initialized) else {
                continue;
            };
            if forward.send(message).await.is_err() {
                break 'reading;
            }
        }
    }
    end(&sender.shared);
}

/// What the endpoint gets of `line`, after the connection answered or routed what it handles.
fn triage(sender: &Sender, line: &[u8], initialized: &mut bool) -> Option<Incoming> {
    let initialize_first = || RpcError::new(RpcError::INVALID_REQUEST, "initialize first");
    let message = match Incoming::parse(line) {
        Ok(message) => message,
        Err(Rejected { id, error }) => {
            // Any request before `initialize` is refused as such, however it is written.
            let error = if *initialized || error.code != RpcError::INVALID_PARAMS {
                error
            } else {
                initialize_first()
            };
            if let Some(id) = id {
                sender.respond(&id, Err(error));
            }
            return None;
        }
    };
    match message {
        Incoming::Response { id, result } => {
            sender.deliver(&id, result);
            None
        }
        Incoming::Notification(Notification::Unknown(_)) => None,
        Incoming::Notification(_) if !*initialized => None,
        Incoming::Request {
            method: Method::Initialize(_),
            ..
        } => {
            *initialized = true;
            Some(message)
        }
        Incoming::Request { id, .. } if !*initialized => {
            sender.respond(&id, Err(initialize_first()));
            None
        }
        Incoming::Request {
            id,
            method: Method::Unknown(name),
        } => {
            let error = RpcError::new(RpcError::METHOD_NOT_FOUND, format!("unknown method {name}"));
            sender.respond(&id, Err(error));
            None
        }
        message => Some(message),
    }
}
