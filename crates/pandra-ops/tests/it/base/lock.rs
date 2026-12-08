//! How `lock` pins a Git or OCI base, refuses one, finds a cycle, and upgrades a branch base.

use std::collections::BTreeMap;
use std::fs;

use crate::common::{Fixture, first_step, make_unreadable, run_in_project};
use pandra_fs::NetworkMode;
use pandra_ops::{ComponentSelector, LockRequestMode, LockfileMode, PullRequest, pull};
use pandra_package::parse_manifest;
use pandra_project::LockMode;
use pandra_protocol::{BasePartKind, ComponentKind, ErrorCode, IssueCode, LockDocument, PartFate};

use super::{
    built, fresh_home, git_base, locked_digest, npm_server, part, reading_skill,
    reviewer_in_registry, reviewer_in_repository, servers, skills, store_files, tools,
    write_project,
};

/// The fixture's lockfile with the `[base]` digest replaced by one of 64 zeros.
fn zero_base_digest(fixture: &Fixture) {
    let digest = locked_digest(fixture).to_string();
    let lockfile = fixture
        .lockfile()
        .replace(&digest, &format!("sha256:{}", "0".repeat(64)));
    fs::write(fixture.project().join("pandra.lock"), lockfile).expect("a file");
}

/// Rewrites the fixture repository's last commit and drops the one it replaced.
fn drop_last_commit(fixture: &Fixture, tag: &str) {
    let repo = &fixture.repo;
    repo.write("agents/reviewer/notes.md", b"Rewritten.\n");
    repo.git(&["add", "--all"]);
    repo.git(&["commit", "-q", "--amend", "-m", "rewritten"]);
    repo.git(&["tag", "-f", tag]);
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "-q", "--prune=now"]);
}

#[tokio::test]
async fn lock_pins_a_git_base() {
    let fixture = Fixture::new();
    let commit = reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &["review"],
    );

    let document = fixture.lock(LockMode::Sync).await.expect("locked");

    let lockfile = fixture.lockfile();
    assert!(lockfile.contains("[base]"), "{lockfile}");
    assert!(
        lockfile.contains(&format!("revision = \"{commit}\"")),
        "{lockfile}"
    );
    let digest = locked_digest(&fixture);
    let base = document.base.expect("the base's report");
    assert_eq!(
        (base.name.as_str(), base.digest, base.previous_digest),
        ("reviewer", digest, None)
    );
    assert_eq!(
        part(&base, BasePartKind::Instructions, None).fate,
        PartFate::Inherited
    );
    assert_eq!(
        part(&base, BasePartKind::Skill, Some("triage")).fate,
        PartFate::Inherited
    );
    let review = part(&base, BasePartKind::Skill, Some("review"));
    assert_eq!(
        (review.fate, review.cause.as_deref()),
        (PartFate::Replaced, Some("[skills.review]"))
    );
    let added: Vec<ComponentKind> = document
        .lockfile
        .added
        .iter()
        .map(|change| change.component)
        .collect();
    assert_eq!(added, [ComponentKind::Base]);

    let package = built(&fixture, NetworkMode::Offline).await.expect("built");
    let provenance = package.manifest().provenance.clone().and_then(|p| p.base);
    let provenance = provenance.expect("provenance.base");
    assert_eq!(
        (
            provenance.digest,
            provenance.revision,
            provenance.path.as_deref()
        ),
        (digest, Some(commit), Some("agents/reviewer"))
    );
}

#[tokio::test]
async fn a_git_base_that_builds_another_package_fails() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    zero_base_digest(&fixture);
    let cx = fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "fresh"));

    let error = fixture
        .build_in(&cx, LockfileMode::Frozen)
        .await
        .expect_err("another package");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
    let remediation = error.to_error_object().remediation;
    assert_eq!(
        remediation
            .first()
            .map(|step| step.command.as_deref().unwrap_or_default()),
        Some("pandra lock --upgrade --base")
    );
    assert_eq!(store_files(&cx), (BTreeMap::new(), BTreeMap::new()));

    let above = fixture.context_at_with(
        NetworkMode::Online,
        fresh_home(&fixture, "above"),
        fixture.root.path().to_path_buf(),
    );
    let error = fixture
        .build_path_in(&above, LockfileMode::Frozen)
        .await
        .expect_err("another package");
    assert_eq!(
        first_step(&error),
        (
            "pandra lock --upgrade --base".to_owned(),
            run_in_project(&fixture, "pin the base again to what its ref names now")
        )
    );
}

