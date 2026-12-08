//! A quest whose members no target gives a harness while several are installed: each member is
//! a problem of the preflight, with a step that gives its agent a target.

use std::fs;

use pandra_ops::ContextOptions;
use pandra_protocol::{CommandLine, ErrorCode, IssueCode};
use pandra_test_support::{HarnessFixture, Scenario, one_step};
use serde_json::{Value, json};

use crate::remote::root_run_in;

use crate::common::guild::member;

use super::{commands, issues, preflight, quest_fixture};

#[tokio::test]
async fn each_member_without_a_target_is_listed_beside_the_other_problems() {
    let fixture = quest_fixture().await;
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );
    for name in ["editor", "checker"] {
        fixture.write_agent(name, "Work.\n");
    }
    let (writer, editor, checker) = (
        fixture.member_dir("writer"),
        fixture.member_dir("editor"),
        fixture.member_dir("checker"),
    );
    // Only the editor, which runs between the other two, has a target.
    fixture.write_config(&format!(
        "[targets.c]\nharness = \"claude-code\"\n\n[agents.\"{editor}\"]\ntarget = \"c\"\n"
    ));
    fixture.write_guild_with(
        &format!(
            "{}\n{}\n{}",
            fixture.reviewer_member("1.2.0"),
            member("editor", &[("path", "agents/editor")]),
            member("checker", &[("path", "agents/checker")])
        ),
        &fixture.write_quest(
            "solo",
            "[[steps]]\nname = \"implement\"\nmember = \"writer\"\noutput-schema = \"schemas/missing.json\"\n\n[[steps]]\nname = \"edit\"\nmember = \"editor\"\n\n[[steps]]\nname = \"check\"\nmember = \"checker\"\n",
        ),
    );

    let error = preflight(&fixture.context(), "solo")
        .await
        .expect_err("two members without a target, and a missing schema");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(
        issues(&error),
        vec![
            (IssueCode::OutputSchemaInvalid, None),
            (IssueCode::HarnessAmbiguous, Some("writer".to_owned())),
            (IssueCode::HarnessAmbiguous, Some("checker".to_owned())),
        ],
        "{error:?}"
    );
    let agents: Vec<&Value> = error
        .issues
        .iter()
        .filter_map(|issue| issue.details.as_ref()?.get("agent"))
        .collect();
    assert_eq!(agents, [&json!(writer), &json!(checker)]);
    // One step per member, which gives its agent a target, and none that runs a member.
    let file = fixture.config_file();
    let file = file.to_str().expect("UTF-8");
    let step = |dir: &str| {
        CommandLine::new([
            "pandra",
            "--config-file",
            file,
            "config",
            "target",
            "use",
            "TARGET",
            "--agent",
            dir,
        ])
        .render()
    };
    assert_eq!(commands(&error), [step(&writer), step(&checker)]);
    // Each step's description names its member, since the steps differ only by their path.
    let descriptions: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.description.as_str())
        .collect();
    assert!(
        descriptions[0].contains("writer") && descriptions[1].contains("checker"),
        "{descriptions:?}"
    );
}

#[tokio::test]
async fn a_nested_quest_s_target_step_names_the_inherited_configuration_file() {
    let fixture = quest_fixture().await;
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );
    fixture.write_guild(&fixture.write_quest("solo", &one_step("implement", "writer")));
    let run = root_run_in(&fixture.context());
    let file = fixture.config_file();
    let nested = fixture
        .context_builder(&fixture.app(), "home")
        .var("PANDRA_RUN_ID", run)
        // Named by the variable, which a step for the agent's own shell leaves out.
        .var("PANDRA_CONFIG_FILE", &file)
        .build()
        .expect("a context");

    let error = preflight(&nested, "solo")
        .await
        .expect_err("two harnesses and no target");

    let file = file.to_str().expect("UTF-8");
    let writer = fixture.member_dir("writer");
    let step = [
        "pandra",
        "--config-file",
        file,
        "config",
        "target",
        "use",
        "TARGET",
        "--agent",
        writer.as_str(),
    ];
    assert_eq!(commands(&error), [CommandLine::new(step).render()]);
    // The message's command that creates a target edits the same file.
    let create = CommandLine::new([
        "pandra",
        "--config-file",
        file,
        "config",
        "target",
        "set",
        "TARGET",
        "--harness",
        "HARNESS",
    ])
    .render();
    assert!(
        error.issues[0].message.contains(&format!("`{create}`")),
        "{}",
        error.issues[0].message
    );
}

#[tokio::test]
async fn a_control_character_in_the_configuration_file_s_name_is_escaped_in_the_message() {
    let fixture = quest_fixture().await;
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );
    fixture.write_guild(&fixture.write_quest("solo", &one_step("implement", "writer")));
    let file = fixture.root.path().join("con\u{1b}[2Jfig.toml");
    fs::write(&file, "").expect("the configuration");
    let cx = fixture
        .context_builder(&fixture.app(), "home")
        .options(ContextOptions {
            config_file: Some(file),
            ..ContextOptions::default()
        })
        .build()
        .expect("a context");

    let error = preflight(&cx, "solo")
        .await
        .expect_err("two harnesses and no target");

    let message = &error.issues[0].message;
    assert!(
        !message.contains('\u{1b}') && message.contains(r"con'$'\x1b''[2Jfig.toml'"),
        "{message:?}"
    );
}
