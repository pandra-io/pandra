//! Approving packages: `agent trust`, `agent untrust`, and the approval blockers that `agent list`
//! and every preflight share, against real directories with a fixed clock.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pandra_config::ConfigRead;
use pandra_fs::{Clock, StoreLock};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Context, InitRequest, LoadRequest, LockfileMode,
    MemberLayers, OpError, PromptChoice, RunRequest, StoredAgent, TrustRequest, UntrustRequest,
    agent_load, agent_ls, agent_rm, agent_trust, agent_untrust, approval_question, approve_shown,
    build, dry_run, init, readiness, untrust_step,
};
use pandra_package::{Digest, ServerIdentity, read_package_file};
use pandra_protocol::{
    ApprovalEntry, ApprovalKind, ErrorCode, Identity, IssueCode, LocalName, RemovedReference,
    Timestamp, TrustDocument,
};
use pandra_state::{
    ApprovalRecord, ApprovalSubject, Approvals, Force, NoPackageUsers, RecordedFetch, RemoteRef,
    Store,
};
use pandra_test_support::{HarnessFixture, Scenario, TempDir, hermetic_env};

use crate::common::block_on;
use crate::common::runs::request;
use crate::common::write_package;

mod bundle;
mod hooks;
mod older;

/// 2026-11-10T12:00:00Z.
const NOW_SECONDS: u64 = 1_794_312_000;

#[derive(Debug)]
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECONDS)
    }
}

fn context_with(temp: &TempDir, dir: &Path, extra: &[(&str, &str)]) -> Context {
    ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .var("PATH", temp.path().join("bin"))
        .vars(extra.iter().copied())
        .clock(Arc::new(FixedClock))
        .build()
        .expect("HOME is set")
}

fn context(temp: &TempDir, dir: &Path) -> Context {
    context_with(temp, dir, &[])
}

/// A project named `reviewer` made by `pandra init`, with `tables` added to its `pandra.toml`,
/// and the fake harness installed.
fn project(temp: &TempDir, tables: &str) -> PathBuf {
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = temp.path().join("reviewer");
    fs::create_dir(&dir).expect("create the project directory");
    block_on(init(&context(temp, &dir), InitRequest::default())).expect("init");
    let definition = dir.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(tables);
    fs::write(&definition, text).expect("write pandra.toml");
    dir
}

fn name(text: &str) -> LocalName {
    LocalName::try_new(text).expect("a valid name")
}

