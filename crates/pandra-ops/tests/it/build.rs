//! Builds of registry MCP servers: from the source store without a request, fetched and verified
//! against the lockfile's digest otherwise.

use crate::common;

use std::fs;

use common::{Fixture, first_step, notes_entry, run_in_project};
use pandra_fs::NetworkMode;
use pandra_ops::{BuildOutput, BuildRequest, LockfileMode, build};
use pandra_package::{Digest, Limits, read_package_file, to_canonical_vec};
use pandra_project::LockMode;
use pandra_protocol::{ErrorCode, IssueCode};
use pandra_test_support::ScenarioEntry;

#[tokio::test]
async fn build_uses_the_store_and_verifies_the_digest() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry("1.4.0", "active", &[])]);
    fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let canonical =
        to_canonical_vec(&notes_entry("1.4.0", "active", &[]).server).expect("canonical server");
    let sources = fixture.dirs().data_dir().join("sources");
    let online = fixture.context(NetworkMode::Online);
    let build_document = || async {
        build(
            &online,
            BuildRequest {
                project: None,
                output: BuildOutput::File(fixture.root.path().join("agent.pandra")),
                lockfile: LockfileMode::Frozen,
            },
        )
        .await
    };

    // The registry is gone; the entry is in the store.
    fixture.serve_registry(Vec::new());
    let requests = fixture.registry.requests().len();
    build_document().await.expect("built from the store");
    assert_eq!(fixture.registry.requests().len(), requests, "no request");
    let file = fs::read(fixture.root.path().join("agent.pandra")).expect("the package file");
    let read = read_package_file(&file, &Limits::default()).expect("a package file");
    let stored = read
        .package
        .tree()
        .file("mcp/notes/server.json")
        .expect("the stored entry");
    assert_eq!(stored.contents(), canonical.as_slice());

    fs::remove_dir_all(&sources).expect("empty the store");
    let offline = fixture
        .build_in(&fixture.context(NetworkMode::Offline), LockfileMode::Frozen)
        .await
        .expect_err("offline with nothing stored");
    assert_eq!(offline.code(), ErrorCode::OfflineUnavailable);

    fixture.serve_registry(vec![notes_entry("1.4.0", "deprecated", &[])]);
    let document = build_document().await.expect("a deprecated entry builds");
    let codes: Vec<IssueCode> = document.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, [IssueCode::McpRegistryVersionDeprecated]);

    fs::remove_dir_all(&sources).expect("empty the store");
    let mut changed = notes_entry("1.4.0", "active", &[]);
    changed.server["description"] = serde_json::json!("changed");
    let served = Digest::sha256(&to_canonical_vec(&changed.server).expect("canonical"));
    fixture.serve_registry(vec![changed]);
    let error = build_document().await.expect_err("other bytes");
    assert_eq!(error.code(), ErrorCode::DigestMismatch);
    let message = error.to_error_object().message;
    assert!(
        message.contains(&served.to_string())
            && message.contains(&Digest::sha256(&canonical).to_string()),
        "{message}"
    );
}

/// A case of [`registry_steps_of_a_path_run_in_their_directory`]: the project locks `notes` with
/// `locked_with` lines from `served_first`, then names it with `then_with` lines while the
/// registry serves `served_then`, and a build of its path in `mode` fails with `code` and a
/// first step of `command` described as `description`.
struct RegistryCase {
    label: &'static str,
    served_first: Vec<ScenarioEntry>,
    locked_with: &'static str,
    served_then: Vec<ScenarioEntry>,
    then_with: &'static str,
    mode: LockfileMode,
    code: ErrorCode,
    command: &'static str,
    description: &'static str,
}

#[tokio::test]
async fn registry_steps_of_a_path_run_in_their_directory() {
    let mut changed = notes_entry("1.4.0", "active", &[]);
    changed.server["description"] = serde_json::json!("changed");
    let rows = [
        RegistryCase {
            label: "changed",
            served_first: vec![notes_entry("1.4.0", "active", &[])],
            locked_with: "",
            served_then: vec![changed],
            then_with: "",
            mode: LockfileMode::Frozen,
            code: ErrorCode::DigestMismatch,
            command: "pandra lock --upgrade --mcp notes",
            description: "choose another version",
        },
        RegistryCase {
            label: "gone",
            served_first: vec![notes_entry("1.4.0", "active", &[])],
            locked_with: "",
            served_then: Vec::new(),
            then_with: "",
            mode: LockfileMode::Frozen,
            code: ErrorCode::McpRegistryEntryNotFound,
            command: "pandra lock --upgrade --mcp notes",
            description: "choose another version",
        },
        RegistryCase {
            label: "pinned gone",
            served_first: vec![notes_entry("1.4.0", "active", &[])],
            locked_with: "version = \"1.4.0\"",
            served_then: Vec::new(),
            then_with: "version = \"1.4.0\"",
            mode: LockfileMode::Frozen,
            code: ErrorCode::McpRegistryEntryNotFound,
            command: "pandra add --mcp io.github.acme/notes",
            description: "pin the newest version in pandra.toml",
        },
        RegistryCase {
            label: "deleted on update",
            served_first: vec![notes_entry("1.4.0", "active", &[])],
            locked_with: "",
            served_then: vec![
                notes_entry("1.4.0", "active", &[]),
                notes_entry("1.3.0", "deleted", &[]),
            ],
            then_with: "version = \"1.3.0\"",
            mode: LockfileMode::Update,
            code: ErrorCode::McpRegistryEntryNotFound,
            command: "pandra add --mcp io.github.acme/notes",
            description: "pin the newest version in pandra.toml",
        },
        RegistryCase {
            label: "method gone on update",
            served_first: vec![notes_entry("1.0.0", "active", &["https://a/mcp"])],
            locked_with: "",
            served_then: vec![
                notes_entry("1.0.0", "active", &["https://a/mcp"]),
                notes_entry("2.0.0", "active", &["https://b/mcp"]),
            ],
            then_with: "version = \"2.0.0\"",
            mode: LockfileMode::Update,
            code: ErrorCode::McpMethodGone,
            command: "pandra add --mcp io.github.acme/notes@2.0.0 --method remote:https://b/mcp",
            description: "select one",
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        fixture.serve_registry(row.served_first);
        fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", row.locked_with));
        fixture.lock(LockMode::Sync).await.expect("locked");
        fixture.serve_registry(row.served_then);
        fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", row.then_with));
        fs::remove_dir_all(fixture.dirs().data_dir().join("sources")).expect("empty the store");
        let above = fixture.context_at(NetworkMode::Online, fixture.root.path().to_path_buf());

        let error = fixture
            .build_path_in(&above, row.mode)
            .await
            .expect_err(row.label);
        assert_eq!(
            (error.code(), first_step(&error)),
            (
                row.code,
                (
                    row.command.to_owned(),
                    run_in_project(&fixture, row.description)
                )
            ),
            "{}",
            row.label
        );
    }
}
