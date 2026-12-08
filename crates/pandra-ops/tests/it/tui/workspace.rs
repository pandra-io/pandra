//! The generated workspace a TUI run names at its end: one the agent left something in, unless the
//! run removed it.

use std::path::PathBuf;

use pandra_ops::{
    PromptChoice, RemoveOnExit, RunRequest, TuiOutcome, WorkspaceChoice, resume_tui_in, run_tui_in,
};
use pandra_test_support::{Scenario, Step};

use super::turns::tui_resume;
use super::{Fixture, Hooks, drive, tui_request, tui_scenario};

/// A TUI whose agent writes a file in its workspace, then waits for the signal that stops it.
fn writing_scenario() -> Scenario {
    write_first(tui_scenario())
}

/// `scenario` with the agent writing a file in its workspace first.
fn write_first(mut scenario: Scenario) -> Scenario {
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "Reviewed.\n".to_owned(),
        },
    );
    scenario
}

/// A TUI run of `f`'s project in a generated workspace with `remove`, stopped once its harness
/// started.
async fn run_once(f: &Fixture, remove: RemoveOnExit) -> TuiOutcome {
    run_request(f, tui_request(PromptChoice::Text(String::new()), remove)).await
}

/// A TUI run of `request`, stopped once its harness started.
async fn run_request(f: &Fixture, request: RunRequest) -> TuiOutcome {
    let tui = run_tui_in(&f.cx, request, f.temp.path());
    let script = async { Hooks::connect(f, 0).await.stop().await };
    let (outcome, ()) = drive(Box::pin(tui), script).await;
    outcome
}

#[tokio::test]
async fn a_run_names_the_workspace_the_agent_wrote_in() {
    let f = Fixture::with(&writing_scenario()).await;

    let outcome = run_once(&f, RemoveOnExit::Keep).await;

    let workspace = PathBuf::from(&f.record(&f.launch()).workspace.path);
    assert_eq!(outcome.workspace_notice, Some(workspace));
}

#[tokio::test]
async fn a_resume_names_the_workspace_the_agent_wrote_in() {
    let f = Fixture::with(&writing_scenario()).await;
    run_once(&f, RemoveOnExit::Keep).await;
    let launch = f.launch();

    let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
    let script = async { Hooks::connect(&f, 1).await.stop().await };
    let (outcome, ()) = drive(Box::pin(tui), script).await;

    let workspace = PathBuf::from(&f.record(&launch).workspace.path);
    assert_eq!(outcome.workspace_notice, Some(workspace));
}

#[tokio::test]
async fn a_worktree_that_rm_keeps_is_named() {
    let f = Fixture::with(&writing_scenario()).await;
    let request = RunRequest {
        workspace: WorkspaceChoice::Worktree,
        ..tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Remove)
    };

    // The file the agent left uncommitted keeps the worktree and its session.
    let outcome = run_request(&f, request).await;

    let workspace = PathBuf::from(&f.record(&f.launch()).workspace.path);
    assert_eq!(outcome.workspace_notice, Some(workspace));
}

#[tokio::test]
async fn no_workspace_is_named_when_empty_or_removed() {
    // A harness closed before its first prompt writes no transcript.
    let unsaved = write_first(Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![Step::WaitSignal],
    });
    for (name, scenario, remove) in [
        ("empty", tui_scenario(), RemoveOnExit::Keep),
        ("removed by --rm", writing_scenario(), RemoveOnExit::Remove),
        (
            "removed without a conversation",
            unsaved,
            RemoveOnExit::Keep,
        ),
    ] {
        let f = Fixture::with(&scenario).await;

        let outcome = run_once(&f, remove).await;

        assert_eq!(outcome.workspace_notice, None, "{name}");
    }
}