#[tokio::test]
async fn a_recorded_git_base_of_another_digest_writes_no_record() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    let locking = fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "locking"));
    fixture
        .lock_in(&locking, LockRequestMode::Run(LockMode::Sync))
        .await
        .expect("locked");
    zero_base_digest(&fixture);
    let cx = fixture.context(NetworkMode::Online);
    pull(
        &cx,
        PullRequest {
            reference: format!("{}//agents/reviewer@reviewer-v1", fixture.git_url()),
        },
    )
    .await
    .expect("pulled");
    let (_, records) = store_files(&cx);

    let error = fixture
        .build_in(&cx, LockfileMode::Frozen)
        .await
        .expect_err("another package");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
    assert_eq!(store_files(&cx).1, records);
}

#[tokio::test]
async fn a_gone_base_commit_offers_the_upgrade() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    drop_last_commit(&fixture, "reviewer-v1");
    let cx = fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "fresh"));

    let error = fixture
        .build_in(&cx, LockfileMode::Frozen)
        .await
        .expect_err("the commit is gone");

    assert_eq!(error.code(), ErrorCode::RevisionNotFound);
    let remediation = error.to_error_object().remediation;
    assert_eq!(
        remediation
            .first()
            .map(|step| step.command.as_deref().unwrap_or_default()),
        Some("pandra lock --upgrade --base")
    );
}

/// A base's server whose upgrade swaps a backslash and `t` in an argument for a TAB, which its
/// rows show alike.
const WIKI: &str = "\n[mcp-servers.wiki]\npackage = \"npm\"\nname = \"@acme/wiki\"\nversion = \"1.0.0\"\nargs = ['a\\tb']\n";
/// [`WIKI`] after the upgrade.
const WIKI_TAB: &str = "\n[mcp-servers.wiki]\npackage = \"npm\"\nname = \"@acme/wiki\"\nversion = \"1.0.0\"\nargs = [\"a\\tb\"]\n";

