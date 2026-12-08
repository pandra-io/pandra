//! A plugin's hooks in what `lock` reports: marked new against the previous pin, its files marked
//! changed, and left out by `hooks = false`.

use std::fs;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{LockfileMode, OperationLimits};
use pandra_package::{
    Component, Dependency, Hook, HookEvent, HookRun, Limits, Matcher, Package, read_package_file,
};
use pandra_project::{ComponentSelector, LockMode};
use pandra_protocol::{ErrorCode, HookSummary, LockDocument, MarkedHook, PluginReport};

use super::{lockfile, plugin_table, remove_sources};

/// A hooks file with a `PreToolUse` hook on `Bash` for each of `commands`.
fn hooks_file(commands: &[&str]) -> String {
    let handlers: Vec<String> = commands
        .iter()
        .map(|command| format!(r#"{{"type":"command","command":"{command}"}}"#))
        .collect();
    format!(
        r#"{{"hooks":{{"PreToolUse":[{{"matcher":"Bash","hooks":[{}]}}]}}}}"#,
        handlers.join(",")
    )
}

/// Commits the plugin `demo` at `plugins/demo`, with one skill, `hooks` as its
/// `hooks/hooks.json`, and `script` as its `hooks/x.sh`.
fn commit_hooks(fixture: &Fixture, hooks: &str, script: &str) -> String {
    let repo = &fixture.repo;
    repo.write(
        "plugins/demo/.claude-plugin/plugin.json",
        br#"{"name":"demo"}"#,
    );
    repo.write(
        "plugins/demo/skills/a/SKILL.md",
        b"---\nname: a\ndescription: A.\n---\nA\n",
    );
    repo.write("plugins/demo/hooks/hooks.json", hooks.as_bytes());
    repo.write("plugins/demo/hooks/x.sh", script.as_bytes());
    repo.commit_all("plugin")
}

/// Defines the plugin's table on `main` with `extra` lines, and pins it.
async fn pin_with(fixture: &Fixture, extra: &str) {
    fixture.define(&plugin_table(fixture, "branch = \"main\"", extra));
    fixture.lock(LockMode::Sync).await.expect("pinned");
}

/// Defines the plugin's table on `main`, taking no skill, so that no mark comes from a skill,
/// with `extra` lines, and pins it.
async fn pin(fixture: &Fixture, extra: &str) {
    pin_with(fixture, &format!("skills = []\n{extra}")).await;
}

async fn upgrade(fixture: &Fixture) -> LockDocument {
    fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Plugin(
            "demo".to_owned(),
        ))))
        .await
        .expect("upgraded")
}

fn report(document: &LockDocument) -> &PluginReport {
    let [report] = document.plugins.as_slice() else {
        panic!("one report: {:?}", document.plugins)
    };
    report
}

/// The hook on `Bash` that runs `command`, not new since the previous pin.
fn kept(command: &str) -> MarkedHook {
    MarkedHook {
        hook: HookSummary {
            event: "PreToolUse".to_owned(),
            matcher: Some("Bash".to_owned()),
            runs: command.to_owned(),
            plugin: None,
        },
        new: false,
    }
}

/// The hook on `Bash` that runs `command`, new since the previous pin.
fn added(command: &str) -> MarkedHook {
    MarkedHook {
        new: true,
        ..kept(command)
    }
}

#[tokio::test]
async fn a_plugin_report_marks_new_hooks() {
    let fixture = Fixture::new();
    commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    pin(&fixture, "").await;
    commit_hooks(&fixture, &hooks_file(&["sh x.sh", "sh y.sh"]), "exit 0\n");

    let document = upgrade(&fixture).await;

    let report = report(&document);
    assert_eq!(report.hooks, [kept("sh x.sh"), added("sh y.sh")]);
    assert_eq!(document.previous_unavailable, Vec::<String>::new());
    assert!(lockfile(&fixture).plugins[0].digest.is_some());
}