fn build_to(cx: &Context, output: BuildOutput) {
    block_on(build(
        cx,
        BuildRequest {
            project: None,
            output,
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build");
}

/// Writes `reviewer.agent.tar` in the project and loads it as `copy`.
fn load_copy(cx: &Context) -> Digest {
    build_to(cx, BuildOutput::File("reviewer.agent.tar".into()));
    load(cx, "reviewer.agent.tar", "copy")
}

/// Loads the package file `file` of the project as `as_name`.
fn load(cx: &Context, file: &str, as_name: &str) -> Digest {
    block_on(agent_load(
        cx,
        LoadRequest {
            file: file.into(),
            name: Some(name(as_name)),
        },
    ))
    .expect("load")
    .package
    .package_digest
}

fn trust(cx: &Context, reference: &str) -> Result<TrustDocument, OpError> {
    block_on(agent_trust(
        cx,
        TrustRequest {
            reference: reference.to_owned(),
        },
    ))
}

fn untrust(cx: &Context, reference: &str) -> Result<Option<String>, OpError> {
    block_on(agent_untrust(
        cx,
        UntrustRequest {
            reference: reference.to_owned(),
        },
    ))
    .map(|document| document.removed.map(|entry| entry.subject))
}

fn with_lock<T>(cx: &Context, act: impl FnOnce(&StoreLock<'_>) -> T) -> T {
    let store = Store::open(cx.dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    act(&lock)
}

/// Writes an approval of `subject` at `approved` whose servers are `servers`.
fn approve_by_hand(
    cx: &Context,
    subject: ApprovalSubject,
    approved: Digest,
    servers: BTreeMap<pandra_package::ServerName, pandra_package::Destination>,
) {
    let record = ApprovalRecord {
        subject,
        approved_digest: approved,
        servers,
        tools: BTreeMap::new(),
        hooks: Vec::new(),
        hook_dirs: BTreeMap::new(),
        approved_at: Timestamp::from_system_time(FixedClock.now()),
    };
    with_lock(cx, |lock| {
        Approvals::open(cx.dirs())
            .expect("approvals")
            .put(lock, &record)
            .expect("put");
    });
}

/// Stores the package of the file `file` in `dir` without a name and installs it under `identity`
/// and `reference`, the first reference of `identity`.
fn store_remote(
    cx: &Context,
    dir: &Path,
    file: &str,
    identity: &Identity,
    reference: RemoteRef,
) -> Digest {
    let (digest, replaced) = install_remote(cx, dir, file, identity, reference);
    assert!(!replaced, "a first fetch releases nothing");
    digest
}

/// [`store_remote`] for a later reference of `identity`, which replaces the installed one.
fn replace_remote(
    cx: &Context,
    dir: &Path,
    file: &str,
    identity: &Identity,
    reference: RemoteRef,
) -> Digest {
    let (digest, replaced) = install_remote(cx, dir, file, identity, reference);
    assert!(replaced, "a later reference replaces the installed one");
    digest
}

/// Stores the package of the file `file` in `dir` and installs it under `identity` and
/// `reference`, with whether that released the reference installed before.
fn install_remote(
    cx: &Context,
    dir: &Path,
    file: &str,
    identity: &Identity,
    reference: RemoteRef,
) -> (Digest, bool) {
    let file = fs::read(dir.join(file)).expect("read the package file");
    let package = read_package_file(&file, &pandra_package::Limits::default())
        .expect("a package file")
        .package;
    let store = Store::open(cx.dirs()).expect("store");
    with_lock(cx, |lock| {
        let staged = store.stage(&package).expect("stage");
        let digest = *store.publish(lock, staged).expect("publish").digest();
        let fetch = RecordedFetch {
            name: Some(package.manifest().name.clone()),
            holder: pandra_state::FetchHolder::Installed,
            identity: identity.clone(),
            reference,
            digest,
            commit: None,
            now: Timestamp::from_system_time(FixedClock.now()),
            registry_names: BTreeMap::new(),
        };
        let replaced = store
            .record_fetch(lock, &fetch, &NoPackageUsers)
            .expect("record")
            .1
            .is_some();
        (digest, replaced)
    })
}

fn oci() -> Identity {
    Identity::Oci("ghcr.io/acme/reviewer".to_owned())
}

fn oci_named(path: &str) -> Identity {
    Identity::Oci(format!("ghcr.io/acme/{path}"))
}

fn remove(cx: &Context, reference: &str, force: Force) -> Result<Vec<RemovedReference>, OpError> {
    block_on(agent_rm(
        cx,
        AgentRemoveRequest {
            references: vec![reference.to_owned()],
            force,
        },
    ))
    .map(|document| document.removed)
}

fn approved(cx: &Context, subject: &ApprovalSubject) -> Option<ApprovalRecord> {
    Approvals::read_only(cx.dirs())
        .get(subject)
        .expect("read the approval")
}

/// Builds the project again, after its instructions change, into `other.agent.tar`: a second
/// package.
fn build_other(cx: &Context, dir: &Path) {
    fs::write(dir.join("instructions.md"), "Be thorough.\n").expect("edit the instructions");
    build_to(cx, BuildOutput::File("other.agent.tar".into()));
}

#[test]
fn trust_writes_a_digest_record_for_loaded_packages() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    // The load comes first, since a load renames every name its digest has.
    let digest = load_copy(&cx);
    build_to(
        &cx,
        BuildOutput::Store {
            name: Some(name("reviewer")),
        },
    );

    let document = trust(&cx, "copy").expect("trust");
    assert_eq!(document.approved.kind, ApprovalKind::Digest);
    assert_eq!(document.approved.subject, digest.to_string());
    assert_eq!(
        document.approved.approved_at.map(|at| at.to_string()),
        Some("2026-11-10T12:00:00Z".to_owned())
    );
    let copy = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents
        .into_iter()
        .find(|entry| entry.agent == "copy")
        .expect("listed");
    assert!(copy.ready, "{:?}", copy.blockers);

    let file = dir.join("reviewer.agent.tar");
    let canonical = fs::canonicalize(&file).expect("canonical");
    let document = trust(&cx, "./reviewer.agent.tar").expect("trust the file");
    assert_eq!(document.approved.kind, ApprovalKind::Digest);
    assert_eq!(document.summary.source, canonical.to_str().expect("UTF-8"));

    let error = trust(&cx, "reviewer").expect_err("a built name");
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert!(
        error
            .to_error_object()
            .message
            .contains("needs no approval"),
        "{error:?}"
    );
}

/// The removal step is printed only while it removes the approval just given: a package file
/// replaced since names another digest, so it has none.
#[test]
fn the_removal_step_names_only_the_approval_given() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let document = trust(&cx, "./reviewer.agent.tar").expect("trust the file");
    let step = untrust_step(&cx, &document.approved, "./reviewer.agent.tar").expect("a step");
    assert_eq!(step.args()[..3], ["pandra", "agent", "untrust"]);

    fs::write(dir.join("instructions.md"), "Be thorough.\n").expect("edit the instructions");
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    assert_eq!(
        untrust_step(&cx, &document.approved, "./reviewer.agent.tar"),
        None
    );
}

/// A local name pinned to a digest names that digest's approval, as `sha256:<hex>` does: the
/// step a run prints for it still removes that approval after the name moves to another package.
#[test]
fn untrust_of_a_pinned_name_removes_that_digest() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    let first = load_copy(&cx);
    trust(&cx, "copy").expect("trust the first");
    fs::write(dir.join("instructions.md"), "Be thorough.\n").expect("edit the instructions");
    let second = load_copy(&cx);
    trust(&cx, "copy").expect("trust the second");

    assert_eq!(
        untrust(&cx, &format!("copy@{first}")).expect("untrust the pin"),
        Some(first.to_string())
    );
    let approvals = Approvals::read_only(cx.dirs());
    assert!(
        approvals
            .get(&ApprovalSubject::Digest(second))
            .expect("read")
            .is_some(),
        "the second approval stays"
    );
}

#[test]
fn untrust_follows_c12_23() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    let digest = Digest::sha256(b"approved");

    let source = ApprovalSubject::Source(oci());
    approve_by_hand(&cx, source.clone(), digest, BTreeMap::new());
    assert_eq!(
        untrust(&cx, "ghcr.io/acme/reviewer").expect("untrust"),
        Some("ghcr.io/acme/reviewer".to_owned())
    );
    let error = untrust(&cx, "ghcr.io/acme/reviewer").expect_err("nothing left");
    assert_eq!(error.code(), ErrorCode::ApprovalNotFound);
    assert_eq!(error.exit_code(), 1);

    approve_by_hand(&cx, source, digest, BTreeMap::new());
    assert_eq!(
        untrust(&cx, "ghcr.io/acme/reviewer:1.2.0").expect("a tag names the source"),
        Some("ghcr.io/acme/reviewer".to_owned())
    );
    let git = Identity::Git("github.com/acme/agents//reviewer".to_owned());
    approve_by_hand(&cx, ApprovalSubject::Source(git), digest, BTreeMap::new());
    assert_eq!(
        untrust(&cx, "github.com/acme/agents/reviewer@v1").expect("a Git source"),
        Some("github.com/acme/agents/reviewer".to_owned())
    );

    // A digest names the approval of that digest, without the store: never a source's, also
    // when several identities hold it.
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let remote = store_remote(
        &cx,
        &dir,
        "reviewer.agent.tar",
        &oci(),
        RemoteRef::Tag("1.2.0".to_owned()),
    );
    approve_by_hand(&cx, ApprovalSubject::Source(oci()), remote, BTreeMap::new());
    let error = untrust(&cx, &remote.to_string()).expect_err("no approval of the digest");
    assert_eq!(error.code(), ErrorCode::ApprovalNotFound);
    let loaded = load_copy(&cx);
    assert_eq!(loaded, remote, "the same package file");
    trust(&cx, "copy").expect("trust the loaded copy");
    assert_eq!(
        untrust(&cx, &remote.to_string()).expect("two identities hold it"),
        Some(remote.to_string())
    );
    let approvals = Approvals::read_only(cx.dirs());
    assert!(
        approvals
            .get(&ApprovalSubject::Source(oci()))
            .expect("read")
            .is_some(),
        "the source's approval stays"
    );

    build_to(
        &cx,
        BuildOutput::Store {
            name: Some(name("reviewer")),
        },
    );
    let error = untrust(&cx, "reviewer").expect_err("a built name");
    assert_eq!(error.code(), ErrorCode::UsageError);
    trust(&cx, "copy").expect("trust");
    assert_eq!(
        untrust(&cx, "copy").expect("a loaded name"),
        Some(loaded.to_string())
    );

    // A digest no identity holds any more, a package file, and a project directory.
    let gone = Digest::sha256(b"gone");
    approve_by_hand(&cx, ApprovalSubject::Digest(gone), gone, BTreeMap::new());
    assert_eq!(
        untrust(&cx, &gone.to_string()).expect("an orphan digest"),
        Some(gone.to_string())
    );
    trust(&cx, "./reviewer.agent.tar").expect("trust the file");
    assert_eq!(
        untrust(&cx, "./reviewer.agent.tar").expect("a package file"),
        Some(loaded.to_string())
    );
    // A package file that is gone points at its digest, which the printed step takes.
    trust(&cx, "./reviewer.agent.tar").expect("trust the file again");
    fs::remove_file(dir.join("reviewer.agent.tar")).expect("remove the file");
    let error = untrust(&cx, "./reviewer.agent.tar")
        .expect_err("a gone file")
        .to_error_object();
    let step = &error.remediation[0];
    assert_eq!(
        (step.command.as_deref(), step.needs_user),
        (Some("pandra agent untrust sha256:DIGEST"), false),
        "{error:?}"
    );
    let printed = step.command.as_deref().expect("a command");
    let digest_hex = loaded.to_string();
    let filled = printed.replace("sha256:DIGEST", &digest_hex);
    assert_eq!(
        untrust(&cx, &filled["pandra agent untrust ".len()..]).expect("the step runs"),
        Some(loaded.to_string())
    );
    let error = untrust(&cx, ".").expect_err("a project");
    assert_eq!(error.code(), ErrorCode::UsageError);
}

#[test]
fn nested_runs_cannot_approve() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let top = context(&temp, &dir);
    let loaded = load_copy(&top);
    let nested = context_with(&temp, &dir, &[("PANDRA_RUN_ID", "run-x")]);

    let error = trust(&nested, "copy").expect_err("nested");
    assert_eq!(error.code(), ErrorCode::NestedRefused);
    // The user's step names a package file by its absolute path, for their own shell.
    let error = trust(&nested, "./reviewer.agent.tar").expect_err("nested file");
    assert_eq!(
        error.to_error_object().remediation[0].command.as_deref(),
        Some(
            format!(
                "pandra agent trust {}",
                dir.join("./reviewer.agent.tar").display()
            )
            .as_str()
        )
    );
    let subject = ApprovalSubject::Digest(loaded);
    let approvals = Approvals::read_only(top.dirs());
    assert_eq!(approvals.get(&subject).expect("read"), None);

    trust(&top, "copy").expect("trust at the top level");
    assert_eq!(
        untrust(&nested, "copy").expect("untrust works nested"),
        Some(loaded.to_string())
    );
}

