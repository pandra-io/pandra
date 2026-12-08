//! A `pandra.lock` that an older Pandra wrote: stale, with `pandra lock` as the one step. Every
//! real version is 1, so these tests write `version = 0`, which only a build with failure points
//! reads.

use std::fs;
use std::path::Path;

use crate::common::{Fixture, SKILL_V1, SKILL_V2, first_step, notes_entry};
use pandra_fs::NetworkMode;
use pandra_ops::{
    AddRequest, AddSource, LockRequestMode, LockfileMode, OpError, RemoveComponentsRequest, add,
    remove,
};
use pandra_project::{ComponentSelector, LockMode};
use pandra_protocol::{ComponentKind, ErrorCode, LockDocument};
use pandra_test_support::GitFixture;

mod budget;

/// Puts the fixture's lockfile, which this Pandra wrote, at version 0.
fn make_older(fixture: &Fixture) {
    let text = fixture.lockfile();
    assert!(text.starts_with("version = 1\n"), "{text}");
    fs::write(
        fixture.project().join("pandra.lock"),
        text.replacen("version = 1\n", "version = 0\n", 1),
    )
    .expect("an older lockfile");
}

/// `lock --check` and a frozen build fail on an older lockfile with the step that rewrites it,
/// and neither fetches nor changes anything before they report it.
#[tokio::test]
async fn an_older_version_fails_check_and_build() {
    let fixture = Fixture::new();
    fixture.define(&fixture.tdd_skill("branch = \"main\""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    make_older(&fixture);
    let before = fixture.lockfile();
    // A command that read the pin would have to fetch it from the server.
    let dirs = fixture.dirs();
    fs::remove_dir_all(dirs.data_dir().join("sources")).expect("no stored sources");
    if dirs.cache_dir().exists() {
        fs::remove_dir_all(dirs.cache_dir()).expect("no Git cache");
    }
    let cx = fixture.context(NetworkMode::Online);
    let assert_stale = |label: &str, error: OpError| {
        assert_eq!(error.code(), ErrorCode::LockfileStale, "{label}");
        assert_eq!(
            error.to_error_object().message,
            "pandra.lock was written by an older Pandra (version 0; this Pandra writes 1)",
            "{label}"
        );
        assert_eq!(error.to_error_object().remediation.len(), 1, "{label}");
        assert_eq!(
            first_step(&error),
            (
                "pandra lock".to_owned(),
                "rewrite pandra.lock in the current version, keeping every pin".to_owned()
            ),
            "{label}"
        );
    };

    let requests = fixture.server.requests().len();
    let check = fixture
        .lock_in(&cx, LockRequestMode::Check)
        .await
        .expect_err("lock --check");
    assert_stale("lock --check", check);
    assert_eq!(fixture.server.requests().len(), requests, "lock --check");
    assert_eq!(fixture.lockfile(), before, "lock --check");

    let build = fixture
        .build_in(&cx, LockfileMode::Frozen)
        .await
        .expect_err("a frozen build");
    assert_stale("a frozen build", build);
    assert_eq!(fixture.server.requests().len(), requests, "a frozen build");
    assert_eq!(fixture.lockfile(), before, "a frozen build");
}

/// The plugin `demo`'s manifest, skill, hooks file, and hook script.
const PLUGIN_JSON: &str = r#"{"name":"demo"}"#;
const SKILL_A: &str = "---\nname: a\ndescription: A.\n---\nA\n";
const SKILL_A2: &str = "---\nname: a\ndescription: A.\n---\nA, changed\n";
const HOOKS: &str = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"sh x.sh"}]}]}}"#;
const SCRIPT: &str = "exit 0\n";

/// A digest no content has.
const ZERO: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// A project pinned in the current version: the Git skill `tdd` of the repository `skills` on
/// `main`, the plugin `demo` with hooks, at the root of the repository `plugins` on `main`, and
/// the registry MCP server `notes`.
struct Pinned {
    fixture: Fixture,
    plugins: GitFixture,
    /// The lockfile this Pandra wrote.
    current: String,
}

/// What a row adds to the pinned project: it writes and commits its files in the fixture's
/// repository and returns its tables.
type Extra = fn(&Fixture) -> String;