#[tokio::test]
async fn an_upgrade_moves_a_branch_base() {
    let fixture = Fixture::new();
    let dir = fixture.repo.path().join("agents/reviewer");
    write_project(&dir, "reviewer", "", &[]);
    reading_skill(&dir, "triage");
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
    // `docs` changes only its transport, which moves its method identifier but none of its rows.
    let docs = "\n[mcp-servers.docs]\nurl = \"https://docs.example/mcp\"\n";
    let first = format!(
        "{definition}\n[skills.triage]\npath = \"skills/triage\"\n{docs}{WIKI}{}{}",
        npm_server("github", "@acme/github"),
        npm_server("jira", "@acme/jira")
    );
    fs::write(dir.join("pandra.toml"), &first).expect("a file");
    fixture.repo.commit_all("reviewer");
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(
            &fixture,
            "agents/reviewer",
            &format!("branch = \"{branch}\""),
        ),
        &[],
    );
    let locked = fixture.lock(LockMode::Sync).await.expect("locked");
    let old_digest = locked_digest(&fixture);
    let first_lockfile = fixture.lockfile();
    reading_skill(&dir, "summarize");
    let second = format!(
        "{}\n[skills.summarize]\npath = \"skills/summarize\"\n{}",
        first.replace("@acme/jira\"", "@acme/jira-cloud\"").replace(
            "docs.example/mcp\"\n",
            "docs.example/mcp\"\ntransport = \"sse\"\n"
        ),
        npm_server("linear", "@acme/linear")
    );
    fs::write(dir.join("pandra.toml"), second.replace(WIKI, WIKI_TAB)).expect("a file");
    fixture.repo.commit_all("more");
    let upgrade = || LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::Base)));
    let expected_servers = vec![
        ("docs".to_owned(), false),
        ("github".to_owned(), false),
        ("jira".to_owned(), true),
        ("linear".to_owned(), true),
        ("wiki".to_owned(), true),
    ];
    let expected_tools = vec![("summarize".to_owned(), vec![("Read".to_owned(), true)])];

    let document = fixture
        .lock_in(&fixture.context(NetworkMode::Online), upgrade())
        .await
        .expect("upgraded");

    assert_ne!(locked_digest(&fixture), old_digest);
    assert_eq!(
        document.base.as_ref().and_then(|base| base.previous_digest),
        Some(old_digest)
    );
    assert_eq!(servers(&document), expected_servers);
    assert_eq!(
        [&locked, &document].map(docs_method),
        [
            "remote:https://docs.example/mcp",
            "remote:https://docs.example/mcp#sse"
        ],
        "only the method identifier of docs changed"
    );
    assert_eq!(document.lockfile.repinned.len(), 1);
    assert_eq!(tools(&document), expected_tools);

    // A store without the previous package builds the previous commit again.
    fs::write(fixture.project().join("pandra.lock"), &first_lockfile).expect("a file");
    let fresh = fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "fresh"));
    let document = fixture.lock_in(&fresh, upgrade()).await.expect("upgraded");
    assert_eq!(servers(&document), expected_servers);
    assert_eq!(tools(&document), expected_tools);
    assert_eq!(document.previous_unavailable, Vec::<String>::new());

    // A previous commit that is gone marks everything new and says why.
    fs::write(fixture.project().join("pandra.lock"), &first_lockfile).expect("a file");
    fixture.repo.git(&["reset", "-q", "--soft", "HEAD~2"]);
    fixture.repo.git(&["commit", "-q", "-m", "squashed"]);
    fixture
        .repo
        .git(&["reflog", "expire", "--expire=now", "--all"]);
    fixture.repo.git(&["gc", "-q", "--prune=now"]);
    let gone = fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "gone"));
    let document = fixture.lock_in(&gone, upgrade()).await.expect("upgraded");
    assert_eq!(
        servers(&document),
        [
            ("docs".to_owned(), true),
            ("github".to_owned(), true),
            ("jira".to_owned(), true),
            ("linear".to_owned(), true),
            ("wiki".to_owned(), true)
        ]
    );
    assert_eq!(
        tools(&document),
        [
            ("summarize".to_owned(), vec![("Read".to_owned(), true)]),
            ("triage".to_owned(), vec![("Read".to_owned(), true)])
        ]
    );
    assert_eq!(document.previous_unavailable, ["base"]);
}

#[tokio::test]
async fn a_git_base_on_a_git_base_builds() {
    let fixture = Fixture::new();
    write_project(
        &fixture.repo.path().join("agents/core"),
        "core",
        "",
        &["core-skill"],
    );
    fixture.repo.commit_all("core");
    fixture.repo.git(&["tag", "core-v1"]);
    let reviewer = fixture.repo.path().join("agents/reviewer");
    write_project(
        &reviewer,
        "reviewer",
        &git_base(&fixture, "agents/core", "tag = \"core-v1\""),
        &[],
    );
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, reviewer),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect("the reviewer is locked");
    fixture.repo.commit_all("reviewer");
    fixture.repo.git(&["tag", "reviewer-v2"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v2\""),
        &[],
    );

    fixture.lock(LockMode::Sync).await.expect("locked");
    let package = built(&fixture, NetworkMode::Offline).await.expect("built");

    assert_eq!(skills(&package), ["core-skill"]);
    let instructions = package
        .tree()
        .file("instructions.md")
        .expect("instructions");
    assert_eq!(
        instructions.contents(),
        b"core rules.\n\nreviewer rules.\n\nmine rules.\n"
    );
}

/// A Git base whose committed lockfile an older Pandra wrote is stale, and its author's to lock.
#[tokio::test]
async fn a_git_base_with_an_older_lockfile_is_its_author_s() {
    let fixture = Fixture::new();
    let base = fixture.repo.path().join("agents/reviewer");
    write_project(&base, "reviewer", &fixture.tdd_skill("tag = \"v1\""), &[]);
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, base.clone()),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect("the base is locked");
    let lockfile = fs::read_to_string(base.join("pandra.lock")).expect("the base's lockfile");
    fs::write(
        base.join("pandra.lock"),
        lockfile.replacen("version = 1\n", "version = 0\n", 1),
    )
    .expect("an older lockfile");
    fixture.repo.commit_all("reviewer");
    fixture.repo.git(&["tag", "reviewer-v1"]);
    fixture.define(&git_base(
        &fixture,
        "agents/reviewer",
        "tag = \"reviewer-v1\"",
    ));

    let error = fixture
        .lock_in(
            &fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "cold")),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect_err("the base's lockfile is stale");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::LockfileStale);
    let codes: Vec<IssueCode> = object.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::LockfileVersionOlder]);
    assert!(
        object.message.ends_with(
            "pandra.lock was written by an older Pandra (version 0; this Pandra writes 1); the project's author has to update pandra.lock"
        ),
        "{}",
        object.message
    );
    assert_eq!(object.remediation, []);
}

