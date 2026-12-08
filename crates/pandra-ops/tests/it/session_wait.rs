//! Waiting for the run that owns a session: at once for a session no run owns, until the owner
//! ends its run, until the timeout, and for an owner that died; what the run kept is reported,
//! and a later resume does not change the run waited for.
//!
//! The owner is simulated as `remove`'s tests simulate it: a run of this process holds the
//! session's lock.

use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_ops::session::{WaitRequest, session_wait, wait_for_run};
use pandra_ops::{PlannedWorkspace, Run, RunEnd, allocate_session_id};
use pandra_protocol::{
    ErrorCode, ErrorObject, FinalAnswer, Issue, IssueCode, Origin, Outcome, RunSkills, SessionId,
    SessionWaitDocument, StreamEvent, Usage,
};
use pandra_state::{LockAttempt, SessionSkills};
use pandra_test_support::skip_as_root;
use tokio::time::Instant;

use crate::remove::{Fixture, INTERRUPTED};

/// How long the simulated owner runs before it ends its run.
const RUN_TIME: Duration = Duration::from_secs(5);

/// The usage the simulated runs report.
const USAGE: Usage = Usage {
    input_tokens: Some(10),
    output_tokens: Some(2),
    cached_input_tokens: None,
    cost_usd: None,
};

/// How the simulated runs that complete end, which no other end looks like.
const COMPLETED: RunEnd = RunEnd {
    outcome: Outcome::Completed,
    exit_code: Some(0),
    skills: Vec::new(),
    usage: USAGE,
};

async fn wait(fixture: &Fixture, id: &SessionId, timeout: Option<Duration>) -> SessionWaitDocument {
    session_wait(
        &fixture.cx,
        WaitRequest {
            session: id.to_string(),
            timeout,
        },
    )
    .await
    .expect("waited")
}

/// A session a run of the test owns, with the run.
async fn owned(fixture: &Fixture) -> (SessionId, pandra_ops::Run) {
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    (id, run)
}

/// A run that resumes the session `id`, which no run owns, as `pandra resume` does.
fn resume(fixture: &Fixture, id: &SessionId) -> Run {
    let mut run = fixture.begin();
    let LockAttempt::Acquired(lock) = fixture.sessions().try_lock_session(id).expect("tried")
    else {
        panic!("session {id} is free");
    };
    run.activate_session(&fixture.cx, id, lock)
        .expect("activated");
    run
}

/// Records in the record of `run` that it completed, as its owner does first when it ends, with
/// `socket` as its owner's control socket.
fn record_end(fixture: &Fixture, run: &Run, socket: &Path) {
    let mut record = run.record().clone();
    record.socket = Some(socket.to_str().expect("a UTF-8 path").to_owned());
    record.ended_at = Some(record.started_at);
    record.outcome = Some(Outcome::Completed);
    fixture
        .sessions()
        .write_run(&record)
        .expect("write the run");
}

/// The events a headless run keeps when it fails after warning and answering.
fn closing() -> (Issue, FinalAnswer, ErrorObject, Vec<StreamEvent>) {
    let warning = Issue {
        code: IssueCode::PermissionDenied,
        message: "the harness's permission checks refused 1 tool call".to_owned(),
        details: None,
    };
    let answer = FinalAnswer {
        text: Some("Looks good.".to_owned()),
        data: None,
    };
    let error = ErrorObject {
        code: ErrorCode::HarnessFailed,
        origin: Origin::Harness,
        message: "the harness failed".to_owned(),
        issues: Vec::new(),
        details: None,
        remediation: Vec::new(),
    };
    let events = vec![
        StreamEvent::Warning(warning.clone()),
        StreamEvent::Answer(answer.clone()),
        StreamEvent::Error(error.clone()),
    ];
    (warning, answer, error, events)
}

#[tokio::test]
async fn a_session_no_run_owns_is_reported_at_once_with_its_last_run() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    let last = resume(&fixture, &id);
    let run = *last.id();
    last.finish(&fixture.cx, COMPLETED).expect("finished");

    let document = wait(&fixture, &id, None).await;

    assert_eq!(
        (document.session_id, document.run_id, document.running),
        (id, run, false)
    );
    assert_eq!(
        (document.outcome, document.exit_code, document.usage),
        (Some(Outcome::Completed), Some(0), Some(USAGE)),
        "as the run's record says"
    );
    assert_eq!(
        (document.answer, document.error, document.warnings),
        (None, None, Vec::new()),
        "a run that kept nothing reports nothing it kept"
    );
}