#[tokio::test]
async fn a_changed_hook_script_marks_the_files_changed() {
    let fixture = Fixture::new();
    commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    pin(&fixture, "").await;
    commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 1\n");

    let document = upgrade(&fixture).await;

    let report = report(&document);
    assert_eq!(report.hooks, [kept("sh x.sh")]);
    assert!(report.hook_files_changed);
}

/// A change to the remote, the store, or the project before the upgrade.
type Change = fn(&Fixture);

/// The previous commit is gone from the remote and the cache, so it cannot be fetched again.
fn drop_previous_commit(fixture: &Fixture) {
    let repo = &fixture.repo;
    repo.git(&["reset", "--hard", "v1"]);
    commit_hooks(fixture, &hooks_file(&["sh x.sh", "sh y.sh"]), "exit 0\n");
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "--prune=now", "--quiet"]);
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the cache");
}

/// The previous pin's `digest` names another tree, so the plugin fetched again does not match.
fn edit_previous_digest(fixture: &Fixture) {
    commit_hooks(fixture, &hooks_file(&["sh x.sh", "sh y.sh"]), "exit 0\n");
    edit_previous_digest_only(fixture);
}

#[tokio::test]
async fn a_previous_plugin_that_cannot_be_compared_marks_every_hook_new() {
    let rows: [(&str, Change); 2] = [
        ("the previous commit is gone", drop_previous_commit),
        ("the previous digest does not match", edit_previous_digest),
    ];
    for (label, change) in rows {
        let fixture = Fixture::new();
        commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
        pin(&fixture, "").await;
        remove_sources(&fixture);
        change(&fixture);

        let document = upgrade(&fixture).await;

        assert_eq!(
            report(&document).hooks,
            [added("sh x.sh"), added("sh y.sh")],
            "{label}"
        );
        assert_eq!(document.previous_unavailable, ["plugin demo"], "{label}");
    }
}

#[tokio::test]
async fn a_table_without_hooks_reports_them_left_out() {
    let fixture = Fixture::new();
    commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    pin(&fixture, "hooks = false\n").await;
    commit_hooks(&fixture, &hooks_file(&["sh x.sh", "sh y.sh"]), "exit 1\n");

    let document = upgrade(&fixture).await;

    let report = report(&document);
    assert_eq!(
        report.hooks_left_out.as_deref(),
        Some("hooks = false (pandra.toml:8)")
    );
    assert_eq!(report.hooks, []);
    assert_eq!(report.hooks_not_taken, []);
    assert!(!report.hook_files_changed);
    assert!(lockfile(&fixture).plugins[0].digest.is_some());
}

#[tokio::test]
async fn a_table_without_hooks_never_reads_them() {
    let fixture = Fixture::new();
    commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    pin(&fixture, "hooks = false\n").await;
    let refused = r#"{"hooks":{"PreToolUse":[{"matcher":"(?!x)","hooks":[{"type":"command","command":"c"}]}]}}"#;
    for hooks in ["{", refused] {
        commit_hooks(&fixture, hooks, "exit 0\n");

        let document = upgrade(&fixture).await;

        assert!(report(&document).hooks_left_out.is_some(), "{hooks}");
    }
}

/// Replaces the pin's `digest` in `pandra.lock` with another, keeping every skill's.
fn edit_previous_digest_only(fixture: &Fixture) {
    let text = fixture.lockfile();
    let digest = lockfile(fixture).plugins[0]
        .digest
        .expect("the pin has a digest")
        .to_string();
    let other = format!("sha256:{}", "0".repeat(64));
    let path = fixture.project().join("pandra.lock");
    fs::write(path, text.replace(&digest, &other)).expect("edit pandra.lock");
}

/// The package `Fixture::build_in` wrote.
fn built_package(fixture: &Fixture) -> Package {
    let bytes = fs::read(fixture.root.path().join("agent.pandra")).expect("read the package file");
    read_package_file(&bytes, &Limits::default())
        .expect("a valid package file")
        .package
}

