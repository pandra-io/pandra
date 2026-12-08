//! The sessions of one run share the launch session's harness home, which stays until the last of them is removed.

use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use pandra_backend::process_start_time;
use pandra_ops::session::{RemoveSessionsRequest, StopSessionsRequest, session_rm, session_stop};
use pandra_ops::{Force, RunEnd, WorkspaceChoice};
use pandra_protocol::{IssueCode, Outcome, SessionId, SessionState, Usage};
use pandra_state::{LaunchRecord, WorkspaceOwner};

use super::{Fixture, POLL};
use crate::common::quests::quest_in_workspace;

/// How the runs these tests drive by hand end.
const COMPLETED: RunEnd = RunEnd {
    outcome: Outcome::Completed,
    exit_code: Some(0),
    skills: Vec::new(),
    usage: Usage {
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
    },
};

#[tokio::test]
async fn shared_homes() {
    let f = Fixture::new().await;
    let a = f.worktree_session().await;
    let worktree = PathBuf::from(&f.record(&a).workspace.path);

    // (1) A TUI run on A creates B, which uses A's home and worktree.
    let mut first = f.take(&a);
    first.take_home_lock(&a).expect("A's home");
    let b = f.create_sharing(&mut first, &a).await;
    let record = f.record(&b);
    assert_eq!(record.shares_with, Some(a));
    assert_eq!(
        (record.home_id(), record.workspace_owner()),
        (&a, WorkspaceOwner::Session(a))
    );
    assert_eq!(record.workspace_quest, None);
    assert_eq!(record.workspace, f.record(&a).workspace);
    let lock = first.take_home_lock(&b).expect("the lock the run holds");
    assert_eq!(lock.id(), &a);

    // (2) B is the run's while it lives.
    f.busy(&f.resume(&b).await);
    first.finish(&f.cx, COMPLETED).expect("finished");

    // (3) Removing A keeps what B uses, and B resumes in it.
    f.rm(&a).await;
    assert!(worktree.is_dir(), "the worktree stays");
    assert!(f.home(&a).is_dir(), "the home stays");
    let resumed = f.resume(&b).await;
    assert_eq!(resumed.exit_code(), 0, "{:?}", resumed.result);
    let last = f.harness.invocations().pop().expect("the harness ran");
    assert_eq!(last.cwd, worktree);
    assert_eq!(
        last.env.get("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        Some(f.home(&a))
    );

    // (4) A session created after resuming B shares the same home, never B's own.
    let mut second = f.take(&b);
    let c = f.create_sharing(&mut second, &b).await;
    assert_eq!(f.record(&c).shares_with, Some(a));
    second.finish(&f.cx, COMPLETED).expect("finished");

    // (5) A run that holds the home through C keeps B from resuming, naming C.
    let mut third = f.take(&c);
    third.take_home_lock(&c).expect("the shared home");
    let message = f.busy(&f.resume(&b).await);
    assert!(message.contains(&c.to_string()), "{message}");
    assert_eq!(
        f.record(&b).state,
        SessionState::Idle,
        "B was left as it was"
    );
    third.finish(&f.cx, COMPLETED).expect("finished");

    // (6) The last session that shares them takes the home and the worktree with it.
    f.rm(&b).await;
    assert!(
        worktree.is_dir() && f.home(&a).is_dir(),
        "C still uses them"
    );
    f.rm(&c).await;
    assert!(!worktree.exists(), "the worktree went with C");
    assert!(!f.home(&a).exists(), "the home went with C");
}

#[tokio::test]
async fn an_unreadable_record_keeps_a_shared_home() {
    let f = Fixture::new().await;
    let a = f.worktree_session().await;
    let worktree = PathBuf::from(&f.record(&a).workspace.path);
    let mut tui = f.take(&a);
    let b = f.create_sharing(&mut tui, &a).await;
    tui.finish(&f.cx, COMPLETED).expect("finished");
    // A's record is planted with something that cannot be read: it may still use the home.
    let a_record =
        f.cx.dirs()
            .data_dir()
            .join(format!("sessions/{a}/session.json"));
    fs::write(&a_record, b"not a record").expect("plant the record");

    let request = RemoveSessionsRequest {
        sessions: vec![b.to_string()],
        force: Force::No,
    };
    let removed = session_rm(&f.cx, request).await.expect("removed");

    assert_eq!(
        removed
            .removed
            .iter()
            .map(|session| (session.session_id, session.workspace_removed))
            .collect::<Vec<_>>(),
        [(b, false)],
        "B goes, without the workspace"
    );
    assert_eq!(
        removed
            .warnings
            .iter()
            .map(|warning| warning.code)
            .collect::<Vec<_>>(),
        // The package stays for the same reason.
        [IssueCode::RecordInvalid, IssueCode::PackageKept],
        "{removed:?}"
    );
    assert!(f.home(&a).is_dir(), "the shared home stays");
    assert!(worktree.is_dir(), "the shared worktree stays");
}

#[tokio::test]
async fn a_sharers_leftover_harness_is_stopped() {
    let f = Fixture::new().await;
    let a = f.worktree_session().await;
    // A TUI run on A creates B and ends; A is resumed and ends since, so B alone names it last.
    let mut tui = f.take(&a);
    let b = f.create_sharing(&mut tui, &a).await;
    let tui_run = *tui.id();
    tui.finish(&f.cx, COMPLETED).expect("finished");
    let resumed = f.resume(&a).await;
    assert_eq!(resumed.exit_code(), 0, "{:?}", resumed.result);
    assert_eq!(
        f.record(&b).runs.last().map(|run| run.run_id),
        Some(tui_run)
    );

    // The TUI run turns out to have died with its harness still running in the shared home.
    let mut leftover = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .spawn()
        .expect("a leftover process");
    let pid = leftover.id();
    let started_at = process_start_time(pid).expect("its start time");
    let mut record = f.run_record(&tui_run);
    record.launch = Some(LaunchRecord { pid, started_at });
    record.exit_code = None;
    f.sessions().write_run(&record).expect("write the run");
    // Reaped as init reaps a leftover whose Pandra died.
    let reaped = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = leftover.try_wait().expect("try") {
                return Some(status);
            }
            if Instant::now() >= deadline {
                let _ = leftover.kill();
                let _ = leftover.wait();
                return None;
            }
            std::thread::sleep(POLL);
        }
    });

    let outcome = f.resume(&a).await;
    let status = reaped.join().expect("joined");
    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    assert_eq!(
        status.and_then(|status| status.signal()),
        Some(15),
        "the harness B's run left in the home is stopped before A's starts there"
    );
}

