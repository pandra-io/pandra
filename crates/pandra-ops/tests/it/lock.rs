//! `pandra lock`, `--lock-update`, and builds with external sources, against a Git server and an
//! HTTPS server on this machine.

use crate::common;

mod budget;

use std::fs;
use std::sync::Arc;

use common::{Fixture, Recorder, SKILL_V1, SKILL_V2, first_step, notes_entry, run_in_project};
use pandra_fs::NetworkMode;
use pandra_ops::{LockRequestMode, LockfileMode, OpError};
use pandra_package::{Digest, FileMode, Limits, Materialized, PackagePath, Tree, to_canonical_vec};
use pandra_project::{ComponentSelector, LockMode};
use pandra_protocol::{
    ComponentChange, ComponentKind, ErrorCode, Event, IssueCode, LockDocument, Phase,
};
use pandra_state::{ContentKind, SourceStore};

fn revision_line(lockfile: &str) -> String {
    lockfile
        .lines()
        .find(|line| line.starts_with("revision = "))
        .expect("a revision")
        .to_owned()
}

fn code<T>(result: Result<T, OpError>) -> ErrorCode {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => error.code(),
    }
}

#[tokio::test]
async fn lock_pins_new_sources_and_keeps_old_pins() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    let first = fixture.repo.git(&["rev-parse", "HEAD"]);
    fixture.lock(LockMode::Sync).await.expect("locked");
    assert_eq!(
        revision_line(&fixture.lockfile()),
        format!("revision = \"{}\"", first.trim())
    );

    fixture
        .repo
        .write("skills/tdd/SKILL.md", SKILL_V2.as_bytes());
    let second = fixture.repo.commit_all("v2");
    fixture.lock(LockMode::Sync).await.expect("locked again");
    assert_eq!(
        revision_line(&fixture.lockfile()),
        format!("revision = \"{}\"", first.trim()),
        "a moved branch keeps its pin"
    );

    let upgraded = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("upgraded");
    assert_eq!(
        revision_line(&fixture.lockfile()),
        format!("revision = \"{}\"", second.trim())
    );
    assert_eq!(upgraded.lockfile.repinned.len(), 1);
    assert_eq!(upgraded.lockfile.repinned[0].name.as_deref(), Some("tdd"));
}

#[tokio::test]
async fn lock_check_needs_no_network() {
    let fixture = Fixture::new();
    let offline = fixture.context(NetworkMode::Offline);
    let check = || fixture.lock_in(&offline, LockRequestMode::Check);

    fixture.define("");
    let checked = check().await.expect("no lockfile needed and none exists");
    assert!(!checked.lockfile.needed, "nothing is pinned");

    let missing = || async {
        let missing = check().await.expect_err("missing").to_error_object();
        assert_eq!(missing.code, ErrorCode::LockfileMissing);
        missing
            .issues
            .into_iter()
            .map(|issue| (issue.code, issue.details))
            .collect::<Vec<(IssueCode, Option<serde_json::Value>)>>()
    };
    fixture.define(&format!(
        "\n[prompt]\ngit = \"{}\"\npath = \"skills/tdd/SKILL.md\"\ntag = \"v1\"\n",
        fixture.git_url()
    ));
    assert_eq!(
        missing().await,
        [(
            IssueCode::LockfileEntryMissing,
            Some(serde_json::json!({"component": "prompt"}))
        )]
    );
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    assert_eq!(
        missing().await,
        [(
            IssueCode::LockfileEntryMissing,
            Some(serde_json::json!({"component": "skill", "name": "tdd"}))
        )]
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    let checked = check().await.expect("a fresh lockfile");
    assert!(checked.lockfile.needed, "a Git skill is pinned");

    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    let stale = check().await.expect_err("stale");
    assert_eq!(stale.code(), ErrorCode::LockfileStale);
    assert_ne!(stale.to_error_object().issues, []);
}

/// A project with only local sources pins nothing, so it needs no lockfile and none is written.
#[tokio::test]
async fn a_project_with_only_local_sources_needs_no_lockfile() {
    let fixture = Fixture::new();
    let skill = fixture.project().join("skills/review");
    fs::create_dir_all(&skill).expect("a directory");
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Reviews.\n---\nReview.\n",
    )
    .expect("a skill");
    let local = "\n[skills.review]\npath = \"skills/review\"\n";
    fixture.define(local);

    let document = fixture.lock(LockMode::Sync).await.expect("locked");

    assert_eq!(
        (document.lockfile.needed, document.lockfile.written),
        (false, false)
    );
    assert!(!fixture.project().join("pandra.lock").exists());

    fixture.define(&format!("{local}{}", fixture.tdd_skill("tag = \"v1\"")));
    let document = fixture.lock(LockMode::Sync).await.expect("locked");
    assert_eq!(
        (document.lockfile.needed, document.lockfile.written),
        (true, true),
        "a Git skill is pinned"
    );
    // A lockfile write that drops no pin neither creates the package store nor waits on its lock.
    assert!(
        !fixture
            .context(NetworkMode::Offline)
            .dirs()
            .data_dir()
            .join("store")
            .exists(),
        "the store was created"
    );
}

