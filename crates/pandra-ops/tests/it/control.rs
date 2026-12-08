//! The control socket: where it goes, the protocol a connection starts with, what it reaches, and
//! the bounds on what a client can make the owner hold.

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_ops::Context;
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{
    ControlClient, ControlError, Run, RunOwner, TuiCall, TuiRequest, allocate_run_id,
    allocate_session_id, socket_path,
};
use pandra_protocol::{
    ControlErrorCode, ControlFailure, ControlMethod, ControlRequest, ControlResponse, ErrorCode,
    InteractionMode, MAX_CONTROL_MESSAGE_BYTES, MESSAGE_MAX, Outcome, ProtocolRange,
    RequestEnvelope, RequestKey, ResponseEnvelope, RunId, RunState, TuiTurn,
};
use pandra_test_support::{TempDir, hermetic_env};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::Instant;

/// A control socket's file name.
const NAME: &str = "0123456789ab.sock";

/// The only protocol version this Pandra speaks.
const ONLY_VERSION: ProtocolRange = ProtocolRange { min: 1, max: 1 };

/// An owner of runs in a home of its own, whose fallback socket directory is inside the test's
/// directory too.
struct Fixture {
    temp: TempDir,
    cx: Context,
    owner: RunOwner,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let owner = RunOwner::start_in(&cx, temp.path()).expect("start owning runs");
        Self { temp, cx, owner }
    }

    fn socket(&self) -> &Path {
        self.owner.socket_path()
    }

    /// Begins a headless run at the root of a tree.
    fn begin(&self) -> Run {
        self.begin_as(InteractionMode::Headless)
    }

    /// Begins a run of `interaction` at the root of a tree.
    fn begin_as(&self, interaction: InteractionMode) -> Run {
        begin_root(&self.cx, &self.owner, interaction, None).expect("begin")
    }
}

/// A connection that sends and reads lines as they are, without the client's checks.
struct Connection {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Connection {
    async fn open(path: &Path) -> Self {
        Self::from(UnixStream::connect(path).await.expect("connect"))
    }

    /// A connection whose `hello` was answered.
    async fn greeted(path: &Path) -> Self {
        let mut connection = Self::open(path).await;
        connection.send(&hello(ONLY_VERSION)).await;
        let response = connection.answer(ControlMethod::Hello).await;
        assert!(response.outcome.is_ok(), "hello failed: {response:?}");
        connection
    }

    async fn send(&mut self, line: &[u8]) {
        self.writer.write_all(line).await.expect("send");
    }

    /// The next line, or `None` once the connection is closed: at its end, or with a reset, as
    /// Linux reports a close that left part of a message unread.
    async fn receive(&mut self) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        match self.reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line),
        }
    }

    /// The next line, read as the answer to `method`.
    async fn answer(&mut self, method: ControlMethod) -> ResponseEnvelope {
        let line = self.receive().await.expect("an answer");
        ResponseEnvelope::parse(&line, method).expect("a valid answer")
    }

    /// The code of the next answer, which must be a failure.
    async fn failure(&mut self, method: ControlMethod) -> ControlErrorCode {
        let response = self.answer(method).await;
        response.outcome.expect_err("a failure").code
    }
}

impl From<UnixStream> for Connection {
    fn from(stream: UnixStream) -> Self {
        let (read, writer) = stream.into_split();
        Self {
            reader: BufReader::new(read),
            writer,
        }
    }
}

fn hello(protocol: ProtocolRange) -> Vec<u8> {
    request(ControlRequest::Hello {
        protocol,
        pandra_version: "0.0.0".to_owned(),
    })
}

fn status(run_id: RunId) -> Vec<u8> {
    request(ControlRequest::Status { run_id })
}

fn request(request: ControlRequest) -> Vec<u8> {
    RequestEnvelope {
        id: RequestKey::Number(1.into()),
        request,
    }
    .to_line()
}

