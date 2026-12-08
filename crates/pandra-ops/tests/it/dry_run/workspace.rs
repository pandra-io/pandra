//! The workspace checks a dry run reports: worktrees and a workspace inside the data directory.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use pandra_ops::{
    BuildOutput, BuildRequest, LockfileMode, RunRequest, WorkspaceChoice, build, dry_run,
};
use pandra_protocol::{IssueCode, LocalName, SessionWorkspaceKind};

use super::{Fixture, config, request};

/// A program named `git` in `bin` that leaves `marker` when anything runs it.
fn git_marker(bin: &Path, marker: &Path) {
    let git = bin.join("git");
    fs::write(
        &git,
        format!("#!/bin/sh\n: > '{}'\nexit 1\n", marker.display()),
    )
    .expect("write the program");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("make it executable");
}

#[tokio::test]
async fn a_worktree_is_checked_when_the_run_starts() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    // A stored agent, since building a project inside a repository reads its ignore rules.
    build(
        &f.cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some(LocalName::try_new("reviewer").expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(f.temp.path().join("reviewer"))
        .status()
        .expect("run git init");
    assert!(status.success());
    let marker = f.temp.path().join("git-ran");
    git_marker(&f.temp.path().join("bin"), &marker);

    let document = dry_run(
        &f.cx,
        RunRequest {
            reference: "reviewer".to_owned(),
            workspace: WorkspaceChoice::Worktree,
            ..request()
        },
    )
    .await
    .expect("a plan");

    assert!(!marker.exists(), "Git ran");
    assert_eq!(document.problems, [], "{:?}", document.problems);
    assert_eq!(document.plan.workspace.kind, SessionWorkspaceKind::Worktree);
    assert_eq!(document.plan.workspace.path, None);
    assert!(
        document
            .checked_at_start
            .iter()
            .any(|item| item.contains("worktree")),
        "{:?}",
        document.checked_at_start
    );
}

/// A workspace inside the data directory is a problem whose fix is the run in a new generated
/// workspace, as the run's pinned rerun has it.
#[tokio::test]
async fn a_workspace_inside_the_data_directory_is_fixed_by_a_new_one() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let inside = f.data_dir().join("inside");
    fs::create_dir_all(&inside).expect("create the directory");

    let document = dry_run(
        &f.cx,
        RunRequest {
            workspace: WorkspaceChoice::Directory(inside),
            ..request()
        },
    )
    .await
    .expect("a plan");

    let [problem] = &document.problems[..] else {
        panic!("one problem: {:?}", document.problems);
    };
    assert_eq!(problem.issue.code, IssueCode::WorkspaceInsideDataDir);
    let steps: Vec<(&str, &str)> = problem
        .remediation
        .iter()
        .filter_map(|step| Some((step.description.as_str(), step.command.as_deref()?)))
        .collect();
    // A dry run's step plans the run, and says so.
    assert!(
        matches!(steps[..], [(description, step)]
            if description == "dry-run it in a new generated workspace instead"
                && step.contains(" --dry-run --workspace new --headless --prompt 'Review the diff.'")),
        "{steps:?}"
    );
}

/// `--worktree` where no repository contains the directory is a problem of the plan, as the run
/// would refuse it, found from the `.git` entries without starting Git.
#[tokio::test]
async fn a_worktree_outside_a_repository_is_a_problem() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    build(
        &f.cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some(LocalName::try_new("reviewer").expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build");
    let bin = f.temp.path().join("bin");
    let marker = f.temp.path().join("git-ran");
    git_marker(&bin, &marker);
    let cx = f.cx_with(Vec::new());

    let document = dry_run(
        &cx,
        RunRequest {
            reference: "reviewer".to_owned(),
            workspace: WorkspaceChoice::Worktree,
            ..request()
        },
    )
    .await
    .expect("a plan");

    assert!(!marker.exists(), "Git ran");
    let codes: Vec<IssueCode> = document.problems.iter().map(|p| p.issue.code).collect();
    assert_eq!(codes, [IssueCode::WorktreeUnavailable]);
    assert_eq!(document.exit_code, 1);
    assert!(
        !document
            .checked_at_start
            .iter()
            .any(|item| item.contains("worktree")),
        "a problem is not also left to the start: {:?}",
        document.checked_at_start
    );
}
