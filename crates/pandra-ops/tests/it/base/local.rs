//! The warnings of a local base, the source a dirty or outside base leaves out, and the bases
//! a fetched project keeps in its repository.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::common::{Fixture, Recorder, git_runs, logging_git};
use pandra_fs::NetworkMode;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, EventSink, LockfileMode, PullRequest, build, build_project,
    pull,
};
use pandra_package::{Limits, Package, read_package_file};
use pandra_protocol::{ErrorCode, IssueCode};
use pandra_state::Store;
use pandra_test_support::GitFixture;
use serde_json::json;

use super::{skills, warnings, write_project};

/// Reads the package file at `path`.
fn package_at(path: &Path) -> Package {
    let bytes = fs::read(path).expect("the package file");
    read_package_file(&bytes, &Limits::default())
        .expect("a package file")
        .package
}

#[tokio::test]
async fn a_local_base_warning_is_reported() {
    let fixture = Fixture::new();
    let base = fixture.root.path().join("base");
    write_project(&base, "reviewer", "", &["triage"]);
    fs::write(fixture.root.path().join("elsewhere.txt"), "MIT\n").expect("a file");
    symlink(
        fixture.root.path().join("elsewhere.txt"),
        base.join("LICENSE"),
    )
    .expect("a link");
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );
    let events = Arc::new(Recorder::default());
    let sink: Arc<dyn EventSink> = Arc::<Recorder>::clone(&events);
    let cx = fixture.context(NetworkMode::Offline).with_events(sink);

    fixture
        .build_in(&cx, LockfileMode::Frozen)
        .await
        .expect("built");

    let skipped = warnings(&events, IssueCode::LicenseFileSkipped);
    // Named by its path in the base, as the base's own build names it.
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert!(
        skipped[0].starts_with("left out the license file LICENSE: "),
        "{skipped:?}"
    );
}

/// A repository at `<root>/mono` with a remote, as a project's own repository is.
fn mono(fixture: &Fixture) -> GitFixture {
    let repo = GitFixture::init(&fixture.root.path().join("mono"));
    repo.set_config("remote.origin.url", "https://github.com/acme/mono");
    repo
}

#[tokio::test]
async fn a_dirty_local_base_omits_the_source() {
    let fixture = Fixture::new();
    let repo = mono(&fixture);
    write_project(&repo.path().join("base"), "reviewer", "", &["triage"]);
    write_project(
        &repo.path().join("proj"),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );
    let commit = repo.commit_all("projects");
    let cx = fixture.context_at(NetworkMode::Offline, repo.path().join("proj"));
    let out = fixture.root.path().join("out.pandra");
    let request = || BuildRequest {
        project: None,
        output: BuildOutput::File(out.clone()),
        lockfile: LockfileMode::Frozen,
    };

    let clean = build(&cx, request()).await.expect("built");

    let source = package_at(&out)
        .manifest()
        .provenance
        .clone()
        .and_then(|p| p.source);
    assert_eq!(source.map(|source| source.revision), Some(commit));
    assert!(clean.warnings.is_empty(), "{:?}", clean.warnings);

    let skill = repo.path().join("base/skills/triage/SKILL.md");
    let mut bytes = fs::read(&skill).expect("the skill");
    bytes.push(b'\n');
    fs::write(&skill, bytes).expect("a file");
    let events = Arc::new(Recorder::default());
    let sink: Arc<dyn EventSink> = Arc::<Recorder>::clone(&events);
    let dirty = build_project(
        &cx.with_events(sink),
        &repo.path().join("proj"),
        LockfileMode::Frozen,
    )
    .await
    .expect("built");

    let source = dirty
        .package
        .manifest()
        .provenance
        .clone()
        .and_then(|p| p.source);
    assert_eq!(source, None);
    let omitted = dirty
        .provenance_omitted
        .expect("why the source is left out");
    assert_eq!(
        omitted.details,
        Some(json!({"reason": "files", "files": [
            {"path": skill.to_str().expect("UTF-8"), "problem": "modified"},
        ]}))
    );
    assert_eq!(
        warnings(&events, IssueCode::ProvenanceOmitted),
        Vec::<String>::new(),
        "the base's build says nothing of it: the project's build has it"
    );
}