#[test]
fn socket_path_falls_back_when_too_long() {
    let temp = TempDir::new();
    let root = temp.path().join("root");
    fs::create_dir(&root).expect("create the fallback root");

    // Exactly 100 bytes stays under the data directory, which this check need not read.
    let short = PathBuf::from(format!("/{}", "d".repeat(72)));
    let path = socket_path(&short, &root, NAME).expect("a socket path");
    assert_eq!(path, short.join("run/sock").join(NAME));
    assert_eq!(path.as_os_str().len(), 100);

    let prefix = temp.path().join("data-");
    let padding = 90usize
        .checked_sub(prefix.as_os_str().len())
        .expect("the temporary directory leaves room for a 90-byte path");
    let data = PathBuf::from(format!("{}{}", prefix.display(), "x".repeat(padding)));
    fs::create_dir(&data).expect("create the data directory");
    assert_eq!(data.as_os_str().len(), 90);
    let uid = fs::metadata(&data).expect("metadata").uid();
    let fallback = root.join(format!("pandra-{uid}"));

    let path = socket_path(&data, &root, NAME).expect("a fallback socket path");
    assert_eq!(path, fallback.join(NAME));
    let mode = fs::symlink_metadata(&fallback).expect("metadata").mode() & 0o777;
    assert_eq!(mode, 0o700, "the fallback directory is private");
    let other = socket_path(&data, &root, "ba9876543210.sock").expect("a second socket path");
    assert_eq!(
        other,
        fallback.join("ba9876543210.sock"),
        "the directory is reused"
    );

    fs::set_permissions(&fallback, Permissions::from_mode(0o755)).expect("chmod");
    let error = socket_path(&data, &root, NAME).expect_err("a directory others can read");
    assert_eq!(error.code(), ErrorCode::PathInvalid, "{error}");
}

#[tokio::test]
async fn hello_negotiates_the_version() {
    let fixture = Fixture::new();
    ControlClient::connect(fixture.socket())
        .await
        .expect("the client agrees on version 1");

    let mut connection = Connection::open(fixture.socket()).await;
    connection.send(&hello(ONLY_VERSION)).await;
    let response = connection.answer(ControlMethod::Hello).await;
    assert_eq!(
        response.outcome,
        Ok(ControlResponse::Hello {
            protocol: 1,
            pandra_version: env!("CARGO_PKG_VERSION").to_owned(),
            methods: vec![
                "status".to_owned(),
                "stop".to_owned(),
                "send".to_owned(),
                "link_reserve".to_owned()
            ],
        })
    );

    let mut connection = Connection::open(fixture.socket()).await;
    connection
        .send(&hello(ProtocolRange { min: 2, max: 3 }))
        .await;
    let failure = connection
        .answer(ControlMethod::Hello)
        .await
        .outcome
        .expect_err("no common version");
    assert_eq!(
        (failure.code, failure.server_range),
        (ControlErrorCode::ProtocolUnsupported, Some(ONLY_VERSION))
    );
    assert_eq!(connection.receive().await, None, "the connection is closed");

    // A client facing an owner that speaks only newer versions.
    let newer = fixture.temp.path().join("newer.sock");
    let listener = UnixListener::bind(&newer).expect("bind");
    let owner = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut connection = Connection::from(stream);
        let line = connection.receive().await.expect("a hello");
        let hello = RequestEnvelope::parse(&line).expect("a valid hello");
        let refusal = ResponseEnvelope {
            id: Some(hello.id),
            outcome: Err(ControlFailure {
                code: ControlErrorCode::ProtocolUnsupported,
                message: "no common version".to_owned(),
                server_range: Some(ProtocolRange { min: 2, max: 3 }),
                client_range: Some(ONLY_VERSION),
                error: None,
            }),
        };
        connection.send(&refusal.to_line()).await;
    });
    let error = ControlClient::connect(&newer)
        .await
        .expect_err("no common version");
    assert!(
        matches!(
            error,
            ControlError::ProtocolUnsupported {
                server: ProtocolRange { min: 2, max: 3 }
            }
        ),
        "{error:?}"
    );
    owner.await.expect("the fake owner answered");
}

#[tokio::test]
async fn first_message_must_be_hello() {
    let fixture = Fixture::new();
    let mut connection = Connection::open(fixture.socket()).await;

    connection
        .send(&status(allocate_run_id().expect("a run ID")))
        .await;

    assert_eq!(
        connection.failure(ControlMethod::Status).await,
        ControlErrorCode::InvalidRequest
    );
    assert_eq!(connection.receive().await, None, "the connection is closed");
}