/// Builds the project from the lockfile, in `network`, and returns the package's digest.
async fn build(fixture: &Fixture, network: NetworkMode) -> String {
    fixture
        .build_in(&fixture.context(network), LockfileMode::Frozen)
        .await
        .expect("built")
}

#[tokio::test]
async fn an_external_plugin_s_hooks_are_packaged() {
    let fixture = Fixture::new();
    let commit = commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    pin_with(&fixture, "").await;

    build(&fixture, NetworkMode::Online).await;

    let package = built_package(&fixture);
    assert_eq!(
        package.manifest().hooks,
        [Hook {
            event: HookEvent::PreToolUse,
            matcher: Matcher::parse("Bash").expect("a matcher"),
            run: HookRun::Plugin {
                plugin: "demo".parse().expect("a namespace"),
                command: "sh x.sh".to_owned(),
            },
            timeout: None,
        }]
    );
    assert!(
        package
            .tree()
            .file("hooks/plugins/demo/hooks/x.sh")
            .is_some()
    );
    assert!(
        package
            .tree()
            .file("hooks/plugins/demo/skills/a/SKILL.md")
            .is_some()
    );
    let provenance = package
        .manifest()
        .provenance
        .as_ref()
        .expect("a provenance");
    let hooks: Vec<&Dependency> = provenance
        .dependencies
        .iter()
        .filter(|dependency| dependency.component == Component::Hooks)
        .collect();
    let digest = lockfile(&fixture).plugins[0].digest.expect("a digest");
    assert_eq!(
        hooks,
        [&Dependency {
            component: Component::Hooks,
            name: None,
            index: None,
            plugin: Some("demo".parse().expect("a namespace")),
            uri: format!("git+{}", fixture.git_url()),
            revision: Some(commit),
            path: Some("plugins/demo".to_owned()),
            digest,
        }]
    );
}

#[tokio::test]
async fn a_plugin_with_hooks_is_read_once_within_the_budget() {
    // The whole plugin, about 60 entries with its 50 bulk files, fits in 80; with its skill's
    // entries counted again it would not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 80,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    for i in 0..50 {
        fixture
            .repo
            .write(&format!("plugins/demo/skills/a/bulk/{i:02}"), b"x");
    }
    commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    pin_with(&fixture, "").await;

    build(&fixture, NetworkMode::Online).await;

    let package = built_package(&fixture);
    assert!(
        package
            .tree()
            .file("hooks/plugins/demo/hooks/x.sh")
            .is_some()
    );
}

#[tokio::test]
async fn a_warm_build_reads_the_hooks_offline() {
    for extra in ["", "hooks = false\n"] {
        let fixture = Fixture::new();
        commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
        pin_with(&fixture, extra).await;
        // Fetched at the pin, then from the source store alone, offline without the Git cache.
        remove_sources(&fixture);
        let fetched = build(&fixture, NetworkMode::Online).await;
        fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the cache");

        let stored = build(&fixture, NetworkMode::Offline).await;

        assert_eq!(stored, fetched, "{extra:?}");
    }
}