fn no_extra(_: &Fixture) -> String {
    String::new()
}

/// The plugin's table, at `git_ref`.
fn plugin_table(fixture: &Fixture, git_ref: &str) -> String {
    format!(
        "\n[plugins.demo]\ngit = \"{}\"\n{git_ref}\n",
        fixture.server.url("/plugins")
    )
}

/// The skill's, the plugin's, and the server's tables, with the skill at `skill_ref` and the
/// plugin at `plugin_ref`.
fn tables(fixture: &Fixture, skill_ref: &str, plugin_ref: &str) -> String {
    format!(
        "{}{}{}",
        fixture.tdd_skill(skill_ref),
        plugin_table(fixture, plugin_ref),
        fixture.registry_server("notes", "io.github.acme/notes", "")
    )
}

/// The project pinned with `skill_md` as the skill's `SKILL.md`, and `extra`.
async fn pinned_with(skill_md: &str, extra: Extra) -> Pinned {
    let fixture = Fixture::new();
    fixture
        .repo
        .write("skills/tdd/SKILL.md", skill_md.as_bytes());
    fixture.repo.commit_all("tdd");
    let extra = extra(&fixture);
    let plugins = GitFixture::init(&fixture.root.path().join("remote/plugins"));
    plugins.write(".claude-plugin/plugin.json", PLUGIN_JSON.as_bytes());
    plugins.write("skills/a/SKILL.md", SKILL_A.as_bytes());
    plugins.write("hooks/hooks.json", HOOKS.as_bytes());
    plugins.write("hooks/x.sh", SCRIPT.as_bytes());
    plugins.commit_all("plugin");
    fixture.serve_registry(vec![notes_entry("1.4.0", "active", &[])]);
    fixture.define(&format!(
        "{}{extra}",
        tables(&fixture, "branch = \"main\"", "branch = \"main\"")
    ));
    Box::pin(fixture.lock(LockMode::Sync))
        .await
        .expect("pinned");
    let current = fixture.lockfile();
    assert!(
        current.contains("[[plugin]]\nname = \"demo\"\ndigest = "),
        "{current}"
    );
    Pinned {
        fixture,
        plugins,
        current,
    }
}

async fn pin_project() -> Pinned {
    pinned_with(SKILL_V1, no_extra).await
}

/// `text` without the `digest` line of its `[[plugin]]` entry.
fn without_plugin_digest(text: &str) -> String {
    let start = text.find("[[plugin]]\n").expect("a [[plugin]] entry");
    let line = start
        + text[start..]
            .find("\ndigest = ")
            .expect("the plugin's digest")
        + 1;
    let end = line + text[line..].find('\n').expect("a line") + 1;
    format!("{}{}", &text[..line], &text[end..])
}

/// `text` with the first digest after `after` in the entry that starts with `header` replaced by
/// [`ZERO`].
fn edit_digest(text: &str, header: &str, after: &str) -> String {
    let start = text.find(header).expect("the entry");
    let from = start
        + text[start..]
            .find(after)
            .expect("the text before the digest");
    let digest = from + text[from..].find("sha256:").expect("a digest");
    format!("{}{ZERO}{}", &text[..digest], &text[digest + ZERO.len()..])
}

/// Writes `text` as the project's lockfile.
fn write_lockfile(fixture: &Fixture, text: &str) {
    fs::write(fixture.project().join("pandra.lock"), text).expect("write pandra.lock");
}

/// Gives the project the lockfile an older Pandra wrote, at version 0 without the plugin's
/// `digest`, and then moves the skill and the plugin on `main`, so that resolving them again
/// would pin other commits.
fn old(pinned: &Pinned) {
    let text = pinned.current.replacen("version = 1\n", "version = 0\n", 1);
    write_lockfile(&pinned.fixture, &without_plugin_digest(&text));
    move_upstream(pinned);
}

/// As [`old`], keeping the plugin's `digest`.
fn old_keeping_the_digest(pinned: &Pinned) {
    let text = pinned.current.replacen("version = 1\n", "version = 0\n", 1);
    write_lockfile(&pinned.fixture, &text);
    move_upstream(pinned);
}

