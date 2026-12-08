//! Stopping the run that owns a session: the run ends `interrupted` and its session stays; a
//! session no run owns is reported as not running, also while a resume holds it before its run;
//! and an argument that names no session fails without keeping the others from being handled.
//!
//! The owner is simulated as `remove`'s tests simulate it.

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::time::Duration;

use pandra_backend::process_start_time;
use pandra_ops::session::{StopSessionsRequest, list_sessions, remove_session_in, session_stop_in};
use pandra_ops::{Force, NewSession, OpError, PlannedWorkspace, allocate_session_id};
use pandra_protocol::{
    ErrorCode, Outcome, SessionId, SessionState, SessionStopDocument, StoppedSession,
};
use pandra_state::{LaunchRecord, LockAttempt};
use tokio::net::UnixListener;
use tokio::process::Command;

use crate::remove::{Fixture, INTERRUPTED};

async fn stop(fixture: &Fixture, sessions: Vec<String>) -> Result<SessionStopDocument, OpError> {
    session_stop_in(
        &fixture.cx,
        StopSessionsRequest { sessions },
        fixture.temp.path(),
    )
    .await
}

fn not_running(id: SessionId) -> StoppedSession {
    StoppedSession {
        session_id: id,
        name: None,
        run_id: None,
    }
}

#[tokio::test]
async fn the_owners_run_is_stopped_and_its_session_stays() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let run_id = *run.id();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    run.update_session(&fixture.cx, &id, |record| record.resumable = true)
        .expect("updated");
    let cx = &fixture.cx;
    // The owner ends its run when it is asked to stop, and gives up waiting long after the stop
    // would have.
    let owner = async move {
        let token = run.control().stop_token().clone();
        let stopped = tokio::time::timeout(Duration::from_secs(60), token.cancelled())
            .await
            .is_ok();
        (stopped, run.finish(cx, INTERRUPTED))
    };

    let ((stopped, finished), document) = tokio::join!(owner, stop(&fixture, vec![id.to_string()]));

    assert!(stopped, "the owner was asked to stop");
    finished.expect("the owner ended its run");
    assert_eq!(
        document.expect("stopped").stopped,
        [StoppedSession {
            session_id: id,
            name: None,
            run_id: Some(run_id),
        }]
    );
    let record = fixture.sessions().read_run(&run_id).expect("readable");
    assert_eq!(
        record.and_then(|record| record.outcome),
        Some(Outcome::Interrupted)
    );
    let listing = list_sessions(&fixture.cx).expect("listed");
    let session = listing
        .sessions
        .iter()
        .find(|session| session.id == id)
        .expect("the session stays");
    assert_eq!(session.state, SessionState::Idle);
}

#[tokio::test]
async fn a_run_whose_owner_closes_its_socket_as_it_ends_is_stopped() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let run_id = *run.id();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    // The owner is ending: it still holds the session, and its control socket closes a connection
    // unanswered, as the socket of an owner that exits does.
    let socket = fixture.socket(&run_id);
    fs::remove_file(&socket).expect("remove the owner's socket");
    let listener = UnixListener::bind(&socket).expect("listen in its place");
    let cx = &fixture.cx;
    let owner = async move {
        let (connection, _) = tokio::time::timeout(Duration::from_secs(60), listener.accept())
            .await
            .expect("the stop connects in time")
            .expect("accepted");
        drop(connection);
        run.finish(cx, INTERRUPTED)
    };

    let (finished, document) = tokio::join!(owner, stop(&fixture, vec![id.to_string()]));

    finished.expect("the owner ended its run");
    assert_eq!(
        document.expect("stopped").stopped,
        [StoppedSession {
            session_id: id,
            name: None,
            run_id: Some(run_id),
        }]
    );
}

