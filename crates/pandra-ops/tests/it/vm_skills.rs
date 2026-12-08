//! The other tools' skills a VM run's Codex gets turned off: only those found inside the
//! directories the run shares with its guest, which finds what its own disk holds past them.

use std::fs;
use std::os::unix::fs::symlink;

use pandra_ops::{ContextOptions, RunRequest, WorkspaceChoice};
use pandra_protocol::HarnessKind;
use pandra_test_support::{HarnessFixture, SCENARIO_SUFFIX, Scenario, TempDir, workspace_bin};

use crate::common::vm::{vm_fixture_with, vm_request};

/// The version of Codex's staged Linux build.
const CODEX_VERSION: &str = "0.167.2";

#[tokio::test]
async fn a_vm_codex_run_turns_off_only_the_skills_inside_its_shares() {
    let guest = TempDir::new();
    let f = vm_fixture_with(
        guest.path(),
        &Scenario::answer("Done."),
        ContextOptions::default(),
        &format!("[harnesses.codex]\nversion = \"{CODEX_VERSION}\"\n"),
    )
    .await;
    pandra_ops::testing::stage_vm(
        &f.context(&[]),
        (HarnessKind::Codex, CODEX_VERSION),
        &f.temp.path().join("vm-parts-codex"),
        &workspace_bin("pandra-fake-harness"),
    )
    .expect("stage Codex's Linux build");
    let codex = f
        .data_dir()
        .join("harnesses/codex")
        .join(format!("{CODEX_VERSION}-linux-arm64/bin"));
    fs::write(
        codex.join(format!("codex{SCENARIO_SUFFIX}")),
        serde_json::to_vec(&Scenario::codex_headless("Done.")).expect("a scenario is JSON"),
    )
    .expect("write Codex's scenario");
    let workspace = f.temp.path().join("work");
    let skill = |dir: &std::path::Path| {
        fs::create_dir_all(dir).expect("create the skill");
        let file = dir.join("SKILL.md");
        fs::write(&file, "---\nname: x\ndescription: Linked.\n---\n").expect("write the skill");
        fs::canonicalize(file).expect("canonical")
    };
    let inner = skill(&workspace.join("shared/inner"));
    let outer = skill(&f.temp.path().join("outside/outer"));
    let skills = workspace.join(".agents/skills");
    fs::create_dir_all(&skills).expect("create the skills directory");
    symlink("../../shared/inner", skills.join("inner")).expect("link inner");
    symlink(outer.parent().expect("a directory"), skills.join("outer")).expect("link outer");

    let outcome = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(workspace),
            harness: Some(HarnessKind::Codex),
            ..vm_request()
        })
        .await;

    f.assert_ok(&outcome);
    let [start] = HarnessFixture::at(&codex, "codex")
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.argv.iter().any(|arg| arg == "app-server"))
        .collect::<Vec<_>>()
        .try_into()
        .expect("one start");
    let config = start
        .argv
        .iter()
        .find(|arg| arg.starts_with("skills.config="))
        .expect("the skills override");
    let disabled = |file: &std::path::Path| {
        config.contains(&format!(
            "{{ path = \"{}\", enabled = false }}",
            file.display()
        ))
    };
    assert!(disabled(&inner), "the linked skill inside: {config}");
    assert!(
        !config.contains(&outer.display().to_string()),
        "the linked skill outside: {config}"
    );
}
