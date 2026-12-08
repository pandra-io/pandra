//! The hand-over of a run to the frontend's detacher at its `session` event, through the public
//! operations with the fake harness on `PATH`: a run and a resume call it once, after the event
//! and before the harness starts, with a new file in the run's directory for the owner's standard
//! error; a hand-over that failed fails the run with `detach_failed`, which the run keeps with
//! its result; one whose command is gone interrupts the run.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::common::Recorder;
use crate::common::runs::{RunFixture, request};
use pandra_fs::CancelToken;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{Context, DetachError, Detacher, EventSink, RunOutcome, Started};
use pandra_protocol::{
    ErrorCode, Event, EventDetail, InteractionMode, Outcome, RunId, SessionId, SessionStarted,
    StreamEvent,
};
use pandra_state::Sessions;
use pandra_test_support::{HarnessFixture, Scenario};
use serde_json::json;

/// The answer the fake harness gives.
const ANSWER: &str = "Looks good.";

/// What the test's detacher writes to the file it is given, so the test finds that file.
const MARK: &[u8] = b"handed over\n";

/// Cancels its token at the `session` event, as a signal the command forwards there would.
#[derive(Debug)]
struct CancelAtSession(CancelToken);

impl EventSink for CancelAtSession {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Session { .. }) {
            self.0.cancel();
        }
    }
}

/// Plants a regular file where the session's run directories go at the `session` event, so the
/// owner's stderr file cannot be created, and passes every event on to `events`.
#[derive(Debug)]
struct BlockRunsAtSession {
    sessions: PathBuf,
    events: Arc<Recorder>,
}

impl EventSink for BlockRunsAtSession {
    fn emit(&self, event: Event) {
        if let Event::Session { started, .. } = &event {
            let runs = self
                .sessions
                .join(started.session_id.to_string())
                .join("runs");
            fs::write(runs, "").expect("plant a file where the run directories go");
        }
        self.events.emit(event);
    }
}

/// What the test's detacher returns.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Answer {
    Detached,
    Failed,
    CommandGone,
}

/// One call of the test's detacher: the session it was given, and what the run had done by then.
#[derive(Debug, Clone)]
struct Call {
    started: SessionStarted,
    /// The `session` events emitted before the call.
    session_events: usize,
    /// The conversations the harness had started before the call.
    conversations: usize,
}

/// A detacher that records each run's call, writes [`MARK`] to the file it is given, and returns what
/// the test set.
#[derive(Debug)]
pub(crate) struct TestDetacher {
    answer: Answer,
    calls: Mutex<Vec<Call>>,
    /// The events and the harness of the run it watches, read at each call.
    watched: Option<(Arc<Recorder>, Arc<HarnessFixture>)>,
}

impl TestDetacher {
    /// A detacher that answers `answer` and watches nothing but its own calls.
    pub(crate) fn new(answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            answer,
            calls: Mutex::new(Vec::new()),
            watched: None,
        })
    }

    /// How many times it was called.
    pub(crate) fn count(&self) -> usize {
        self.calls.lock().expect("not poisoned").len()
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().expect("not poisoned").clone()
    }
}

impl Detacher for TestDetacher {
    fn detach(&self, started: Started<'_>, mut stderr: File) -> Result<(), DetachError> {
        // A quest's own hand-over is not one of a run's.
        let Started::Run(started) = started else {
            return Ok(());
        };
        stderr
            .write_all(MARK)
            .expect("write the owner's stderr file");
        let (session_events, conversations) = match &self.watched {
            Some((events, harness)) => (
                events
                    .events()
                    .iter()
                    .filter(|event| matches!(event, Event::Session { .. }))
                    .count(),
                conversations(harness),
            ),
            None => (0, 0),
        };
        self.calls.lock().expect("not poisoned").push(Call {
            started: started.clone(),
            session_events,
            conversations,
        });
        match self.answer {
            Answer::Detached => Ok(()),
            Answer::Failed => Err(DetachError::Failed(io::Error::from(
                io::ErrorKind::PermissionDenied,
            ))),
            Answer::CommandGone => Err(DetachError::CommandGone),
        }
    }
}

