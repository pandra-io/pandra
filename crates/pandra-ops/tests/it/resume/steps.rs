//! The steps a resume's errors give.

use std::fs;

use pandra_fs::remove_tree;
use pandra_ops::session::{PickScope, ResumeRequest, SessionChoice};
use pandra_ops::{RunRequest, WorkspaceChoice, dry_run_resume};
use pandra_protocol::{CommandLine, ErrorCode, PermissionMode, RunGuildLabel, SessionState};
use pandra_test_support::Scenario;

use crate::common::guild_label;
use crate::common::runs::request;

use super::{ANSWER, Fixture, resume_request, session_of, steps};

/// The bypass step resumes the session, also for a guild member's session outside a quest, as a
/// `guild run --acp` endpoint resumes one, rather than starting the member anew.
#[tokio::test]
async fn permission_remediation_names_the_bypass() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let started = f.run(request()).await;
    let id = session_of(&started);
    f.play(&Scenario::mode("default"));
    let member = RunGuildLabel {
        quest: None,
        ..guild_label()
    };
    let rows = [
        ("a resume", None),
        ("a member's resume outside a quest", Some(member)),
    ];

    for (label, guild) in rows {
        let mut request = resume_request(SessionChoice::Named(id.to_string()));
        request.options.guild = guild;
        f.resume(request).await;

        let error = f.error_event();
        assert_eq!(error.code, ErrorCode::PermissionModeUnavailable, "{label}");
        assert_eq!(
            steps(&error),
            [(
                format!(
                    "pandra resume {id} --permission-mode bypass --headless --prompt 'Now fix it.'"
                ),
                true
            )],
            "{label}"
        );
        assert_eq!(
            f.record(&id).state,
            SessionState::Idle,
            "{label}: still resumable"
        );
    }
}

/// A session whose package left the store steps to a new session of its agent, in the resume's
/// permission mode.
#[tokio::test]
async fn a_package_gone_from_the_store_steps_to_a_new_session() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let id = session_of(&f.run(request()).await);
    let record = f.record(&id);
    let package =
        f.cx.dirs()
            .data_dir()
            .join("store/packages/sha256")
            .join(record.agent.package_digest.hex());
    // The store makes a package read-only, which `fs::remove_dir_all` cannot empty.
    remove_tree(&package).expect("remove the package");
    let read_only = || ResumeRequest {
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::ReadOnly),
            ..pandra_ops::RunOptions::default()
        },
        ..resume_request(SessionChoice::Named(id.to_string()))
    };

    f.resume(read_only()).await;

    let error = f.error_event();
    assert_eq!(error.code, ErrorCode::PackageMissing, "{error:?}");
    let identity = record.agent.identity.to_string();
    assert_eq!(
        steps(&error),
        [(
            CommandLine::new([
                "pandra",
                "run",
                &identity,
                "--permission-mode",
                "read-only",
                "--prompt",
                "...",
            ])
            .render(),
            false
        )]
    );
    // A dry run's step plans the new session.
    let planned = dry_run_resume(&f.cx, read_only())
        .await
        .expect_err("refused")
        .to_error_object();
    assert_eq!(
        steps(&planned),
        [(
            CommandLine::new([
                "pandra",
                "run",
                &identity,
                "--dry-run",
                "--permission-mode",
                "read-only",
                "--prompt",
                "...",
            ])
            .render(),
            false
        )]
    );
    assert_eq!(
        planned.remediation[0].description,
        "dry-run a new session of the agent"
    );
}

/// A dry run of `--last` that finds no session here steps to planning the newest one anywhere,
/// in the resume's mode, so following the step starts nothing.
#[tokio::test]
async fn a_dry_run_of_last_steps_to_a_dry_run() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let elsewhere = f.inner.temp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create another directory");
    f.run(RunRequest {
        workspace: WorkspaceChoice::Directory(elsewhere),
        ..request()
    })
    .await;

    let planned = dry_run_resume(
        &f.cx,
        ResumeRequest {
            options: pandra_ops::RunOptions {
                permission: Some(PermissionMode::ReadOnly),
                ..pandra_ops::RunOptions::default()
            },
            ..resume_request(SessionChoice::Last {
                scope: PickScope::CurrentDirectory,
            })
        },
    )
    .await
    .expect_err("no session here")
    .to_error_object();

    assert_eq!(planned.code, ErrorCode::SessionNotFound, "{planned:?}");
    assert_eq!(
        steps(&planned),
        [(
            "pandra resume --last --all --dry-run --permission-mode read-only --prompt ..."
                .to_owned(),
            false
        )]
    );
}
