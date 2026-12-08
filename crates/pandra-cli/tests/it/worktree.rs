//! The worktree option creates a locked Git worktree for the session.

use crate::common;
use crate::runs;
use common::text;
use pandra_test_support::{GitFixture, Scenario};
use runs::RunFixture;

#[test]
fn run_worktree() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let repo = GitFixture::init(&fixture.project);
    repo.commit_all("initial project");
    let path = format!(
        "{}:/usr/bin:/bin",
        fixture.sandbox.root.path().join("bin").display()
    );
    let out = fixture.pandra_with(
        ["run", ".", "--worktree", "--prompt", "x"],
        &[("PATH", &path)],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let sessions = fixture.sessions();
    let workspace = sessions[0]["workspace"].as_str().expect("workspace");
    let listing = repo.git(&["worktree", "list", "--porcelain"]);
    assert!(listing.contains(workspace), "{listing}");
    // `git worktree list --porcelain` tells that a worktree is locked only from Git 2.31.
    let name = std::path::Path::new(workspace)
        .file_name()
        .expect("a directory name");
    assert!(
        fixture
            .project
            .join(".git/worktrees")
            .join(name)
            .join("locked")
            .is_file(),
        "{listing}"
    );
}

#[test]
fn outside_a_repository_the_step_runs_in_the_current_directory() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    // No repository above the sandbox counts, whatever the machine has.
    let ceiling = fixture.sandbox.root.path().display().to_string();
    let path = format!(
        "{}:/usr/bin:/bin",
        fixture.sandbox.root.path().join("bin").display()
    );
    let env = [
        ("GIT_CEILING_DIRECTORIES", ceiling.as_str()),
        ("PATH", path.as_str()),
    ];

    let out = fixture.pandra_with(["run", ".", "--worktree", "--prompt", "x"], &env);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.ends_with(
            "\n  To run it in the current directory instead, without a worktree:\n    pandra run . --headless --prompt x\n"
        ),
        "{stderr}"
    );
    // The step works as printed, with the prompt filled in.
    let out = fixture.pandra_with(["run", ".", "--prompt", "x"], &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}