#[tokio::test]
async fn a_local_base_outside_the_repository_omits_the_source() {
    let fixture = Fixture::new();
    let repo = mono(&fixture);
    write_project(
        &repo.path().join("proj"),
        "mine",
        "\n[base]\npath = \"../../base\"\n",
        &[],
    );
    repo.commit_all("project");
    write_project(
        &fixture.root.path().join("base"),
        "reviewer",
        "",
        &["triage"],
    );
    let built = build_project(
        &fixture.context_at(NetworkMode::Offline, repo.path().join("proj")),
        &repo.path().join("proj"),
        LockfileMode::Frozen,
    )
    .await
    .expect("built");

    let source = built
        .package
        .manifest()
        .provenance
        .clone()
        .and_then(|p| p.source);
    assert_eq!(source, None);
    let omitted = built
        .provenance_omitted
        .expect("why the source is left out");
    assert_eq!(
        omitted
            .details
            .as_ref()
            .map(|details| &details["files"][0]["problem"]),
        Some(&json!("outside")),
        "{omitted:?}"
    );
}

#[tokio::test]
async fn a_fetched_project_and_its_bases_stay_in_the_repository() {
    let fixture = Fixture::new();
    let repo = &fixture.repo;
    repo.write(
        "reviewer/pandra.toml",
        b"name = \"reviewer\"\n\n[base]\npath = \"../base\"\n",
    );
    let base = "name = \"core\"\n\n[[instructions]]\ntext = \"Core rules.\"\n\n\
                [skills.triage]\npath = \"skills/triage\"\n\n\
                [skills.style]\npath = \"../shared/style\"\n";
    repo.write("base/pandra.toml", base.as_bytes());
    repo.write(
        "base/skills/triage/SKILL.md",
        b"---\nname: triage\ndescription: T.\n---\nT\n",
    );
    repo.write(
        "shared/style/SKILL.md",
        b"---\nname: style\ndescription: S.\n---\nS\n",
    );
    repo.write("base/README.md", b"Read me.\n");
    repo.write("AGENTS.md", b"Agents.\n");
    for dir in ["", "reviewer/", "base/"] {
        symlink("AGENTS.md", repo.path().join(format!("{dir}CLAUDE.md"))).expect("a link");
    }
    symlink("README.md", repo.path().join("base/notes")).expect("a link");
    let head = repo.git(&["rev-parse", "HEAD"]);
    fs::create_dir_all(repo.path().join("docs/sub")).expect("a directory");
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},docs/sub"),
    ]);
    repo.commit_all("agents");
    let cx = fixture.context(NetworkMode::Online);
    // What `../../../registry-credentials.json` reaches from `<data>/tmp/pull-<n>/base/`.
    let data = cx.dirs().data_dir().to_owned();
    fs::create_dir_all(&data).expect("data");
    fs::write(data.join("registry-credentials.json"), "secret\n").expect("credentials");
    let request = || PullRequest {
        reference: format!("{}//reviewer", fixture.git_url()),
    };

    let pulled = pull(&cx, request()).await.expect("pulled");

    let package = Store::open(cx.dirs())
        .expect("the store")
        .package(&pulled.pulled.package.package_digest)
        .expect("the store")
        .expect("the package")
        .read()
        .expect("a package");
    assert_eq!(skills(&package), ["style", "triage"]);

    repo.write(
        "base/pandra.toml",
        format!("{base}\n[[instructions]]\npath = \"../../../registry-credentials.json\"\n")
            .as_bytes(),
    );
    repo.commit_all("reach out");
    let outside = pull(&cx, request())
        .await
        .expect_err("outside the repository");
    assert_eq!(outside.code(), ErrorCode::SourceInvalid);
    let message = outside.to_error_object().message;
    assert!(
        message.contains("outside the fetched repository"),
        "{message}"
    );

    repo.write("base/pandra.toml", base.as_bytes());
    symlink("SKILL.md", repo.path().join("shared/style/link")).expect("a link");
    repo.commit_all("a link the base reads");
    let linked = pull(&cx, request())
        .await
        .expect_err("a link the build reads");
    assert_eq!(linked.code(), ErrorCode::SourceInvalid);
    let message = linked.to_error_object().message;
    assert!(
        message.contains("symbolic links") && message.contains("shared/style/link"),
        "{message}"
    );
}