#[tokio::test]
async fn session_stop_leaves_a_sharer_s_leftover_alone() {
    let f = Fixture::new().await;
    let a = f.worktree_session().await;
    // A TUI run on A creates B and ends; A is resumed and ends since, so B alone names it last.
    let mut tui = f.take(&a);
    let b = f.create_sharing(&mut tui, &a).await;
    let tui_run = *tui.id();
    tui.finish(&f.cx, COMPLETED).expect("finished");
    let resumed = f.resume(&a).await;
    assert_eq!(resumed.exit_code(), 0, "{:?}", resumed.result);
    assert_eq!(
        f.record(&b).runs.last().map(|run| run.run_id),
        Some(tui_run)
    );
    // B's last run left its harness running in the home A shares.
    let mut leftover = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .spawn()
        .expect("a leftover process");
    let pid = leftover.id();
    let started_at = process_start_time(pid).expect("its start time");
    let mut record = f.run_record(&tui_run);
    record.launch = Some(LaunchRecord { pid, started_at });
    record.exit_code = None;
    f.sessions().write_run(&record).expect("write the run");

    let document = session_stop(
        &f.cx,
        StopSessionsRequest {
            sessions: vec![a.to_string()],
        },
    )
    .await;
    let running = leftover.try_wait().expect("try").is_none();
    let _ = leftover.kill();
    let _ = leftover.wait();

    let stopped = document.expect("handled").stopped;
    assert_eq!(
        stopped
            .iter()
            .map(|s| (s.session_id, s.run_id))
            .collect::<Vec<_>>(),
        [(a, None)]
    );
    assert!(running, "B's harness is left alone");
}

/// Sessions A and B in the workspace of a quest whose record is gone, and C, which a TUI started
/// by resuming B created: C uses B's harness home and the quest's workspace, and records no quest.
async fn three_sessions(f: &Fixture) -> [SessionId; 3] {
    let sessions = f.sessions();
    let (quest, created, path) = quest_in_workspace(&sessions, 5, None);
    let a = f.session_in(WorkspaceChoice::Quest(quest)).await;
    let b = f.session_in(WorkspaceChoice::Quest(quest)).await;
    sessions
        .remove_quest(created.lock)
        .expect("the quest ended");
    let mut tui = f.take(&b);
    let c = f.create_sharing(&mut tui, &b).await;
    tui.finish(&f.cx, COMPLETED).expect("finished");
    let record = f.record(&c);
    assert_eq!(
        (record.shares_with, record.workspace_quest, record.guild),
        (Some(b), Some(quest), None),
        "B's home and the quest's workspace"
    );
    assert_eq!(
        record.workspace.path,
        path.to_str().expect("UTF-8"),
        "the quest's workspace"
    );
    [a, b, c]
}

#[tokio::test]
async fn removing_the_first_quest_session_first() {
    let f = Fixture::new().await;
    let [a, b, c] = three_sessions(&f).await;
    let workspace = PathBuf::from(&f.record(&a).workspace.path);

    f.rm(&a).await;
    assert!(!f.home(&a).exists(), "no one else uses A's home");
    assert!(workspace.is_dir(), "B and C still work in it");
    f.rm(&b).await;
    assert!(f.home(&b).is_dir(), "C still uses B's home");
    assert!(workspace.is_dir());
    f.rm(&c).await;
    assert!(!f.home(&b).exists(), "the home went with C");
    assert!(!workspace.exists(), "the workspace went with C");
}

#[tokio::test]
async fn removing_the_tui_session_first() {
    let f = Fixture::new().await;
    let [a, b, c] = three_sessions(&f).await;
    let workspace = PathBuf::from(&f.record(&a).workspace.path);

    f.rm(&c).await;
    assert!(f.home(&a).is_dir() && f.home(&b).is_dir() && workspace.is_dir());
    f.rm(&b).await;
    assert!(!f.home(&b).exists(), "the home went with B");
    assert!(workspace.is_dir(), "A still works in it");
    f.rm(&a).await;
    assert!(!f.home(&a).exists());
    assert!(!workspace.exists(), "the workspace went with A");
}
