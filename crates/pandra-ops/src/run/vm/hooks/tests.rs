use std::path::Path;

use pandra_protocol::{
    ControlErrorCode, ControlMethod, ControlRequest, ControlResponse, InteractionMode,
    MAX_CONTROL_MESSAGE_BYTES, NetworkPreset, ProtocolRange, RequestEnvelope, RequestKey,
    ResponseEnvelope, TuiSource, TuiTurn,
};
use pandra_test_support::{TempDir, hermetic_env};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;

use super::*;
use crate::run::control::tui::TuiCall;
use crate::run::{Run, RunOwner};
use crate::testing::{ContextBuilder, begin_root};
use crate::{Context, allocate_session_id};

/// The only protocol version this Pandra speaks.
const ONLY_VERSION: ProtocolRange = ProtocolRange { min: 1, max: 1 };

/// An owner of runs in a home of its own, with one TUI run whose hook socket serves.
struct Fixture {
    _temp: TempDir,
    cx: Context,
    owner: RunOwner,
    run: Run,
    calls: mpsc::Receiver<TuiCall>,
    socket: HookSocket,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let owner = RunOwner::start_in(&cx, temp.path()).expect("start owning runs");
        let (run, calls) = tui_run(&cx, &owner);
        let socket = hook_socket(&owner, run.id()).expect("the hook socket");
        Self {
            _temp: temp,
            cx,
            owner,
            run,
            calls,
            socket,
        }
    }

    fn path(&self) -> &Path {
        &self.socket.path
    }
}

/// A TUI run of `owner` with a handler, and the receiver of what reaches it.
fn tui_run(cx: &Context, owner: &RunOwner) -> (Run, mpsc::Receiver<TuiCall>) {
    let run = begin_root(cx, owner, InteractionMode::Tui, None).expect("begin");
    let (handler, calls) = mpsc::channel(1);
    run.control().set_tui_handler(handler);
    (run, calls)
}

/// A connection that sends and reads lines as they are.
struct Connection {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Connection {
    async fn open(path: &Path) -> Self {
        let (read, writer) = UnixStream::connect(path)
            .await
            .expect("connect")
            .into_split();
        Self {
            reader: BufReader::new(read),
            writer,
        }
    }