#[test]
fn readiness_reports_approval_blockers() {
    let temp = TempDir::new();
    let dir = project(
        &temp,
        "\n[mcp-servers.notes]\nurl = \"https://notes.example/mcp\"\n",
    );
    let cx = context(&temp, &dir);
    let loaded = load_copy(&cx);

    let copy = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents
        .into_iter()
        .find(|entry| entry.agent == "copy")
        .expect("listed");
    let codes: Vec<IssueCode> = copy.blockers.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PackageNotApproved]);
    assert!(
        copy.blockers[0]
            .message
            .starts_with(&format!("copy@{loaded}")),
        "{}",
        copy.blockers[0].message
    );

    let remote = store_remote(
        &cx,
        &dir,
        "reviewer.agent.tar",
        &oci(),
        RemoteRef::Tag("1.2.0".to_owned()),
    );
    let store = Store::open(cx.dirs()).expect("store");
    let package = store.package(&remote).expect("look up").expect("stored");
    let manifest = package.manifest().expect("manifest");
    let agent = StoredAgent {
        identity: oci(),
        reference: format!("ghcr.io/acme/reviewer@{remote}"),
        package,
        held_by: pandra_state::HeldBy::Installed,
    };
    let older = Digest::sha256(b"older");
    approve_by_hand(&cx, ApprovalSubject::Source(oci()), older, BTreeMap::new());
    let changed = readiness(
        &cx,
        &agent,
        None,
        &ConfigRead::Missing,
        MemberLayers::default(),
    );
    let codes: Vec<IssueCode> = changed.blockers.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PackageChanged]);
    let details = changed.blockers[0].details.as_ref().expect("details");
    assert_eq!(details["changes"][0]["kind"], "server_added");

    let servers = manifest
        .mcp_servers
        .iter()
        .map(|(name, server)| {
            let method = server.select(None).expect("a default");
            (name.clone(), ServerIdentity::of(method).destination())
        })
        .collect();
    approve_by_hand(&cx, ApprovalSubject::Source(oci()), older, servers);
    let covered = readiness(
        &cx,
        &agent,
        None,
        &ConfigRead::Missing,
        MemberLayers::default(),
    );
    assert!(
        covered.blockers.iter().all(|issue| !matches!(
            issue.code,
            IssueCode::PackageNotApproved | IssueCode::PackageChanged
        )),
        "{:?}",
        covered.blockers
    );
}

