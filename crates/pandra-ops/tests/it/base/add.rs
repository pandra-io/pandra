//! `pandra add --base`: the table it writes, adding a base again, and the bases it refuses.

use std::fs;

use crate::common::Fixture;
use pandra_protocol::{BasePartKind, ComponentKind, ErrorCode, IssueCode, PartFate};

use super::{
    add_base, definition_text, git_base, locked_digest, npm_server, part, reading_skill,
    reviewer_in_registry, reviewer_in_repository, write_project,
};

#[tokio::test]
async fn add_base_writes_the_table() {
    let fixture = Fixture::new();
    let base = fixture.root.path().join("base");
    write_project(
        &base,
        "reviewer",
        &npm_server("jira", "@acme/jira"),
        &["review"],
    );
    reading_skill(&base, "triage");
    let definition = fs::read_to_string(base.join("pandra.toml")).expect("the definition");
    fs::write(
        base.join("pandra.toml"),
        format!("{definition}\n[skills.triage]\npath = \"skills/triage\"\n"),
    )
    .expect("a file");
    write_project(&fixture.project(), "mine", "", &["review"]);

    let document = add_base(&fixture, "../base").await.expect("added");

    let text = definition_text(&fixture);
    assert!(
        text.contains("[base]\npath = \"../base\"\n\n[[instructions]]"),
        "{text}"
    );
    assert!(!fixture.project().join("pandra.lock").exists());
    assert_eq!(document.added[0].component, ComponentKind::Base);
    let report = document.base.expect("the base's report");
    assert_eq!(
        part(&report, BasePartKind::Skill, Some("triage")).fate,
        PartFate::Inherited
    );
    let servers: Vec<(&str, bool)> = report
        .servers
        .iter()
        .map(|server| (server.server.name.as_str(), server.new))
        .collect();
    assert_eq!(servers, [("jira", true)]);
    let tools: Vec<(&str, Vec<(&str, bool)>)> = document
        .skills
        .iter()
        .map(|skill| {
            let entries = skill
                .allowed_tools
                .iter()
                .map(|entry| (entry.value.as_str(), entry.new))
                .collect();
            (skill.name.as_str(), entries)
        })
        .collect();
    assert_eq!(tools, [("triage", vec![("Read", true)])]);
}

#[tokio::test]
async fn add_base_with_a_git_reference() {
    let fixture = Fixture::new();
    let commit = reviewer_in_repository(&fixture);
    write_project(&fixture.project(), "mine", "", &[]);

    add_base(
        &fixture,
        &format!("{}//agents/reviewer@reviewer-v1", fixture.git_url()),
    )
    .await
    .expect("added");

    let text = definition_text(&fixture);
    let table = git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\"");
    assert!(text.contains(table.trim_start()), "{text}");
    let lockfile = fixture.lockfile();
    assert!(
        lockfile.contains("[base]") && lockfile.contains(&format!("revision = \"{commit}\"")),
        "{lockfile}"
    );
}

#[tokio::test]
async fn add_base_with_an_oci_reference() {
    let fixture = Fixture::new();
    let (_registry, reference) = reviewer_in_registry(&fixture).await;
    write_project(&fixture.project(), "mine", "", &[]);

    add_base(&fixture, &reference).await.expect("added");

    let text = definition_text(&fixture);
    assert!(
        text.contains(&format!("[base]\noci = \"{reference}\"\n")),
        "{text}"
    );
    let lockfile = fixture.lockfile();
    assert!(lockfile.contains("digest = \"sha256:"), "{lockfile}");
}

#[tokio::test]
async fn adding_a_base_again_replaces_it() {
    let fixture = Fixture::new();
    let (_registry, reference) = reviewer_in_registry(&fixture).await;
    write_project(&fixture.root.path().join("base"), "core", "", &["triage"]);
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, "../base").await.expect("added");
    let text = definition_text(&fixture).replace(
        "path = \"../base\"\n",
        "path = \"../base\"\nexclude-skills = [\"triage\"]\n",
    );
    fs::write(fixture.project().join("pandra.toml"), text).expect("a file");

    let document = add_base(&fixture, &reference).await.expect("replaced");

    let text = definition_text(&fixture);
    assert!(
        text.contains(&format!("oci = \"{reference}\"")) && !text.contains("path = \"../base\""),
        "{text}"
    );
    assert!(text.contains("exclude-skills = [\"triage\"]"), "{text}");
    assert_eq!(document.updated.len(), 1);
}