/// Commits a change to the skill and to the plugin on `main`.
fn move_upstream(pinned: &Pinned) {
    let repo = &pinned.fixture.repo;
    repo.write("skills/tdd/SKILL.md", SKILL_V2.as_bytes());
    repo.commit_all("tdd v2");
    pinned
        .plugins
        .write("skills/a/SKILL.md", SKILL_A2.as_bytes());
    pinned.plugins.commit_all("plugin v2");
}

/// Removes the Git cache, so that a read of a pin that bypasses the store reaches the server.
fn remove_git_cache(fixture: &Fixture) {
    let cache = fixture.dirs().cache_dir().to_path_buf();
    if cache.exists() {
        fs::remove_dir_all(cache).expect("no Git cache");
    }
}

/// The paths of the requests the fixture's Git and file server received.
fn request_paths(fixture: &Fixture) -> Vec<String> {
    fixture
        .server
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect()
}

/// A rewrite pins every component again at its pin, fills in what this Pandra records (the
/// plugin's `digest`), and lists nothing, reading the stored skill and server from the data
/// directory.
#[tokio::test]
async fn lock_rewrites_an_older_version_keeping_every_pin() {
    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    old(&pinned);
    remove_git_cache(fixture);
    let requests = request_paths(fixture).len();
    let registry_requests = fixture.registry.requests().len();

    let document = fixture.lock(LockMode::Sync).await.expect("rewritten");

    assert_eq!(fixture.lockfile(), pinned.current);
    let changes = &document.lockfile;
    assert_eq!(
        (
            changes.added.len(),
            changes.repinned.len(),
            changes.removed.len(),
            changes.written
        ),
        (0, 0, 0, true)
    );
    assert_eq!(
        (
            document.skills.len(),
            document.plugins.len(),
            document.base.is_some()
        ),
        (0, 0, false)
    );
    let during = request_paths(fixture).split_off(requests);
    assert!(
        !during.iter().any(|path| path.starts_with("/skills")),
        "{during:?}"
    );
    assert!(
        during.iter().any(|path| path.starts_with("/plugins")),
        "{during:?}"
    );
    assert_eq!(fixture.registry.requests().len(), registry_requests);
    fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect("a frozen build");
}

/// The `[[plugin]]` entry's `digest` line of `text`.
fn plugin_digest_line(text: &str) -> &str {
    let start = text.find("[[plugin]]\n").expect("a [[plugin]] entry");
    text[start..]
        .lines()
        .take_while(|line| !line.is_empty())
        .find(|line| line.starts_with("digest = "))
        .unwrap_or("no digest")
}

/// Checks that the writer `label` rewrote the lockfile in the current version with the plugin's
/// `digest`.
fn assert_rewritten(label: &str, pinned: &Pinned) {
    let text = pinned.fixture.lockfile();
    assert!(text.starts_with("version = 1\n"), "{label}: {text}");
    assert_eq!(
        plugin_digest_line(&text),
        plugin_digest_line(&pinned.current),
        "{label}"
    );
}

/// The request that adds the local skill at `path` of the project.
fn local_skill(fixture: &Fixture, name: &str) -> AddRequest {
    let dir = fixture.project().join("skills").join(name);
    fs::create_dir_all(&dir).expect("a skill directory");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: S.\n---\nS\n"),
    )
    .expect("a SKILL.md");
    AddRequest {
        source: AddSource::Input {
            text: format!("./skills/{name}"),
            path: None,
            git_ref: None,
        },
        kind: ComponentKind::Skill,
        skills: Vec::new(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    }
}

/// `add`, `remove`, and a build that updates the lockfile rewrite an older one as `lock` does.
#[tokio::test]
async fn a_rewrite_runs_in_every_writer() {
    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    old(&pinned);
    let cx = fixture.context(NetworkMode::Online);
    add(&cx, local_skill(fixture, "extra")).await.expect("add");
    assert_rewritten("add", &pinned);

    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    let cx = fixture.context(NetworkMode::Online);
    add(&cx, local_skill(fixture, "lint"))
        .await
        .expect("a second skill");
    let pinned = Pinned {
        current: fixture.lockfile(),
        ..pinned
    };
    old(&pinned);
    let request = RemoveComponentsRequest {
        selector: Some(ComponentSelector::Skill("lint".to_owned())),
    };
    remove(&cx, request).await.expect("remove");
    assert_rewritten("remove", &pinned);

    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    old(&pinned);
    fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Update)
        .await
        .expect("a build that updates the lockfile");
    assert_rewritten("a build with --lock-update", &pinned);
}

