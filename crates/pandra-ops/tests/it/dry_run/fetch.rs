//! A dry run fetches what its plan needs, through the run's code and checks, keeps what a run's
//! fetch keeps, and writes nothing else.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::NetworkMode;
use pandra_ops::{OperationLimits, RunRequest, dry_run};
use pandra_package::{Digest, FileMode, Limits, PackagePath, Tree};
use pandra_project::{LockMode, Lockfile};
use pandra_protocol::{ErrorCode, HarnessKind};
use pandra_state::SourceStore;

use crate::common::{Fixture, notes_entry};

/// A dry run's request that names its harness, so that it plans whatever is on `PATH`.
pub(crate) fn claude_code_request() -> RunRequest {
    RunRequest {
        harness: Some(HarnessKind::ClaudeCode),
        ..super::request()
    }
}

fn lockfile(fixture: &Fixture) -> Lockfile {
    Lockfile::parse(&fixture.lockfile()).expect("a valid lockfile")
}

/// The digest `pandra.lock` pins for the skill `name`.
fn skill_pin(fixture: &Fixture, name: &str) -> Digest {
    lockfile(fixture)
        .skills
        .iter()
        .find(|skill| skill.name.as_str() == name)
        .unwrap_or_else(|| panic!("{name} is locked"))
        .digest
}

/// Leaves out the source store and every cache, so that a build has to fetch.
fn forget_sources(fixture: &Fixture) {
    let dirs = fixture.dirs();
    fs::remove_dir_all(dirs.data_dir().join("sources")).expect("remove the source store");
    if dirs.cache_dir().exists() {
        fs::remove_dir_all(dirs.cache_dir()).expect("remove the caches");
    }
}

/// Every file under `dir` with its bytes, by path relative to `root`, leaving out the paths that
/// start with one of `skipped`.
fn files(root: &Path, dir: &Path, skipped: &[PathBuf], found: &mut BTreeMap<PathBuf, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("an entry").path();
        if skipped.iter().any(|skip| path.starts_with(skip)) {
            continue;
        }
        if path.is_dir() {
            files(root, &path, skipped, found);
        } else {
            let bytes = fs::read(&path).expect("read a file");
            let relative = path.strip_prefix(root).expect("below the root").to_owned();
            found.insert(relative, bytes);
        }
    }
}

/// Every file of the fixture outside what a fetch writes: the source store, the Git cache, and
/// the lock files.
fn outside_the_fetch(fixture: &Fixture) -> BTreeMap<PathBuf, Vec<u8>> {
    let dirs = fixture.dirs();
    let skipped = [
        dirs.data_dir().join("sources"),
        dirs.data_dir().join("locks"),
        dirs.cache_dir().join("git"),
        fixture.root.path().join("remote"),
    ];
    let mut found = BTreeMap::new();
    files(
        fixture.root.path(),
        fixture.root.path(),
        &skipped,
        &mut found,
    );
    found
}

#[tokio::test]
async fn a_dry_run_fetches_and_keeps_a_locked_git_source() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let pinned = skill_pin(&fixture, "tdd");
    forget_sources(&fixture);
    let before = outside_the_fetch(&fixture);

    let offline = dry_run(
        &fixture.context(NetworkMode::Offline),
        claude_code_request(),
    )
    .await
    .expect_err("offline");
    dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect("a plan");

    assert_eq!(offline.code(), ErrorCode::OfflineUnavailable);
    assert!(
        offline
            .to_error_object()
            .message
            .contains(&format!("{}//skills/tdd needs fetching", fixture.git_url())),
        "{offline}"
    );
    assert!(SourceStore::open(&fixture.dirs()).contains(&pinned));
    assert_eq!(outside_the_fetch(&fixture), before);
}