#[tokio::test]
async fn an_edited_plugin_pin_is_refused() {
    let rows = [
        ("from the store, hooks taken", "", false),
        ("fetched, hooks taken", "", true),
        ("from the store, hooks = false", "hooks = false\n", false),
        ("fetched, hooks = false", "hooks = false\n", true),
    ];
    for (label, extra, fetched) in rows {
        let fixture = Fixture::new();
        commit_hooks(&fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
        pin_with(&fixture, extra).await;
        edit_previous_digest_only(&fixture);
        if fetched {
            remove_sources(&fixture);
        }

        let error = fixture
            .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
            .await
            .expect_err(label);

        assert_eq!(error.code(), ErrorCode::DigestMismatch, "{label}: {error}");
    }
}

/// A local plugin is not pinned, so `lock` checks its hooks when it reads it, as the build does;
/// a table with `hooks = false` leaves them unchecked.
#[tokio::test]
async fn lock_checks_a_local_plugin_s_hooks() {
    let fixture = Fixture::new();
    let plugin = fixture.project().join("p");
    for (path, text) in [
        (".claude-plugin/plugin.json", r#"{"name":"p"}"#),
        (
            "hooks/hooks.json",
            r#"{"hooks":{"PreToolUse":[{"matcher":"(?!x)","hooks":[{"type":"command","command":"c"}]}]}}"#,
        ),
    ] {
        let path = plugin.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
        fs::write(path, text).expect("write the file");
    }
    let rows = [
        ("hooks taken", "", Some(ErrorCode::PluginInvalid)),
        ("hooks = false", "hooks = false\n", None),
    ];
    for (name, extra, refused) in rows {
        fixture.define(&format!("\n[plugins.p]\npath = \"p\"\n{extra}"));

        let result = fixture.lock(LockMode::Sync).await;

        assert_eq!(result.err().map(|error| error.code()), refused, "{name}");
    }
}

/// The archive of a plugin with `files`, each a path and its contents.
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tree = pandra_package::Tree::new();
    for (path, contents) in files {
        let path = pandra_package::PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, contents.to_vec(), pandra_package::FileMode::Regular)
            .expect("a free path");
    }
    tree.to_archive()
}

/// Puts the fixture's lockfile, which pins only the plugin, at version 0 without the plugin's
/// `digest` line when it has one, as an older Pandra wrote it.
fn make_older(fixture: &Fixture) {
    let text: String = fixture
        .lockfile()
        .replacen("version = 1\n", "version = 0\n", 1)
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("digest = "))
        .collect();
    fs::write(fixture.project().join("pandra.lock"), text).expect("an older lockfile");
}

/// A rewrite records the whole `digest` of a plugin with hooks, and none for a plugin without.
#[tokio::test]
async fn a_rewrite_records_the_digest_only_of_a_plugin_with_hooks() {
    fn with_hooks(fixture: &Fixture) {
        commit_hooks(fixture, &hooks_file(&["sh x.sh"]), "exit 0\n");
    }
    fn without_hooks(fixture: &Fixture) {
        let repo = &fixture.repo;
        repo.write(
            "plugins/demo/.claude-plugin/plugin.json",
            br#"{"name":"demo"}"#,
        );
        repo.write(
            "plugins/demo/skills/a/SKILL.md",
            b"---\nname: a\ndescription: A.\n---\nA\n",
        );
        repo.commit_all("plugin");
    }
    type Commit = fn(&Fixture);
    let rows: [(&str, Commit, bool); 2] = [
        ("with hooks", with_hooks, true),
        ("without hooks", without_hooks, false),
    ];
    for (label, commit, digest) in rows {
        let fixture = Fixture::new();
        commit(&fixture);
        pin_with(&fixture, "").await;
        let current = fixture.lockfile();
        assert_eq!(current.contains("\ndigest = \"sha256:"), digest, "{label}");
        make_older(&fixture);

        fixture
            .lock(LockMode::Sync)
            .await
            .unwrap_or_else(|error| panic!("{label}: {error}"));

        assert_eq!(fixture.lockfile(), current, "{label}");
    }
}

