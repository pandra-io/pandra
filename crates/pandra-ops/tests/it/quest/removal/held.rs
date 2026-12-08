//! `--rm` while another process holds one of the quest's sessions: that session stays, and the
//! quest's record stays with it.

use std::fs;
use std::time::{Duration, Instant};

use pandra_ops::{RemoveOnExit, WorkspaceChoice};
use pandra_protocol::{Event, IssueCode};
use pandra_state::{LockAttempt, Sessions};

use super::{built, fixture_with, run};
use crate::quest::record::{quest_dir, sessions_of};

#[tokio::test]
async fn rm_keeps_the_record_of_a_quest_whose_session_another_process_holds() {
    // The command waits until the test holds the quest's first session.
    let script = ": > ../ready-$$\nwhile [ ! -e ../go ]; do sleep 0.05; done\n";
    let fixture = fixture_with(&built(script)).await;
    let path =
        pandra_fs::EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let sleep = pandra_fs::find_program("sleep", &path).expect("sleep on PATH");
    std::os::unix::fs::symlink(sleep, fixture.root.path().join("bin/sleep")).expect("link sleep");
    let workspaces = fixture.data().join("workspaces");

    let (ran, (held, _lock)) = tokio::join!(
        run(&fixture, WorkspaceChoice::Generated, RemoveOnExit::Remove),
        async {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !fs::read_dir(&workspaces).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().starts_with("ready-"))
            }) {
                assert!(Instant::now() < deadline, "the command started");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
            let mut records: Vec<_> = sessions
                .list()
                .expect("listed")
                .into_iter()
                .filter_map(|listed| match listed {
                    pandra_state::Listed::Record(record) => Some(record),
                    pandra_state::Listed::Invalid { .. } => None,
                })
                .collect();
            records.sort_by_key(|record| record.created_at);
            let held = records[0].id;
            let LockAttempt::Acquired(lock) = sessions.try_lock_session(&held).expect("tried")
            else {
                panic!("the session's lock is free");
            };
            fs::write(workspaces.join("go"), "").expect("let the command end");
            (held, lock)
        }
    );

    let kept: Vec<_> = ran
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some((issue.code, issue.details)),
            _ => None,
        })
        .collect();
    assert_eq!(
        kept,
        [(
            IssueCode::SessionBusy,
            Some(serde_json::json!({ "session_id": held }))
        )]
    );
    assert_eq!(sessions_of(&fixture, ran.id()), [held.to_string()]);
    assert!(quest_dir(&fixture, ran.id()).is_dir());
}
