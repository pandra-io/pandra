//! Listing, inspecting, removing, and saving stored agents, against real directories with a
//! fixed clock.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::block_on;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Context, ContextOptions, InitRequest,
    InspectForm, InspectRequest, LoadRequest, LockfileMode, OpError, SaveRequest, agent_inspect,
    agent_load, agent_ls, agent_rm, agent_save, build, init,
};
use pandra_package::{Limits, read_package_file};
use pandra_protocol::{
    AgentEntry, BuildDocument, ErrorCode, Identity, IssueCode, LocalName, OriginKind,
    RemovedReference,
};
use pandra_state::{Force, NoPackageUsers, RecordedFetch, RemoteRef, Store};
use pandra_test_support::{HarnessFixture, Scenario, TempDir, hermetic_env};

fn home(temp: &TempDir) -> PathBuf {
    temp.path().join("home")
}

/// The only directory on the `PATH` of the contexts of these tests.
fn harness_dir(temp: &TempDir) -> PathBuf {
    temp.path().join("bin")
}

/// Puts the fake harness on the `PATH` of the contexts, as an installed Claude Code.
fn install_harness(temp: &TempDir) {
    fs::create_dir_all(harness_dir(temp)).expect("create the harness directory");
    HarnessFixture::install(
        &harness_dir(temp),
        &Scenario {
            version: "2.1.285 (Claude Code)".to_owned(),
            steps: Vec::new(),
        },
    );
}

fn context_with(temp: &TempDir, dir: &Path, config_file: Option<&str>) -> Context {
    context_full(temp, dir, config_file, &[])
}

