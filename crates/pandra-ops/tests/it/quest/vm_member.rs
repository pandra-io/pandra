//! A quest whose configuration selects the VM backend for a member: the member is one problem of
//! the preflight, before anything of it is planned, with a step that runs it on the host.

use std::fs;

use pandra_protocol::IssueCode;
use pandra_test_support::{HarnessFixture, Scenario, workspace_bin};
use serde_json::{Value, json};

use crate::common::command_with_env;
use crate::common::guild::member;

use super::{issues, preflight, quest_fixture};

/// The quest file of two steps, `edit` by `editor` and `check` by `checker`.
const TWO_STEPS: &str = "[[steps]]\nname = \"edit\"\nmember = \"editor\"\n\n[[steps]]\nname = \"check\"\nmember = \"checker\"\n";

#[tokio::test]
async fn two_members() {
    let fixture = quest_fixture().await;
    for name in ["editor", "checker"] {
        fixture.write_agent(name, "Work.\n");
    }
    let (editor, checker) = (fixture.member_dir("editor"), fixture.member_dir("checker"));
    fixture.write_config(&format!(
        "[defaults]\nbackend = \"vm\"\n\n[agents.\"{checker}\"]\nbackend = \"vm\"\n"
    ));
    fixture.write_guild_with(
        &format!(
            "{}\n{}",
            member("editor", &[("path", "agents/editor")]),
            member("checker", &[("path", "agents/checker")])
        ),
        &fixture.write_quest("pair", TWO_STEPS),
    );

    let error = preflight(&fixture.context(), "pair")
        .await
        .expect_err("two members on the VM");

    assert_eq!(
        issues(&error),
        [
            (IssueCode::VmQuestUnsupported, Some("editor".to_owned())),
            (IssueCode::VmQuestUnsupported, Some("checker".to_owned())),
        ],
        "{error:?}"
    );
    let messages: Vec<&str> = error
        .issues
        .iter()
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        messages,
        [
            format!(
                "editor: defaults.backend selects the vm backend for {editor}, and a quest does not run members in a VM yet"
            ),
            format!(
                "checker: agents.\"{checker}\".backend selects the vm backend for {checker}, and a quest does not run members in a VM yet"
            ),
        ]
    );
    let agents: Vec<&Value> = error
        .issues
        .iter()
        .filter_map(|issue| issue.details.as_ref()?.get("agent"))
        .collect();
    assert_eq!(agents, [&json!(editor), &json!(checker)]);

    // Each step, run as printed, moves its member to the host.
    let cx = fixture.context();
    for step in &error.remediation {
        let printed = step.command.clone().expect("a command");
        let mut words = shlex::split(&printed).expect("a shell command line");
        words[0] = workspace_bin("pandra").to_str().expect("UTF-8").to_owned();
        let out = command_with_env(&words[0], cx.env_vars())
            .args(&words[1..])
            .current_dir(cx.current_dir())
            .output()
            .expect("the step ran");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{printed}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    if let Err(error) = preflight(&fixture.context(), "pair").await {
        assert!(
            !error
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::VmQuestUnsupported),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn harness_ambiguous_too() {
    let fixture = quest_fixture().await;
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );
    for name in ["editor", "checker"] {
        fixture.write_agent(name, "Work.\n");
    }
    let editor = fixture.member_dir("editor");
    fixture.write_config(&format!("[agents.\"{editor}\"]\nbackend = \"vm\"\n"));
    fixture.write_guild_with(
        &format!(
            "{}\n{}",
            member("editor", &[("path", "agents/editor")]),
            member("checker", &[("path", "agents/checker")])
        ),
        &fixture.write_quest("pair", TWO_STEPS),
    );

    let error = preflight(&fixture.context(), "pair")
        .await
        .expect_err("refused");

    assert_eq!(
        issues(&error),
        [
            (IssueCode::VmQuestUnsupported, Some("editor".to_owned())),
            (IssueCode::HarnessAmbiguous, Some("checker".to_owned())),
        ],
        "{error:?}"
    );
}

#[tokio::test]
async fn mixed() {
    let fixture = quest_fixture().await;
    for name in ["editor", "checker"] {
        fixture.write_agent(name, "Work.\n");
    }
    let editor = fixture.member_dir("editor");
    // The VM member's project does not build.
    fs::write(
        std::path::Path::new(&editor).join("pandra.toml"),
        "not = [valid",
    )
    .expect("break the project");
    fixture.write_config(&format!("[agents.\"{editor}\"]\nbackend = \"vm\"\n"));
    fixture.write_guild_with(
        &format!(
            "{}\n{}",
            member("editor", &[("path", "agents/editor")]),
            member("checker", &[("path", "agents/checker")])
        ),
        &fixture.write_quest("pair", TWO_STEPS),
    );

    let error = preflight(&fixture.context(), "pair")
        .await
        .expect_err("refused");

    assert_eq!(
        issues(&error),
        [(IssueCode::VmQuestUnsupported, Some("editor".to_owned()))],
        "{error:?}"
    );
}