#[tokio::test]
async fn status_and_stop_reach_the_run() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    // Other processes find the socket in the run's record.
    let recorded = run
        .record()
        .socket
        .clone()
        .expect("the record names the socket");
    let mut client = ControlClient::connect(Path::new(&recorded))
        .await
        .expect("connect");
    let running = client.status(run.id()).await.expect("status");
    assert_eq!(running.state, RunState::Running);

    assert_eq!(
        client.stop(run.id()).await.expect("stop"),
        RunState::Stopping
    );
    assert!(run.control().stop_token().is_cancelled());
    let stopping = client.status(run.id()).await.expect("status");
    assert_eq!(
        (stopping.run_id, stopping.state),
        (*run.id(), RunState::Stopping)
    );

    let unknown = allocate_run_id().expect("a run ID");
    assert!(matches!(
        client.status(&unknown).await,
        Err(ControlError::RunNotFound)
    ));
    assert!(matches!(
        client.stop(&unknown).await,
        Err(ControlError::RunNotFound)
    ));
}

#[tokio::test]
async fn hello_lists_tui_methods_only_for_a_tui_run() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let methods = |response: ResponseEnvelope| match response.outcome {
        Ok(ControlResponse::Hello { methods, .. }) => methods,
        other => panic!("not a hello: {other:?}"),
    };
    let mut connection = Connection::open(fixture.socket()).await;
    connection.send(&hello(ONLY_VERSION)).await;
    assert_eq!(
        methods(connection.answer(ControlMethod::Hello).await),
        ["status", "stop", "send", "link_reserve"],
        "a run without a TUI handler"
    );
    connection
        .send(&request(ControlRequest::TuiTurnCheck {
            run_id: *run.id(),
            native_id: "abc".to_owned(),
        }))
        .await;
    assert_eq!(
        connection.failure(ControlMethod::TuiTurnCheck).await,
        ControlErrorCode::RunNotFound,
        "a run without a handler cannot answer"
    );

    let (handler, mut calls) = tokio::sync::mpsc::channel::<TuiCall>(1);
    run.control().set_tui_handler(handler);
    // The run's task answers what reaches it.
    let answering = tokio::spawn(async move {
        let call = calls.recv().await.expect("a call");
        assert_eq!(
            call.request,
            TuiRequest::TurnCheck {
                native_id: "abc".to_owned()
            }
        );
        let blocked = TuiTurn::Blocked {
            reason: "in use".to_owned(),
        };
        let _ = call.answer.send(Ok(ControlResponse::TuiTurn(blocked)));
    });
    let mut connection = Connection::open(fixture.socket()).await;
    connection.send(&hello(ONLY_VERSION)).await;
    assert_eq!(
        methods(connection.answer(ControlMethod::Hello).await),
        [
            "status",
            "stop",
            "send",
            "link_reserve",
            "tui_session_start",
            "tui_turn_check"
        ],
        "a TUI run's owner"
    );
    let mut client = ControlClient::connect(fixture.socket())
        .await
        .expect("connect");
    assert_eq!(
        client
            .tui_turn_check(run.id(), "abc")
            .await
            .expect("answered"),
        TuiTurn::Blocked {
            reason: "in use".to_owned()
        }
    );
    answering.await.expect("the run answered");
    let other = allocate_run_id().expect("a run ID");
    assert!(matches!(
        client.tui_turn_check(&other, "abc").await,
        Err(ControlError::RunNotFound)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_tui_run_that_does_not_answer_frees_the_connection() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let (handler, _calls) = tokio::sync::mpsc::channel::<TuiCall>(1);
    run.control().set_tui_handler(handler);
    let mut connection = Connection::greeted(fixture.socket()).await;
    let asked = Instant::now();
    connection
        .send(&request(ControlRequest::TuiTurnCheck {
            run_id: *run.id(),
            native_id: "abc".to_owned(),
        }))
        .await;
    let failure = tokio::time::timeout(
        Duration::from_secs(30),
        connection.failure(ControlMethod::TuiTurnCheck),
    )
    .await
    .expect("an answer before the client gives up");
    assert_eq!(failure, ControlErrorCode::RunNotFound);
    let waited = asked.elapsed();
    assert!(
        waited >= Duration::from_secs(10) && waited < Duration::from_secs(11),
        "answered after {waited:?}"
    );
}

/// An owner at `path` that answers the first connection's `hello` after `delay` and nothing after
/// it, keeping the connection open.
fn slow_owner(path: &Path, delay: Duration) {
    let listener = UnixListener::bind(path).expect("bind the owner's socket");
    // Ends with the test's runtime.
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut connection = Connection::from(stream);
        let line = connection.receive().await.expect("the hello");
        let hello = RequestEnvelope::parse(&line).expect("a request");
        tokio::time::sleep(delay).await;
        let answer = ResponseEnvelope {
            id: Some(hello.id),
            outcome: Ok(ControlResponse::Hello {
                protocol: 1,
                pandra_version: "0.0.0".to_owned(),
                methods: Vec::new(),
            }),
        };
        connection.send(&answer.to_line()).await;
        while connection.receive().await.is_some() {}
    });
}

