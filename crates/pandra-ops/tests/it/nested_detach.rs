//! A nested `--detach` links its child to the parent run's owner: the child reserves a place
//! after its preflight and before anything of it is recorded, names its session before the
//! hand-over, and ends `interrupted` when the parent goes first. A link that ends after its bind
//! stops the harness the reserved run left, only in the bound session and once its lock is free.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pandra_backend::{Leftover, process_start_time};
use pandra_fs::CancelToken;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, stop_reserved_leftover};
use pandra_ops::testing::begin_root;
use pandra_ops::{Context, ContextOptions, EventSink, Run, RunOutcome, RunOwner, RunRequest};
use pandra_protocol::{
    ControlMethod, ControlRequest, ControlResponse, ErrorCode, Event, InteractionMode, Outcome,
    ProtocolRange, RequestEnvelope, RequestKey, ResponseEnvelope, RunId, SessionId,
};
use pandra_state::{LaunchRecord, LockAttempt};
use pandra_test_support::claude_steps::{
    assistant_text, expect_message, init, lifecycle, named_result,
};
use pandra_test_support::{PROMPT_ACK, Scenario, Step, skip_as_root};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::{Child, Command};

use crate::common::Recorder;
use crate::common::runs::{RunFixture, request};
use crate::detach::{Answer, TestDetacher};
use crate::remove::INTERRUPTED;

mod stops;

/// A parent run begun on an owner of its own in `f`'s home, with no harness.
struct Parent {
    owner: RunOwner,
    run: Run,
}

impl Parent {
    fn begin(f: &RunFixture, interaction: InteractionMode) -> Self {
        let cx = f.context(&[]);
        let owner = RunOwner::start_in(&cx, f.temp.path()).expect("start owning runs");
        let run = begin_root(&cx, &owner, interaction, None).expect("begin");
        Self { owner, run }
    }

    fn id(&self) -> RunId {
        *self.run.id()
    }

    fn socket(&self) -> &Path {
        self.owner.socket_path()
    }
}

/// A context of a nested invocation under `parent` that detaches to `detacher`, with a cancel
/// token of its own, as a child's owner is a process of its own.
fn child_context(f: &RunFixture, parent: &RunId, detacher: &Arc<TestDetacher>) -> Context {
    f.context(&[("PANDRA_RUN_ID", parent.to_string())])
        .with_detacher(Arc::<TestDetacher>::clone(detacher))
        .with_cancel(CancelToken::new())
}

/// The run records of `f`'s data directory.
fn run_records(f: &RunFixture) -> usize {
    fs::read_dir(f.data_dir().join("run"))
        .expect("the run records")
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        })
        .count()
}

/// What a refused child must not have left: sessions, run records, and harness starts.
fn footprint(f: &RunFixture) -> (usize, usize, usize) {
    let sessions = f.sessions().list().expect("listed").len();
    (sessions, run_records(f), f.conversations().len())
}

/// A raw connection to an owner's socket, as another process would open it.
pub(crate) struct Link {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Link {
    /// A connection that said `hello` and reserved a place for `child` among `parent`'s children.
    async fn reserve(socket: &Path, parent: &RunId, child: &RunId) -> Self {
        let (read, writer) = UnixStream::connect(socket)
            .await
            .expect("connect")
            .into_split();
        let mut link = Self {
            reader: BufReader::new(read),
            writer,
        };
        let hello = ControlRequest::Hello {
            protocol: ProtocolRange { min: 1, max: 1 },
            pandra_version: "0.0.0".to_owned(),
        };
        assert!(link.ask(hello, ControlMethod::Hello).await.is_ok(), "hello");
        let reserve = ControlRequest::LinkReserve {
            run_id: *parent,
            child_run_id: *child,
        };
        assert_eq!(
            link.ask(reserve, ControlMethod::LinkReserve).await,
            Ok(ControlResponse::LinkReserved {}),
            "the place is reserved"
        );
        link
    }

