//! The session a run makes: `--rm`, the answer before the close, the active session, its exit code, and its workspace.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pandra_fs::CancelToken;
use pandra_ops::{
    EventSink, OutputSchemaSource, RemoveOnExit, RunOutcome, RunRequest, WorkspaceChoice,
};
use pandra_protocol::{Event, Outcome, SessionState};
use pandra_state::{Sessions, Store, WorkspaceOwner, generated_workspace_dir, home_dir};
use pandra_test_support::{GitFixture, HarnessFixture, Scenario, Step, TempDir, link_git};
use rustix::process::{Pid, test_kill_process};
use serde_json::json;

use super::{ANSWER, assert_kept, error_event, kinds, session_event, session_of};
use crate::common::Recorder;
use crate::common::runs::{RunFixture, request};

/// How often a test polls a record it waits for.
pub(super) const POLL: Duration = Duration::from_millis(20);

/// How long a test waits for a run to get somewhere before it fails.
pub(super) const PATIENCE: Duration = Duration::from_secs(20);

/// The answer scenario that first writes `notes.md` into its working directory.
fn writes_notes() -> Scenario {
    let mut scenario = Scenario::answer(ANSWER);
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    scenario
}

/// A configured `read-only` reaches Claude Code: it starts in `dontAsk`, which it reports, and the
/// run answers.
#[tokio::test]
async fn a_configured_read_only_runs_in_dont_ask() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    f.configure("[defaults]\npermission-mode = \"read-only\"\n");

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [start] = f.conversations().try_into().expect("one start");
    let mode = start
        .argv
        .iter()
        .skip_while(|arg| *arg != "--permission-mode")
        .nth(1);
    assert_eq!(mode.map(String::as_str), Some("dontAsk"));
}

/// Notes whether the session's record still exists when the `result` event arrives, and passes
/// every event on to `events`.
#[derive(Debug)]
struct RecordAtResult {
    sessions: Sessions,
    exists: Mutex<Option<bool>>,
    events: Arc<Recorder>,
}

impl EventSink for RecordAtResult {
    fn emit(&self, event: Event) {
        if let Event::Result(result) = &event
            && let Some(id) = &result.session_id
        {
            let exists = self.sessions.read(id).expect("a readable record").is_some();
            *self.exists.lock().expect("not poisoned") = Some(exists);
        }
        self.events.emit(event);
    }
}

#[tokio::test]
async fn rm_removes_the_session() {
    let f = RunFixture::with_scenario(&writes_notes()).await;
    let sink = Arc::new(RecordAtResult {
        sessions: f.sessions(),
        exists: Mutex::new(None),
        events: Arc::clone(f.recorder()),
    });
    let cx = f
        .context(&[])
        .with_events(Arc::<RecordAtResult>::clone(&sink));

    let outcome = f
        .run_in(
            &cx,
            RunRequest {
                remove: RemoveOnExit::Remove,
                ..request()
            },
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let id = session_of(&outcome);
    assert_eq!(f.sessions().read(&id).expect("readable"), None);
    assert!(!generated_workspace_dir(&f.data_dir(), &WorkspaceOwner::Session(id)).exists());
    assert!(!home_dir(&f.data_dir(), &id).exists());
    let digest = session_event(&f).package_digest;
    let store = Store::open(f.context(&[]).dirs()).expect("open the store");
    assert!(
        store.package(&digest).expect("readable").is_none(),
        "the build cache is released"
    );
    assert_eq!(
        *sink.exists.lock().expect("not poisoned"),
        Some(false),
        "the result comes after the removal"
    );
    assert_eq!(kinds(&f).last().map(String::as_str), Some("result"));
}

/// At the first `answer` event, notes whether the harness still runs and interrupts the run, as
/// a signal while the harness closes would, and passes every event on to `events`.
#[derive(Debug)]
struct InterruptAtAnswer {
    harness: Arc<HarnessFixture>,
    cancel: CancelToken,
    harness_alive: OnceLock<bool>,
    events: Arc<Recorder>,
}

impl EventSink for InterruptAtAnswer {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Answer(_)) && self.harness_alive.get().is_none() {
            let pid = self
                .harness
                .invocations()
                .pop()
                .and_then(|invocation| Pid::from_raw(invocation.pid))
                .expect("the harness started");
            self.harness_alive
                .set(test_kill_process(pid).is_ok())
                .expect("one answer sets it");
            self.cancel.cancel();
        }
        self.events.emit(event);
    }
}

/// The answer is the result of the prompt: it goes out as soon as the turn completes, before the
/// harness is closed, and an interrupt that arrives while the harness is closing leaves the run
/// completed with exit code 0, because the answer was already given.
#[tokio::test]
async fn answer_precedes_the_close_and_an_interrupt_in_it() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    let sink = Arc::new(InterruptAtAnswer {
        harness: Arc::clone(f.harness()),
        cancel: f.cancel().clone(),
        harness_alive: OnceLock::new(),
        events: Arc::clone(f.recorder()),
    });
    let cx = f
        .context(&[])
        .with_events(Arc::<InterruptAtAnswer>::clone(&sink));

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(
        sink.harness_alive.get().copied(),
        Some(true),
        "the answer goes out while the harness still runs"
    );
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(outcome.exit_code(), 0);
    let kinds = kinds(&f);
    assert!(!kinds.iter().any(|kind| kind == "error"), "{kinds:?}");
    assert_eq!(kinds.last().map(String::as_str), Some("result"));
    let run_id = f.record(&session_of(&outcome)).runs[0].run_id;
    let run = f
        .sessions()
        .read_run(&run_id)
        .expect("a readable run record")
        .expect("a run record");
    // The record keeps the harness's own exit code, which depends on whether the interrupt
    // reached the harness before it closed, so only the outcome is checked.
    assert_eq!(run.outcome, Some(Outcome::Completed));
}