/// The names in `dir` and below it, so a test sees whether anything was created.
fn tree(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            found.push(path.display().to_string());
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn a_dry_run_reports_the_approval_and_creates_nothing() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    let loaded = load_copy(&cx);
    let data = cx.dirs().data_dir().to_path_buf();
    let before = tree(&data);

    let document = dry_run(
        &cx,
        RunRequest {
            reference: "copy".to_owned(),
            prompt: PromptChoice::Text("Review it.".to_owned()),
            ..request()
        },
    )
    .await
    .expect("a plan");

    let problem = document
        .problems
        .iter()
        .find(|problem| problem.issue.code == IssueCode::PackageNotApproved)
        .expect("the approval is a problem");
    let steps: Vec<String> = problem
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        steps,
        [
            format!("pandra agent inspect copy@{loaded}"),
            format!("pandra agent trust copy@{loaded}"),
        ]
    );
    assert_eq!(tree(&data), before, "nothing was created");
}

#[test]
fn a_changed_namespaced_skill_is_named_under_its_namespace() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    write_package(
        &dir.join("reviewer.agent.tar"),
        &serde_json::json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"superpowers": ["brainstorming"]},
            "skills": ["brainstorming", "review"],
        }),
        &[
            (
                "skills/brainstorming/SKILL.md",
                "---\nname: brainstorming\ndescription: d\nallowed-tools: Bash(git diff:*)\n---\n",
            ),
            (
                "skills/review/SKILL.md",
                "---\nname: review\ndescription: d\n---\n",
            ),
        ],
    );
    let remote = store_remote(
        &cx,
        &dir,
        "reviewer.agent.tar",
        &oci(),
        RemoteRef::Tag("1.2.0".to_owned()),
    );
    let store = Store::open(cx.dirs()).expect("store");
    let package = store.package(&remote).expect("look up").expect("stored");
    let agent = StoredAgent {
        identity: oci(),
        reference: format!("ghcr.io/acme/reviewer@{remote}"),
        package,
        held_by: pandra_state::HeldBy::Installed,
    };
    // An approved revision whose skills pre-approved no tool.
    approve_by_hand(
        &cx,
        ApprovalSubject::Source(oci()),
        Digest::sha256(b"older"),
        BTreeMap::new(),
    );

    let ready = readiness(
        &cx,
        &agent,
        None,
        &ConfigRead::Missing,
        MemberLayers::default(),
    );

    let codes: Vec<IssueCode> = ready.blockers.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PackageChanged]);
    assert!(
        ready.blockers[0].message.contains(
            "this update lets skill superpowers:brainstorming run Bash(git diff:*) without asking"
        ),
        "{}",
        ready.blockers[0].message
    );
}