/// A repository `mono` with a remote whose root holds a skill `shared/style`, a project `base`
/// with it, and a project `agent` on that base with the skill `shared/tone` and `tables`, all
/// committed; with a context in `agent` whose `git` logs each run, and the log.
fn shared_work_tree(fixture: &Fixture, tables: &str) -> (Context, PathBuf) {
    let repo = mono(fixture);
    for skill in ["style", "tone"] {
        repo.write(
            &format!("shared/{skill}/SKILL.md"),
            format!("---\nname: {skill}\ndescription: S.\n---\n{skill}\n").as_bytes(),
        );
    }
    repo.write(
        "base/pandra.toml",
        b"name = \"base\"\n\n[[instructions]]\ntext = \"Base.\"\n\n[skills.style]\npath = \"../shared/style\"\n",
    );
    repo.write(
        "agent/pandra.toml",
        format!(
            "name = \"agent\"\n\n[base]\npath = \"../base\"\n\n[skills.tone]\npath = \"../shared/tone\"\n{tables}"
        )
        .as_bytes(),
    );
    repo.commit_all("projects");
    let log = logging_git(&fixture.root.path().join("bin"));
    let mut search = fixture.root.path().join("bin").into_os_string();
    search.push(":");
    search.push(std::env::var_os("PATH").expect("PATH"));
    let env = fixture
        .env()
        .into_iter()
        .map(|(name, value)| match name {
            "PATH" => (name, search.clone()),
            _ => (name, value),
        })
        .collect();
    let cx = fixture.context_at_with(NetworkMode::Offline, env, repo.path().join("agent"));
    (cx, log)
}

/// A project and its base, in one work tree, find it, list its ignore rules, and read its status
/// once between them.
#[tokio::test]
async fn a_project_and_its_base_share_what_git_found() {
    let fixture = Fixture::new();
    let (cx, log) = shared_work_tree(&fixture, "");

    build_project(
        &cx,
        &fixture.root.path().join("mono/agent"),
        LockfileMode::Frozen,
    )
    .await
    .expect("built");

    let logged = fs::read_to_string(&log).expect("the log");
    assert_eq!(git_runs(&log, "rev-parse --show-toplevel"), 1, "{logged}");
    assert_eq!(git_runs(&log, "ls-files -z --others"), 1, "{logged}");
    assert_eq!(git_runs(&log, "status --porcelain=v2"), 1, "{logged}");
    assert_eq!(git_runs(&log, "check-ignore"), 0, "{logged}");
}

/// Lock resolution reads the project's local plugins through the lookups the build shares.
#[tokio::test]
async fn a_lock_update_shares_what_git_found() {
    let fixture = Fixture::new();
    let (cx, log) = shared_work_tree(&fixture, "\n[plugins.tools]\npath = \"../plugins/tools\"\n");
    let repo = GitFixture::open(&fixture.root.path().join("mono"));
    repo.write(
        "plugins/tools/.claude-plugin/plugin.json",
        br#"{"name":"tools"}"#,
    );
    repo.write(
        "plugins/tools/skills/check/SKILL.md",
        b"---\nname: check\ndescription: S.\n---\ncheck\n",
    );
    let agent = repo.path().join("agent");
    build_project(&cx, &agent, LockfileMode::Update)
        .await
        .expect("locked and built");
    repo.commit_all("the plugin and the lockfile");
    fs::remove_file(&log).expect("clear the log");

    build_project(&cx, &agent, LockfileMode::Update)
        .await
        .expect("built with a current lockfile");

    let logged = fs::read_to_string(&log).expect("the log");
    assert_eq!(git_runs(&log, "rev-parse --show-toplevel"), 1, "{logged}");
    assert_eq!(git_runs(&log, "ls-files -z --others"), 1, "{logged}");
}
