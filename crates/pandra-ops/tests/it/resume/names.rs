//! The steps of a run refused for a name another session has.

use std::fs;
use std::path::PathBuf;

use pandra_ops::session::{RemoveSessionsRequest, list_sessions, session_rm};
use pandra_ops::{Force, RunRequest, WorkspaceChoice};
use pandra_protocol::{ErrorCode, HarnessKind, IssueCode, PermissionMode, SessionState};
use pandra_state::testing::run_record;
use pandra_state::{RemovalIntent, SessionRecord, Sessions, home_dir};
use pandra_test_support::Scenario;
use serde_json::json;

use crate::common::runs::request;

use super::{ANSWER, Fixture, NOW, name, run_id, session_of, steps, timestamp};

#[tokio::test]
async fn names_are_unique_early() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let request = || RunRequest {
        name: Some(name("pr-12")),
        ..request()
    };
    let first = f.run(request()).await;
    let id = session_of(&first);

    let second = f.run(request()).await;

    let error = f.error_event();
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    let [issue] = error.issues.as_slice() else {
        panic!("one issue: {:?}", error.issues);
    };
    assert_eq!(issue.code, IssueCode::SessionNameTaken);
    assert_eq!(
        issue.details,
        Some(json!({"name": "pr-12", "session_id": id}))
    );
    // No run works on the session, so it can also be removed to free the name.
    assert_eq!(
        steps(&error),
        [
            ("pandra resume pr-12 --prompt ...".to_owned(), false),
            ("pandra session remove pr-12".to_owned(), true),
            (
                "pandra run . --workspace new --headless --prompt 'Review the diff.'".to_owned(),
                false
            )
        ]
    );
    assert_eq!(
        error.remediation[1].description,
        "remove that session and start a new one with the name"
    );
    assert_eq!(second.result.session_id, None);
    // A run with --detach and a permission mode is told to resume the session so too.
    f.inner.forget_events();
    f.run(RunRequest {
        options: pandra_ops::RunOptions {
            detach: true,
            permission: Some(PermissionMode::ReadOnly),
            ..pandra_ops::RunOptions::default()
        },
        ..request()
    })
    .await;
    assert_eq!(
        steps(&f.error_event())[0],
        (
            "pandra resume pr-12 --permission-mode read-only --detach --prompt ...".to_owned(),
            false
        )
    );
    // A dry run is told to plan the resume.
    let planned = pandra_ops::dry_run(
        &f.cx,
        RunRequest {
            options: pandra_ops::RunOptions {
                permission: Some(PermissionMode::ReadOnly),
                ..pandra_ops::RunOptions::default()
            },
            ..request()
        },
    )
    .await
    .expect("a plan");
    let taken = planned
        .problems
        .iter()
        .find(|problem| problem.issue.code == IssueCode::SessionNameTaken)
        .expect("the name's problem");
    assert_eq!(
        taken.remediation[0].command.as_deref(),
        Some("pandra resume pr-12 --dry-run --permission-mode read-only --prompt ...")
    );
    assert_eq!(
        taken.remediation[0].description,
        "dry-run the resume of the session that has the name"
    );
    assert_eq!(
        list_sessions(&f.cx)
            .expect("list the sessions")
            .sessions
            .len(),
        1,
        "nothing was created"
    );
    assert_eq!(f.conversations().len(), 1, "no harness started");
}

#[tokio::test]
async fn a_taken_name_s_steps_follow_the_state_of_its_session() {
    let request = || RunRequest {
        name: Some(name("pr-12")),
        ..request()
    };
    // A name an unavailable session holds: the step removes that session, which frees it.
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    drop(f.write(&f.unavailable_record(1, "pr-12")).await);
    f.run(request()).await;
    let error = f.error_event();
    assert_eq!(
        steps(&error)[0],
        ("pandra session remove pr-12".to_owned(), true)
    );
    assert_eq!(
        error.remediation[0].description,
        "remove the session that holds the name; it ended before the harness started a conversation"
    );
    session_rm(
        &f.cx,
        RemoveSessionsRequest {
            sessions: vec!["pr-12".to_owned()],
            force: Force::No,
        },
    )
    .await
    .expect("removed");
    assert_eq!(f.run(request()).await.exit_code(), 0, "the name is free");

    // A name a session whose removal was interrupted holds: the step finishes the removal, since
    // resume refuses that session.
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let mut removing = f.idle_record(1);
    removing.name = Some(name("pr-12"));
    removing.state = SessionState::Removing;
    removing.removal = Some(RemovalIntent {
        started_at: timestamp(NOW),
        force: Force::No,
    });
    drop(f.write(&removing).await);
    f.run(request()).await;
    let error = f.error_event();
    assert_eq!(
        steps(&error),
        [
            ("pandra session remove pr-12".to_owned(), true),
            (
                "pandra run . --workspace new --headless --prompt 'Review the diff.'".to_owned(),
                false
            )
        ]
    );
    assert_eq!(
        error.remediation[0].description,
        "finish removing the session that holds the name"
    );
    session_rm(
        &f.cx,
        RemoveSessionsRequest {
            sessions: vec!["pr-12".to_owned()],
            force: Force::No,
        },
    )
    .await
    .expect("the removal finished");
    assert_eq!(f.run(request()).await.exit_code(), 0, "the name is free");
}

