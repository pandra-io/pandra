//! `pandra remove` of a base, and the names a base's skills share with plugins.

use std::fs;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{ComponentSelector, OpError, RemoveComponentsRequest, remove};
use pandra_project::LockMode;
use pandra_protocol::{ErrorCode, IssueCode};

use super::{built, definition_text, git_base, reviewer_in_repository, write_project};

/// `pandra remove` with `selector` in the fixture's project.
async fn remove_with(
    fixture: &Fixture,
    selector: ComponentSelector,
) -> Result<pandra_protocol::RemoveComponentsDocument, OpError> {
    remove(
        &fixture.context(NetworkMode::Online),
        RemoveComponentsRequest {
            selector: Some(selector),
        },
    )
    .await
}

#[tokio::test]
async fn remove_base() {
    let fixture = Fixture::new();
    write_project(&fixture.root.path().join("base"), "core", "", &["triage"]);
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );

    remove_with(&fixture, ComponentSelector::Base)
        .await
        .expect("removed");

    assert!(!definition_text(&fixture).contains("[base]"));

    reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    remove_with(&fixture, ComponentSelector::Base)
        .await
        .expect("removed");
    assert!(!definition_text(&fixture).contains("[base]"));
    assert!(
        !fixture.lockfile().contains("[base]"),
        "{}",
        fixture.lockfile()
    );

    let error = remove_with(&fixture, ComponentSelector::Base)
        .await
        .expect_err("no base");
    assert_eq!(error.code(), ErrorCode::ComponentNotFound);
}

#[tokio::test]
async fn a_plugin_is_removed_and_upgraded_by_its_name() {
    let fixture = Fixture::new();
    let plugin = fixture.project().join("demo/skills/triage");
    fs::create_dir_all(&plugin).expect("a directory");
    fs::write(
        plugin.join("SKILL.md"),
        "---\nname: triage\ndescription: Triage.\n---\n",
    )
    .expect("a skill");
    write_project(
        &fixture.project(),
        "mine",
        "\n[plugins.demo]\npath = \"demo\"\n",
        &[],
    );

    fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Skill(
            "demo".to_owned(),
        ))))
        .await
        .expect("upgraded");
    let removed = remove_with(&fixture, ComponentSelector::Skill("demo".to_owned()))
        .await
        .expect("removed");

    assert_eq!(removed.removed.len(), 1, "{removed:?}");
    assert!(!definition_text(&fixture).contains("[plugins.demo]"));
}

#[tokio::test]
async fn a_name_for_the_base_offers_its_flag() {
    let fixture = Fixture::new();
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );

    let removed = remove_with(&fixture, ComponentSelector::Skill("../base".to_owned()))
        .await
        .expect_err("no skill of the name");
    let upgraded = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Skill(
            "../base".to_owned(),
        ))))
        .await
        .expect_err("no skill of the name");

    for (error, step) in [
        (removed, "pandra remove --base"),
        (upgraded, "pandra lock --upgrade --base"),
    ] {
        assert_eq!(error.code(), ErrorCode::ComponentNotFound, "{step}");
        let steps: Vec<String> = error
            .to_error_object()
            .remediation
            .into_iter()
            .map(|step| step.command.unwrap_or_default())
            .collect();
        assert_eq!(steps, [step]);
    }
}

#[tokio::test]
async fn lock_refuses_a_base_skill_beside_a_plugin_skill() {
    let fixture = Fixture::new();
    write_project(&fixture.root.path().join("base"), "core", "", &["triage"]);
    let plugin = fixture.project().join("demo/skills/triage");
    fs::create_dir_all(&plugin).expect("a directory");
    fs::write(
        plugin.join("SKILL.md"),
        "---\nname: triage\ndescription: P.\n---\nP\n",
    )
    .expect("a file");
    write_project(
        &fixture.project(),
        "mine",
        &format!(
            "{}\n[plugins.demo]\npath = \"demo\"\n\n[base]\npath = \"../base\"\n",
            fixture.tdd_skill("tag = \"v1\"")
        ),
        &[],
    );

    let error = fixture
        .lock(LockMode::Sync)
        .await
        .expect_err("triage twice");

    let tables: Vec<(IssueCode, String)> = error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| {
            let table = issue.details.as_ref().expect("details")["table"].to_string();
            (issue.code, table)
        })
        .collect();
    assert_eq!(
        tables,
        [
            (IssueCode::SkillDuplicate, "\"[base]\"".to_owned()),
            (IssueCode::SkillDuplicate, "\"[plugins.demo]\"".to_owned()),
        ]
    );
    assert!(!fixture.project().join("pandra.lock").exists());
}

#[tokio::test]
async fn a_base_error_suggests_no_rename() {
    let fixture = Fixture::new();
    let base = fixture.root.path().join("base");
    write_project(&base, "core", "", &["triage"]);
    let definition = fs::read_to_string(base.join("pandra.toml")).expect("the definition");
    fs::write(
        base.join("pandra.toml"),
        definition.replace("[skills.triage]", "[skills.wrong]"),
    )
    .expect("a file");
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );

    let error = built(&fixture, NetworkMode::Offline)
        .await
        .expect_err("the base's key is not its skill's name");

    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillNameMismatch);
    let details = object.issues[0].details.as_ref().expect("details");
    assert!(
        details.get("rename_to").is_none(),
        "the person does not edit the base here: {details}"
    );
}

/// The name `base` of a skill and a plugin stands for one of them, so the base's step is not
/// offered beside the plugin's.
#[tokio::test]
async fn a_name_of_a_skill_and_a_plugin_offers_the_plugin_flag() {
    let fixture = Fixture::new();
    write_project(&fixture.root.path().join("core"), "core", "", &[]);
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../core\"\n\n[plugins.base]\npath = \"demo\"\n",
        &["base"],
    );
    let before = definition_text(&fixture);

    let error = remove_with(&fixture, ComponentSelector::Skill("base".to_owned()))
        .await
        .expect_err("two components of the name");

    assert_eq!(error.code(), ErrorCode::ComponentAmbiguous);
    let steps: Vec<String> = error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| step.command.unwrap_or_default())
        .collect();
    assert_eq!(steps, ["pandra remove --plugin base"]);
    assert_eq!(definition_text(&fixture), before);
}