#[test]
fn the_approval_step_is_quoted_for_a_shell() {
    // A repository's Git URL may hold shell syntax, which the step must not run when pasted.
    let pinned = format!("https://example.test/a$(id).git@{}", "a".repeat(40));
    let summary = pandra_protocol::ApprovalSummary {
        name: "x".to_owned(),
        version: None,
        source: pinned.clone(),
        package_digest: pandra_package::Digest::sha256(b"x"),
        description: None,
        skills: Vec::new(),
        removed: Vec::new(),
        hooks: Vec::new(),
        servers: Vec::new(),
        secrets: Vec::new(),
    };
    let detail = pandra_protocol::ApprovalDetail {
        state: pandra_protocol::ApprovalState::NotApproved,
        approved_digest: None,
        approved_at: None,
        changes: Vec::new(),
    };

    let text = pandra_ops::approval_text(
        &detail,
        &pinned,
        &pandra_ops::SkillNamespaces::from_summary(&summary),
        pandra_ops::Invocation::TopLevel,
        pandra_ops::Coloring::Off,
    );

    assert!(
        text.ends_with(&format!(
            "    pandra agent trust 'https://example.test/a$(id).git@{}'",
            "a".repeat(40)
        )),
        "{text}"
    );
}

#[test]
fn a_source_s_approval_goes_with_its_last_reference() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let tag = RemoteRef::Tag("1.2.0".to_owned());
    let a = store_remote(&cx, &dir, "reviewer.agent.tar", &oci(), tag);
    approve_by_hand(&cx, ApprovalSubject::Source(oci()), a, BTreeMap::new());

    let last = remove(&cx, "ghcr.io/acme/reviewer:1.2.0", Force::No).expect("remove 1.2.0");
    assert_eq!(
        last.iter()
            .map(|removed| removed.approval_removed.clone())
            .collect::<Vec<_>>(),
        [Some(ApprovalEntry {
            subject: "ghcr.io/acme/reviewer".to_owned(),
            kind: ApprovalKind::Source,
            approved_digest: Some(a),
            approved_at: Some("2026-11-10T12:00:00Z".parse().expect("a timestamp")),
        })]
    );
    assert_eq!(approved(&cx, &ApprovalSubject::Source(oci())), None);
}

