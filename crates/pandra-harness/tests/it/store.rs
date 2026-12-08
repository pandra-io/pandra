//! The store of managed harnesses under the data directory.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, EnvVars};
use pandra_harness::managed::{ManagedHarness, ManagedHarnesses, Platform, release_version};
use pandra_protocol::HarnessKind;
use pandra_test_support::TempDir;

/// Directories whose data directory is `<root>/data/pandra`.
fn dirs(root: &Path) -> Dirs {
    let vars = [
        ("HOME", root.to_path_buf()),
        ("XDG_DATA_HOME", root.join("data")),
    ];
    Dirs::from_env(&EnvVars::from_vars(
        vars.into_iter()
            .map(|(name, value)| (OsString::from(name), value.into_os_string())),
    ))
    .expect("directories")
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).map_or_default(|entries| {
        entries
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    });
    names.sort();
    names
}

fn write_entry(dir: &Path, bytes: &[u8]) -> PathBuf {
    let entry = dir.join("claude");
    fs::write(&entry, bytes).expect("write the entry");
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).expect("chmod");
    entry
}

#[test]
fn stage_complete_list_and_remove() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let data = dirs.data_dir().to_path_buf();
    let store = ManagedHarnesses::new(&dirs);
    let version = release_version("2.1.311").expect("a release");

    let staging = store
        .stage(HarnessKind::ClaudeCode, &version, None)
        .expect("stage");
    let staged = staging.dir().to_path_buf();
    assert_eq!(staged.parent(), Some(data.join("tmp").as_path()));
    let name = staged
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    let suffix = name
        .strip_prefix("harness-claude-code-2.1.311-")
        .unwrap_or_else(|| panic!("{name}"));
    assert!(
        suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit()),
        "{name}"
    );
    let mode = fs::metadata(&staged).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    write_entry(&staged, b"#!/bin/sh\n");

    let installation = staging.complete("claude").expect("complete");
    let dir = data.join("harnesses/claude-code/2.1.311");
    assert_eq!(
        installation,
        ManagedHarness {
            harness: HarnessKind::ClaudeCode,
            version: version.clone(),
            dir: dir.clone(),
            entry: dir.join("claude"),
        }
    );
    assert!(
        !staged.exists(),
        "the staging directory became the installation"
    );
    assert_eq!(
        store.installed(HarnessKind::ClaudeCode, &version, "claude", None),
        Some(installation.clone())
    );
    assert_eq!(
        store
            .list(HarnessKind::ClaudeCode, "claude", None)
            .expect("list"),
        vec![installation]
    );
    assert!(
        store
            .remove(HarnessKind::ClaudeCode, &version, None)
            .expect("remove")
    );
    assert_eq!(
        store.installed(HarnessKind::ClaudeCode, &version, "claude", None),
        None
    );
    assert!(
        !store
            .remove(HarnessKind::ClaudeCode, &version, None)
            .expect("remove again")
    );
}

#[test]
fn a_directory_without_its_entry_is_not_installed_and_is_replaced() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let store = ManagedHarnesses::new(&dirs);
    let version = release_version("2.1.300").expect("a release");
    let dir = dirs.data_dir().join("harnesses/claude-code/2.1.300");
    fs::create_dir_all(&dir).expect("create the leftover");
    fs::write(dir.join("stray"), b"left by a crash").expect("write");

    assert_eq!(
        store.installed(HarnessKind::ClaudeCode, &version, "claude", None),
        None
    );
    assert_eq!(
        store
            .list(HarnessKind::ClaudeCode, "claude", None)
            .expect("list"),
        vec![]
    );

    let staging = store
        .stage(HarnessKind::ClaudeCode, &version, None)
        .expect("stage");
    write_entry(staging.dir(), b"#!/bin/sh\n");
    staging.complete("claude").expect("complete");
    assert!(
        store
            .installed(HarnessKind::ClaudeCode, &version, "claude", None)
            .is_some()
    );
    assert_eq!(names(&dir), ["claude"]);
}