/// Writes and commits the instructions file `rules.md`, and returns its table.
fn git_instructions(fixture: &Fixture) -> String {
    fixture.repo.write("rules.md", b"Follow the rules.\n");
    fixture.repo.commit_all("rules");
    format!(
        "\n[[instructions]]\ngit = \"{}\"\npath = \"rules.md\"\nbranch = \"main\"\n",
        fixture.git_url()
    )
}

/// Writes and commits the prompt file `prompt.md`, and returns its table.
fn git_prompt(fixture: &Fixture) -> String {
    fixture.repo.write("prompt.md", b"Review the change.\n");
    fixture.repo.commit_all("prompt");
    format!(
        "\n[prompt]\ngit = \"{}\"\npath = \"prompt.md\"\nbranch = \"main\"\n",
        fixture.git_url()
    )
}

/// Writes and commits the project `reviewer` at `agents/reviewer`, tagged `reviewer-v1`, and
/// returns the `[base]` table that names it.
fn git_base(fixture: &Fixture) -> String {
    fixture.repo.write(
        "agents/reviewer/pandra.toml",
        b"name = \"reviewer\"\n\n[[instructions]]\ntext = \"Review.\"\n",
    );
    fixture.repo.commit_all("reviewer");
    fixture.repo.git(&["tag", "reviewer-v1"]);
    format!(
        "\n[base]\ngit = \"{}\"\npath = \"agents/reviewer\"\ntag = \"reviewer-v1\"\n",
        fixture.git_url()
    )
}

/// A rewrite checks every digest an older entry records, on each path that reads one.
#[tokio::test]
async fn a_rewrite_checks_every_recorded_digest() {
    type Older = fn(&Pinned);
    let rows: [(&str, Extra, Older, &str, &str); 7] = [
        ("[[skill]]", no_extra, old, "[[skill]]", "revision"),
        (
            "[[mcp-server]]",
            no_extra,
            old,
            "[[mcp-server]]",
            "registry-url",
        ),
        (
            "a skill of [[plugin]]",
            no_extra,
            old,
            "[[plugin]]",
            "skills = [",
        ),
        (
            "the whole digest of [[plugin]]",
            no_extra,
            old_keeping_the_digest,
            "[[plugin]]",
            "name = ",
        ),
        (
            "[[instructions]]",
            git_instructions,
            old,
            "[[instructions]]",
            "revision",
        ),
        ("[prompt]", git_prompt, old, "[prompt]", "revision"),
        ("[base]", git_base, old, "[base]", "revision"),
    ];
    for (label, extra, older, header, after) in rows {
        let pinned = pinned_with(SKILL_V1, extra).await;
        let fixture = &pinned.fixture;
        older(&pinned);
        let edited = edit_digest(&fixture.lockfile(), header, after);
        write_lockfile(fixture, &edited);

        let result = fixture.lock(LockMode::Sync).await;

        assert_eq!(
            result.map(|_| ()).map_err(|error| error.code()),
            Err(ErrorCode::DigestMismatch),
            "{label}"
        );
        assert_eq!(fixture.lockfile(), edited, "{label}");
    }
}

/// Every file under `dir`, with its contents, so that a test sees what a command kept.
fn listing(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(next) = dirs.pop() {
        for entry in fs::read_dir(&next).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let contents = fs::read(&path).unwrap_or_default();
                files.push((path.display().to_string(), contents));
            }
        }
    }
    files.sort();
    files
}