    /// Reports that the child completed with `text`, and returns once the owner kept it.
    pub(crate) async fn completed(&mut self, text: &str) {
        let outcome = ControlRequest::LinkOutcome {
            outcome: Outcome::Completed,
            exit_code: Some(0),
            text: Some(text.to_owned()),
            text_bytes: u64::try_from(text.len()).expect("a short text"),
        };
        assert_eq!(
            self.ask(outcome, ControlMethod::LinkOutcome).await,
            Ok(ControlResponse::LinkKept {}),
            "the outcome is kept"
        );
    }

    /// Ends the link from this side and waits until the owner has handled its end and closed it.
    async fn close(mut self) {
        self.writer.shutdown().await.expect("end the link");
        tokio::time::timeout(Duration::from_secs(10), self.ended())
            .await
            .expect("the owner handled the end in time");
    }

    /// Waits until the owner closes the link.
    pub(crate) async fn ended(&mut self) {
        let mut rest = Vec::new();
        let read = self.reader.read_until(b'\n', &mut rest).await;
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "the owner sent {rest:?} instead of closing the link"
        );
    }

    async fn bind(&mut self, session: &SessionId) {
        let bind = ControlRequest::LinkBind {
            session_id: *session,
            name: None,
        };
        assert_eq!(
            self.ask(bind, ControlMethod::LinkBind).await,
            Ok(ControlResponse::LinkBound {}),
            "the session is bound"
        );
    }

    async fn ask(
        &mut self,
        request: ControlRequest,
        method: ControlMethod,
    ) -> Result<ControlResponse, pandra_protocol::ControlFailure> {
        let line = RequestEnvelope {
            id: RequestKey::Number(1.into()),
            request,
        }
        .to_line();
        self.writer.write_all(&line).await.expect("send");
        let mut answer = Vec::new();
        self.reader
            .read_until(b'\n', &mut answer)
            .await
            .expect("an answer");
        ResponseEnvelope::parse(&answer, method)
            .expect("a valid answer")
            .outcome
    }
}

/// A `/bin/sleep` that leads its own group, as a harness does, left under the launch of the run
/// `run` of `f`, which then records no exit code.
fn leave_sleep(f: &RunFixture, run: &RunId) -> Child {
    let sleep = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("a leftover process");
    let pid = sleep.id().expect("running");
    let sessions = f.sessions();
    let mut record = sessions.read_run(run).expect("readable").expect("the run");
    record.launch = Some(LaunchRecord {
        pid,
        started_at: process_start_time(pid).expect("its start time"),
    });
    record.exit_code = None;
    sessions.write_run(&record).expect("write the run");
    sleep
}

/// A session of `f` whose one run completed, and that run.
async fn finished_session(f: &RunFixture) -> (SessionId, RunId) {
    let outcome = f.run(request()).await;
    f.assert_ok(&outcome);
    let session = outcome.result.session_id.expect("a session");
    let run = f.record(&session).runs[0].run_id;
    (session, run)
}

/// Waits up to `limit` for `sleep` to end, and gives the signal that ended it.
async fn ended_by(sleep: &mut Child, limit: Duration) -> Option<i32> {
    tokio::time::timeout(limit, sleep.wait())
        .await
        .ok()
        .and_then(|status| status.expect("waited").signal())
}