#[tokio::test]
async fn a_dry_run_fetches_a_registry_entry() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry("1.4.0", "active", &[])]);
    fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    forget_sources(&fixture);
    // A trust store that cannot be read: offline, the request never gets that far.
    let mut env = fixture.env();
    for (name, value) in &mut env {
        if *name == "SSL_CERT_FILE" {
            *value = fixture.root.path().join("missing.pem").into_os_string();
        }
    }

    let offline = dry_run(
        &fixture.context_with(NetworkMode::Offline, env),
        claude_code_request(),
    )
    .await
    .expect_err("offline");
    let document = dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect("a plan");

    assert_eq!(offline.code(), ErrorCode::OfflineUnavailable);
    assert!(
        offline
            .to_error_object()
            .message
            .contains("MCP server \"notes\""),
        "{offline}"
    );
    let servers: Vec<&str> = document
        .plan
        .mcp_servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(servers, ["notes"]);
}

#[tokio::test]
async fn a_dry_run_keeps_nothing_that_differs_from_its_pin() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("tag = \"v1\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let fetched = skill_pin(&fixture, "tdd");
    let pinned = Digest::sha256(b"other content");
    let lock = fixture
        .lockfile()
        .replace(&fetched.to_string(), &pinned.to_string());
    fs::write(fixture.project().join("pandra.lock"), lock).expect("write pandra.lock");
    forget_sources(&fixture);

    let error = dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect_err("another digest");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
    let store = SourceStore::open(&fixture.dirs());
    assert!(!store.contains(&fetched), "the fetched content was kept");
    assert!(!store.contains(&pinned), "the pinned digest was kept");
}

/// The skills `a` and `b`, each an archive member of `files` files.
fn budget_filling_skills(fixture: &Fixture, files: usize) -> String {
    let mut tables = String::new();
    for name in ["a", "b"] {
        let mut tree = Tree::new();
        let skill_md = format!("---\nname: {name}\ndescription: S.\n---\nS\n");
        let mut skill = vec![(format!("{name}/SKILL.md"), skill_md)];
        skill.extend((1..files).map(|i| (format!("{name}/f{i:04}"), "x".to_owned())));
        for (path, contents) in skill {
            let path = PackagePath::try_new(&path).expect("a package path");
            tree.insert_file(path, contents.into_bytes(), FileMode::Regular)
                .expect("a free path");
        }
        let archive = format!("{name}.tar");
        fixture.serve(&archive, &tree.to_archive());
        write!(
            tables,
            "\n[skills.{name}]\nurl = \"{}\"\npath = \"{name}\"\n",
            fixture.file_url(&archive)
        )
        .expect("a string takes text");
    }
    tables
}

#[tokio::test]
async fn a_git_source_past_the_budget_is_not_kept() {
    let fixture = Fixture::new();
    let tables = budget_filling_skills(&fixture, 500);
    fixture.define(&format!(
        "{tables}\n[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
        fixture.git_url()
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let pins = ["a", "b", "tdd"].map(|name| skill_pin(&fixture, name));
    forget_sources(&fixture);
    // Locked at the real budget, as setup only, since the lock reads every source the dry run
    // reads. The skills of 500 files each take the dry run's whole budget of 1,000 entries.
    let fixture = fixture.with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });

    let error = dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect_err("past the budget");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error}");
    let store = SourceStore::open(&fixture.dirs());
    let kept = pins.map(|pin| store.contains(&pin));
    assert_eq!(kept, [true, true, false], "a, b, and tdd kept");
}

#[tokio::test]
async fn a_registry_entry_past_the_budget_is_not_kept() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry("1.4.0", "active", &[])]);
    let mut tables = budget_filling_skills(&fixture, 500);
    tables.push_str(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    fixture.define(&tables);
    fixture.lock(LockMode::Sync).await.expect("locked");
    let entry = lockfile(&fixture).mcp_servers[0].digest;
    forget_sources(&fixture);
    // Locked at the real budget, as setup only, since the lock reads every source the dry run
    // reads. The skills of 500 files each take the dry run's whole budget of 1,000 entries.
    let fixture = fixture.with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });

    let error = dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect_err("past the budget");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error}");
    assert!(error.to_error_object().message.contains("notes"), "{error}");
    assert!(!SourceStore::open(&fixture.dirs()).contains(&entry));
}