    /// A connection whose `hello` was answered.
    async fn greeted(path: &Path) -> Self {
        let mut connection = Self::open(path).await;
        connection.send(&hello()).await;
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

    async fn answer(&mut self, method: ControlMethod) -> ResponseEnvelope {
        let line = self.receive().await.expect("an answer");
        ResponseEnvelope::parse(&line, method).expect("a valid answer")
    }

    async fn failure(&mut self, method: ControlMethod) -> ControlErrorCode {
        let response = self.answer(method).await;
        response.outcome.expect_err("a failure").code
    }
}

fn request(request: ControlRequest) -> Vec<u8> {
    RequestEnvelope {
        id: RequestKey::Number(1.into()),
        request,
    }
    .to_line()
}

fn hello() -> Vec<u8> {
    request(ControlRequest::Hello {
        protocol: ONLY_VERSION,
        pandra_version: "0.0.0".to_owned(),
    })
}

fn turn_check(run: &RunId) -> Vec<u8> {
    request(ControlRequest::TuiTurnCheck {
        run_id: *run,
        native_id: "abc".to_owned(),
    })
}

/// A report and a turn check for the run reach its handler, and the hook gets its answers.
#[tokio::test]
async fn serves_the_runs_reports() {
    let mut f = Fixture::new();
    let session = allocate_session_id().expect("an ID");
    let mut connection = Connection::greeted(f.path()).await;
    let start = request(ControlRequest::TuiSessionStart {
        run_id: *f.run.id(),
        native_id: "abc".to_owned(),
        source: TuiSource::Startup,
        transcript_path: None,
    });

    connection.send(&start).await;
    let call = f.calls.recv().await.expect("the report");
    let reported = call.request.clone();
    let _ = call.answer.send(Ok(ControlResponse::TuiSessionStarted {
        session_id: session,
    }));
    let started = connection.answer(ControlMethod::TuiSessionStart).await;
    connection.send(&turn_check(f.run.id())).await;
    let call = f.calls.recv().await.expect("the turn check");
    let checked = call.request.clone();
    let blocked = TuiTurn::Blocked {
        reason: "in use".to_owned(),
    };
    let _ = call
        .answer
        .send(Ok(ControlResponse::TuiTurn(blocked.clone())));
    let turn = connection.answer(ControlMethod::TuiTurnCheck).await;

    assert_eq!(
        (reported, checked),
        (
            TuiRequest::SessionStart {
                native_id: "abc".to_owned(),
                source: TuiSource::Startup,
                transcript_path: None,
            },
            TuiRequest::TurnCheck {
                native_id: "abc".to_owned()
            }
        )
    );
    assert_eq!(
        (started.outcome, turn.outcome),
        (
            Ok(ControlResponse::TuiSessionStarted {
                session_id: session
            }),
            Ok(ControlResponse::TuiTurn(blocked))
        )
    );
}

/// Another run of the same owner, with a handler of its own, is not found, and neither run's
/// handler hears of it.
#[tokio::test]
async fn another_run_is_not_found() {
    let mut f = Fixture::new();
    let (other, mut other_calls) = tui_run(&f.cx, &f.owner);
    let mut connection = Connection::greeted(f.path()).await;

    connection.send(&turn_check(other.id())).await;

    assert_eq!(
        connection.failure(ControlMethod::TuiTurnCheck).await,
        ControlErrorCode::RunNotFound
    );
    assert!(f.calls.try_recv().is_err(), "the run's handler was called");
    assert!(
        other_calls.try_recv().is_err(),
        "the other run's handler was called"
    );
}

/// Every method but the two reports is refused for the run itself, the run is not stopped, and
/// the connection stays open.
#[tokio::test]
async fn other_methods_are_refused() {
    let f = Fixture::new();
    let run = *f.run.id();
    let rows = [
        ("status", ControlRequest::Status { run_id: run }),
        ("stop", ControlRequest::Stop { run_id: run }),
        (
            "send",
            ControlRequest::Send {
                run_id: run,
                text: "hi".to_owned(),
                from_run: None,
            },
        ),
        (
            "link_reserve",
            ControlRequest::LinkReserve {
                run_id: run,
                child_run_id: crate::allocate_run_id().expect("a run ID"),
            },
        ),
        (
            "allow_hosts",
            ControlRequest::AllowHosts {
                run_id: run,
                destinations: vec!["example.com".to_owned()],
            },
        ),
        (
            "remove_hosts",
            ControlRequest::RemoveHosts {
                run_id: run,
                destinations: vec!["example.com".to_owned()],
            },
        ),
        (
            "set_network",
            ControlRequest::SetNetwork {
                run_id: run,
                preset: NetworkPreset::Open,
            },
        ),
        ("policy", ControlRequest::Policy { run_id: run }),
    ];
    let mut connection = Connection::greeted(f.path()).await;
    for (row, refused) in rows {
        let method = refused.method();
        connection.send(&request(refused)).await;
        let failure = connection.answer(method).await.outcome.expect_err(row);
        assert_eq!(
            (failure.code, failure.message.as_str()),
            (
                ControlErrorCode::MethodNotFound,
                format!("{row} is not served on a run's hook socket").as_str()
            ),
            "{row}"
        );
    }
    assert!(!f.run.control().stop_token().is_cancelled());
    // Still open: a report is still answered.
    connection.send(&turn_check(&run)).await;
    drop(f.calls);
    assert_eq!(
        connection.failure(ControlMethod::TuiTurnCheck).await,
        ControlErrorCode::RunNotFound,
        "a run whose task is gone"
    );
}

/// `hello` lists the two reports and nothing else.
#[tokio::test]
async fn hello_lists_the_two_methods() {
    let f = Fixture::new();
    let mut connection = Connection::open(f.path()).await;

    connection.send(&hello()).await;

    match connection.answer(ControlMethod::Hello).await.outcome {
        Ok(ControlResponse::Hello { methods, .. }) => {
            assert_eq!(methods, ["tui_session_start", "tui_turn_check"]);
        }
        other => panic!("not a hello: {other:?}"),
    }
}

/// A report before `hello` closes the connection.
#[tokio::test]
async fn the_first_request_must_be_hello() {
    let f = Fixture::new();
    let mut connection = Connection::open(f.path()).await;

    connection.send(&turn_check(f.run.id())).await;

    assert_eq!(
        connection.failure(ControlMethod::TuiTurnCheck).await,
        ControlErrorCode::InvalidRequest
    );
    assert_eq!(connection.receive().await, None, "the connection is closed");
}

/// A line one byte past the bound is refused and closes the connection; one of exactly the bound
/// is parsed.
#[tokio::test]
async fn a_line_past_the_bound_closes() {
    let f = Fixture::new();
    let other = crate::allocate_run_id().expect("a run ID");
    let mut connection = Connection::greeted(f.path()).await;
    // Padding is whitespace JSON allows.
    let mut largest = turn_check(&other);
    largest.pop();
    largest.resize(MAX_CONTROL_MESSAGE_BYTES, b' ');
    largest.push(b'\n');
    connection.send(&largest).await;
    assert_eq!(
        connection.failure(ControlMethod::TuiTurnCheck).await,
        ControlErrorCode::RunNotFound,
        "a line of exactly the bound"
    );

    let mut longer = vec![b' '; MAX_CONTROL_MESSAGE_BYTES + 1];
    longer.push(b'\n');
    // The socket closes the connection before it reads the end, which can fail the write.
    let _ = connection.writer.write_all(&longer).await;

    assert_eq!(
        connection.failure(ControlMethod::TuiTurnCheck).await,
        ControlErrorCode::InvalidRequest
    );
    assert_eq!(connection.receive().await, None, "the connection is closed");
}

/// The 65th connection held open at once is closed when it is accepted.
#[tokio::test]
async fn connections_are_bounded() {
    let f = Fixture::new();
    let mut open = Vec::new();
    for _ in 0..64 {
        open.push(Connection::greeted(f.path()).await);
    }

    let mut refused = Connection::open(f.path()).await;
    let _ = refused.writer.write_all(&hello()).await;

    assert_eq!(refused.receive().await, None);
}

/// The socket's file is there while it serves and gone once it is dropped.
#[tokio::test]
async fn the_file_goes_with_the_socket() {
    let f = Fixture::new();
    let path = f.path().to_owned();
    assert_eq!(path, hook_socket_path(f.owner.socket_path()));
    assert!(path.try_exists().expect("check the socket"));

    drop(f.socket);

    assert!(!path.try_exists().expect("check the socket"));
}