#[tokio::test(start_paused = true)]
async fn a_deadline_ends_a_hello_the_owner_does_not_answer() {
    let temp = TempDir::new();
    let socket = temp.path().join(NAME);
    // Longer than the hello's own limit of 10 seconds.
    slow_owner(&socket, Duration::from_secs(60));
    let start = Instant::now();

    let connected = ControlClient::connect_until(&socket, start + Duration::from_secs(3)).await;

    assert!(
        matches!(connected, Err(ControlError::Timeout)),
        "{connected:?}"
    );
    let waited = start.elapsed();
    assert!(
        (Duration::from_secs(3)..Duration::from_secs(4)).contains(&waited),
        "gave up after {waited:?}"
    );
}

/// A client of an owner at `socket` that says hello at 6 seconds and answers nothing after it,
/// connected with a deadline 12 seconds after the returned start. A request's own limit of 10
/// seconds would end its wait at 16.
async fn client_after_slow_hello(socket: &Path) -> (ControlClient, Instant) {
    slow_owner(socket, Duration::from_secs(6));
    let start = Instant::now();
    let client = ControlClient::connect_until(socket, start + Duration::from_secs(12))
        .await
        .expect("the owner says hello in time");
    (client, start)
}

/// Asserts that a request sent by [`client_after_slow_hello`]'s client gave up at its deadline.
fn assert_gave_up_at_the_deadline<T: std::fmt::Debug>(
    outcome: &Result<T, ControlError>,
    start: Instant,
) {
    assert!(matches!(outcome, Err(ControlError::Timeout)), "{outcome:?}");
    let waited = start.elapsed();
    assert!(
        (Duration::from_secs(12)..Duration::from_secs(13)).contains(&waited),
        "gave up after {waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_deadline_ends_a_turn_check_after_a_slow_hello() {
    let temp = TempDir::new();
    let (mut client, start) = client_after_slow_hello(&temp.path().join(NAME)).await;
    let run = allocate_run_id().expect("a run ID");

    let checked = client.tui_turn_check(&run, "abc").await;

    assert_gave_up_at_the_deadline(&checked, start);
}

#[tokio::test]
async fn hostile_input_is_bounded() {
    let fixture = Fixture::new();
    let unknown = allocate_run_id().expect("a run ID");

    // A message of exactly the largest size is read: padding is whitespace JSON allows.
    let mut connection = Connection::greeted(fixture.socket()).await;
    let mut largest = status(unknown);
    largest.pop();
    largest.resize(MAX_CONTROL_MESSAGE_BYTES, b' ');
    largest.push(b'\n');
    connection.send(&largest).await;
    assert_eq!(
        connection.failure(ControlMethod::Status).await,
        ControlErrorCode::RunNotFound
    );

    // One byte more is refused, and the rest is not read.
    let mut connection = Connection::greeted(fixture.socket()).await;
    let mut longer = vec![b'x'; MAX_CONTROL_MESSAGE_BYTES + 1];
    longer.push(b'\n');
    // The owner closes the connection before it reads the end, which can fail the write.
    let _ = connection.writer.write_all(&longer).await;
    assert_eq!(
        connection.failure(ControlMethod::Status).await,
        ControlErrorCode::InvalidRequest
    );
    assert_eq!(connection.receive().await, None, "the connection is closed");

    let mut connection = Connection::greeted(fixture.socket()).await;
    connection.send(b"{\n").await;
    assert_eq!(
        connection.failure(ControlMethod::Status).await,
        ControlErrorCode::ParseError
    );

    // A fresh owner, so no connection above is still being closed.
    let fixture = Fixture::new();
    let mut open = Vec::new();
    for _ in 0..64 {
        open.push(
            ControlClient::connect(fixture.socket())
                .await
                .expect("connect"),
        );
    }
    let refused = ControlClient::connect(fixture.socket()).await;
    assert!(
        matches!(refused, Err(ControlError::Unreachable { .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn socket_file_goes_with_the_owner() {
    let fixture = Fixture::new();
    let socket = fixture.socket().to_owned();
    assert!(socket.try_exists().expect("check the socket"));

    drop(fixture.owner);

    assert!(!socket.try_exists().expect("check the socket"));
}

#[tokio::test(start_paused = true)]
async fn idle_connections_are_closed() {
    let fixture = Fixture::new();
    let mut connection = Connection::open(fixture.socket()).await;
    let start = Instant::now();

    assert_eq!(connection.receive().await, None, "the connection is closed");

    let waited = start.elapsed();
    assert!(
        (Duration::from_secs(60)..Duration::from_secs(61)).contains(&waited),
        "closed after {waited:?}"
    );
}

/// The longest the client waits for the answer to `send`: the owner's two waits of 60 seconds, and
/// 5 more seconds.
const CLIENT_SEND_WAIT: Duration = Duration::from_secs(125);

/// Sends `text` to `run` through a new client of `socket`, from outside every run.
async fn send(socket: &Path, run: &RunId, text: &str) -> Result<(), ControlError> {
    let mut client = ControlClient::connect(socket).await.expect("connect");
    client.send(run, text, None).await
}

/// Asserts that `waited` is `seconds` and less than a second more.
fn assert_waited(waited: Duration, seconds: u64) {
    assert!(
        (Duration::from_secs(seconds)..Duration::from_secs(seconds + 1)).contains(&waited),
        "answered after {waited:?}, not {seconds} seconds"
    );
}

#[tokio::test]
async fn send_reaches_only_a_running_headless_run() {
    let fixture = Fixture::new();
    for interaction in [InteractionMode::Tui, InteractionMode::Acp] {
        let run = fixture.begin_as(interaction);
        let sent = send(fixture.socket(), run.id(), "hi").await;
        assert!(
            matches!(sent, Err(ControlError::NotHeadless)),
            "{interaction:?}: {sent:?}"
        );
    }
    let stopping = fixture.begin();
    stopping.control().request_stop();
    let sent = send(fixture.socket(), stopping.id(), "hi").await;
    assert!(
        matches!(sent, Err(ControlError::RunNotFound)),
        "stopping: {sent:?}"
    );
}

#[tokio::test]
async fn a_message_has_one_byte_to_message_max() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let longest = "a".repeat(MESSAGE_MAX);
    let rows = [
        ("empty", String::new()),
        ("too long", format!("{longest}b")),
    ];
    for (name, text) in rows {
        let mut connection = Connection::greeted(fixture.socket()).await;
        connection
            .send(&request(ControlRequest::Send {
                run_id: *run.id(),
                text,
                from_run: None,
            }))
            .await;
        assert_eq!(
            connection.failure(ControlMethod::Send).await,
            ControlErrorCode::InvalidRequest,
            "{name}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_of_message_max_bytes_is_taken_to_the_run() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    // Nobody takes it over, so the run's wait, not the bound, ends it.
    let sent = send(fixture.socket(), run.id(), &"a".repeat(MESSAGE_MAX)).await;
    assert!(matches!(sent, Err(ControlError::NotTaken)), "{sent:?}");
}

/// What a [`mute_owner`] does once it read a request.
#[derive(Clone, Copy)]
enum Then {
    /// It closes the connection.
    Close,
    /// It keeps the connection open and answers nothing.
    Wait,
}

/// An owner at `path` that says hello on its first connection, reads one request, and then does
/// as `then` says.
fn mute_owner(path: &Path, then: Then) {
    let listener = UnixListener::bind(path).expect("bind the owner's socket");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut connection = Connection::from(stream);
        let line = connection.receive().await.expect("the hello");
        let hello = RequestEnvelope::parse(&line).expect("a request");
        let answer = ResponseEnvelope {
            id: Some(hello.id),
            outcome: Ok(ControlResponse::Hello {
                protocol: 1,
                pandra_version: "0.0.0".to_owned(),
                methods: Vec::new(),
            }),
        };
        connection.send(&answer.to_line()).await;
        connection.receive().await.expect("the request");
        if let Then::Wait = then {
            while connection.receive().await.is_some() {}
        }
    });
}

#[tokio::test(start_paused = true)]
async fn the_client_waits_both_waits_and_five_seconds() {
    let temp = TempDir::new();
    let socket = temp.path().join(NAME);
    mute_owner(&socket, Then::Wait);
    let run = allocate_run_id().expect("a run ID");
    let start = Instant::now();
    let sent = send(&socket, &run, "hi").await;
    assert!(matches!(sent, Err(ControlError::Unconfirmed)), "{sent:?}");
    assert_waited(start.elapsed(), CLIENT_SEND_WAIT.as_secs());
}

#[tokio::test]
async fn a_connection_lost_after_the_request_is_unconfirmed() {
    let temp = TempDir::new();
    let socket = temp.path().join(NAME);
    mute_owner(&socket, Then::Close);
    let run = allocate_run_id().expect("a run ID");
    let sent = send(&socket, &run, "hi").await;
    assert!(matches!(sent, Err(ControlError::Unconfirmed)), "{sent:?}");
}

#[tokio::test]
async fn an_answer_under_an_earlier_request_s_id_is_refused() {
    let temp = TempDir::new();
    let socket = temp.path().join(NAME);
    let listener = UnixListener::bind(&socket).expect("bind the owner's socket");
    // An owner that answers the request after `hello` under the hello's ID.
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut connection = Connection::from(stream);
        let line = connection.receive().await.expect("the hello");
        let hello = RequestEnvelope::parse(&line).expect("a request");
        let greeted = ResponseEnvelope {
            id: Some(hello.id.clone()),
            outcome: Ok(ControlResponse::Hello {
                protocol: 1,
                pandra_version: "0.0.0".to_owned(),
                methods: Vec::new(),
            }),
        };
        connection.send(&greeted.to_line()).await;
        connection.receive().await.expect("the request");
        let stale = ResponseEnvelope {
            id: Some(hello.id),
            outcome: Err(ControlFailure {
                code: ControlErrorCode::RunNotFound,
                message: "no such run".to_owned(),
                server_range: None,
                client_range: None,
                error: None,
            }),
        };
        connection.send(&stale.to_line()).await;
        while connection.receive().await.is_some() {}
    });
    let mut client = ControlClient::connect(&socket)
        .await
        .expect("the owner says hello");
    let run = allocate_run_id().expect("a run ID");

    let status = client.status(&run).await;

    assert!(
        matches!(status, Err(ControlError::Protocol(_))),
        "the hello's ID answers no later request: {status:?}"
    );
}

/// A link that reserved a place among the children of `parent`.
async fn reserved(socket: &Path, parent: &RunId) -> Connection {
    let mut link = Connection::greeted(socket).await;
    link.send(&link_reserve(parent)).await;
    let response = link.answer(ControlMethod::LinkReserve).await;
    assert_eq!(
        response.outcome,
        Ok(ControlResponse::LinkReserved {}),
        "the place is reserved"
    );
    link
}

/// A link of `parent` bound to a new session.
async fn bound(socket: &Path, parent: &RunId) -> Connection {
    let mut link = reserved(socket, parent).await;
    link.send(&link_bind()).await;
    let response = link.answer(ControlMethod::LinkBind).await;
    assert_eq!(
        response.outcome,
        Ok(ControlResponse::LinkBound {}),
        "the session is bound"
    );
    link
}

fn link_reserve(parent: &RunId) -> Vec<u8> {
    request(ControlRequest::LinkReserve {
        run_id: *parent,
        child_run_id: allocate_run_id().expect("a run ID"),
    })
}

fn link_bind() -> Vec<u8> {
    request(ControlRequest::LinkBind {
        session_id: allocate_session_id().expect("a session ID"),
        name: None,
    })
}

fn link_outcome() -> Vec<u8> {
    request(ControlRequest::LinkOutcome {
        outcome: Outcome::Completed,
        exit_code: Some(0),
        text: Some("done".to_owned()),
        text_bytes: 4,
    })
}

#[tokio::test]
async fn a_stopping_run_admits_no_link() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    run.control().request_stop();

    let mut link = Connection::greeted(fixture.socket()).await;
    link.send(&link_reserve(run.id())).await;

    assert_eq!(
        link.failure(ControlMethod::LinkReserve).await,
        ControlErrorCode::RunNotFound
    );
}

#[tokio::test]
async fn a_reservation_dropped_before_its_bind_frees_its_place() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let mut links = Vec::new();
    for _ in 0..4 {
        links.push(reserved(fixture.socket(), run.id()).await);
    }

    drop(links.pop());

    // The owner sees the end of the dropped link on its own task.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut link = Connection::greeted(fixture.socket()).await;
        link.send(&link_reserve(run.id())).await;
        match link.answer(ControlMethod::LinkReserve).await.outcome {
            Ok(ControlResponse::LinkReserved {}) => break,
            Err(failure) if failure.code == ControlErrorCode::LimitReached => {
                assert!(Instant::now() < deadline, "the place was never freed");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            other => panic!("not a reservation: {other:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_admitted_link_has_no_idle_timeout() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let mut link = reserved(fixture.socket(), run.id()).await;
    let mut ordinary = Connection::greeted(fixture.socket()).await;
    let start = Instant::now();

    assert_eq!(
        ordinary.receive().await,
        None,
        "an ordinary connection closes"
    );
    let waited = start.elapsed();
    assert!(
        (Duration::from_secs(60)..Duration::from_secs(61)).contains(&waited),
        "closed after {waited:?}"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    link.send(&link_bind()).await;

    assert_eq!(
        link.answer(ControlMethod::LinkBind).await.outcome,
        Ok(ControlResponse::LinkBound {})
    );
}

#[tokio::test]
async fn admitted_links_do_not_count_toward_the_connection_limit() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let mut links = Vec::new();
    for _ in 0..4 {
        links.push(reserved(fixture.socket(), run.id()).await);
    }

    let mut open = Vec::new();
    for n in 0..64 {
        let client = ControlClient::connect(fixture.socket()).await;
        open.push(client.unwrap_or_else(|error| panic!("connection {n}: {error}")));
    }
}

#[tokio::test]
async fn stopping_the_run_closes_its_links() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let mut link = bound(fixture.socket(), run.id()).await;

    run.control().request_stop();

    assert_eq!(link.receive().await, None, "the link is closed");
}

#[tokio::test]
async fn a_link_takes_one_bind_then_one_outcome() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    // An outcome a reader without the bound would keep.
    let longer = request(ControlRequest::LinkOutcome {
        outcome: Outcome::Completed,
        exit_code: Some(0),
        text: Some("x".repeat(MAX_CONTROL_MESSAGE_BYTES)),
        text_bytes: 0,
    });
    let rows: [(&str, bool, Vec<u8>, ControlMethod); 4] = [
        ("a second bind", true, link_bind(), ControlMethod::LinkBind),
        (
            "an outcome before the bind",
            false,
            link_outcome(),
            ControlMethod::LinkOutcome,
        ),
        (
            "another method",
            true,
            status(*run.id()),
            ControlMethod::Status,
        ),
        (
            "a line over the bound",
            true,
            longer,
            ControlMethod::LinkOutcome,
        ),
    ];
    for (name, bind_first, line, method) in rows {
        let mut link = if bind_first {
            bound(fixture.socket(), run.id()).await
        } else {
            reserved(fixture.socket(), run.id()).await
        };
        // The owner closes the link before it reads the end of a long line.
        let _ = link.writer.write_all(&line).await;
        assert_eq!(
            link.failure(method).await,
            ControlErrorCode::InvalidRequest,
            "{name}"
        );
        assert_eq!(link.receive().await, None, "{name}: the link is closed");
    }
}