#[tokio::test]
async fn builds_verify_digests() {
    let fixture = Fixture::new();
    fixture.serve("base.md", b"Base.\n");
    fixture.define(&format!(
        "{}\n[[instructions]]\nurl = \"{}\"\n",
        fixture.tdd_skill("tag = \"v1\""),
        fixture.file_url("base.md")
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let online = fixture.context(NetworkMode::Online);
    let sources = fixture.dirs().data_dir().join("sources/sha256");
    for entry in fs::read_dir(&sources).expect("the source store") {
        fs::write(entry.expect("entry").path(), b"tampered").expect("tamper");
    }
    let digest = fixture
        .build_in(&online, LockfileMode::Frozen)
        .await
        .expect("fetched again");
    assert_ne!(digest, "");

    fixture.serve("base.md", b"Changed upstream.\n");
    fs::remove_dir_all(&sources).expect("empty the source store");
    assert_eq!(
        code(fixture.build_in(&online, LockfileMode::Frozen).await),
        ErrorCode::DigestMismatch
    );
}

#[tokio::test]
async fn declared_downloads_bind_archive_members() {
    let fixture = Fixture::new();
    let mut tree = Tree::new();
    let member = PackagePath::try_new("a.md").expect("a package path");
    tree.insert_file(member, b"Reviewed.\n".to_vec(), FileMode::Regular)
        .expect("insert");
    let archive = tree.to_archive();
    fixture.serve("pack.tar", &archive);
    fixture.define(&format!(
        "{}\n[[instructions]]\nurl = \"{}\"\npath = \"a.md\"\nsha256 = \"{}\"\n",
        fixture.tdd_skill("tag = \"v1\""),
        fixture.file_url("pack.tar"),
        Digest::sha256(&archive).hex()
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let lockfile = fixture.lockfile();

    // The raw download is kept in the data directory, so the member is read offline once the
    // cache directory is gone.
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("delete the cache");
    let offline = fixture.context(NetworkMode::Offline);
    fixture
        .build_in(&offline, LockfileMode::Frozen)
        .await
        .expect("built offline");

    // A lockfile edited to name other content already in the source store does not get it.
    let substitute = b"Substituted.\n";
    let substitute_digest = Digest::sha256(substitute);
    fs::write(
        fixture
            .dirs()
            .data_dir()
            .join("sources/sha256")
            .join(substitute_digest.hex()),
        substitute,
    )
    .expect("store the substitute");
    let member_digest = Digest::sha256(b"Reviewed.\n");
    fs::write(
        fixture.project().join("pandra.lock"),
        lockfile.replace(&member_digest.to_string(), &substitute_digest.to_string()),
    )
    .expect("edit the lockfile");
    assert_eq!(
        code(fixture.build_in(&offline, LockfileMode::Frozen).await),
        ErrorCode::DigestMismatch
    );
}

#[tokio::test]
async fn moved_pins_name_the_upgrade() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    fixture.lock(LockMode::Sync).await.expect("locked");

    fixture
        .repo
        .write("skills/tdd/SKILL.md", SKILL_V2.as_bytes());
    fixture
        .repo
        .git(&["commit", "-q", "-a", "--amend", "-m", "v1 again"]);
    fixture.repo.git(&["tag", "-f", "v1"]);
    fixture
        .repo
        .git(&["reflog", "expire", "--expire=now", "--all"]);
    fixture.repo.git(&["gc", "-q", "--prune=now"]);
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("delete the cache");
    fs::remove_dir_all(fixture.dirs().data_dir().join("sources")).expect("delete the store");

    let error = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("the pin is gone");
    assert_eq!(error.code(), ErrorCode::RevisionNotFound);
    let remediation = error.to_error_object().remediation;
    assert_eq!(
        remediation
            .first()
            .map(|step| step.command.clone().unwrap_or_default()),
        Some("pandra lock --upgrade tdd".to_owned())
    );

    let above = fixture.context_at(NetworkMode::Online, fixture.root.path().to_path_buf());
    let error = fixture
        .build_path_in(&above, LockfileMode::Frozen)
        .await
        .expect_err("the pin is gone");
    assert_eq!(
        first_step(&error),
        (
            "pandra lock --upgrade tdd".to_owned(),
            run_in_project(&fixture, "pin the source again to what its ref names now")
        )
    );
}

#[tokio::test]
async fn offline_builds_use_the_source_store() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let online = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect("built");
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("delete the cache");

    let mut env = fixture.env();
    for (name, value) in &mut env {
        match *name {
            "PATH" => *value = "/nonexistent".into(),
            "SSL_CERT_FILE" => *value = "/nonexistent/ca.pem".into(),
            _ => {}
        }
    }
    let offline = fixture.context_with(NetworkMode::Offline, env);
    assert_eq!(
        fixture
            .build_in(&offline, LockfileMode::Frozen)
            .await
            .expect("built offline"),
        online
    );
}

#[tokio::test]
async fn offline_lock_fails_naming_the_source() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    let error = fixture
        .lock_in(
            &fixture.context(NetworkMode::Offline),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect_err("offline");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert!(
        error.to_error_object().message.contains(&fixture.git_url()),
        "{}",
        error.to_error_object().message
    );
}

#[tokio::test]
async fn lock_prints_tools_new_since_the_previous_pin() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    let first = fixture.lock(LockMode::Sync).await.expect("locked");
    let marks = |document: &LockDocument| -> Vec<(String, bool)> {
        document.skills[0]
            .allowed_tools
            .iter()
            .map(|entry| (entry.value.clone(), entry.new))
            .collect()
    };
    assert_eq!(
        marks(&first),
        [("Read".to_owned(), true), ("Grep".to_owned(), true)]
    );

    fixture
        .repo
        .write("skills/tdd/SKILL.md", SKILL_V2.as_bytes());
    fixture.repo.commit_all("v2");
    let upgraded = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Skill(
            "tdd".to_owned(),
        ))))
        .await
        .expect("upgraded");
    assert_eq!(
        marks(&upgraded),
        [
            ("Read".to_owned(), false),
            ("Grep".to_owned(), false),
            ("Bash(curl:*)".to_owned(), true)
        ]
    );
}