#[test]
fn a_pinned_removal_takes_each_approval_its_holders_were_the_last_to_show() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let tag = |tag: &str| RemoteRef::Tag(tag.to_owned());
    let a = store_remote(&cx, &dir, "reviewer.agent.tar", &oci(), tag("1.2.0"));
    let file = "reviewer.agent.tar";
    store_remote(&cx, &dir, file, &oci(), RemoteRef::PinnedDigest(a));
    for path in ["other", "second", "unapproved"] {
        store_remote(&cx, &dir, file, &oci_named(path), tag("1.0.0"));
    }
    load(&cx, file, "copy");
    build_other(&cx, &dir);
    let other = oci_named("other");
    store_remote(&cx, &dir, "other.agent.tar", &other, tag("2.0.0"));
    for identity in [oci(), other.clone(), oci_named("second")] {
        approve_by_hand(&cx, ApprovalSubject::Source(identity), a, BTreeMap::new());
    }
    trust(&cx, "copy").expect("trust the loaded name");

    let removed = remove(&cx, &a.to_string(), Force::Yes).expect("remove the package");

    let pinned = format!("ghcr.io/acme/reviewer@{a}");
    let digest = a.to_string();
    assert_eq!(
        removed
            .iter()
            .map(|removed| (
                removed.reference.as_str(),
                removed
                    .approval_removed
                    .as_ref()
                    .map(|entry| entry.subject.as_str())
            ))
            .collect::<Vec<_>>(),
        [
            (pinned.as_str(), Some("ghcr.io/acme/reviewer")),
            ("ghcr.io/acme/second:1.0.0", Some("ghcr.io/acme/second")),
            ("ghcr.io/acme/unapproved:1.0.0", None),
            ("copy", Some(digest.as_str())),
        ]
    );
    assert_eq!(approved(&cx, &ApprovalSubject::Source(oci())), None);
    let second = ApprovalSubject::Source(oci_named("second"));
    assert_eq!(approved(&cx, &second), None);
    assert_eq!(approved(&cx, &ApprovalSubject::Digest(a)), None);
    assert!(approved(&cx, &ApprovalSubject::Source(other)).is_some());
}

