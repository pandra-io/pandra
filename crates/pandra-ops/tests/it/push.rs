//! `pandra push` against a fake registry: exact bytes, the destination and version rules, the
//! lockfile and offline rules, and the registry's own message for a refused push.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, ContextOptions, LockMode, LockRequest, LockRequestMode,
    LockfileMode, OpError, PullRequest, PushRequest, PushSource, build, lock, pull, push,
};
use pandra_package::{Limits, read_package_file};
use pandra_protocol::{ErrorCode, Identity, PushDocument, Timestamp};
use pandra_state::{NoPackageUsers, RecordedFetch, RemoteRef, Store};
use pandra_test_support::{HttpResponse, TempDir};

use crate::remote;
use remote::{Home, Registry, project};

async fn push_from(
    cx: &Context,
    destination: &str,
    source: PushSource,
) -> Result<PushDocument, OpError> {
    push(
        cx,
        PushRequest {
            destination: destination.to_owned(),
            source,
        },
    )
    .await
}

/// The current directory's project, built from its lockfile as it is.
fn frozen() -> PushSource {
    PushSource::Project {
        lockfile: LockfileMode::Frozen,
    }
}

/// The stored package `reference` names.
fn stored(reference: &str) -> PushSource {
    PushSource::Stored {
        reference: reference.to_owned(),
    }
}

/// The commands of `error`'s steps, in order.
fn step_commands(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| step.command.unwrap_or_default())
        .collect()
}