/// An upgrade whose plugin gains hooks at the same skills lists the plugin, reports its hook as
/// new, and records its whole `digest`.
#[tokio::test]
async fn an_upgrade_that_adds_hooks_is_reported() {
    let plugin_json: &[u8] = br#"{"name":"tools"}"#;
    let skill: &[u8] = b"---\nname: a\ndescription: A.\n---\nA\n";
    let fixture = Fixture::new();
    fixture.serve(
        "tools.tar",
        &archive(&[
            (".claude-plugin/plugin.json", plugin_json),
            ("skills/a/SKILL.md", skill),
        ]),
    );
    fixture.define(&format!(
        "\n[plugins.tools]\nurl = \"{}\"\n",
        fixture.file_url("tools.tar")
    ));
    fixture.lock(LockMode::Sync).await.expect("pinned");
    assert!(lockfile(&fixture).plugins[0].digest.is_none());
    let hooks = hooks_file(&["sh x.sh"]);
    fixture.serve(
        "tools.tar",
        &archive(&[
            (".claude-plugin/plugin.json", plugin_json),
            ("skills/a/SKILL.md", skill),
            ("hooks/hooks.json", hooks.as_bytes()),
            ("hooks/x.sh", b"exit 0\n"),
        ]),
    );

    let document = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Plugin(
            "tools".to_owned(),
        ))))
        .await
        .expect("upgraded");

    let repinned: Vec<Option<String>> = document
        .lockfile
        .repinned
        .iter()
        .map(|update| update.name.clone())
        .collect();
    assert_eq!(repinned, [Some("tools".to_owned())]);
    assert_eq!(report(&document).hooks, [added("sh x.sh")]);
    assert!(lockfile(&fixture).plugins[0].digest.is_some());
}

/// A rewrite refuses a plugin whose hooks a new pin would refuse, and a download without a
/// declared `sha256` that gained hooks since its entry was written, and writes nothing.
#[tokio::test]
async fn a_rewrite_refuses_hooks_its_pin_does_not_allow() {
    /// A Git plugin whose hooks a build refuses, pinned while its table left them out, then
    /// taken.
    async fn refused_hooks(fixture: &Fixture) {
        let refused = r#"{"hooks":{"PreToolUse":[{"matcher":"(?!x)","hooks":[{"type":"command","command":"c"}]}]}}"#;
        commit_hooks(fixture, refused, "exit 0\n");
        pin_with(fixture, "hooks = false\n").await;
        fixture.define(&plugin_table(fixture, "branch = \"main\"", ""));
        make_older(fixture);
    }
    /// A plugin downloaded without a `sha256`, pinned without hooks, whose download then gains
    /// them at the same skills.
    async fn gained_hooks(fixture: &Fixture) {
        let plugin_json: &[u8] = br#"{"name":"demo"}"#;
        let skill: &[u8] = b"---\nname: a\ndescription: A.\n---\nA\n";
        let hooks = hooks_file(&["sh x.sh"]);
        fixture.serve(
            "demo.tar",
            &archive(&[
                (".claude-plugin/plugin.json", plugin_json),
                ("skills/a/SKILL.md", skill),
            ]),
        );
        fixture.define(&format!(
            "\n[plugins.demo]\nurl = \"{}\"\n",
            fixture.file_url("demo.tar")
        ));
        fixture.lock(LockMode::Sync).await.expect("pinned");
        make_older(fixture);
        fixture.serve(
            "demo.tar",
            &archive(&[
                (".claude-plugin/plugin.json", plugin_json),
                ("skills/a/SKILL.md", skill),
                ("hooks/hooks.json", hooks.as_bytes()),
                ("hooks/x.sh", b"exit 0\n"),
            ]),
        );
    }
    let (refused, gained) = (Fixture::new(), Fixture::new());
    refused_hooks(&refused).await;
    gained_hooks(&gained).await;
    let rows = [
        ("refused hooks", refused, ErrorCode::PluginInvalid),
        ("gained hooks", gained, ErrorCode::DigestMismatch),
    ];
    for (label, fixture, code) in rows {
        let older = fixture.lockfile();

        let Err(error) = fixture.lock(LockMode::Sync).await else {
            panic!("{label}: the rewrite succeeded");
        };

        assert_eq!(error.code(), code, "{label}: {error}");
        assert_eq!(fixture.lockfile(), older, "{label}");
    }
}