/// A name a session that a run is working on holds: the resume waits for that run to end, and no
/// step removes that session.
#[tokio::test]
async fn a_name_a_live_run_holds_waits_for_that_run() {
    let request = || RunRequest {
        name: Some(name("pr-12")),
        ..request()
    };
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let mut owned = f.idle_record(1);
    owned.name = Some(name("pr-12"));
    owned.state = SessionState::Active;
    owned.owner = Some(run_id(7));
    let _held = f.write(&owned).await;
    f.run(request()).await;
    let error = f.error_event();
    assert_eq!(
        error.remediation[0].description,
        "wait for the run that works on the session to end"
    );
    assert_eq!(
        steps(&error),
        [
            ("pandra session wait pr-12".to_owned(), false),
            ("pandra resume pr-12 --prompt ...".to_owned(), false),
            (
                "pandra run . --workspace new --headless --prompt 'Review the diff.'".to_owned(),
                false
            )
        ]
    );

    // Inside that run, neither the wait nor the resume could end, so the name's issue has no
    // step and says why.
    Sessions::open(f.cx.dirs())
        .expect("sessions")
        .write_run(&run_record(run_id(7)))
        .expect("write the enclosing run's record");
    let nested = f.inner.context(&[("PANDRA_RUN_ID", run_id(7).to_string())]);
    let planned = pandra_ops::dry_run(&nested, request())
        .await
        .expect("a plan");
    let taken = planned
        .problems
        .iter()
        .find(|problem| problem.issue.code == IssueCode::SessionNameTaken)
        .expect("the name's problem");
    assert_eq!(
        taken.issue.message,
        format!(
            "session {} has the name pr-12 already, and the run this invocation runs in works on it",
            owned.id
        )
    );
    assert_eq!(taken.remediation, []);
}

/// A step that resumes a session of another harness, the one with the run's name or the one
/// whose workspace the run names, takes the first mode that harness has in place of the run's.
#[tokio::test]
async fn a_step_to_another_harness_s_session_takes_a_mode_it_has() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let pi = SessionRecord {
        name: Some(name("pi-12")),
        harness: HarnessKind::Pi,
        ..f.idle_record(1)
    };
    drop(f.write(&pi).await);
    let workspace = PathBuf::from(&pi.workspace.path);
    fs::create_dir_all(&workspace).expect("create the Pi session's workspace");
    let auto = || pandra_ops::RunOptions {
        permission: Some(PermissionMode::Auto),
        ..pandra_ops::RunOptions::default()
    };
    let rows = [
        (
            "name",
            RunRequest {
                name: Some(name("pi-12")),
                options: auto(),
                ..request()
            },
        ),
        (
            "workspace",
            RunRequest {
                workspace: WorkspaceChoice::Directory(workspace),
                options: auto(),
                ..request()
            },
        ),
    ];
    for (row, request) in rows {
        f.inner.forget_events();
        f.run(request).await;
        assert_eq!(
            steps(&f.error_event())[0],
            (
                "pandra resume pi-12 --permission-mode read-only --prompt ...".to_owned(),
                false
            ),
            "{row}"
        );
    }
}

/// A step to a session whose home refuses the run's `read-only` takes the first mode that home
/// allows, which only the user takes, as the resume's own refusal of the home leaves to the user.
#[tokio::test]
async fn a_step_to_a_session_whose_home_refuses_read_only_is_the_user_s() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let taken = SessionRecord {
        name: Some(name("cc-12")),
        ..f.idle_record(1)
    };
    drop(f.write(&taken).await);
    let skills = home_dir(f.cx.dirs().data_dir(), taken.home_id()).join("skills");
    fs::create_dir_all(skills.join("mine")).expect("create a skill in the home");

    f.run(RunRequest {
        name: Some(name("cc-12")),
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::ReadOnly),
            ..pandra_ops::RunOptions::default()
        },
        ..request()
    })
    .await;

    assert_eq!(
        steps(&f.error_event())[0],
        (
            "pandra resume cc-12 --permission-mode auto --prompt ...".to_owned(),
            true
        )
    );
}