/// A context of `home` whose current directory is the project `dir`, with a repository lookup
/// stopped at `root`, the test's temporary directory that holds the project.
fn context_in(
    home: &Home,
    root: &std::path::Path,
    dir: &std::path::Path,
    network: NetworkMode,
) -> Context {
    ContextBuilder::new(dir)
        .vars(home.vars())
        .var("GIT_CEILING_DIRECTORIES", root)
        .clock(Arc::new(remote::FixedClock))
        .options(ContextOptions {
            network,
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set")
}

/// The digest `build -o` gives the project, which is what a push must upload.
async fn built_digest(
    home: &Home,
    root: &std::path::Path,
    dir: &std::path::Path,
) -> pandra_package::Digest {
    let file = home.path().join("built.tar");
    build(
        &context_in(home, root, dir, NetworkMode::Online),
        BuildRequest {
            project: None,
            output: BuildOutput::File(file.clone()),
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("built");
    read_package_file(&fs::read(file).expect("file"), &Limits::default())
        .expect("package file")
        .artifact
        .digest()
}

fn local_state_is_empty(home: &Home) {
    let data = home.data();
    for dir in ["store/packages/sha256", "store/references", "approvals"] {
        let entries = fs::read_dir(data.join(dir)).map_or(0, Iterator::count);
        assert_eq!(entries, 0, "{dir}");
    }
    assert!(!data.join("store/names.json").exists(), "no local name");
}

#[tokio::test]
async fn pushes_a_project_as_exact_bytes() {
    let registry = Registry::new();
    let temp = TempDir::new();
    let dir = project(temp.path(), Some("1.2.0"), "Read", "A\n", "");
    let home = Home::new();
    let destination = format!("{}/acme/reviewer", registry.host());

    // A current directory that is not canonical, so `from` shows that it is made canonical.
    let current = dir.join("skills").join("..");
    let document = push_from(
        &context_in(&home, temp.path(), &current, NetworkMode::Online),
        &destination,
        frozen(),
    )
    .await
    .expect("pushed");

    assert_eq!(document.pushed.name, "reviewer");
    assert_eq!(document.pushed.version, "1.2.0");
    let canonical = fs::canonicalize(&dir).expect("canonical");
    assert_eq!(document.pushed.from, canonical.to_string_lossy());
    assert_eq!(document.pushed.to, format!("{destination}:1.2.0"));
    let digest = built_digest(&Home::new(), temp.path(), &dir).await;
    assert_eq!(document.pushed.package_digest, digest);
    let manifest = registry
        .registry
        .manifest("acme/reviewer", "1.2.0")
        .expect("the tag");
    let parsed = pandra_package::parse_manifest(&manifest).expect("a package manifest");
    assert_eq!(pandra_package::Digest::sha256(&manifest), digest);
    for descriptor in [&parsed.config, &parsed.layer] {
        assert!(
            registry
                .registry
                .blob("acme/reviewer", &descriptor.digest)
                .is_some()
        );
    }
    local_state_is_empty(&home);
}

#[tokio::test]
async fn destination_and_version_rules() {
    let registry = Registry::new();
    let temp = TempDir::new();
    let home = Home::new();
    let destination = format!("{}/acme/x", registry.host());
    let unversioned = project(&temp.path().join("a"), None, "Read", "A\n", "");
    let metadata = project(&temp.path().join("b"), Some("1.2.0+b5"), "Read", "A\n", "");
    let plain = project(&temp.path().join("c"), Some("1.2.0"), "Read", "A\n", "");
    let file = plain.join("x.agent.tar");
    fs::write(&file, b"not read").expect("file");
    let local = "--from takes only a package in the store";
    let rows = [
        (
            &unversioned,
            frozen(),
            destination.clone(),
            "has no version",
            vec![],
        ),
        (
            &metadata,
            frozen(),
            destination.clone(),
            "is not a valid OCI tag",
            vec![format!("pandra push {destination}:TAG")],
        ),
        (
            &plain,
            frozen(),
            format!("{destination}@sha256:{}", "0".repeat(64)),
            "not a digest",
            vec![],
        ),
        (
            &plain,
            frozen(),
            "reviewer".to_owned(),
            "OCI reference",
            vec![],
        ),
        // A package file gets the load step; a directory, the project itself here, gets none.
        (
            &plain,
            stored("./x.agent.tar"),
            destination.clone(),
            local,
            vec!["pandra agent load ./x.agent.tar".to_owned()],
        ),
        (
            &plain,
            stored("../reviewer"),
            destination.clone(),
            local,
            vec![],
        ),
    ];
    for (dir, source, destination, says, steps) in rows {
        let error = push_from(
            &context_in(&home, temp.path(), dir, NetworkMode::Online),
            &destination,
            source,
        )
        .await
        .expect_err(says);
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::UsageError, "{says}");
        assert!(object.message.contains(says), "{says}: {object:?}");
        assert_eq!(step_commands(&error), steps, "{says}");
    }
    assert_eq!(
        registry.request_count(),
        0,
        "every row fails before a request"
    );

    let tagged = push_from(
        &context_in(&home, temp.path(), &metadata, NetworkMode::Online),
        &format!("{destination}:rc"),
        frozen(),
    )
    .await
    .expect("an explicit tag");
    assert_eq!(tagged.pushed.to, format!("{destination}:rc"));
}

#[tokio::test]
async fn pushes_a_stored_package_as_its_bytes() {
    let registry = Registry::new();
    let temp = TempDir::new();
    let home = Home::new();
    let destination = format!("{}/acme/x", registry.host());
    let plain = project(temp.path(), Some("1.2.0"), "Read", "A\n", "");
    build(
        &context_in(&home, temp.path(), &plain, NetworkMode::Online),
        BuildRequest {
            project: None,
            output: BuildOutput::Store { name: None },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("built into the store");
    let pushed = push_from(
        &context_in(&home, temp.path(), &plain, NetworkMode::Online),
        &format!("{destination}-copy"),
        stored("reviewer"),
    )
    .await
    .expect("pushed from the store");
    assert_eq!(pushed.pushed.from, "reviewer", "the AGENT as typed");
    assert_eq!(
        pushed.pushed.package_digest,
        built_digest(&Home::new(), temp.path(), &plain).await
    );
    let references = home.data().join("store/references");
    assert_eq!(
        fs::read_dir(references).map_or(0, Iterator::count),
        0,
        "a stored source gains no identity"
    );
}

#[tokio::test]
async fn a_stored_push_keeps_from_in_its_steps() {
    let registry = Registry::new();
    let temp = TempDir::new();
    let home = Home::new();
    let destination = format!("{}/acme/x", registry.host());
    let metadata = project(&temp.path().join("b"), Some("1.2.0+b5"), "Read", "A\n", "");
    build(
        &context_in(&home, temp.path(), &metadata, NetworkMode::Online),
        BuildRequest {
            project: None,
            output: BuildOutput::Store { name: None },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("built into the store");
    let elsewhere = context_in(&home, temp.path(), temp.path(), NetworkMode::Online);

    let error = push_from(&elsewhere, &destination, stored("reviewer"))
        .await
        .expect_err("no tag");
    assert_eq!(
        step_commands(&error),
        [format!("pandra push {destination}:TAG --from reviewer")]
    );
    // A local path is refused before --offline is: the step that fixes it works offline too.
    let offline = push_from(
        &context_in(&home, temp.path(), temp.path(), NetworkMode::Offline),
        &destination,
        stored("./x.agent.tar"),
    )
    .await
    .expect_err("a local path");
    assert_eq!(offline.code(), ErrorCode::UsageError);
    assert_eq!(registry.request_count(), 0);
}

#[tokio::test]
async fn lock_update_and_offline() {
    let registry = Registry::new();
    let temp = TempDir::new();
    let home = Home::new();
    let destination = format!("{}/acme/x", registry.host());
    // A registry server with no lockfile: a frozen build fails, an update locks it.
    let mcp = pandra_test_support::PlainServer::start(
        pandra_test_support::FakeRegistry::new(pandra_test_support::RegistryScenario {
            entries: vec![pandra_test_support::ScenarioEntry {
                name: "io.github.acme/notes".to_owned(),
                version: "1.0.0".to_owned(),
                status: "active",
                is_latest: true,
                server: serde_json::json!({
                    "name": "io.github.acme/notes",
                    "version": "1.0.0",
                    "packages": [{
                        "registryType": "npm",
                        "identifier": "@acme/notes",
                        "version": "1.0.0",
                        "transport": {"type": "stdio"}
                    }]
                }),
            }],
            page_size: 0,
        })
        .handler(),
    );
    let dir = project(
        temp.path(),
        Some("1.2.0"),
        "Read",
        "A\n",
        &format!(
            "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\nversion = \"1.0.0\"\n",
            mcp.url("")
        ),
    );

    let offline = push_from(
        &context_in(&home, temp.path(), &dir, NetworkMode::Offline),
        &destination,
        PushSource::Project {
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect_err("offline");
    assert_eq!(offline.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(
        offline.to_error_object().message,
        "`pandra push` uploads to the registry, which --offline does not allow",
        "refused by push itself, before the build"
    );
    assert!(!dir.join("pandra.lock").exists(), "nothing was built");
    // The steps run in order: `pandra lock`, then the same push, both on the configuration file
    // the push was given.
    let config = temp.path().join("config.toml");
    fs::write(&config, "").expect("config");
    let on_file = ContextBuilder::new(&dir)
        .vars(home.vars())
        .var("GIT_CEILING_DIRECTORIES", temp.path())
        .clock(Arc::new(remote::FixedClock))
        .options(ContextOptions {
            config_file: Some(config.clone()),
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set");
    let missing = push_from(&on_file, &destination, frozen())
        .await
        .expect_err("no lockfile");
    assert_eq!(missing.code(), ErrorCode::LockfileMissing);
    let flag = format!("pandra --config-file {}", config.display());
    assert_eq!(step_commands(&missing), [format!("{flag} lock")]);
    assert_eq!(registry.request_count(), 0);
    // The steps as printed: the lock, then the same push.
    lock(
        &on_file,
        LockRequest {
            mode: LockRequestMode::Run(LockMode::Sync),
        },
    )
    .await
    .expect("the lock step");
    push_from(&on_file, &destination, frozen())
        .await
        .expect("the push step");

    // --lock-update does both in one command.
    fs::remove_file(dir.join("pandra.lock")).expect("remove the lockfile");
    push_from(
        &context_in(&home, temp.path(), &dir, NetworkMode::Online),
        &destination,
        PushSource::Project {
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("locked and pushed");
    assert!(dir.join("pandra.lock").exists());
}

#[tokio::test]
async fn outside_a_project_names_the_stored_push() {
    let registry = Registry::new();
    let temp = TempDir::new();
    let home = Home::new();
    let destination = format!("{}/acme/x", registry.host());

    let error = push_from(
        &context_in(&home, temp.path(), temp.path(), NetworkMode::Online),
        &destination,
        frozen(),
    )
    .await
    .expect_err("no project");

    assert_eq!(error.code(), ErrorCode::ProjectNotFound);
    let message = error.to_error_object().message;
    assert!(
        message.ends_with("; `--from AGENT` pushes a package in the store instead"),
        "{message}"
    );
    // Only build's step: the stored push replaces it, so it is not a step after it.
    assert_eq!(step_commands(&error), ["pandra init"]);
    assert_eq!(registry.request_count(), 0);
}

#[tokio::test]
async fn rejected_pushes_show_the_registry_message() {
    let registry = Registry::new();
    registry.registry.set_override(
        "/manifests/1.2.0",
        HttpResponse::new(413).body(b"too big".to_vec()),
    );
    let temp = TempDir::new();
    let dir = project(temp.path(), Some("1.2.0"), "Read", "A\n", "");
    let home = Home::new();

    let error = push_from(
        &context_in(&home, temp.path(), &dir, NetworkMode::Online),
        &format!("{}/acme/x", registry.host()),
        frozen(),
    )
    .await
    .expect_err("refused");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::RegistryRejected);
    assert_eq!(
        object.details,
        Some(serde_json::json!({"status": 413, "message": "too big"}))
    );
}

/// Records the stored package `digest` under the Git reference `git`'s ref `v1`, as a pull of
/// that reference would.
async fn record_under_v1(home: &Home, git: &str, digest: pandra_package::Digest, commit: &str) {
    let store = Store::open(home.context().dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &digest)),
                holder: pandra_state::FetchHolder::Installed,
                identity: Identity::Git(git.to_owned()),
                reference: RemoteRef::GitRef("v1".to_owned()),
                digest,
                commit: Some(commit.to_owned()),
                now: Timestamp::from_system_time(std::time::UNIX_EPOCH),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
}

#[tokio::test]
async fn pushes_a_stored_git_reference_as_it_names_now() {
    let registry = Registry::new();
    let home = Home::new();
    let old = remote::simple("Old\n").await;
    let new = remote::simple("New\n").await;
    registry
        .registry
        .put_package("acme/old", Some("1.2.0"), &old);
    registry
        .registry
        .put_package("acme/new", Some("1.2.0"), &new);
    for name in ["old", "new"] {
        pull(
            &home.context(),
            PullRequest {
                reference: format!("{}/acme/{name}:1.2.0", registry.host()),
            },
        )
        .await
        .expect("pulled");
    }
    let git = "https://git.example.com/acme/agents.git//r";
    // The ref named the old package, then moved to the new one.
    record_under_v1(&home, git, old.digest(), &"a".repeat(40)).await;
    record_under_v1(&home, git, new.digest(), &"b".repeat(40)).await;
    let destination = format!("{}/acme/copy", registry.host());
    let cx = home.context();

    let pushed = push_from(&cx, &destination, stored(&format!("{git}@v1")))
        .await
        .expect("a stored Git reference pushes");

    assert_eq!(pushed.pushed.package_digest, new.digest());
    assert_eq!(
        pushed.pushed.from,
        format!("{git}@v1"),
        "the AGENT as typed"
    );
    // The commit the ref named before is no reference the store holds any more.
    let old_commit = push_from(
        &cx,
        &destination,
        stored(&format!("{git}@{}", "a".repeat(40))),
    )
    .await
    .expect_err("the old commit is not stored");
    assert_eq!(old_commit.code(), ErrorCode::AgentNotFound);
}

/// A `--from` tag that is not installed is refused with the installed reference, which the step
/// pushes instead, before any request.
#[tokio::test]
async fn push_from_a_tag_not_installed_names_the_installed_one() {
    let registry = Registry::new();
    let a = remote::simple("A\n").await;
    let b = remote::simple("B\n").await;
    registry.registry.put_package("acme/r", Some("1.0.0"), &a);
    registry.registry.put_package("acme/r", Some("2.0.0"), &b);
    let home = Home::new();
    let agent = format!("{}/acme/r", registry.host());
    pull(
        &home.context(),
        PullRequest {
            reference: format!("{agent}:2.0.0"),
        },
    )
    .await
    .expect("pull");
    let destination = format!("{}/acme/copy", registry.host());
    let requests = registry.request_count();

    let error = push_from(
        &home.context(),
        &destination,
        stored(&format!("{agent}:1.0.0")),
    )
    .await
    .expect_err("1.0.0 is not installed");

    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert_eq!(
        step_commands(&error),
        [format!("pandra push {destination} --from {agent}:2.0.0")]
    );
    assert_eq!(registry.request_count(), requests, "no request");
}

/// A `--from` source the store does not hold is refused with the step that pulls it, before any
/// request.
#[tokio::test]
async fn push_from_a_source_the_store_lacks_asks_for_a_pull() {
    let registry = Registry::new();
    let home = Home::new();
    let destination = format!("{}/acme/x", registry.host());
    let unrecorded = format!("{}/acme/unrecorded:1", registry.host());
    for source in ["github.com/acme/agents/x", unrecorded.as_str()] {
        let error = push_from(&home.context(), &destination, stored(source))
            .await
            .expect_err(source);

        assert_eq!(error.code(), ErrorCode::AgentNotFound, "{source}");
        assert_eq!(
            step_commands(&error),
            [format!("pandra pull {source}")],
            "{source}"
        );
    }
    assert_eq!(registry.request_count(), 0, "no request");
}