#[test]
fn staging_is_removed_on_drop() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let store = ManagedHarnesses::new(&dirs);
    let version = release_version("2.1.311").expect("a release");
    let staging = store
        .stage(HarnessKind::ClaudeCode, &version, None)
        .expect("stage");
    let staged = staging.dir().to_path_buf();
    write_entry(&staged, b"partial");

    drop(staging);
    assert!(!staged.exists());
    assert_eq!(names(&dirs.data_dir().join("tmp")), Vec::<String>::new());
}

#[test]
fn staging_reclaims_leftovers_of_its_harness() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let tmp = dirs.data_dir().join("tmp");
    let leftover = tmp.join("harness-claude-code-2.1.300-deadbeef");
    fs::create_dir_all(&leftover).expect("create the leftover");
    fs::write(leftover.join("claude"), b"partial").expect("write");
    fs::create_dir_all(tmp.join("harness-codex-0.167.0-deadbeef")).expect("another harness");
    // A plain file of that name, as a stray tool might leave, would block every install.
    fs::write(tmp.join("harness-claude-code-2.1.299-file"), b"stray").expect("write");
    let store = ManagedHarnesses::new(&dirs);

    let staging = store
        .stage(
            HarnessKind::ClaudeCode,
            &release_version("2.1.311").expect("a release"),
            None,
        )
        .expect("stage");
    let staged = staging
        .dir()
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        names(&tmp),
        [staged, "harness-codex-0.167.0-deadbeef".to_owned()]
    );
}

#[test]
fn a_file_at_a_version_path_is_replaced_and_removed() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let store = ManagedHarnesses::new(&dirs);
    let version = release_version("2.1.311").expect("a release");
    let harness = dirs.data_dir().join("harnesses/claude-code");
    fs::create_dir_all(&harness).expect("create");
    fs::write(harness.join("2.1.311"), b"stray").expect("write a file where a version goes");

    let staging = store
        .stage(HarnessKind::ClaudeCode, &version, None)
        .expect("stage");
    write_entry(staging.dir(), b"#!/bin/sh\n");
    staging.complete("claude").expect("the file is replaced");
    assert!(
        store
            .installed(HarnessKind::ClaudeCode, &version, "claude", None)
            .is_some()
    );

    fs::remove_dir_all(harness.join("2.1.311")).expect("clear");
    fs::write(harness.join("2.1.311"), b"stray").expect("write again");
    assert!(
        store
            .remove(HarnessKind::ClaudeCode, &version, None)
            .expect("the file is removed")
    );
}

#[test]
fn non_release_directory_names_are_ignored() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let harness = dirs.data_dir().join("harnesses/claude-code");
    for name in ["latest", "2.1.311-beta.1"] {
        fs::create_dir_all(harness.join(name)).expect("create");
        write_entry(&harness.join(name), b"#!/bin/sh\n");
    }
    let store = ManagedHarnesses::new(&dirs);
    assert_eq!(
        store
            .list(HarnessKind::ClaudeCode, "claude", None)
            .expect("list"),
        vec![]
    );
}

/// An agent can write the data directory, so a link planted at a version directory or at its
/// entry is not an installation: runs would otherwise start whatever it points to.
#[test]
fn links_are_not_installations() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let harness = dirs.data_dir().join("harnesses/claude-code");
    let elsewhere = root.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create");
    let program = write_entry(&elsewhere, b"#!/bin/sh\n");

    let linked_entry = harness.join("2.1.311");
    fs::create_dir_all(&linked_entry).expect("create");
    std::os::unix::fs::symlink(&program, linked_entry.join("claude")).expect("link the entry");
    std::os::unix::fs::symlink(&elsewhere, harness.join("2.1.317")).expect("link the directory");

    let store = ManagedHarnesses::new(&dirs);
    for version in ["2.1.311", "2.1.317"] {
        let version = release_version(version).expect("a version");
        assert_eq!(
            store.installed(HarnessKind::ClaudeCode, &version, "claude", None),
            None,
            "{version:?}"
        );
    }
    assert_eq!(
        store
            .list(HarnessKind::ClaudeCode, "claude", None)
            .expect("list"),
        vec![]
    );
}