#[test]
fn a_damaged_approval_record_does_not_stop_the_next() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let tag = RemoteRef::Tag("1.0.0".to_owned());
    let other = oci_named("other");
    let a = store_remote(&cx, &dir, "reviewer.agent.tar", &other, tag);
    let tag = RemoteRef::Tag("1.2.0".to_owned());
    store_remote(&cx, &dir, "reviewer.agent.tar", &oci(), tag);
    approve_by_hand(&cx, ApprovalSubject::Source(other), a, BTreeMap::new());
    let sources = temp
        .path()
        .join("home/.local/share/pandra/approvals/sources");
    let [damaged]: [String; 1] = tree(&sources).try_into().expect("one record");
    let damaged = PathBuf::from(damaged);
    approve_by_hand(&cx, ApprovalSubject::Source(oci()), a, BTreeMap::new());
    fs::write(&damaged, "not json").expect("damage the record");

    let error = remove(&cx, &a.to_string(), Force::Yes).expect_err("a damaged record");

    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    let message = error.to_string();
    let path = damaged.to_str().expect("a UTF-8 path");
    assert!(
        message.contains(path),
        "names the damaged record: {message}"
    );
    let details = error.to_error_object().details.expect("details");
    let removed: Vec<RemovedReference> =
        serde_json::from_value(details["removed"].clone()).expect("removed references");
    assert_eq!(
        removed
            .iter()
            .map(|removed| (
                removed.reference.as_str(),
                removed
                    .approval_removed
                    .as_ref()
                    .map(|entry| entry.subject.as_str())
            ))
            .collect::<Vec<_>>(),
        [
            ("ghcr.io/acme/other:1.0.0", None),
            ("ghcr.io/acme/reviewer:1.2.0", Some("ghcr.io/acme/reviewer")),
        ]
    );
    assert_eq!(approved(&cx, &ApprovalSubject::Source(oci())), None);
    assert!(damaged.is_file(), "the damaged record stays");
}

