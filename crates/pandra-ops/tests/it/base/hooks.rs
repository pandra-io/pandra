//! The hooks a base brings, in what `lock` reports when it pins the base again.

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{ComponentSelector, LockRequestMode};
use pandra_project::LockMode;
use pandra_protocol::{HookSummary, MarkedHook};

use super::{git_base, write_project};

/// The base `reviewer`'s definition, with a `PreToolUse` hook on `Bash` that runs `hooks/deny.sh`.
const HOOKED: &str =
    "\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/deny.sh\"\n";

#[tokio::test]
async fn a_base_upgrade_marks_changed_hook_files() {
    let fixture = Fixture::new();
    let dir = fixture.repo.path().join("agents/reviewer");
    write_project(&dir, "reviewer", HOOKED, &[]);
    fixture
        .repo
        .write_executable("agents/reviewer/hooks/deny.sh", b"#!/bin/sh\nexit 0\n");
    fixture.repo.commit_all("reviewer");
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(
            &fixture,
            "agents/reviewer",
            &format!("branch = \"{branch}\""),
        ),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    // One byte of the script changes; the hook stays as it was.
    fixture
        .repo
        .write_executable("agents/reviewer/hooks/deny.sh", b"#!/bin/sh\nexit 1\n");
    fixture.repo.commit_all("deny");

    let document = fixture
        .lock_in(
            &fixture.context(NetworkMode::Online),
            LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::Base))),
        )
        .await
        .expect("upgraded");

    let base = document.base.expect("the base's report");
    assert_eq!(
        base.hooks,
        [MarkedHook {
            hook: HookSummary {
                event: "PreToolUse".to_owned(),
                matcher: Some("Bash".to_owned()),
                runs: "hooks/agents/reviewer/deny.sh".to_owned(),
                plugin: None,
            },
            new: false,
        }]
    );
    assert_eq!(base.hook_files_changed, ["hooks/agents/reviewer"]);
}