/// A new session is `active` once its harness names the conversation, while its first turn still
/// runs, not `creating` until the turn ends.
#[tokio::test]
async fn a_new_session_is_active_while_its_turn_runs() {
    let f = RunFixture::with_scenario(&Scenario::slow_until_interrupt()).await;

    let watch = async {
        let started = Instant::now();
        let active = loop {
            let session = f.with_events(|events| {
                events.iter().find_map(|event| match event {
                    Event::Session {
                        started: session, ..
                    } => Some(session.session_id),
                    _ => None,
                })
            });
            let state = session
                .and_then(|session| f.sessions().read(&session).ok().flatten())
                .map(|record| record.state);
            if state == Some(SessionState::Active) {
                break true;
            }
            if started.elapsed() > PATIENCE {
                break false;
            }
            tokio::time::sleep(POLL).await;
        };
        f.cancel().cancel();
        active
    };
    let (outcome, active) = tokio::join!(f.run(request()), watch);

    assert!(active, "the session became active during its turn");
    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    // The record keeps the run's own exit code, not the harness's status (143).
    assert_eq!(outcome.exit_code(), 130);
    assert_kept(&f, &outcome);
    let record = f.record(&session_of(&outcome));
    let run = f
        .sessions()
        .read_run(&record.runs[0].run_id)
        .expect("a readable run record")
        .expect("a run record");
    assert_eq!(
        (run.outcome, run.exit_code),
        (Some(Outcome::Interrupted), Some(130))
    );
}

/// A run record keeps the run's own outcome and exit code, the `result` event's, not the
/// harness's status: `failed` and 1 for an answer that misses its schema, although the harness
/// completed its turn (an interrupted run's 130 is
/// `a_new_session_is_active_while_its_turn_runs`'s).
#[tokio::test]
async fn the_record_keeps_the_runs_exit_code() {
    let last_run = |f: &RunFixture, outcome: &RunOutcome| {
        let record = f.record(&session_of(outcome));
        let run = f
            .sessions()
            .read_run(&record.runs[0].run_id)
            .expect("a readable run record")
            .expect("a run record");
        (run.outcome, run.exit_code)
    };
    let f = RunFixture::with_scenario(&Scenario::structured(&json!({"ok": "yes"}))).await;
    let schema = f.temp.path().join("answer.schema.json");
    fs::write(
        &schema,
        r#"{"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}"#,
    )
    .expect("write the schema");
    let mismatch = f
        .run(RunRequest {
            output_schema: Some(OutputSchemaSource::File(schema)),
            ..request()
        })
        .await;
    assert_eq!(mismatch.exit_code(), 1);
    assert_eq!(last_run(&f, &mismatch), (Some(Outcome::Failed), Some(1)));
    assert_kept(&f, &mismatch);
}

/// A run in another session's generated workspace is pointed at that session, by the
/// workspace's canonical path, also when the data directory is reached through a link.
#[tokio::test]
async fn a_generated_workspace_names_its_session() {
    let outside = TempDir::new();
    fs::create_dir(outside.path().join("data")).expect("create the data home");
    std::os::unix::fs::symlink(outside.path().join("data"), outside.path().join("link"))
        .expect("link the data home");
    let link = outside.path().join("link");
    // The data home and the fixture's directory are both in the temporary directory, which stops
    // a lookup of a repository from either of them.
    let temp = outside.path().parent().expect("the temporary directory");
    let f = RunFixture::builder()
        .scenario(&Scenario::answer(ANSWER))
        .vars(&[
            ("XDG_DATA_HOME", link.to_str().expect("a UTF-8 path")),
            (
                "GIT_CEILING_DIRECTORIES",
                temp.to_str().expect("a UTF-8 path"),
            ),
        ])
        .build()
        .await;
    let first = f.run(request()).await;
    let id = session_of(&first);
    let workspace = PathBuf::from(&f.record(&id).workspace.path);
    f.forget_events();

    let outcome = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(workspace.join(".")),
            ..request()
        })
        .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = error_event(&f);
    let canonical = fs::canonicalize(&workspace).expect("the workspace");
    assert_eq!(
        error.issues[0].message,
        format!(
            "the workspace {} belongs to session {}, which removes it with the session",
            canonical.display(),
            id.short()
        )
    );
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some(format!("pandra resume {id} --prompt ...").as_str())
    );
}

/// A run builds the project's package with its provenance but leaves the `provenance_omitted`
/// warning to `pandra push`, which publishes the package for others.
#[tokio::test]
async fn a_run_shows_no_provenance_warning() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    let repo = GitFixture::init(&f.temp.path().join("reviewer"));
    repo.commit_all("the agent");
    link_git(&f.temp.path().join("bin"));

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let kinds = kinds(&f);
    assert!(
        !kinds.iter().any(|kind| kind.starts_with("warning")),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn workspace_notice() {
    let cases = [
        (writes_notes(), RemoveOnExit::Keep, true),
        (Scenario::answer(ANSWER), RemoveOnExit::Keep, false),
        (writes_notes(), RemoveOnExit::Remove, false),
    ];
    for (scenario, remove, noticed) in cases {
        let f = RunFixture::with_scenario(&scenario).await;

        let outcome = f
            .run(RunRequest {
                remove,
                ..request()
            })
            .await;

        assert_eq!(outcome.result.outcome, Outcome::Completed);
        let expected = noticed.then(|| {
            generated_workspace_dir(
                &f.data_dir(),
                &WorkspaceOwner::Session(session_of(&outcome)),
            )
        });
        assert_eq!(outcome.workspace_notice, expected, "{remove:?}");
    }
}