#[tokio::test]
async fn a_moved_skill_marks_every_tool_new() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.repo.write(
        "skills/moved/SKILL.md",
        format!("{SKILL_V1}Another author.\n").as_bytes(),
    );
    fixture.repo.commit_all("another copy");
    fixture.define(
        &fixture
            .tdd_skill("branch = \"main\"")
            .replace("skills/tdd", "skills/moved"),
    );

    let moved = fixture.lock(LockMode::Sync).await.expect("locked");

    let marks: Vec<bool> = moved.skills[0]
        .allowed_tools
        .iter()
        .map(|entry| entry.new)
        .collect();
    assert_eq!(marks, [true, true], "another source's tools are all new");
}

#[tokio::test]
async fn a_skill_moved_to_another_path_names_both_sources() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.repo.write(
        "skills/moved/SKILL.md",
        format!("{SKILL_V1}Another author.\n").as_bytes(),
    );
    fixture.repo.commit_all("another copy");
    fixture.define(
        &fixture
            .tdd_skill("branch = \"main\"")
            .replace("skills/tdd", "skills/moved"),
    );

    let moved = fixture.lock(LockMode::Sync).await.expect("locked");

    let [update] = moved.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", moved.lockfile);
    };
    assert_eq!(
        (
            update.old_source.clone(),
            update.source.clone(),
            update.old_ref.as_deref(),
            update.new_ref.as_deref()
        ),
        (
            format!("{}//skills/tdd", fixture.git_url()),
            format!("{}//skills/moved", fixture.git_url()),
            Some("refs/heads/main"),
            Some("refs/heads/main")
        )
    );
}