#[tokio::test]
async fn lock_finds_a_cycle_through_the_project() {
    let fixture = Fixture::new();
    write_project(
        &fixture.root.path().join("base"),
        "reviewer",
        "\n[base]\npath = \"../project\"\n",
        &[],
    );
    write_project(
        &fixture.project(),
        "mine",
        &format!(
            "{}\n[base]\npath = \"../base\"\n",
            fixture.tdd_skill("tag = \"v1\"")
        ),
        &[],
    );

    let error = fixture.lock(LockMode::Sync).await.expect_err("a cycle");

    assert_eq!(error.code(), ErrorCode::BaseCycle);
}

#[tokio::test]
async fn lock_pins_an_oci_base() {
    let fixture = Fixture::new();
    let (registry, reference) = reviewer_in_registry(&fixture).await;
    write_project(
        &fixture.project(),
        "mine",
        &format!("\n[base]\noci = \"{reference}\"\n"),
        &[],
    );

    fixture.lock(LockMode::Sync).await.expect("locked");

    let lockfile = fixture.lockfile();
    assert!(
        lockfile.contains(&format!("oci = \"{reference}\"")),
        "{lockfile}"
    );
    assert!(!lockfile.contains("revision"), "{lockfile}");
    let package = built(&fixture, NetworkMode::Offline).await.expect("built");
    let base = package.manifest().provenance.clone().and_then(|p| p.base);
    assert_eq!(
        base.map(|base| base.uri),
        Some(format!("oci://{}/acme/reviewer", registry.host()))
    );
}

#[tokio::test]
async fn an_unreadable_locked_oci_base_is_downloaded_again() {
    let fixture = Fixture::new();
    let (registry, reference) = reviewer_in_registry(&fixture).await;
    write_project(
        &fixture.project(),
        "mine",
        &format!("\n[base]\noci = \"{reference}\"\n"),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    let digest = locked_digest(&fixture);
    make_unreadable(&fixture.context(NetworkMode::Online), &digest);
    let seen = registry.request_count();

    let error = built(&fixture, NetworkMode::Online)
        .await
        .expect_err("the registry serves the same digest")
        .to_error_object();

    let manifest = registry
        .registry
        .manifest("acme/reviewer", "1.2.0")
        .expect("the base's manifest");
    let manifest = parse_manifest(&manifest).expect("a package manifest");
    let requests = registry.requests_after(seen);
    for blob in [manifest.config.digest, manifest.layer.digest] {
        let request = format!("GET /v2/acme/reviewer/blobs/{blob}");
        assert!(requests.contains(&request), "{request} in {requests:?}");
    }
    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(error.remediation, []);
}

#[tokio::test]
async fn a_missing_excluded_name_fails_the_lock() {
    let fixture = Fixture::new();
    write_project(
        &fixture.root.path().join("base"),
        "reviewer",
        "",
        &["triage"],
    );
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\nexclude-skills = [\"nope\"]\n",
        &[],
    );

    let error = fixture
        .lock(LockMode::Sync)
        .await
        .expect_err("no such skill");

    let codes: Vec<IssueCode> = error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::ExcludedNotFound]);
    assert!(!fixture.project().join("pandra.lock").exists());
}

/// The method identifier of the base's server `docs` in `document`.
fn docs_method(document: &LockDocument) -> String {
    document
        .base
        .as_ref()
        .and_then(|base| {
            base.servers
                .iter()
                .find(|server| server.server.name == "docs")
        })
        .expect("the base brings docs")
        .server
        .method
        .clone()
}