#[tokio::test]
async fn a_refused_child_records_nothing() {
    let f = RunFixture::new().await;
    let tui = Parent::begin(&f, InteractionMode::Tui);
    let acp = Parent::begin(&f, InteractionMode::Acp);
    let ended = Parent::begin(&f, InteractionMode::Headless);
    let ended_id = ended.id();
    let Parent {
        owner: ended_owner,
        run: ended_run,
    } = ended;
    ended_run
        .finish(&f.context(&[]), INTERRUPTED)
        .expect("finished");
    let full = Parent::begin(&f, InteractionMode::Headless);
    let mut held = Vec::new();
    for _ in 0..4 {
        let child = pandra_ops::allocate_run_id().expect("a run ID");
        held.push(Link::reserve(full.socket(), &full.id(), &child).await);
    }
    let rows = [
        ("a TUI parent", tui.id(), ErrorCode::NestedModeUnsupported),
        ("an ACP parent", acp.id(), ErrorCode::NestedModeUnsupported),
        (
            "a parent that ended",
            ended_id,
            ErrorCode::ParentRunNotFound,
        ),
        (
            "a parent with four children",
            full.id(),
            ErrorCode::DetachedChildrenExceeded,
        ),
    ];
    for (name, parent, code) in rows {
        let before = footprint(&f);
        let detacher = TestDetacher::new(Answer::Detached);

        let outcome = f
            .run_in(&child_context(&f, &parent, &detacher), request())
            .await;

        assert_eq!(outcome.exit_code(), 1, "{name}");
        assert_eq!(f.last_error().code, code, "{name}");
        assert_eq!(footprint(&f), before, "{name}: nothing recorded or started");
        assert_eq!(detacher.count(), 0, "{name}: not handed over");
    }
    drop(ended_owner);
}

#[tokio::test]
async fn a_sandbox_s_refusal_of_the_parent_s_socket_records_nothing() {
    // Root connects to a socket whatever its mode.
    if skip_as_root() {
        return;
    }
    let f = RunFixture::new().await;
    let parent = Parent::begin(&f, InteractionMode::Headless);
    fs::set_permissions(parent.socket(), fs::Permissions::from_mode(0o000)).expect("chmod");
    let before = footprint(&f);
    let detacher = TestDetacher::new(Answer::Detached);

    let outcome = f
        .run_in(&child_context(&f, &parent.id(), &detacher), request())
        .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessSandboxed);
    let call = error.issues[0]
        .details
        .as_ref()
        .and_then(|details| details["call"].as_str().map(str::to_owned));
    assert_eq!(call.as_deref(), Some("connect"));
    assert_eq!(footprint(&f), before, "nothing recorded or started");
    assert_eq!(detacher.count(), 0, "not handed over");
}

#[tokio::test]
async fn a_resumed_child_reserves_too() {
    let f = RunFixture::new().await;
    let (session, _) = finished_session(&f).await;
    let runs = f.record(&session).runs.len();
    let parent = Parent::begin(&f, InteractionMode::Tui);
    let before = footprint(&f);
    let detacher = TestDetacher::new(Answer::Detached);
    let resume = ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("Now fix it.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    };

    let outcome = f
        .resume_in(&child_context(&f, &parent.id(), &detacher), resume)
        .await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(f.last_error().code, ErrorCode::NestedModeUnsupported);
    assert_eq!(footprint(&f), before, "nothing recorded or started");
    assert_eq!(
        f.record(&session).runs.len(),
        runs,
        "the session took no run"
    );
    assert_eq!(detacher.count(), 0, "not handed over");
}

/// Stops the parent run at the child's `session` event, and records every event.
#[derive(Debug)]
struct StopParentAtSession {
    parent: CancelToken,
    events: Arc<Recorder>,
}

impl EventSink for StopParentAtSession {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Session { .. }) {
            self.parent.cancel();
        }
        self.events.emit(event);
    }
}

#[tokio::test]
async fn a_parent_stopped_before_the_hand_over_interrupts_the_child() {
    let f = RunFixture::new().await;
    let parent = Parent::begin(&f, InteractionMode::Headless);
    let detacher = TestDetacher::new(Answer::Detached);
    let sink = StopParentAtSession {
        parent: parent.run.control().stop_token().clone(),
        events: Arc::clone(f.recorder()),
    };
    let cx = child_context(&f, &parent.id(), &detacher).with_events(Arc::new(sink));

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    assert_eq!(detacher.count(), 0, "not handed over");
    assert!(f.conversations().is_empty(), "no harness started");
    let session = outcome.result.session_id.expect("the child's session");
    let record = f.record(&session);
    assert!(record.conversation.is_none(), "no conversation");
    let run = f
        .sessions()
        .read_run(&record.runs[0].run_id)
        .expect("readable")
        .expect("the child's run is kept");
    assert_eq!(run.outcome, Some(Outcome::Interrupted));
}