/// A context whose environment has `extra` on top of `HOME` and `PATH`.
fn context_full(
    temp: &TempDir,
    dir: &Path,
    config_file: Option<&str>,
    extra: &[(&str, &str)],
) -> Context {
    ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .var("PATH", harness_dir(temp))
        .vars(extra.iter().copied())
        .options(ContextOptions {
            config_file: config_file.map(PathBuf::from),
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set")
}

fn context(temp: &TempDir, dir: &Path) -> Context {
    context_with(temp, dir, None)
}

/// A project named `reviewer` made by `pandra init`.
fn project(temp: &TempDir) -> PathBuf {
    let dir = temp.path().join("reviewer");
    fs::create_dir(&dir).expect("create the project directory");
    block_on(init(&context(temp, &dir), InitRequest::default())).expect("init");
    dir
}

fn configure(temp: &TempDir, text: &str) {
    let dir = home(temp).join(".config").join("pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("config.toml"), text).expect("write the configuration");
}

fn local_name(name: &str) -> LocalName {
    LocalName::try_new(name).expect("a valid name")
}

fn build_to(cx: &Context, output: BuildOutput) -> BuildDocument {
    block_on(build(
        cx,
        BuildRequest {
            project: None,
            output,
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build")
}

fn build_into_store(cx: &Context, name: &str) -> BuildDocument {
    build_to(
        cx,
        BuildOutput::Store {
            name: Some(local_name(name)),
        },
    )
}

fn list(cx: &Context) -> Vec<AgentEntry> {
    block_on(agent_ls(cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents
}

/// The names in `dir`, sorted; none when it does not exist.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

fn data(temp: &TempDir) -> PathBuf {
    home(temp).join(".local").join("share").join("pandra")
}

fn stored(temp: &TempDir) -> Vec<String> {
    entries(&data(temp).join("store").join("packages").join("sha256"))
}

fn remove(
    cx: &Context,
    references: &[&str],
    force: Force,
) -> Result<Vec<RemovedReference>, OpError> {
    block_on(agent_rm(
        cx,
        AgentRemoveRequest {
            references: references
                .iter()
                .map(|&reference| reference.to_owned())
                .collect(),
            force,
        },
    ))
    .map(|document| document.removed)
}

#[test]
fn ls_lists_identities_with_pinned_references() {
    let temp = TempDir::new();
    install_harness(&temp);
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    // The load comes first, since a load renames every name its digest has.
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    block_on(agent_load(
        &cx,
        LoadRequest {
            file: "reviewer.agent.tar".into(),
            name: Some(local_name("copy")),
        },
    ))
    .expect("load");
    let built = build_into_store(&cx, "reviewer").package;

    let agents = list(&cx);
    let names: Vec<_> = agents.iter().map(|entry| entry.agent.as_str()).collect();
    assert_eq!(names, ["copy", "reviewer"]);
    for entry in &agents {
        assert_eq!(entry.package_digest, built.package_digest);
        assert_eq!(
            entry.reference,
            format!("{}@{}", entry.agent, built.package_digest)
        );
        assert_eq!(entry.harness.as_deref(), Some("claude-code"));
    }
    let [copy, reviewer] = agents.as_slice() else {
        panic!("two agents");
    };
    assert!(reviewer.ready);
    assert_eq!(reviewer.blockers, []);
    assert!(!copy.ready);
    let codes: Vec<_> = copy.blockers.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PackageNotApproved]);
}

#[test]
fn invalid_configuration_makes_agents_unready() {
    let temp = TempDir::new();
    install_harness(&temp);
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    build_into_store(&cx, "reviewer");

    // The configuration is written after the build, which refuses a name it uses.
    configure(&temp, "a = = 1\n");
    let agents = list(&cx);
    let [entry] = agents.as_slice() else {
        panic!("one agent");
    };
    assert!(!entry.ready);
    let [issue] = entry.blockers.as_slice() else {
        panic!("one blocker");
    };
    assert_eq!(issue.code, IssueCode::ConfigurationInvalid);
}

/// The blockers are the preflight's checks on local state, the declared variables included: an
/// agent that requires a variable the environment lacks is not ready, and is ready once it is
/// set, an empty value counting as a value.
#[test]
fn ls_checks_the_required_variables() {
    let temp = TempDir::new();
    install_harness(&temp);
    let dir = project(&temp);
    let file = dir.join("pandra.toml");
    let mut text = fs::read_to_string(&file).expect("read the definition");
    text.push_str("\n[env.GITHUB_TOKEN]\nrequired = true\n");
    fs::write(&file, text).expect("write the definition");
    build_into_store(&context(&temp, &dir), "reviewer");

    let agents = list(&context(&temp, &dir));
    let [entry] = agents.as_slice() else {
        panic!("one agent");
    };
    assert!(!entry.ready);
    let [issue] = entry.blockers.as_slice() else {
        panic!("one blocker: {:?}", entry.blockers);
    };
    assert_eq!(issue.code, IssueCode::EnvMissing);
    assert_eq!(
        issue.details.as_ref().map(|details| &details["name"]),
        Some(&serde_json::json!("GITHUB_TOKEN"))
    );

    let agents = list(&context_full(&temp, &dir, None, &[("GITHUB_TOKEN", "")]));
    assert!(agents[0].ready, "{:?}", agents[0].blockers);
}

#[test]
fn inspect_shows_projects_without_writing() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let built = build_to(&cx, BuildOutput::File("reviewer.agent.tar".into())).package;
    let before = entries(&data(&temp));

    let inspected = block_on(agent_inspect(
        &cx,
        InspectRequest {
            form: InspectForm::Json,
            reference: ".".into(),
        },
    ))
    .expect("inspect")
    .agent;
    assert_eq!(inspected.package_digest, built.package_digest);
    assert_eq!(inspected.manifest["name"], "reviewer");
    let canonical = fs::canonicalize(&dir).expect("canonical path");
    let canonical = canonical.to_str().expect("UTF-8");
    assert_eq!(inspected.reference, canonical);
    let [identity] = inspected.identities.as_slice() else {
        panic!("one identity");
    };
    assert_eq!(identity.agent, canonical);
    assert_eq!(identity.path.as_deref(), Some(canonical));
    assert!(identity.origin.is_none() && identity.stored_at.is_none());

    assert_eq!(entries(&data(&temp)), before);
    assert_eq!(stored(&temp), Vec::<String>::new());
    assert_eq!(entries(&data(&temp).join("tmp")), Vec::<String>::new());
}

#[test]
fn inspect_verifies_package_files_in_memory() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let built = build_to(&cx, BuildOutput::File("reviewer.agent.tar".into())).package;

    let inspect = |reference: &str| {
        block_on(agent_inspect(
            &cx,
            InspectRequest {
                form: InspectForm::Json,
                reference: reference.into(),
            },
        ))
    };
    let inspected = inspect("./reviewer.agent.tar").expect("inspect").agent;
    assert_eq!(inspected.package_digest, built.package_digest);
    assert_eq!(inspected.manifest["name"], "reviewer");
    assert_eq!(inspected.identities, []);
    assert_eq!(stored(&temp), Vec::<String>::new());

    fs::write(dir.join("bad.agent.tar"), b"not a package file").expect("write the file");
    let error = inspect("./bad.agent.tar").expect_err("not a package file");
    assert_eq!(error.code(), ErrorCode::PackageFileInvalid);

    // A stored agent shows its identities with where they came from.
    build_into_store(&cx, "reviewer");
    let stored_agent = inspect("reviewer").expect("inspect").agent;
    let [identity] = stored_agent.identities.as_slice() else {
        panic!("one identity");
    };
    assert_eq!(identity.agent, "reviewer");
    assert_eq!(identity.origin, Some(OriginKind::Build));
}

#[test]
fn rm_follows_decision_35() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let digest = build_into_store(&cx, "a")
        .package
        .package_digest
        .to_string();

    // One name: the package goes with it.
    let removed = remove(&cx, &["a"], Force::No).expect("remove");
    assert_eq!(removed.len(), 1);
    assert!(removed[0].package_deleted);
    // The package is named by its manifest, read before its files go.
    assert_eq!(
        (removed[0].name.as_str(), removed[0].version.as_deref()),
        ("reviewer", Some("0.1.0"))
    );
    assert_eq!(stored(&temp), Vec::<String>::new());

    // A name that exists and one that does not: the first is removed, the error lists the second.
    build_into_store(&cx, "a");
    let error = remove(&cx, &["a", "b"], Force::No).expect_err("b does not exist");
    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert!(error.to_string().contains('b'));
    let details = error.to_error_object().details.expect("details");
    assert_eq!(details["removed"][0]["agent"], "a");
    assert_eq!(list(&cx).len(), 0);

    // A digest with two names, a loaded and a built one, has several references unless forced,
    // which removes both, and only the last one deletes the package.
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    block_on(agent_load(
        &cx,
        LoadRequest {
            file: "reviewer.agent.tar".into(),
            name: Some(local_name("a")),
        },
    ))
    .expect("load");
    build_into_store(&cx, "b");
    let error = remove(&cx, &[&digest], Force::No).expect_err("two names");
    assert_eq!(error.code(), ErrorCode::SeveralReferences);
    assert_eq!(list(&cx).len(), 2);
    let removed = remove(&cx, &[&digest], Force::Yes).expect("remove both");
    let summary: Vec<_> = removed
        .iter()
        .map(|identity| {
            (
                identity.agent.as_str(),
                identity.name.as_str(),
                identity.version.as_deref(),
                identity.package_deleted,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("a", "reviewer", Some("0.1.0"), false),
            ("b", "reviewer", Some("0.1.0"), true)
        ]
    );
    assert_eq!(stored(&temp), Vec::<String>::new());
}

#[test]
fn rm_refusals_escape_the_references_they_name() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let digest = build_into_store(&cx, "a").package.package_digest;
    let git = "https://git.example.com/acme/agents.git//r";
    let store = Store::open(cx.dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = block_on(locks.store(|| {})).expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &digest)),
                holder: pandra_state::FetchHolder::Installed,
                identity: Identity::Git(git.to_owned()),
                reference: RemoteRef::GitRef("v\u{202e}1".to_owned()),
                digest,
                commit: Some("c".repeat(40)),
                now: "2026-11-10T09:00:00Z".parse().expect("a timestamp"),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);

    for (row, input, escaped) in [
        (
            "a ref the record does not hold",
            format!("{git}@w\u{202e}2"),
            "w\\u{202e}2",
        ),
        (
            "the bare identity lists the refs it holds",
            git.to_owned(),
            "v\\u{202e}1",
        ),
    ] {
        let error = remove(&cx, &[&input], Force::No).expect_err(row);

        let message = error.to_string();
        assert_eq!(error.code(), ErrorCode::AgentNotFound, "{row}");
        assert!(!message.contains('\u{202e}'), "{row}: {message}");
        assert!(message.contains(escaped), "{row}: {message}");
    }
}

/// A remote reference the store never held is refused as not found, though the local names
/// cannot be read: its removal reads none.
#[test]
fn rm_of_an_absent_remote_reference_reads_no_names() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    build_into_store(&cx, "a");
    fs::write(data(&temp).join("store").join("names.json"), "not json").expect("damage the names");

    let error = remove(&cx, &["ghcr.io/acme/absent:1.0"], Force::No).expect_err("not stored");

    assert_eq!(error.code(), ErrorCode::AgentNotFound);
}

#[test]
fn save_writes_no_tag_and_replaces_atomically() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let built = build_into_store(&cx, "reviewer").package;
    let file = dir.join("out.agent.tar");
    fs::write(&file, b"old").expect("write the old file");

    let saved = block_on(agent_save(
        &cx,
        SaveRequest {
            reference: "reviewer".into(),
            output: "out.agent.tar".into(),
        },
    ))
    .expect("save")
    .file;
    assert_eq!(saved.package_digest, built.package_digest);
    assert_eq!(saved.tag, None);
    let read = read_package_file(&fs::read(&file).expect("read the file"), &Limits::default())
        .expect("a valid package file");
    assert_eq!(read.tag, None);
    assert_eq!(read.artifact.digest(), built.package_digest);

    let error = block_on(agent_save(
        &cx,
        SaveRequest {
            reference: ".".into(),
            output: "other.agent.tar".into(),
        },
    ))
    .expect_err("a project is not a stored agent");
    assert_eq!(error.code(), ErrorCode::NotAStoredAgent);
    let steps: Vec<_> = error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| step.command.unwrap_or_default())
        .collect();
    assert_eq!(steps, ["pandra build -o FILE"]);
    assert!(!dir.join("other.agent.tar").exists());
}