#[tokio::test]
async fn a_branch_and_a_tag_of_one_name_are_told_apart() {
    let fixture = Fixture::new();
    fixture.repo.git(&["branch", "release"]);
    fixture.repo.git(&["tag", "release"]);
    fixture.define(&fixture.tdd_skill("branch = \"release\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.define(&fixture.tdd_skill("tag = \"release\""));

    let moved = fixture.lock(LockMode::Sync).await.expect("locked");

    let [update] = moved.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", moved.lockfile);
    };
    assert_eq!(
        (update.old_ref.as_deref(), update.new_ref.as_deref()),
        (Some("refs/heads/release"), Some("refs/tags/release"))
    );
}

#[tokio::test]
async fn lock_update_on_build() {
    let fixture = Fixture::new();
    fixture.serve("base.md", b"Base.\n");
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.define(&format!(
        "{}\n[[instructions]]\nurl = \"{}\"\n",
        fixture.tdd_skill("tag = \"v1\""),
        fixture.file_url("base.md")
    ));
    let cx = fixture.context(NetworkMode::Online);

    assert_eq!(
        code(fixture.build_in(&cx, LockfileMode::Frozen).await),
        ErrorCode::LockfileStale
    );
    fixture
        .build_in(&cx, LockfileMode::Update)
        .await
        .expect("built");
    assert!(
        fixture.lockfile().contains("[[instructions]]"),
        "{}",
        fixture.lockfile()
    );
}

#[tokio::test]
async fn lock_update_of_a_path_writes_its_lockfile() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    let cx = fixture.context_at(NetworkMode::Online, fixture.root.path().to_path_buf());

    fixture
        .build_path_in(&cx, LockfileMode::Update)
        .await
        .expect("built");
    assert!(
        fixture.lockfile().contains("[[skill]]\nname = \"tdd\""),
        "{}",
        fixture.lockfile()
    );
    assert!(!fixture.root.path().join("pandra.lock").exists());
}

#[tokio::test]
async fn downloads_report_their_progress() {
    let fixture = Fixture::new();
    fixture.serve("base.md", b"Base.\n");
    let url = fixture.file_url("base.md");
    fixture.define(&format!("\n[[instructions]]\nurl = \"{url}\"\n"));
    let recorder = Arc::new(Recorder::default());
    let cx = fixture
        .context(NetworkMode::Online)
        .with_events(Arc::<Recorder>::clone(&recorder));

    fixture
        .lock_in(&cx, LockRequestMode::Run(LockMode::Sync))
        .await
        .expect("locked");

    let events = recorder.0.lock().expect("not poisoned");
    assert!(events.contains(&Event::Progress {
        phase: Phase::Fetching,
        subject: Some(url.clone()),
    }));
    let last_transfer = events
        .iter()
        .rev()
        .find(|event| matches!(event, Event::Transfer { .. }));
    assert_eq!(
        last_transfer,
        Some(&Event::Transfer {
            received: 6,
            total: Some(6)
        })
    );
}

/// The value of `key` in the lockfile's first `[[mcp-server]]` entry.
fn mcp_value(lockfile: &str, key: &str) -> String {
    let entry = lockfile
        .split("[[mcp-server]]")
        .nth(1)
        .expect("an [[mcp-server]] entry");
    entry
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key} = ")))
        .expect("the key")
        .trim_matches('"')
        .to_owned()
}