#[tokio::test]
async fn a_bind_to_a_live_session_stops_nothing() {
    let scenario = Scenario::claude_taking([
        Step::WaitFile("go".to_owned()),
        Step::Emit(assistant_text("CHILD")),
        Step::Emit(named_result("CHILD", &["${prompt}"])),
    ]);
    let f = RunFixture::builder()
        .scenario(&scenario)
        .options(ContextOptions {
            link_lock_wait: Some(Duration::from_millis(200)),
            ..ContextOptions::default()
        })
        .build()
        .await;
    let parent = Parent::begin(&f, InteractionMode::Headless);
    let detacher = TestDetacher::new(Answer::Detached);
    let cx = child_context(&f, &parent.id(), &detacher);
    let claimed = async {
        // The child's harness has started, so its run and session are recorded.
        crate::common::runs::acknowledged(f.harness(), PROMPT_ACK).await;
        let (session, run) = {
            let listed = f.sessions().list().expect("listed");
            let [pandra_state::Listed::Record(record)] = listed.as_slice() else {
                panic!("one session: {listed:?}");
            };
            (record.id, record.runs[0].run_id)
        };
        let mut link = Link::reserve(parent.socket(), &parent.id(), &run).await;
        link.bind(&session).await;
        // The owner closes the link only once it has tried the live child's lock and given up,
        // after the 200 ms the context sets rather than the 5 seconds of production.
        tokio::time::timeout(Duration::from_secs(3), link.close())
            .await
            .expect("the owner gave up within the wait the context sets");
        fs::write(f.harness().path_dir().join("go"), "").expect("let the child answer");
    };

    let (outcome, ()) = tokio::join!(f.run_in(&cx, request()), claimed);

    f.assert_ok(&outcome);
    assert_eq!(
        outcome.answer.and_then(|answer| answer.text).as_deref(),
        Some("CHILD")
    );
}

#[tokio::test]
async fn a_link_s_end_stops_the_reserved_run_of_its_session() {
    let f = RunFixture::new().await;
    let (session, run) = finished_session(&f).await;
    let mut sleep = leave_sleep(&f, &run);
    let parent = Parent::begin(&f, InteractionMode::Headless);
    let mut link = Link::reserve(parent.socket(), &parent.id(), &run).await;
    link.bind(&session).await;

    drop(link);

    assert_eq!(
        ended_by(&mut sleep, Duration::from_secs(10)).await,
        Some(15),
        "stopped by SIGTERM"
    );
}

#[tokio::test]
async fn a_leftover_of_another_session_is_left_alone() {
    let f = RunFixture::new().await;
    let (_, run) = finished_session(&f).await;
    let (other, _) = finished_session(&f).await;
    let mut sleep = leave_sleep(&f, &run);

    let stopped = stop_reserved_leftover(f.context(&[]).dirs(), &other, &run, Duration::ZERO).await;

    assert_eq!(stopped, Leftover::Absent);
    assert!(
        sleep.try_wait().expect("looked at").is_none(),
        "a run another session's link names is left alone"
    );
}

