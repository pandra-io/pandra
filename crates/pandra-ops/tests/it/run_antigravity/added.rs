//! Instructions holding `@[label](path)`, which `agy` expands in a rule file: refused or left out
//! of a TUI run, and given as written to a headless run through `session/new`.

use std::fs;

use pandra_ops::{RunRequest, WorkspaceChoice, dry_run};
use pandra_protocol::{InteractionMode, IssueCode};
use pandra_test_support::Scenario;
use serde_json::{Value, json};

use super::{ANSWER, request};
use crate::common::PRELOAD_NOTE;
use crate::common::runs::RunFixture;

/// A fixture of `agy` answering, adding the repository's instructions.
async fn with_repo_source() -> RunFixture {
    RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .config_file("[defaults]\ninstruction-sources = [\"repo\"]\n")
        .build()
        .await
}

/// The text `session/new` appends to `agy`'s instructions in the fixture's one run.
fn appended(f: &RunFixture) -> String {
    let [start] = f.conversations().try_into().expect("one conversation");
    let new = (start.stdin.iter())
        .find(|line| line.contains(r#""method":"session/new""#))
        .expect("a session/new");
    let request: Value = serde_json::from_str(new).expect("JSON");
    let text = request.pointer("/params/_meta/antigravity/systemPrompt/append");
    text.and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// The details of each issue of `code` that a TUI dry run gives, its problems and its warnings.
async fn tui_issues(f: &RunFixture, code: IssueCode) -> Vec<Value> {
    let request = RunRequest {
        interaction: InteractionMode::Tui,
        workspace: WorkspaceChoice::Directory(f.project()),
        ..request()
    };
    let document = dry_run(&f.context(&[]), request).await.expect("a plan");
    let problems = document.problems.into_iter().map(|problem| problem.issue);
    (problems.chain(document.warnings))
        .filter(|issue| issue.code == code)
        .filter_map(|issue| issue.details)
        .collect()
}

/// The agent's own instructions holding the form fail a TUI run before it starts, and reach a
/// headless run as written.
#[tokio::test]
async fn the_agent_s_instructions_with_the_form_fail_only_a_tui_run() {
    let f = with_repo_source().await;
    fs::write(f.project().join("instructions.md"), "Read @[a](b).\n").expect("write them");

    let refused = tui_issues(&f, IssueCode::InstructionsUndeliverable).await;
    let outcome = f.run(request()).await;

    assert_eq!(refused, [json!({"file": "instructions.md"})]);
    f.assert_ok(&outcome);
    assert!(appended(&f).contains("Read @[a](b)."), "{}", appended(&f));
}

/// A repository rule that `agy` reads in every turn is left out of a TUI run when it holds the
/// form, with a warning, and reaches a headless run as written; one without the form reaches the
/// instructions.
#[tokio::test]
async fn a_repository_rule_with_the_form_is_left_out_of_a_tui_run() {
    let f = with_repo_source().await;
    let rules = f.project().join(".agents/rules");
    fs::create_dir_all(&rules).expect("the rules folder");
    fs::write(
        rules.join("x.md"),
        "---\ntrigger: always_on\n---\nSee @[x](~/notes.md)\n",
    )
    .expect("write the rule");
    fs::write(
        rules.join("y.md"),
        "---\ntrigger: always_on\n---\nPlain rule.\n",
    )
    .expect("write the rule");

    let skipped = tui_issues(&f, IssueCode::InstructionsFileSkipped).await;
    let outcome = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(f.project()),
            ..request()
        })
        .await;

    let path = rules.join("x.md").canonicalize().expect("the rule's path");
    let skipped_paths: Vec<Value> = skipped
        .iter()
        .map(|details| details["path"].clone())
        .collect();
    assert_eq!(skipped_paths, [json!(path.display().to_string())]);
    f.assert_ok(&outcome);
    let text = appended(&f);
    assert!(text.contains("See @[x](~/notes.md)"), "{text}");
    assert!(text.contains("Plain rule."), "{text}");
}

/// A preloaded skill's block names the skill as `agy` lists it: a skill without a namespace as
/// one of Pandra's plugin, `pandra:<skill>`.
#[tokio::test]
async fn a_preloaded_skill_is_named_as_pandra_s_plugin_s() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .config_file("")
        .build()
        .await;
    fs::write(
        f.project().join("pandra.toml"),
        "name = \"reviewer\"\n\n[skills.review]\npath = \"skills/review\"\n",
    )
    .expect("write pandra.toml");
    let skill = f.project().join("skills/review");
    fs::create_dir_all(&skill).expect("create the skill");
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: d\n---\nReview it.\n",
    )
    .expect("write SKILL.md");
    f.configure(&format!(
        "[agents.\"{}\"]\npreload-skills = [\"review\"]\n",
        f.identity()
    ));

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(
        appended(&f),
        format!(
            "{PRELOAD_NOTE}\n\n<skill>\n<name>pandra:review</name>\n---\nname: review\ndescription: d\n---\nReview it.\n\n</skill>\n"
        )
    );
}