#[tokio::test(start_paused = true)]
async fn the_owners_run_is_waited_for_and_reports_what_it_kept() {
    let fixture = Fixture::new().await;
    let (id, run) = owned(&fixture).await;
    let run_id = *run.id();
    let (warning, answer, error, events) = closing();
    let cx = &fixture.cx;
    let sessions = fixture.sessions();
    let owner = async move {
        tokio::time::sleep(RUN_TIME).await;
        sessions
            .keep_events(&id, &run_id, &events)
            .expect("kept the events");
        run.finish(
            cx,
            RunEnd {
                outcome: Outcome::Failed,
                exit_code: Some(1),
                skills: Vec::new(),
                usage: USAGE,
            },
        )
        .expect("finished");
    };
    let started = Instant::now();

    let ((), document) = tokio::join!(owner, wait(&fixture, &id, None));

    assert!(started.elapsed() >= RUN_TIME, "it waited for the run");
    assert_eq!((document.run_id, document.running), (run_id, false));
    assert_eq!(
        (document.outcome, document.exit_code, document.usage),
        (Some(Outcome::Failed), Some(1), Some(USAGE))
    );
    assert_eq!(
        (document.answer, document.error, document.warnings),
        (Some(answer), Some(error), vec![warning]),
        "what the run kept"
    );
}

#[tokio::test(start_paused = true)]
async fn the_timeout_reports_the_run_running() {
    let fixture = Fixture::new().await;
    let (id, run) = owned(&fixture).await;
    let started = Instant::now();

    let document = wait(&fixture, &id, Some(Duration::from_secs(90))).await;

    assert_eq!(
        started.elapsed(),
        Duration::from_secs(90),
        "it waited the timeout"
    );
    assert_eq!((document.run_id, document.running), (*run.id(), true));
    assert_eq!(
        (
            document.outcome,
            document.exit_code,
            document.usage,
            document.skills
        ),
        (None, None, None, None),
        "a running run has no end yet"
    );
    drop(run);
}

#[tokio::test(start_paused = true)]
async fn a_timeout_too_long_for_the_clock_waits_for_the_run() {
    let fixture = Fixture::new().await;
    let (id, run) = owned(&fixture).await;
    let cx = &fixture.cx;
    let owner = async move {
        tokio::time::sleep(RUN_TIME).await;
        run.finish(cx, INTERRUPTED).expect("finished");
    };

    let ((), document) = tokio::join!(owner, wait(&fixture, &id, Some(Duration::MAX)));

    assert!(!document.running, "it waited until the run ended");
    assert_eq!(document.outcome, Some(Outcome::Interrupted));
}

#[tokio::test]
async fn an_owner_that_died_leaves_its_run_interrupted() {
    let fixture = Fixture::new().await;
    let (id, run) = owned(&fixture).await;
    let run_id = *run.id();
    // The owner dies without ending the run, which releases the session's lock.
    drop(run);

    let document = wait(&fixture, &id, None).await;

    assert_eq!((document.run_id, document.running), (run_id, false));
    assert_eq!(
        (document.outcome, document.exit_code),
        (Some(Outcome::Interrupted), None)
    );
}

#[tokio::test]
async fn a_run_whose_owner_died_before_a_resume_took_its_session_has_ended() {
    let fixture = Fixture::new().await;
    let (id, mut run) = owned(&fixture).await;
    let first = *run.id();
    run.update_session(&fixture.cx, &id, |record| record.resumable = true)
        .expect("updated");
    // The owner dies without ending the run, and a resume takes the session and keeps it.
    drop(run);
    let later = resume(&fixture, &id);

    let document = wait_for_run(&fixture.cx, id, first, Some(Duration::ZERO))
        .await
        .expect("waited");

    assert_eq!((document.run_id, document.running), (first, false));
    assert_eq!(document.outcome, Some(Outcome::Interrupted));
    drop(later);
}

/// Where a run's record names its owner's control socket, from the fixture and the path the owner
/// bound.
type RecordedSocket = fn(&Fixture, PathBuf) -> PathBuf;

#[tokio::test]
async fn a_run_that_recorded_its_end_runs_until_it_releases_its_session() {
    let rows: [(&str, RecordedSocket); 2] = [
        ("the socket where the owner bound it", |_, socket| socket),
        (
            "the socket through a link to the data directory",
            |fixture, socket| {
                let alias = fixture.temp.path().join("alias");
                symlink(fixture.data_dir(), &alias).expect("link the data directory");
                alias.join(
                    socket
                        .strip_prefix(fixture.data_dir())
                        .expect("a socket in the data directory"),
                )
            },
        ),
    ];
    for (name, recorded) in rows {
        let fixture = Fixture::new().await;
        let (id, mut run) = owned(&fixture).await;
        let run_id = *run.id();
        // The owner has written the session's record without itself and still holds its lock, as
        // it does until that write is synced.
        let socket = recorded(&fixture, fixture.socket(&run_id));
        record_end(&fixture, &run, &socket);
        run.update_session(&fixture.cx, &id, |record| record.owner = None)
            .expect("updated");

        let held = wait_for_run(&fixture.cx, id, run_id, Some(Duration::ZERO))
            .await
            .expect("waited");
        run.finish(&fixture.cx, COMPLETED).expect("finished");
        let released = wait_for_run(&fixture.cx, id, run_id, Some(Duration::ZERO))
            .await
            .expect("waited");

        assert_eq!((held.running, released.running), (true, false), "{name}");
    }
}