#[test]
fn a_digest_approval_goes_with_the_loaded_name() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    let a = load_copy(&cx);
    build_to(
        &cx,
        BuildOutput::Store {
            name: Some(name("reviewer")),
        },
    );
    let held: Vec<Identity> = Store::open(cx.dirs())
        .expect("store")
        .identities(&a)
        .expect("identities");
    assert_eq!(held.len(), 2, "copy and reviewer hold one digest: {held:?}");
    trust(&cx, "copy").expect("trust the loaded name");
    let approval = |removed: Vec<RemovedReference>| {
        removed
            .into_iter()
            .map(|removed| {
                removed
                    .approval_removed
                    .map(|entry| (entry.kind, entry.subject))
            })
            .collect::<Vec<_>>()
    };

    // The built name never took the approval.
    let built = remove(&cx, "reviewer", Force::No).expect("remove reviewer");
    assert_eq!(approval(built), [None]);
    assert!(approved(&cx, &ApprovalSubject::Digest(a)).is_some());

    let copy = remove(&cx, "copy", Force::No).expect("remove copy");
    assert_eq!(
        approval(copy),
        [Some((ApprovalKind::Digest, a.to_string()))]
    );
    assert_eq!(approved(&cx, &ApprovalSubject::Digest(a)), None);
}

/// A remote reference pinned to the package removes every local name of it too, so the last
/// loaded name's removal takes the digest's approval.
#[test]
fn a_pinned_remote_reference_takes_the_approval_of_the_last_loaded_name() {
    type Pin = fn(Digest) -> (RemoteRef, String);
    let by_digest: Pin = |a| {
        (
            RemoteRef::PinnedDigest(a),
            format!("ghcr.io/acme/reviewer@{a}"),
        )
    };
    let by_commit: Pin = |_| {
        let commit = "c".repeat(40);
        let reference = format!("https://git.example.com/acme/agents.git//r@{commit}");
        (RemoteRef::PinnedCommit(commit), reference)
    };
    let git = Identity::Git("https://git.example.com/acme/agents.git//r".to_owned());
    for (row, identity, pinned) in [
        ("an OCI digest", oci(), by_digest),
        ("a Git commit", git, by_commit),
    ] {
        let temp = TempDir::new();
        let dir = project(&temp, "");
        let cx = context(&temp, &dir);
        let a = load_copy(&cx);
        let (pin, reference) = pinned(a);
        store_remote(&cx, &dir, "reviewer.agent.tar", &identity, pin);
        trust(&cx, "copy").expect("trust the loaded name");

        let removed = remove(&cx, &reference, Force::Yes).expect(row);

        let digest = a.to_string();
        assert_eq!(
            removed
                .iter()
                .map(|removed| (
                    removed.reference.as_str(),
                    removed
                        .approval_removed
                        .as_ref()
                        .map(|entry| entry.subject.as_str())
                ))
                .collect::<Vec<_>>(),
            [(reference.as_str(), None), ("copy", Some(digest.as_str()))],
            "{row}"
        );
        assert_eq!(approved(&cx, &ApprovalSubject::Digest(a)), None, "{row}");
    }
}

#[test]
fn approve_shown_refuses_a_package_file_replaced_since_the_question() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let question =
        block_on(approval_question(&cx, "./reviewer.agent.tar".to_owned())).expect("the question");
    let shown = ApprovalSubject::Digest(question.digest);
    // Another build takes the file's place before the answer.
    build_other(&cx, &dir);
    fs::rename(dir.join("other.agent.tar"), dir.join("reviewer.agent.tar")).expect("replace");

    let error = block_on(approve_shown(&cx, &question)).expect_err("replaced");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
    let replaced =
        block_on(approval_question(&cx, "./reviewer.agent.tar".to_owned())).expect("the question");
    assert!(approved(&cx, &shown).is_none());
    assert!(
        approved(&cx, &ApprovalSubject::Digest(replaced.digest)).is_none(),
        "nothing approved"
    );
    block_on(approve_shown(&cx, &replaced)).expect("the package shown is approved");
    assert!(approved(&cx, &ApprovalSubject::Digest(replaced.digest)).is_some());
}