#[tokio::test(start_paused = true)]
async fn a_session_its_run_removed_as_it_stopped_keeps_its_name() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let run_id = *run.id();
    let new = NewSession {
        name: Some("fix".parse().expect("a name")),
        ..fixture
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await
    };
    let id = fixture.create(&mut run, new).await;
    let cx = &fixture.cx;
    let root = fixture.temp.path();
    // The owner ends its run when it is asked to stop and removes the session itself, as a run
    // that never had a conversation does.
    let owner = async move {
        let token = run.control().stop_token().clone();
        let stopped = tokio::time::timeout(Duration::from_secs(60), token.cancelled())
            .await
            .is_ok();
        run.finish(cx, INTERRUPTED).expect("finished");
        remove_session_in(cx, &id, Force::No, root)
            .await
            .expect("the run removed it");
        stopped
    };

    let (stopped, document) = tokio::join!(owner, stop(&fixture, vec![id.to_string()]));

    assert!(stopped, "the owner was asked to stop");
    assert_eq!(
        document.expect("stopped").stopped,
        [StoppedSession {
            session_id: id,
            name: Some("fix".parse().expect("a name")),
            run_id: Some(run_id),
        }]
    );
}

#[tokio::test]
async fn a_session_no_run_owns_is_not_running() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;

    let document = stop(&fixture, vec![id.to_string()]).await.expect("handled");

    assert_eq!(document.stopped, [not_running(id)]);
}

#[tokio::test]
async fn a_harness_a_dead_owner_left_is_stopped() {
    let fixture = Fixture::new().await;
    let (id, run_id) = fixture.idle_session().await;
    // A process left under the last run's launch, leading its own group as a harness does.
    let mut leftover = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("a leftover process");
    let pid = leftover.id().expect("running");
    let started_at = process_start_time(pid).expect("its start time");
    let sessions = fixture.sessions();
    let mut record = sessions
        .read_run(&run_id)
        .expect("readable")
        .expect("the run");
    record.launch = Some(LaunchRecord { pid, started_at });
    record.exit_code = None;
    sessions.write_run(&record).expect("write the run");

    // Reaped while the stop runs, as init reaps a leftover whose Pandra died.
    let (document, status) = tokio::join!(
        stop(&fixture, vec![id.to_string()]),
        tokio::time::timeout(Duration::from_secs(5), leftover.wait())
    );

    assert_eq!(
        document.expect("handled").stopped,
        [StoppedSession {
            session_id: id,
            name: None,
            run_id: Some(run_id),
        }]
    );
    let status = status.expect("the leftover ends in time").expect("waited");
    assert_eq!(status.signal(), Some(15), "stopped by SIGTERM");
    // The run's record still names the launch, whose process is gone now.
    let again = stop(&fixture, vec![id.to_string()]).await.expect("handled");
    assert_eq!(again.stopped, [not_running(id)]);
}

#[tokio::test]
async fn a_session_held_without_an_owner_is_not_running_and_stays_held() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    // A resume holds the session before its run owns it.
    let LockAttempt::Acquired(lock) = fixture.sessions().try_lock_session(&id).expect("tried")
    else {
        panic!("the session is free");
    };

    let document = stop(&fixture, vec![id.to_string()]).await.expect("handled");

    assert_eq!(document.stopped, [not_running(id)]);
    assert!(
        matches!(
            fixture.sessions().try_lock_session(&id).expect("tried"),
            LockAttempt::Busy
        ),
        "the resume still holds the session"
    );
    drop(lock);
}

#[tokio::test]
async fn an_unknown_argument_fails_after_the_others_are_handled() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;

    let error = stop(&fixture, vec!["nothing-here".to_owned(), id.to_string()])
        .await
        .expect_err("one session is unknown");

    assert_eq!(error.code(), ErrorCode::SessionNotFound);
    assert!(
        error
            .to_string()
            .starts_with("1 session was not stopped: nothing-here"),
        "{error}"
    );
    let details = error.to_error_object().details.expect("details");
    assert_eq!(
        details["stopped"][0]["session_id"],
        id.to_string(),
        "the other session was handled"
    );
}