#[tokio::test]
async fn adding_the_same_base_again_pins_it_again() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(&fixture.project(), "mine", "", &[]);
    let text = format!("{}//agents/reviewer@{branch}", fixture.git_url());
    add_base(&fixture, &text).await.expect("added");
    let definition = definition_text(&fixture);
    let old_digest = locked_digest(&fixture);
    write_project(
        &fixture.repo.path().join("agents/reviewer"),
        "reviewer",
        "",
        &["triage", "review", "summarize"],
    );
    let commit = fixture.repo.commit_all("summarize");

    let document = add_base(&fixture, &text).await.expect("added again");

    assert_eq!(definition_text(&fixture), definition);
    assert_ne!(locked_digest(&fixture), old_digest);
    assert!(
        fixture
            .lockfile()
            .contains(&format!("revision = \"{commit}\"")),
        "{}",
        fixture.lockfile()
    );
    assert_eq!(
        document.base.and_then(|base| base.previous_digest),
        Some(old_digest)
    );
}

#[tokio::test]
async fn a_base_without_a_tag_is_refused() {
    let fixture = Fixture::new();
    let (registry, _) = reviewer_in_registry(&fixture).await;
    write_project(&fixture.project(), "mine", "", &[]);
    let before = definition_text(&fixture);

    let error = add_base(&fixture, &format!("{}/acme/reviewer", registry.host()))
        .await
        .expect_err("no tag");

    assert_eq!(error.code(), ErrorCode::ReferenceWithoutTag);
    assert_eq!(definition_text(&fixture), before);
    assert!(!fixture.project().join("pandra.lock").exists());
}

#[tokio::test]
async fn a_base_that_is_no_project_is_refused() {
    let fixture = Fixture::new();
    let empty = fixture.root.path().join("empty");
    fs::create_dir_all(&empty).expect("a directory");
    write_project(&fixture.project(), "mine", "", &[]);
    let before = definition_text(&fixture);

    let error = add_base(&fixture, "../empty")
        .await
        .expect_err("no project");

    assert_eq!(error.code(), ErrorCode::ProjectNotFound);
    let empty = fs::canonicalize(&empty).expect("canonical");
    let message = error.to_error_object().message;
    assert!(message.contains(&empty.display().to_string()), "{message}");
    assert_eq!(definition_text(&fixture), before);
    assert!(!fixture.project().join("pandra.lock").exists());
}

#[tokio::test]
async fn an_exclusion_the_new_base_lacks_is_refused() {
    let fixture = Fixture::new();
    write_project(&fixture.root.path().join("base"), "core", "", &["triage"]);
    write_project(&fixture.root.path().join("other"), "other", "", &["review"]);
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\nexclude-skills = [\"triage\"]\n",
        &[],
    );
    // A lockfile the refusal must leave as it is.
    fs::write(fixture.project().join("pandra.lock"), "version = 1\n").expect("a file");
    let before = definition_text(&fixture);

    let error = add_base(&fixture, "../other").await.expect_err("no triage");

    let codes: Vec<IssueCode> = error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::ExcludedNotFound]);
    assert_eq!(definition_text(&fixture), before);
    assert_eq!(fixture.lockfile(), "version = 1\n");
}

#[tokio::test]
async fn replacing_a_path_base_with_another_pins_no_digest() {
    let fixture = Fixture::new();
    write_project(&fixture.root.path().join("base"), "reviewer", "", &[]);
    write_project(&fixture.root.path().join("other"), "other", "", &[]);
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, "../base").await.expect("added");

    let document = add_base(&fixture, "../other").await.expect("replaced");

    let [update] = document.updated.as_slice() else {
        panic!("one table updated: {document:?}");
    };
    assert_eq!(
        (
            update.old_source.as_str(),
            update.source.as_str(),
            update.old_digest,
            update.new_digest
        ),
        ("../base", "../other", None, None)
    );
}