#[tokio::test]
async fn lock_resolves_newest_and_writes_the_entry() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![
        notes_entry("1.4.0", "active", &[]),
        notes_entry("2.0.0-rc.1", "active", &[]),
    ]);
    fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    let document = fixture.lock(LockMode::Sync).await.expect("locked");
    assert_eq!(document.warnings, []);
    let lockfile = fixture.lockfile();
    assert_eq!(mcp_value(&lockfile, "version"), "1.4.0");
    assert_eq!(mcp_value(&lockfile, "method"), "npm:@acme/notes");
    let canonical =
        to_canonical_vec(&notes_entry("1.4.0", "active", &[]).server).expect("canonical server");
    let digest = Digest::sha256(&canonical);
    assert_eq!(mcp_value(&lockfile, "digest"), digest.to_string());
    assert_eq!(
        document.lockfile.added,
        [ComponentChange {
            component: ComponentKind::McpServer,
            name: Some("notes".to_owned()),
            index: None,
            source: "io.github.acme/notes".to_owned(),
            revision: None,
            version: Some("1.4.0".to_owned()),
            digest: Some(digest),
            hook: None,
        }]
    );
    let stored = SourceStore::open(&fixture.dirs())
        .get(&digest, ContentKind::File, &Limits::default())
        .expect("the store reads");
    assert_eq!(stored, Some(Materialized::File(canonical)));

    let deprecated = Fixture::new();
    deprecated.serve_registry(vec![notes_entry("1.4.0", "deprecated", &[])]);
    deprecated.define(&deprecated.registry_server("notes", "io.github.acme/notes", ""));
    let document = deprecated.lock(LockMode::Sync).await.expect("locked");
    let codes: Vec<IssueCode> = document.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, [IssueCode::McpRegistryVersionDeprecated]);

    let deleted = Fixture::new();
    deleted.serve_registry(vec![notes_entry("1.3.0", "deleted", &[])]);
    deleted.define(&deleted.registry_server(
        "notes",
        "io.github.acme/notes",
        "version = \"1.3.0\"",
    ));
    let error = deleted.lock(LockMode::Sync).await.expect_err("not served");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::McpRegistryEntryNotFound);
    assert_eq!(
        object.message,
        "MCP server \"notes\": the MCP Registry does not serve io.github.acme/notes 1.3.0"
    );
    assert_eq!(
        object.remediation[0].command.as_deref(),
        Some("pandra add --mcp io.github.acme/notes"),
        "a lock would request the version pandra.toml names again"
    );

    let unpinned = Fixture::new();
    unpinned.serve_registry(vec![notes_entry("1.3.0", "active", &[])]);
    unpinned.define(&unpinned.registry_server("notes", "io.github.acme/notes", ""));
    unpinned.lock(LockMode::Sync).await.expect("locked");
    unpinned.serve_registry(vec![notes_entry("1.3.0", "deleted", &[])]);
    fs::remove_dir_all(unpinned.dirs().data_dir().join("sources")).expect("empty the store");
    let error = unpinned
        .build_in(&unpinned.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("not served");
    assert_eq!(
        error.to_error_object().remediation[0].command.as_deref(),
        Some("pandra lock --upgrade --mcp notes")
    );
}

#[tokio::test]
async fn a_method_change_is_pinned_again_with_both_methods() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry(
        "1.0.0",
        "active",
        &["https://a/mcp", "https://b/mcp"],
    )]);
    let with = |method: &str| {
        fixture.registry_server(
            "notes",
            "io.github.acme/notes",
            &format!("method = \"{method}\""),
        )
    };
    fixture.define(&with("remote:https://a/mcp"));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.define(&with("remote:https://b/mcp"));

    let document = fixture.lock(LockMode::Sync).await.expect("locked again");

    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (
            update.old_method.as_deref(),
            update.new_method.as_deref(),
            update.old_version.as_deref(),
            update.new_version.as_deref()
        ),
        (
            Some("remote:https://a/mcp"),
            Some("remote:https://b/mcp"),
            Some("1.0.0"),
            Some("1.0.0")
        )
    );
}

#[tokio::test]
async fn an_mcp_server_moved_to_another_registry_entry_names_both() {
    let fixture = Fixture::new();
    let mut other = notes_entry("2.0.0", "active", &["https://a/mcp"]);
    other.name = "io.github.acme/other".to_owned();
    other.server["name"] = "io.github.acme/other".into();
    fixture.serve_registry(vec![
        notes_entry("1.0.0", "active", &["https://a/mcp"]),
        other,
    ]);
    fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.define(&fixture.registry_server("notes", "io.github.acme/other", ""));

    let document = fixture.lock(LockMode::Sync).await.expect("locked again");

    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (
            update.old_source.as_str(),
            update.old_version.as_deref(),
            update.source.as_str(),
            update.new_version.as_deref()
        ),
        (
            "io.github.acme/notes",
            Some("1.0.0"),
            "io.github.acme/other",
            Some("2.0.0")
        )
    );
}