#[tokio::test]
async fn a_link_s_end_waits_for_a_lock_still_held() {
    let f = RunFixture::new().await;
    let (session, run) = finished_session(&f).await;
    let mut sleep = leave_sleep(&f, &run);
    let cx = f.context(&[]);
    let LockAttempt::Acquired(lock) = f.sessions().try_lock_session(&session).expect("tried")
    else {
        panic!("the session is free");
    };
    let stop = stop_reserved_leftover(cx.dirs(), &session, &run, Duration::from_secs(10));
    let mut stop = std::pin::pin!(stop);

    // Only the tries while the lock is held run on paused time, which passes a second of them
    // at once.
    tokio::time::pause();
    let pending = tokio::time::timeout(Duration::from_secs(1), stop.as_mut()).await;
    tokio::time::resume();
    assert!(pending.is_err(), "the stop waits while the lock is held");
    assert!(sleep.try_wait().expect("looked at").is_none());
    drop(lock);

    let (stopped, signal) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(10), stop),
        ended_by(&mut sleep, Duration::from_secs(10))
    );

    assert_eq!(stopped.expect("the stop ends"), Leftover::Stopped);
    assert_eq!(signal, Some(15), "stopped by SIGTERM");
}

/// Runs `future`, failing the test when it takes longer than any row needs. The runs are boxed,
/// since they hold several runs' futures.
fn bounded<T>(future: impl Future<Output = T>) -> impl Future<Output = T> {
    let future = Box::pin(future);
    async move {
        tokio::time::timeout(Duration::from_secs(30), future)
            .await
            .expect("the runs ended in time")
    }
}

/// Waits until a harness of `f` took its prompt, and removes the acknowledgement, so the next
/// start's can be waited for.
async fn started(f: &RunFixture) {
    let ack = f.harness().path_dir().join(PROMPT_ACK);
    crate::common::runs::acknowledged(f.harness(), PROMPT_ACK).await;
    fs::remove_file(ack).expect("remove the acknowledgement");
}

/// Lets a waiting harness of `f` go on past `file`.
fn release(f: &RunFixture, file: &str) {
    fs::write(f.harness().path_dir().join(file), "").expect("release the harness");
}

/// The run of the one session of `f`, a parent whose harness runs.
fn only_run(f: &RunFixture) -> RunId {
    let listed = f.sessions().list().expect("listed");
    let [pandra_state::Listed::Record(record)] = listed.as_slice() else {
        panic!("one session: {listed:?}");
    };
    record.runs[0].run_id
}