/// A rewrite that is refused keeps none of the content it fetched, also when the refusal is the
/// scan of the reference records, after every read.
#[tokio::test]
async fn a_refused_rewrite_keeps_nothing() {
    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    old(&pinned);
    let data = fixture.dirs().data_dir().to_path_buf();
    fs::remove_dir_all(data.join("sources")).expect("no stored sources");
    let older = fixture.lockfile();

    let edited = edit_digest(&older, "[[mcp-server]]", "registry-url");
    write_lockfile(fixture, &edited);
    let before = listing(&data);
    let refused = fixture.lock(LockMode::Sync).await.expect_err("refused");
    assert_eq!(
        refused.code(),
        ErrorCode::DigestMismatch,
        "the server's digest"
    );
    assert_eq!(listing(&data), before, "the server's digest");

    write_lockfile(fixture, &older);
    let references = data.join("store/references");
    fs::create_dir_all(&references).expect("the reference records");
    fs::write(references.join("broken.json"), "not JSON").expect("an unreadable record");
    let before = listing(&data);
    let refused = fixture.lock(LockMode::Sync).await.expect_err("refused");
    assert_eq!(
        refused.code(),
        ErrorCode::RecordInvalid,
        "the reference scan"
    );
    assert_eq!(listing(&data), before, "the reference scan");
}

/// A rewrite lists no entry, also when two entries hold the same bytes, which a lookup by digest
/// would pair with each other.
#[tokio::test]
async fn a_rewrite_lists_no_entry_of_the_same_bytes() {
    fn twins(fixture: &Fixture) -> String {
        fixture.repo.write("one/rules.md", b"The same rules.\n");
        fixture.repo.write("two/rules.md", b"The same rules.\n");
        fixture.repo.commit_all("twins");
        let table = |path: &str| {
            format!(
                "\n[[instructions]]\ngit = \"{}\"\npath = \"{path}\"\nbranch = \"main\"\n",
                fixture.git_url()
            )
        };
        format!("{}{}", table("one/rules.md"), table("two/rules.md"))
    }
    let pinned = pinned_with(SKILL_V1, twins).await;
    let fixture = &pinned.fixture;
    old(&pinned);

    let document = fixture.lock(LockMode::Sync).await.expect("rewritten");

    assert_eq!(document.lockfile.repinned, []);
    assert_eq!(fixture.lockfile(), pinned.current);
}

/// A changed source is pinned again and listed alone, beside the rewrite of the rest.
#[tokio::test]
async fn a_rewrite_resolves_only_what_changed() {
    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    fixture.repo.git(&["tag", "pinned"]);
    old(&pinned);
    fixture.define(&tables(fixture, "tag = \"pinned\"", "branch = \"main\""));

    let document = fixture.lock(LockMode::Sync).await.expect("rewritten");

    let repinned: Vec<(ComponentKind, Option<String>)> = document
        .lockfile
        .repinned
        .iter()
        .map(|update| (update.component, update.name.clone()))
        .collect();
    assert_eq!(repinned, [(ComponentKind::Skill, Some("tdd".to_owned()))]);
    let text = fixture.lockfile();
    assert_eq!(
        plugin_digest_line(&text),
        plugin_digest_line(&pinned.current)
    );
    assert_eq!(
        text.replace("tag = \"pinned\"", "branch = \"main\""),
        pinned.current
    );
}

/// A rewrite that must fetch offline fails and writes nothing.
#[tokio::test]
async fn a_rewrite_offline_writes_nothing() {
    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    old(&pinned);
    remove_git_cache(fixture);
    let older = fixture.lockfile();

    let error = fixture
        .lock_in(
            &fixture.context(NetworkMode::Offline),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect_err("offline");

    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(fixture.lockfile(), older);
}

/// `--upgrade` on an older lockfile resolves every component again and writes the current
/// version.
#[tokio::test]
async fn an_upgrade_writes_the_current_version() {
    let pinned = pin_project().await;
    let fixture = &pinned.fixture;
    old(&pinned);
    let skill_head = fixture.repo.git(&["rev-parse", "HEAD"]);
    let plugin_head = pinned.plugins.git(&["rev-parse", "HEAD"]);

    let document: LockDocument = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("upgraded");

    assert!(fixture.lockfile().starts_with("version = 1\n"));
    let repinned: Vec<(ComponentKind, Option<String>)> = document
        .lockfile
        .repinned
        .iter()
        .map(|update| (update.component, update.new_revision.clone()))
        .collect();
    assert_eq!(
        repinned,
        [
            (ComponentKind::Skill, Some(skill_head.trim().to_owned())),
            (ComponentKind::Plugin, Some(plugin_head.trim().to_owned())),
        ]
    );
}