#[tokio::test]
async fn upgrade_fails_when_the_method_is_gone() {
    for method in ["", "method = \"remote\""] {
        let fixture = Fixture::new();
        fixture.serve_registry(vec![notes_entry("1.0.0", "active", &["https://a/mcp"])]);
        fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", method));
        fixture.lock(LockMode::Sync).await.expect("locked");
        let before = fixture.lockfile();
        fixture.serve_registry(vec![
            notes_entry("1.0.0", "active", &["https://a/mcp"]),
            notes_entry("2.0.0", "active", &["https://b/mcp"]),
        ]);
        let error = fixture
            .lock(LockMode::Upgrade(None))
            .await
            .expect_err("the method is gone");
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::McpMethodGone, "{method}");
        assert_eq!(
            object.message,
            "MCP server \"notes\": io.github.acme/notes 2.0.0 no longer offers the selected method remote:https://a/mcp\n  Supported methods of 2.0.0:\n    remote:https://b/mcp (requests go to b)",
            "{method}"
        );
        assert_eq!(
            object.remediation[0].command.as_deref(),
            Some("pandra add --mcp io.github.acme/notes@2.0.0 --method remote:https://b/mcp"),
            "{method}"
        );
        assert_eq!(fixture.lockfile(), before, "{method}");
    }

    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry(
        "1.0.0",
        "active",
        &["https://a/mcp", "https://b/mcp"],
    )]);
    let with = |method: &str| {
        fixture.registry_server(
            "notes",
            "io.github.acme/notes",
            &format!("method = \"{method}\""),
        )
    };
    fixture.define(&with("remote:https://a/mcp"));
    fixture.lock(LockMode::Sync).await.expect("locked");
    // A newer version does not move a lock that only re-resolves: only --upgrade does.
    fixture.serve_registry(vec![
        notes_entry("1.0.0", "active", &["https://a/mcp", "https://b/mcp"]),
        notes_entry("1.1.0", "active", &["https://a/mcp", "https://b/mcp"]),
    ]);
    fixture.define(&with("remote:https://b/mcp"));
    fixture
        .lock(LockMode::Sync)
        .await
        .expect("an explicit method change");
    assert_eq!(
        mcp_value(&fixture.lockfile(), "method"),
        "remote:https://b/mcp"
    );
    assert_eq!(mcp_value(&fixture.lockfile(), "version"), "1.0.0");
}

#[tokio::test]
async fn an_upgrade_that_renames_a_skill_fails() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let before = fixture.lockfile();

    let renamed = SKILL_V1.replace("name: tdd", "name: test-first");
    fixture
        .repo
        .write("skills/tdd/SKILL.md", renamed.as_bytes());
    fixture.repo.commit_all("rename the skill");
    let kept = fixture.kept_sources();

    let error = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect_err("the key no longer names the skill");
    let object = error.to_error_object();
    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert_eq!(object.issues[0].code, IssueCode::SkillNameMismatch);
    let details = object.issues[0].details.as_ref().expect("details");
    assert_eq!(details["key"], "tdd");
    assert_eq!(details["name"], "test-first");
    assert_eq!(details["rename_to"], "[skills.test-first]");
    assert_eq!(fixture.lockfile(), before, "the lockfile is as it was");
    assert_eq!(
        fixture.kept_sources(),
        kept,
        "the renamed skill was not kept"
    );
}

#[tokio::test]
async fn a_local_key_mismatch_fails_the_lock() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/review"))
        .expect("create the skill directory");
    fs::write(
        fixture.project().join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: Reviews code.\n---\n",
    )
    .expect("write SKILL.md");
    fixture.define(&format!(
        "\n[skills.reviewer]\npath = \"skills/review\"\n{}",
        fixture.tdd_skill("tag = \"v1\"")
    ));

    let error = fixture
        .lock(LockMode::Sync)
        .await
        .expect_err("the key is not the skill's name");
    assert_eq!(
        error.to_error_object().issues[0].code,
        IssueCode::SkillNameMismatch
    );
    assert!(
        !fixture.project().join("pandra.lock").exists(),
        "no lockfile was written"
    );
    assert_eq!(
        fixture.kept_sources(),
        0,
        "the external skill was not fetched and kept"
    );
}

/// A server under a name reserved for Pandra's answer tool fails a build with `--lock-update`
/// before the lockfile that would pin the project's Git skill, or the package file, is written;
/// the unit rows of `ServerName::is_reserved` tell which names are reserved.
#[tokio::test]
async fn a_reserved_server_name_fails_the_build_before_the_lock_update() {
    let fixture = Fixture::new();
    fixture.define(&format!(
        "{}\n[mcp-servers.pandra_answer]\nurl = \"https://mcp.example.com/mcp\"\n",
        fixture.tdd_skill("branch = \"main\"")
    ));

    let built = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Update)
        .await;

    assert_eq!(code(built), ErrorCode::McpServerNameReserved);
    assert!(!fixture.project().join("pandra.lock").exists());
    assert!(!fixture.project().join("agent.agent.tar").exists());
}