/// The texts of the synthetic user lines the first harness of `f` read: the parent's outcome
/// messages.
fn outcome_messages(f: &RunFixture) -> Vec<String> {
    f.conversations()[0]
        .stdin
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|line| line["type"] == "user" && line["isSynthetic"] == true)
        .map(|line| {
            line["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

/// A parent whose first turn waits for `parent.go` and answers `first`, and whose turn for one
/// outcome message answers `then`.
fn parent_scenario(first: Value, then: Value) -> Scenario {
    Scenario::claude_taking([
        Step::WaitFile("parent.go".to_owned()),
        Step::Emit(first),
        expect_message("outcome", None),
        lifecycle("${outcome}", "queued"),
        lifecycle("${outcome}", "started"),
        init(),
        Step::Emit(then),
    ])
}

/// A child that answers `text` once `file` exists.
fn child_scenario(file: &str, text: &str) -> Scenario {
    Scenario::claude_taking([
        Step::WaitFile(file.to_owned()),
        Step::Emit(assistant_text(text)),
        Step::Emit(named_result(text, &["${prompt}"])),
    ])
}

/// Runs a parent of `request` with `parent` playing, and a child under it with `child` playing,
/// once the parent took its prompt; the parent's turn ends while the child counts, and the child
/// answers once the parent waits. Gives the parent's and the child's outcomes.
async fn tree(
    f: &RunFixture,
    request: RunRequest,
    parent: &Scenario,
    child: &Scenario,
) -> (RunOutcome, RunOutcome) {
    f.play(parent);
    let detacher = TestDetacher::new(Answer::Detached);
    let children = async {
        started(f).await;
        let parent_run = only_run(f);
        f.play(child);
        let cx = child_context(f, &parent_run, &detacher);
        let steps = async {
            started(f).await;
            release(f, "parent.go");
            f.waiting_for_background().await;
            release(f, "child.go");
        };
        let (child, ()) = tokio::join!(f.run_in(&cx, crate::common::runs::request()), steps);
        child
    };
    let parent_cx = f.context(&[]);
    bounded(async { tokio::join!(f.run_in(&parent_cx, request), children) }).await
}

#[tokio::test]
async fn a_child_s_outcome_reaches_its_waiting_parent() {
    let f = RunFixture::new().await;
    let parent = parent_scenario(
        named_result("PARENT-WAITING", &["${prompt}"]),
        named_result("PARENT-DONE", &["${outcome}"]),
    );

    let (parent, child) = tree(
        &f,
        request(),
        &parent,
        &child_scenario("child.go", "CHILD-ANSWER"),
    )
    .await;

    f.assert_ok(&parent);
    assert_eq!(
        parent.answer.and_then(|answer| answer.text).as_deref(),
        Some("PARENT-DONE")
    );
    assert_eq!(child.result.outcome, Outcome::Completed);
    let session = child.result.session_id.expect("the child's session");
    let [message] = outcome_messages(&f)
        .try_into()
        .expect("one outcome message");
    assert!(
        message.contains(&format!(
            "- {session}: completed, exit code 0\n  > CHILD-ANSWER"
        )),
        "{message}"
    );
}

#[tokio::test]
async fn a_schema_run_waits_for_its_children_before_an_accepted_answer() {
    let f = RunFixture::new().await;
    let mut structured = named_result(r#"{"word":"done"}"#, &["${outcome}"]);
    structured["structured_output"] = serde_json::json!({"word": "done"});
    let parent = parent_scenario(named_result("not a word", &["${prompt}"]), structured);

    let (parent, _) = tree(
        &f,
        crate::common::runs::structured_request(&f),
        &parent,
        &child_scenario("child.go", "CHILD-ANSWER"),
    )
    .await;

    f.assert_ok(&parent);
    assert_eq!(
        parent.answer.and_then(|answer| answer.data),
        Some(serde_json::json!({"word": "done"}))
    );
}

#[tokio::test]
async fn a_long_answer_reaches_the_parent_cut() {
    let f = RunFixture::new().await;
    let parent = parent_scenario(
        named_result("PARENT-WAITING", &["${prompt}"]),
        named_result("PARENT-DONE", &["${outcome}"]),
    );
    let long = "a".repeat(1_572_864);

    let (parent, child) = tree(&f, request(), &parent, &child_scenario("child.go", &long)).await;

    f.assert_ok(&parent);
    assert_eq!(child.result.outcome, Outcome::Completed);
    let [message] = outcome_messages(&f)
        .try_into()
        .expect("one outcome message");
    assert!(
        message.ends_with("  > [cut after 2000 of 1572864 bytes]"),
        "{}",
        &message[message.len().saturating_sub(200)..]
    );
}

#[tokio::test]
async fn outcomes_that_end_together_are_all_delivered() {
    // The second child ends while the first's outcome is being handed over; the harness answers
    // that first message only once the test lets it.
    let f = RunFixture::new().await;
    f.play(&Scenario::claude_taking([
        Step::WaitFile("parent.go".to_owned()),
        Step::Emit(named_result("PARENT-WAITING", &["${prompt}"])),
        expect_message("first", Some("first.ack")),
        Step::WaitFile("handed.go".to_owned()),
        lifecycle("${first}", "queued"),
        expect_message("second", None),
        lifecycle("${second}", "queued"),
        lifecycle("${first}", "started"),
        lifecycle("${second}", "started"),
        init(),
        Step::Emit(named_result("PARENT-DONE", &["${first}", "${second}"])),
    ]));
    let detacher = TestDetacher::new(Answer::Detached);
    let children = async {
        started(&f).await;
        let parent_run = only_run(&f);
        let cx = child_context(&f, &parent_run, &detacher);
        f.play(&child_scenario("a.go", "A"));
        let a = f.run_in(&cx, request());
        let b = async {
            started(&f).await;
            f.play(&child_scenario("b.go", "B"));
            let b = f.run_in(&cx, request());
            let steps = async {
                started(&f).await;
                release(&f, "parent.go");
                f.waiting_for_background().await;
                release(&f, "a.go");
                crate::common::runs::acknowledged(f.harness(), "first.ack").await;
                release(&f, "b.go");
            };
            let (b, ()) = tokio::join!(b, steps);
            b
        };
        let (a, b) = tokio::join!(a, b);
        release(&f, "handed.go");
        (a, b)
    };

    let parent_cx = f.context(&[]);
    let (parent, (a, b)) =
        bounded(async { tokio::join!(f.run_in(&parent_cx, request()), children) }).await;

    f.assert_ok(&parent);
    let messages = outcome_messages(&f).join("\n");
    for child in [a, b] {
        let session = child.result.session_id.expect("a child's session");
        assert!(
            messages.contains(&session.to_string()),
            "{session}: {messages}"
        );
    }
}

#[tokio::test]
async fn a_child_that_leaves_before_its_bind_ends_the_wait_without_a_turn() {
    let f = RunFixture::new().await;
    f.play(&Scenario::claude_taking([
        Step::WaitFile("parent.go".to_owned()),
        Step::Emit(named_result("PARENT-WAITING", &["${prompt}"])),
    ]));
    let leaving = async {
        started(&f).await;
        let parent_run = only_run(&f);
        let socket = f
            .sessions()
            .read_run(&parent_run)
            .expect("readable")
            .and_then(|record| record.socket)
            .expect("the parent's socket");
        let child = pandra_ops::allocate_run_id().expect("a run ID");
        let link = Link::reserve(Path::new(&socket), &parent_run, &child).await;
        release(&f, "parent.go");
        f.waiting_for_background().await;
        drop(link);
    };

    let parent_cx = f.context(&[]);
    let (parent, ()) =
        bounded(async { tokio::join!(f.run_in(&parent_cx, request()), leaving) }).await;

    f.assert_ok(&parent);
    assert_eq!(
        parent.answer.and_then(|answer| answer.text).as_deref(),
        Some("PARENT-WAITING")
    );
    assert_eq!(outcome_messages(&f), Vec::<String>::new(), "no message");
}

/// Plays `count` children of the run of `f` over its owner's socket, once its harness took the
/// prompt: each reserves a place and binds a session.
pub(crate) async fn children_of(f: &RunFixture, count: usize) -> Vec<Link> {
    crate::common::runs::acknowledged(f.harness(), PROMPT_ACK).await;
    let parent = only_run(f);
    let socket = f
        .sessions()
        .read_run(&parent)
        .expect("readable")
        .and_then(|record| record.socket)
        .expect("the parent's socket");
    let mut links = Vec::new();
    for _ in 0..count {
        let child = pandra_ops::allocate_run_id().expect("a run ID");
        let mut link = Link::reserve(Path::new(&socket), &parent, &child).await;
        link.bind(&pandra_ops::allocate_session_id().expect("a session ID"))
            .await;
        links.push(link);
    }
    links
}

/// [`children_of`], then lets the harness end its turn on `parent.go` and waits until the run
/// waits for the children.
pub(crate) async fn waiting_parent(f: &RunFixture, count: usize) -> Vec<Link> {
    let links = children_of(f, count).await;
    release(f, "parent.go");
    f.waiting_for_background().await;
    links
}

#[tokio::test]
async fn a_link_in_its_cleanup_closes_when_the_run_stops() {
    let f = RunFixture::builder()
        .options(ContextOptions {
            link_lock_wait: Some(Duration::from_secs(60)),
            ..ContextOptions::default()
        })
        .build()
        .await;
    let (session, run) = finished_session(&f).await;
    // The owner's cleanup of the link below waits for this lock.
    let LockAttempt::Acquired(_lock) = f.sessions().try_lock_session(&session).expect("tried")
    else {
        panic!("the session is free");
    };
    let parent = Parent::begin(&f, InteractionMode::Headless);
    let mut link = Link::reserve(parent.socket(), &parent.id(), &run).await;
    link.bind(&session).await;
    let refused = link
        .ask(
            ControlRequest::Status {
                run_id: parent.id(),
            },
            ControlMethod::Status,
        )
        .await;
    assert!(refused.is_err(), "a link takes no status: {refused:?}");

    parent.run.control().request_stop();

    tokio::time::timeout(Duration::from_secs(5), link.ended())
        .await
        .expect("the link closes when the run stops, not when its cleanup ends");
}

/// Names the directory the owner role and its test share.
const ROLE_ROOT: &str = "PANDRA_TEST_LINK_ROOT";

/// The owner half of the test below: begins a headless run, writes its socket and run ID, and
/// once the test says the link is admitted starts a process that outlives it, as a harness the run
/// starts after an admission can, then waits to be killed.
#[tokio::test]
#[ignore = "runs only as a child of a_process_started_after_a_link_s_admission_does_not_hold_it"]
async fn link_owner_role() {
    if std::env::var(pandra_test_support::CHILD_ENV).as_deref() != Ok("link-owner") {
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os(ROLE_ROOT).expect("the test's directory"));
    let cx = pandra_ops::testing::ContextBuilder::new(&root)
        .vars(pandra_test_support::hermetic_env(&root))
        .build()
        .expect("HOME is set");
    let owner = RunOwner::start_in(&cx, &root).expect("start owning runs");
    let run = begin_root(&cx, &owner, InteractionMode::Headless, None).expect("begin");
    let socket = owner.socket_path().display().to_string();
    fs::write(root.join("owner"), format!("{socket}\n{}\n", run.id())).expect("write the owner");
    println!("listening");
    while !root.join("admitted").exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Not stopped when the helper is killed, as a harness outlives a killed owner.
    let harness = Command::new("/bin/sleep")
        .arg("1000")
        .spawn()
        .expect("start a process");
    let pid = harness.id().expect("running");
    fs::write(root.join("harness"), pid.to_string()).expect("write its process ID");
    println!("started");
    std::future::pending::<()>().await;
    drop(harness);
}

#[tokio::test]
async fn a_process_started_after_a_link_s_admission_does_not_hold_it() {
    let temp = pandra_test_support::TempDir::new();
    let root = temp.path();
    let mut owner = pandra_test_support::ChildTest::spawn(
        "nested_detach::link_owner_role",
        "link-owner",
        &[(ROLE_ROOT, root.as_os_str())],
    );
    owner.wait_line("listening");
    let written = fs::read_to_string(root.join("owner")).expect("the owner's socket and run");
    let [socket, run] = written
        .lines()
        .collect::<Vec<_>>()
        .try_into()
        .expect("two lines");
    let parent: RunId = run.parse().expect("a run ID");
    let child = pandra_ops::allocate_run_id().expect("a run ID");
    let mut link = Link::reserve(Path::new(socket), &parent, &child).await;
    fs::write(root.join("admitted"), "").expect("say the link is admitted");
    owner.wait_line("started");
    let harness: i32 = fs::read_to_string(root.join("harness"))
        .expect("its process ID")
        .parse()
        .expect("a process ID");

    // Killed, so the owner shuts nothing down: only the closing of its descriptors ends the link.
    owner.kill();
    let closed = tokio::time::timeout(Duration::from_secs(5), link.ended()).await;

    let process = rustix::process::Pid::from_raw(harness).expect("a process ID");
    let _ = rustix::process::kill_process(process, rustix::process::Signal::KILL);
    closed.expect("the link ends with its owner, whatever the process started after it holds");
}
