//! A `read-only` run on Claude Code: the rules that let the agent read the files of its skills.

use std::fs;
use std::path::PathBuf;

use pandra_protocol::Outcome;
use pandra_test_support::Scenario;
use serde_json::{Value, json};

use super::define;
use crate::common::runs::{RunFixture, request};
use crate::common::write;

/// The harness's answer.
const ANSWER: &str = "Done.";

/// The run's settings file allows reading the session's home `skills` and the run's generation,
/// where the links of the home's skills lead.
#[tokio::test]
async fn a_read_only_claude_code_run_may_read_its_skills() {
    let scenario = Scenario::answer(ANSWER).recording_file("--settings", "settings.json");
    let f = RunFixture::builder().scenario(&scenario).build().await;
    define(
        &f,
        "name = \"reviewer\"\n\n[skills.review]\npath = \"skills/review\"\n",
    );
    write(
        &f.project(),
        &[(
            "skills/review/SKILL.md",
            b"---\nname: review\ndescription: d\n---\nReview it.\n",
        )],
    );
    f.configure("[defaults]\npermission-mode = \"read-only\"\n");

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let invocation = f.harness().invocations().pop().expect("a launch");
    let home = PathBuf::from(&invocation.env["CLAUDE_CONFIG_DIR"]);
    let skill = fs::read_link(home.join("skills/review")).expect("the skill is a link");
    let generation = skill
        .ancestors()
        .nth(2)
        .expect("the link leads into the generation's skills");
    let recorded: Value = serde_json::from_slice(
        &fs::read(f.bin().join("settings.json")).expect("the recorded settings"),
    )
    .expect("JSON");
    assert_eq!(
        recorded["permissions"],
        json!({"allow": [
            format!("Read(/{}/skills/**)", home.display()),
            format!("Read(/{}/**)", generation.display()),
        ]})
    );
}