/// The conversations `harness` started: its starts with a prompt, `--version` left out.
fn conversations(harness: &HarnessFixture) -> usize {
    harness
        .invocations()
        .iter()
        .filter(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
        .count()
}

/// A project `reviewer` made by `pandra init`, with a home of its own and the fake harness on
/// `PATH` answering [`ANSWER`].
struct Fixture {
    inner: RunFixture,
    cx: Context,
}

impl Fixture {
    async fn new() -> Self {
        let inner = RunFixture::builder()
            .scenario(&Scenario::answer(ANSWER))
            .build()
            .await;
        let cx = inner.context(&[]);
        Self { inner, cx }
    }

    /// A detacher that answers `answer` and watches this fixture's run.
    fn detacher(&self, answer: Answer) -> Arc<TestDetacher> {
        Arc::new(TestDetacher {
            answer,
            calls: Mutex::new(Vec::new()),
            watched: Some((
                Arc::clone(self.inner.recorder()),
                Arc::clone(self.inner.harness()),
            )),
        })
    }

    /// Runs the project headless, handing it over to `detacher` when one is given.
    async fn run(&self, detacher: Option<&Arc<TestDetacher>>) -> RunOutcome {
        self.inner.run_in(&self.with(detacher), request()).await
    }

    /// Resumes `session` headless, handing it over to `detacher`.
    async fn resume(&self, session: &SessionId, detacher: &Arc<TestDetacher>) -> RunOutcome {
        let request = ResumeRequest {
            session: SessionChoice::Named(session.to_string()),
            prompt: ResumePrompt::Text("Now fix it.".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        };
        self.inner
            .resume_in(&self.with(Some(detacher)), request)
            .await
    }

    fn with(&self, detacher: Option<&Arc<TestDetacher>>) -> Context {
        match detacher {
            Some(detacher) => self
                .cx
                .clone()
                .with_detacher(Arc::<TestDetacher>::clone(detacher)),
            None => self.cx.clone(),
        }
    }

    fn sessions(&self) -> Sessions {
        self.inner.sessions()
    }

    /// The last run of `session`.
    fn last_run(&self, session: &SessionId) -> RunId {
        self.inner
            .record(session)
            .runs
            .last()
            .expect("a run")
            .run_id
    }

    /// The owner's stderr file of the run `run` of `session`.
    fn stderr_file(&self, session: &SessionId, run: &RunId) -> PathBuf {
        self.inner
            .data_dir()
            .join("sessions")
            .join(session.to_string())
            .join("runs")
            .join(run.to_string())
            .join("stderr.log")
    }

    /// The last `session` event.
    fn session_event(&self) -> SessionStarted {
        self.inner
            .recorded()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                Event::Session {
                    started: session, ..
                } => Some(session),
                _ => None,
            })
            .expect("a session event")
    }
}

fn session_of(outcome: &RunOutcome) -> SessionId {
    outcome.result.session_id.expect("a session was created")
}

#[tokio::test]
async fn a_run_hands_over_once_after_its_session_event_and_before_its_harness() {
    let fixture = Fixture::new().await;
    let detacher = fixture.detacher(Answer::Detached);

    let outcome = fixture.run(Some(&detacher)).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "the run goes on"
    );
    let id = session_of(&outcome);
    let [call] = detacher.calls().try_into().expect("called once");
    assert_eq!(call.started, fixture.session_event());
    assert_eq!(
        (call.session_events, call.conversations),
        (1, 0),
        "after the session event, before the harness"
    );
    let stderr = fixture.stderr_file(&id, &fixture.last_run(&id));
    assert_eq!(fs::read(stderr).expect("the owner's stderr file"), MARK);
}