#[tokio::test]
async fn a_reader_that_cannot_write_the_lock_reads_the_end_of_a_run_whose_owner_exited() {
    if skip_as_root() {
        return;
    }
    let fixture = Fixture::new().await;
    let (id, run_id) = fixture.idle_session().await;
    // The owner exited, which removed its control socket, and this reader may not write the
    // session's lock file.
    fs::remove_file(fixture.socket(&run_id)).expect("remove the owner's socket");
    let lock = fixture
        .data_dir()
        .join("locks")
        .join(format!("session-{id}.lock"));
    fs::set_permissions(&lock, Permissions::from_mode(0o444)).expect("make the lock read-only");

    let document = wait_for_run(&fixture.cx, id, run_id, Some(Duration::ZERO))
        .await
        .expect("waited");

    // The usage the run recorded, which an owner that died leaves none of.
    let recorded = Usage {
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
    };
    assert_eq!(
        (document.running, document.outcome, document.usage),
        (false, Some(Outcome::Interrupted), Some(recorded))
    );
}

#[tokio::test]
async fn an_owner_that_died_after_recording_the_end_leaves_that_end() {
    let fixture = Fixture::new().await;
    let (id, run) = owned(&fixture).await;
    let run_id = *run.id();
    record_end(&fixture, &run, &fixture.socket(&run_id));
    // The owner dies before it writes the session's record, which still names it.
    drop(run);

    let document = wait_for_run(&fixture.cx, id, run_id, Some(Duration::ZERO))
        .await
        .expect("waited");

    assert_eq!(
        (document.running, document.outcome),
        (false, Some(Outcome::Completed))
    );
}

#[tokio::test]
async fn a_session_a_resume_holds_before_its_run_is_reported_at_once() {
    let fixture = Fixture::new().await;
    let (id, run_id) = fixture.idle_session().await;
    // The last run's owner has exited, which removed its control socket, and a resume holds the
    // session before its run owns it.
    let socket = fixture.socket(&run_id);
    fs::remove_file(&socket).expect("remove the owner's socket");
    let LockAttempt::Acquired(lock) = fixture.sessions().try_lock_session(&id).expect("tried")
    else {
        panic!("the session is free");
    };

    let document = wait_for_run(&fixture.cx, id, run_id, Some(Duration::ZERO))
        .await
        .expect("waited");

    assert_eq!((document.run_id, document.running), (run_id, false));
    drop(lock);
}

#[tokio::test]
async fn an_unknown_session_is_not_found() {
    let fixture = Fixture::new().await;

    let error = session_wait(
        &fixture.cx,
        WaitRequest {
            session: "nothing-here".to_owned(),
            timeout: None,
        },
    )
    .await
    .expect_err("no such session");

    assert_eq!(error.code(), ErrorCode::SessionNotFound);
}

#[tokio::test(start_paused = true)]
async fn a_later_resume_does_not_change_the_run_waited_for() {
    let fixture = Fixture::new().await;
    let (id, mut run) = owned(&fixture).await;
    let run_id = *run.id();
    run.update_session(&fixture.cx, &id, |record| record.resumable = true)
        .expect("updated");
    let fixture = &fixture;
    // The owner ends its run, and a resume takes the session at once and keeps it.
    let owner = async move {
        tokio::time::sleep(RUN_TIME).await;
        run.finish(&fixture.cx, COMPLETED).expect("finished");
        resume(fixture, &id)
    };
    let waiting = tokio::time::timeout(Duration::from_secs(3600), wait(fixture, &id, None));

    let (resumed, document) = tokio::join!(owner, waiting);

    let document = document.expect("the wait did not wait for the resume");
    assert_eq!((document.run_id, document.running), (run_id, false));
    assert_eq!(document.outcome, Some(Outcome::Completed));
    drop(resumed);
}

#[tokio::test]
async fn wait_gives_the_skills_of_the_run_it_waited_for() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    let (other, _) = fixture.idle_session().await;
    let lists = |loaded: &str| RunSkills {
        loaded: vec![loaded.to_owned()],
        preloaded: Vec::new(),
        not_loaded: vec!["lint".to_owned()],
        loaded_in_run: vec![loaded.to_owned()],
    };
    let run = resume(&fixture, &id);
    run.finish(
        &fixture.cx,
        RunEnd {
            skills: vec![
                SessionSkills {
                    session_id: other,
                    skills: lists("simplify"),
                },
                SessionSkills {
                    session_id: id,
                    skills: lists("review"),
                },
            ],
            ..COMPLETED
        },
    )
    .expect("finished");

    let document = wait(&fixture, &id, None).await;

    assert_eq!(document.skills, Some(lists("review")));
}