/// A link planted at `<data>/tmp` or at a harness's directory would send the reclaim, a removal,
/// or the completion into its target; each refuses and leaves the target as it was.
#[test]
fn linked_store_directories_are_refused() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let data = dirs.data_dir().to_path_buf();
    fs::create_dir_all(&data).expect("create");
    let store = ManagedHarnesses::new(&dirs);
    let v311 = release_version("2.1.311").expect("a version");
    let v317 = release_version("2.1.317").expect("a version");

    let tmp_target = root.path().join("tmp-target");
    fs::create_dir_all(&tmp_target).expect("create");
    fs::write(tmp_target.join("harness-claude-code-precious"), b"keep").expect("write");
    std::os::unix::fs::symlink(&tmp_target, data.join("tmp")).expect("link tmp");
    assert!(store.stage(HarnessKind::ClaudeCode, &v317, None).is_err());
    assert_eq!(names(&tmp_target), ["harness-claude-code-precious"]);
    fs::remove_file(data.join("tmp")).expect("unlink tmp");

    let harness_target = root.path().join("harness-target");
    fs::create_dir_all(harness_target.join("2.1.311")).expect("create");
    write_entry(&harness_target.join("2.1.311"), b"#!/bin/sh\n");
    fs::create_dir_all(data.join("harnesses")).expect("create");
    std::os::unix::fs::symlink(&harness_target, data.join("harnesses/claude-code"))
        .expect("link the harness directory");
    assert_eq!(
        store.installed(HarnessKind::ClaudeCode, &v311, "claude", None),
        None
    );
    assert!(store.remove(HarnessKind::ClaudeCode, &v311, None).is_err());
    let staging = store
        .stage(HarnessKind::ClaudeCode, &v317, None)
        .expect("stage under a real tmp");
    write_entry(staging.dir(), b"#!/bin/sh\n");
    assert!(staging.complete("claude").is_err());
    assert_eq!(names(&harness_target), ["2.1.311"]);
    assert_eq!(names(&harness_target.join("2.1.311")), ["claude"]);
}

#[test]
fn both_platforms_side_by_side() {
    let root = TempDir::new();
    let dirs = dirs(root.path());
    let store = ManagedHarnesses::new(&dirs);
    let version = release_version("2.1.327").expect("a release");
    let linux = Some(Platform::LINUX_ARM64);
    for platform in [None, linux] {
        let staging = store
            .stage(HarnessKind::ClaudeCode, &version, platform)
            .expect("stage");
        write_entry(staging.dir(), b"#!/bin/sh\n");
        staging.complete("claude").expect("complete");
    }

    let harnesses = dirs.data_dir().join("harnesses/claude-code");
    assert_eq!(
        store.dir(HarnessKind::ClaudeCode, &version, None),
        harnesses.join("2.1.327")
    );
    assert_eq!(
        store.dir(HarnessKind::ClaudeCode, &version, linux),
        harnesses.join("2.1.327-linux-arm64")
    );
    for platform in [None, linux] {
        let dir = store.dir(HarnessKind::ClaudeCode, &version, platform);
        let installed = store.installed(HarnessKind::ClaudeCode, &version, "claude", platform);
        assert_eq!(
            installed.map(|found| found.dir),
            Some(dir.clone()),
            "{platform:?}"
        );
        let listed: Vec<PathBuf> = store
            .list(HarnessKind::ClaudeCode, "claude", platform)
            .expect("list")
            .into_iter()
            .map(|found| found.dir)
            .collect();
        assert_eq!(listed, [dir], "{platform:?}");
    }
    assert!(
        store
            .remove(HarnessKind::ClaudeCode, &version, linux)
            .expect("remove")
    );
    assert!(
        store
            .installed(HarnessKind::ClaudeCode, &version, "claude", None)
            .is_some()
    );
    assert_eq!(
        store.installed(HarnessKind::ClaudeCode, &version, "claude", linux),
        None
    );
}