#[tokio::test]
async fn a_resume_hands_over_once_as_a_run_does() {
    let fixture = Fixture::new().await;
    let id = session_of(&fixture.run(None).await);
    let detacher = fixture.detacher(Answer::Detached);

    let outcome = fixture.resume(&id, &detacher).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "the resume goes on"
    );
    let [call] = detacher.calls().try_into().expect("called once");
    assert_eq!(call.started, fixture.session_event());
    assert_eq!(call.started.session_id, id);
    assert_eq!(
        (call.session_events, call.conversations),
        (2, 1),
        "after the resume's session event, before its harness"
    );
    let stderr = fixture.stderr_file(&id, &fixture.last_run(&id));
    assert_eq!(fs::read(stderr).expect("the owner's stderr file"), MARK);
}

#[tokio::test]
async fn a_failed_hand_over_fails_the_run_before_its_harness_and_is_kept() {
    let fixture = Fixture::new().await;
    let detacher = fixture.detacher(Answer::Failed);

    let outcome = fixture.run(Some(&detacher)).await;

    assert_eq!(
        (outcome.result.outcome, outcome.exit_code()),
        (Outcome::Failed, 1)
    );
    assert_eq!(fixture.inner.conversations().len(), 0, "no harness starts");
    let id = session_of(&outcome);
    let run = fixture.last_run(&id);
    let [error] = fixture.inner.errors().try_into().expect("one error");
    assert_eq!(error.code, ErrorCode::DetachFailed);
    assert_eq!(
        error.details,
        Some(json!({ "session_id": id, "run_id": run })),
        "the details name the session and the run"
    );
    let kept = fixture
        .sessions()
        .kept_events(&id, &run)
        .expect("readable kept events")
        .expect("kept events");
    assert_eq!(
        kept,
        [
            StreamEvent::Error(error),
            StreamEvent::project(&Event::Result(outcome.result), EventDetail::Default)
                .expect("a result is projected"),
        ],
        "`session wait` finds the error and the result"
    );
}

#[tokio::test]
async fn a_stderr_file_that_cannot_be_created_fails_the_run_before_the_hand_over() {
    let fixture = Fixture::new().await;
    let detacher = fixture.detacher(Answer::Detached);
    let cx = fixture
        .with(Some(&detacher))
        .with_events(Arc::new(BlockRunsAtSession {
            sessions: fixture.inner.data_dir().join("sessions"),
            events: Arc::clone(fixture.inner.recorder()),
        }));

    let outcome = fixture.inner.run_in(&cx, request()).await;

    assert_eq!(
        (outcome.result.outcome, outcome.exit_code()),
        (Outcome::Failed, 1)
    );
    assert_eq!(detacher.count(), 0, "no owner is detached");
    assert_eq!(fixture.inner.conversations().len(), 0, "no harness starts");
    let id = session_of(&outcome);
    let error = fixture.inner.errors().into_iter().next().expect("an error");
    assert_eq!(error.code, ErrorCode::DetachFailed);
    assert_eq!(
        error.details,
        Some(json!({ "session_id": id, "run_id": fixture.last_run(&id) })),
        "the details name the session and the run"
    );
}

#[tokio::test]
async fn a_hand_over_whose_command_is_gone_interrupts_the_run() {
    let fixture = Fixture::new().await;
    let detacher = fixture.detacher(Answer::CommandGone);

    let outcome = fixture.run(Some(&detacher)).await;

    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    assert_eq!(detacher.count(), 1);
    assert_eq!(fixture.inner.conversations().len(), 0, "no harness starts");
}

#[tokio::test]
async fn a_run_cancelled_by_its_session_event_is_never_handed_over() {
    let fixture = Fixture::new().await;
    let detacher = fixture.detacher(Answer::Detached);
    let token = CancelToken::new();
    let cx = fixture
        .with(Some(&detacher))
        .with_cancel(token.clone())
        .with_events(Arc::new(CancelAtSession(token)));

    let outcome = fixture.inner.run_in(&cx, request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    assert_eq!(detacher.count(), 0, "no owner is detached");
    let id = session_of(&outcome);
    assert!(
        !fixture.stderr_file(&id, &fixture.last_run(&id)).exists(),
        "no stderr file is made"
    );
    assert_eq!(fixture.inner.conversations().len(), 0, "no harness starts");
}
