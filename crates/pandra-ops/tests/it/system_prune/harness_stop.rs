//! A harness a dead Pandra left running is stopped before its session directory goes.

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pandra_backend::process_start_time;
use pandra_ops::session::{RemoveRefusal, remove_session_in};
use pandra_ops::{PruneRequest, system_prune_in};
use pandra_protocol::{RunId, SessionId};
use pandra_state::{Force, LaunchRecord, WorkspaceOwner, generated_workspace_dir};
use pandra_test_support::TempDir;

use super::{Fixture, package, run_record};

#[tokio::test]
async fn a_leftover_harness_is_stopped_first() {
    let fixture = Fixture::new();
    let digest = fixture.publish(&package("used"));
    // A harness a dead Pandra left in the first session, leading its own group, which exits 3 when
    // stopped while the session's workspace still exists; and another process whose ID a record
    // names with another start time.
    let workspace = generated_workspace_dir(
        fixture.data(),
        &WorkspaceOwner::Session(SessionId::from_random_bytes([1; 16])),
    );
    fs::create_dir_all(&workspace).expect("create the workspace");
    fs::write(workspace.join("notes.md"), b"work").expect("write a file");
    let leftover = leftover_harness(
        r#"if [ -d "$0" ]; then exit 3; else exit 4; fi"#,
        &[&workspace],
    );
    let mut unrelated = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .spawn()
        .expect("an unrelated process");
    let (left, reused) = (
        RunId::from_random_bytes([1; 16]),
        RunId::from_random_bytes([2; 16]),
    );
    let started_at = process_start_time(leftover.id()).expect("its start time");
    let leftover_pid = leftover.id();
    let launches = [
        (left, leftover_pid, started_at),
        (reused, unrelated.id(), "0".to_owned()),
    ];
    for (run, pid, started_at) in launches {
        let mut record = run_record(run, &fixture.data().join("run/sock/00000000000c.sock"));
        record.launch = Some(LaunchRecord { pid, started_at });
        fixture.sessions.write_run(&record).expect("write the run");
    }
    fixture.session_after(1, digest, None, Some(left));
    fixture.session_after(2, digest, None, Some(reused));
    let reaped = reap(leftover);

    let document = system_prune_in(
        &fixture.cx,
        PruneRequest { sessions: true },
        fixture.fallback_root.path(),
    )
    .await;

    let stopped = reaped.join().expect("joined");
    let untouched = unrelated.try_wait().expect("try");
    let _ = unrelated.kill();
    let _ = unrelated.wait();
    let document = document.expect("pruned");
    assert_eq!(
        document
            .sessions
            .expect("the sessions' document")
            .removed
            .len(),
        2
    );
    assert_eq!(
        stopped.and_then(|status| status.code()),
        Some(3),
        "the leftover is stopped with SIGTERM before the session's files go"
    );
    assert_eq!(untouched, None, "a reused ID is left alone");
}

#[tokio::test]
async fn a_session_directory_swapped_during_the_stop_is_refused() {
    let fixture = Fixture::new();
    let digest = fixture.publish(&package("used"));
    let id = SessionId::from_random_bytes([1; 16]);
    let session_dir = fixture.data().join("sessions").join(id.to_string());
    let outside = TempDir::new();
    let moved = outside.path().join("session");
    // A harness that, when stopped, swaps the session's directory for a link to a copy outside.
    let leftover = leftover_harness(
        r#"mv "$0" "$1"; ln -s "$1" "$0"; exit 0"#,
        &[&session_dir, &moved],
    );
    let run = RunId::from_random_bytes([1; 16]);
    let mut record = run_record(run, &fixture.data().join("run/sock/00000000000c.sock"));
    let started_at = process_start_time(leftover.id()).expect("its start time");
    record.launch = Some(LaunchRecord {
        pid: leftover.id(),
        started_at,
    });
    fixture.sessions.write_run(&record).expect("write the run");
    fixture.session_after(1, digest, None, Some(run));
    let reaped = reap(leftover);

    let removed =
        remove_session_in(&fixture.cx, &id, Force::No, fixture.fallback_root.path()).await;

    assert!(
        reaped.join().expect("joined").is_some(),
        "the harness was stopped"
    );
    assert!(
        matches!(removed, Err(RemoveRefusal::Failed(_))),
        "the removal is refused: {removed:?}"
    );
    assert!(
        moved.join("session.json").is_file(),
        "the record behind the link is neither rewritten away nor deleted"
    );
}

/// A harness a dead Pandra left running: `sh` leading its own group, running `on_term` when it is
/// stopped, with `args` as `$0`, `$1`, ...; it has set its trap by the time this returns.
fn leftover_harness(on_term: &str, args: &[&Path]) -> Child {
    let script = format!("trap '{on_term}' TERM; echo ready; while :; do sleep 0.1; done");
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .args(args)
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("a leftover process");
    let mut ready = String::new();
    BufReader::new(child.stdout.as_mut().expect("its output"))
        .read_line(&mut ready)
        .expect("read its output");
    assert_eq!(ready, "ready\n", "the harness set its trap");
    child
}

/// Reaps `child` as init reaps a leftover whose Pandra died, so a stop sees it gone; `None` when it
/// did not exit within five seconds.
fn reap(mut child: Child) -> thread::JoinHandle<Option<ExitStatus>> {
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().expect("try") {
                return Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            thread::yield_now();
        }
    })
}
