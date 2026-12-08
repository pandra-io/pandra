//! `agent list`, `inspect`, `remove`, and `save` on packages pulled from a fake registry.

use std::collections::BTreeMap;
use std::fs;

use pandra_ops::{
    AgentRemoveRequest, Force, InspectForm, InspectRequest, LoadRequest, OpError, PullRequest,
    RemoveComponentsRequest, SaveRequest, TrustRequest, agent_inspect, agent_load, agent_ls,
    agent_rm, agent_save, agent_trust, pull, remove,
};
use pandra_package::{Limits, read_package_file};
use pandra_project::ComponentSelector;
use pandra_protocol::{
    ApprovalState, ErrorCode, Identity, IssueCode, RegistryNameState, RemovedReference, Timestamp,
};
use pandra_state::{NoPackageUsers, RecordedFetch, RemoteRef, Store};
use pandra_test_support::{FakeRegistry, PlainServer, RegistryScenario, ScenarioEntry, TempDir};

use crate::common::steps;
use crate::remote;
use remote::{Home, NOW_SECONDS, Registry, artifact_of, project, simple};

async fn pull_in(home: &Home, reference: &str) {
    pull(
        &home.context(),
        PullRequest {
            reference: reference.to_owned(),
        },
    )
    .await
    .unwrap_or_else(|error| panic!("pull {reference}: {error:?}"));
}

async fn rm(
    home: &Home,
    references: &[&str],
    force: Force,
) -> Result<Vec<RemovedReference>, OpError> {
    agent_rm(
        &home.context(),
        AgentRemoveRequest {
            references: references.iter().map(|r| (*r).to_owned()).collect(),
            force,
        },
    )
    .await
    .map(|document| document.removed)
}

#[tokio::test]
async fn ls_lists_remote_rows_with_blockers() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    registry.registry.put_package("acme/x", None, &b);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await;
    pull_in(&home, &format!("{x}@{}", b.digest())).await;

    let agents = agent_ls(&home.context(), pandra_ops::ListScope::Held)
        .await
        .expect("listed")
        .agents;

    // The digest pull replaced the tag, whose package went.
    let expected = vec![(format!("{x}@{}", b.digest()), b.digest())];
    let rows: Vec<(String, _)> = agents
        .iter()
        .map(|entry| (entry.reference.clone(), entry.package_digest))
        .collect();
    assert_eq!(rows, expected);
    for entry in &agents {
        assert_eq!(entry.agent, x);
        let codes: Vec<IssueCode> = entry.blockers.iter().map(|issue| issue.code).collect();
        assert!(codes.contains(&IssueCode::PackageNotApproved), "{codes:?}");
    }
}

#[tokio::test]
async fn inspect_shows_approval_and_registry_names() {
    let scenario = RegistryScenario {
        entries: vec![ScenarioEntry {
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
    };
    let mcp = PlainServer::start(FakeRegistry::new(scenario).handler());
    let dir = TempDir::new();
    let artifact = artifact_of(&project(
        dir.path(),
        Some("1.2.0"),
        "Read",
        "A\n",
        &format!(
            "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\nversion = \"1.0.0\"\n",
            mcp.url("")
        ),
    ))
    .await;
    let registry = Registry::new();
    registry
        .registry
        .put_package("acme/x", Some("1.2.0"), &artifact);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await;
    let inspect = || async {
        agent_inspect(
            &home.context(),
            InspectRequest {
                form: InspectForm::Json,
                reference: format!("{x}:1.2.0"),
            },
        )
        .await
        .expect("inspected")
        .agent
    };

    let before = inspect().await;
    assert_eq!(before.identities.len(), 1);
    let identity = &before.identities[0];
    assert_eq!(identity.agent, x);
    assert_eq!(identity.origin, None);
    assert_eq!(
        identity.stored_at,
        Some(Timestamp::from_system_time(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECONDS)
        ))
    );
    assert_eq!(
        identity.registry_names,
        Some(BTreeMap::from([(
            "notes".to_owned(),
            RegistryNameState::Verified
        )]))
    );
    assert_eq!(before.approval.state, ApprovalState::NotApproved);

    agent_trust(
        &home.context(),
        TrustRequest {
            reference: format!("{x}:1.2.0"),
        },
    )
    .await
    .expect("approved");
    let after = inspect().await;
    assert_eq!(after.approval.state, ApprovalState::Approved);
    assert_eq!(after.approval.approved_digest, Some(artifact.digest()));
}

#[tokio::test]
async fn rm_follows_c12_11() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let x = format!("{}/acme/x", registry.host());

    // A remote tag and a local name hold A.
    let home = Home::new();
    pull_in(&home, &format!("{x}:1.2.0")).await;
    let file = home.path().join("x.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("file");
    agent_load(
        &home.context(),
        LoadRequest {
            file: file.clone(),
            name: Some("copy".parse().expect("a name")),
        },
    )
    .await
    .expect("loaded");
    assert_eq!(
        listed_references(&home).await,
        [
            (x.clone(), vec![(format!("{x}:1.2.0"), "1.2.0".to_owned())]),
            ("copy".to_owned(), vec![("copy".to_owned(), "-".to_owned())]),
        ]
    );
    let digest = a.digest().to_string();
    let error = rm(&home, &[&digest], Force::No).await.expect_err("several");
    assert_eq!(error.code(), ErrorCode::SeveralReferences);
    let pinned_name = format!("copy@{digest}");
    let error = rm(&home, &[&pinned_name], Force::No)
        .await
        .expect_err("several");
    assert_eq!(error.code(), ErrorCode::SeveralReferences);
    let removed = rm(&home, &[&pinned_name], Force::Yes)
        .await
        .expect("forced");
    let summary: Vec<(&str, bool)> = removed
        .iter()
        .map(|removed| (removed.reference.as_str(), removed.package_deleted))
        .collect();
    assert_eq!(
        summary,
        [(format!("{x}:1.2.0").as_str(), false), ("copy", true)]
    );
    let agents = agent_ls(&home.context(), pandra_ops::ListScope::Held)
        .await
        .expect("listed")
        .agents;
    assert!(agents.is_empty(), "{agents:?}");

    // A repository that does not hold the digest removes nothing, whoever else holds it.
    let home = Home::new();
    pull_in(&home, &format!("{x}:1.2.0")).await;
    let other = format!("{}/acme/other@{}", registry.host(), a.digest());
    let error = rm(&home, &[&other], Force::Yes)
        .await
        .expect_err("not this repository's");
    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert_eq!(
        agent_ls(&home.context(), pandra_ops::ListScope::Held)
            .await
            .expect("listed")
            .agents
            .len(),
        1
    );

    // A bare OCI reference the store has no record of names nothing to remove.
    let unknown = format!("{}/acme/unknown", registry.host());
    let error = rm(&home, &[&unknown], Force::No).await.expect_err("bare");
    assert_eq!(error.code(), ErrorCode::ReferenceWithoutTag);
}

/// Pins the package `tag` of `x` names now in the store by the lockfile `/w<tag>`, so the next
/// pull does not release it.
async fn pin_pulled(home: &Home, x: &str, tag: &str) {
    let store = Store::open(home.context().dirs()).expect("store");
    let identity = Identity::Oci(x.to_owned());
    let record = store
        .reference_record(&identity)
        .expect("read")
        .expect("recorded");
    let digest = record.installed.expect("installed").digest;
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &digest)),
                holder: pandra_state::FetchHolder::Pin {
                    lockfile: format!("/w{tag}/pandra-guild.lock").into(),
                },
                identity,
                reference: RemoteRef::Tag(tag.to_owned()),
                digest,
                commit: None,
                now: Timestamp::from_system_time(std::time::UNIX_EPOCH),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("pinned");
}

/// Each entry of `agent list` as its `agent` and the `reference` and `label` of its references.
async fn listed_references(home: &Home) -> Vec<(String, Vec<(String, String)>)> {
    agent_ls(&home.context(), pandra_ops::ListScope::Held)
        .await
        .expect("listed")
        .agents
        .into_iter()
        .map(|entry| {
            let references = entry
                .references
                .into_iter()
                .map(|held| (held.reference, held.label))
                .collect();
            (entry.agent, references)
        })
        .collect()
}

/// `pandra remove` outside a project gives the `agent remove` step for a pulled tag, which
/// `agent remove` takes, and none for the bare identity `agent list` shows, which it refuses.
#[tokio::test]
async fn remove_gives_the_agent_remove_step_only_for_what_agent_remove_takes() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let x = format!("{}/acme/x", registry.host());
    let tagged = format!("{x}:1.2.0");
    let home = Home::new();
    pull_in(&home, &tagged).await;

    let rows = [
        (
            "the tag",
            &tagged,
            vec![(Some(format!("pandra agent remove {tagged}")), false)],
        ),
        ("the bare identity", &x, Vec::new()),
    ];
    for (row, argument, expected) in rows {
        let request = RemoveComponentsRequest {
            selector: Some(ComponentSelector::Skill(argument.clone())),
        };
        let object = remove(&home.context(), request)
            .await
            .expect_err(row)
            .to_error_object();
        assert_eq!(object.code, ErrorCode::ProjectNotFound, "{row}");
        let agent_steps: Vec<_> = steps(&object)
            .into_iter()
            .filter(|(command, _)| command.as_deref().is_some_and(|c| c.contains(" agent ")))
            .collect();
        assert_eq!(agent_steps, expected, "{row}");
    }
}

/// A tag of an identity the store never recorded is not in the store, and the refusal says how
/// to list what is.
#[tokio::test]
async fn rm_of_a_reference_the_store_does_not_hold_lists_the_store() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let x = format!("{}/acme/x", registry.host());
    let home = Home::new();
    pull_in(&home, &format!("{x}:1.2.0")).await;

    let absent = format!("{}/acme/y:9.9.9", registry.host());
    let object = rm(&home, &[&absent], Force::No)
        .await
        .expect_err("absent")
        .to_error_object();
    assert_eq!(object.code, ErrorCode::AgentNotFound);
    assert_eq!(object.message, format!("{absent} is not in the store"));
    assert_eq!(
        steps(&object),
        [(Some("pandra agent list".to_owned()), false)]
    );
}

/// A bare Git reference names the default branch; when the identity's record holds only other
/// references, the refusal names each of them as a step, but not a pinned commit that another
/// reference of its package also holds, whose removal would take the whole package.
#[tokio::test]
async fn rm_of_a_bare_git_reference_lists_the_references_held() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    // The package is stored by a pull, then recorded under a Git identity's ref only.
    pull_in(&home, &format!("{}/acme/x:1.2.0", registry.host())).await;
    let git = "https://git.example.com/acme/agents.git//r";
    let store = Store::open(home.context().dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &a.digest())),
                holder: pandra_state::FetchHolder::Installed,
                identity: Identity::Git(git.to_owned()),
                reference: RemoteRef::GitRef("v1".to_owned()),
                digest: a.digest(),
                commit: Some("c".repeat(40)),
                now: Timestamp::from_system_time(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECONDS),
                ),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);

    let object = rm(&home, &[git], Force::No)
        .await
        .expect_err("no default branch")
        .to_error_object();

    assert_eq!(object.code, ErrorCode::AgentNotFound);
    assert_eq!(
        object.message,
        format!("{git} is not a reference the store holds; remove its reference: {git}@v1")
    );
    assert_eq!(
        steps(&object),
        [(Some(format!("pandra agent remove {git}@v1")), false)]
    );
}

/// A bare identity is inspected as `--agent` selects it: the installed package, never one that
/// a lockfile outside the current directory's guild pins, however new.
#[tokio::test]
async fn inspect_of_a_bare_identity_selects_as_agent_does() {
    let registry = Registry::new();
    let (a, b) = (simple("A\n").await, simple("B\n").await);
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    registry.registry.put_package("acme/x", Some("2.0.0"), &b);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:2.0.0")).await;
    crate::common::record_held(
        &home.context(),
        (
            &Identity::Oci(x.clone()),
            RemoteRef::Tag("2.0.0".to_owned()),
        ),
        b.digest(),
        None,
        pandra_state::FetchHolder::Pin {
            lockfile: "/elsewhere/pandra-guild.lock".into(),
        },
    );
    pull_in(&home, &format!("{x}:1.2.0")).await;

    let inspected = agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: x.clone(),
        },
    )
    .await
    .expect("inspected");

    assert_eq!(inspected.agent.package_digest, a.digest());
}

/// A bare Git identity whose default branch is installed is ambiguous where the guild pins another
/// commit of it, as `--agent` selects it, rather than the installed default branch.
#[tokio::test]
async fn inspect_of_an_installed_git_identity_reads_the_guild_pins() {
    let registry = Registry::new();
    let (a, b) = (simple("A\n").await, simple("B\n").await);
    registry.registry.put_package("acme/x", Some("1.0.0"), &a);
    registry.registry.put_package("acme/x", Some("2.0.0"), &b);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    let git = Identity::Git("https://git.example.com/acme/agents.git//r".to_owned());
    let (installed, pinned) = ("c".repeat(40), "d".repeat(40));
    pull_in(&home, &format!("{x}:1.0.0")).await;
    crate::common::record_held(
        &home.context(),
        (&git, RemoteRef::DefaultBranch),
        a.digest(),
        Some(installed.clone()),
        pandra_state::FetchHolder::Installed,
    );
    pull_in(&home, &format!("{x}:2.0.0")).await;
    fs::write(home.path().join("pandra-guild.toml"), "").expect("the guild file");
    let lockfile = fs::canonicalize(home.path())
        .expect("canonical")
        .join("pandra-guild.lock");
    crate::common::record_held(
        &home.context(),
        (&git, RemoteRef::PinnedCommit(pinned.clone())),
        b.digest(),
        Some(pinned.clone()),
        pandra_state::FetchHolder::Pin { lockfile },
    );

    let object = agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: git.to_string(),
        },
    )
    .await
    .expect_err("two packages")
    .to_error_object();

    assert_eq!(
        steps(&object),
        [(Some("pandra agent inspect AGENT".to_owned()), true)]
    );
    assert_eq!(
        (object.code, object.details),
        (
            ErrorCode::AgentAmbiguous,
            Some(serde_json::json!({ "references": [
                format!("{git}@{installed}"),
                format!("{git}@{pinned}"),
            ]}))
        )
    );
}

/// A bare OCI identity that only another directory's guild pins is refused with its pin and the
/// step that inspects the pinned reference, which runs.
#[tokio::test]
async fn inspect_of_a_bare_identity_pinned_elsewhere_names_the_pin() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.0.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.0.0")).await;
    crate::common::record_held(
        &home.context(),
        (
            &Identity::Oci(x.clone()),
            RemoteRef::Tag("1.0.0".to_owned()),
        ),
        a.digest(),
        None,
        pandra_state::FetchHolder::Pin {
            lockfile: "/elsewhere/pandra-guild.lock".into(),
        },
    );
    rm(&home, &[&format!("{x}:1.0.0")], Force::Yes)
        .await
        .expect("uninstalled");
    let inspect = async |reference: String| {
        agent_inspect(
            &home.context(),
            InspectRequest {
                form: InspectForm::Json,
                reference,
            },
        )
        .await
    };

    let object = inspect(x.clone())
        .await
        .expect_err("pinned elsewhere")
        .to_error_object();

    let pinned = format!("{x}@{}", a.digest());
    assert_eq!(
        (object.code, object.details.clone()),
        (
            ErrorCode::AgentNotFound,
            Some(serde_json::json!({ "pins": [{
                "reference": pinned,
                "lockfile": "/elsewhere/pandra-guild.lock",
            }]}))
        )
    );
    assert_eq!(
        steps(&object)[0],
        (Some(format!("pandra agent inspect {pinned}")), false)
    );
    let inspected = inspect(pinned).await.expect("the step runs");
    assert_eq!(inspected.agent.package_digest, a.digest());
}

/// Inspect names the tag or branch REF named, and only when the store holds the shown package
/// under it: not for a digest, a bare identity, or a Git identity the store holds by a commit.
#[tokio::test]
async fn inspect_names_the_tag_or_branch_the_store_holds() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await;
    let git = "https://git.example.com/acme/agents.git//r";
    let commit = "c".repeat(40);
    let store = Store::open(home.context().dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &a.digest())),
                holder: pandra_state::FetchHolder::Installed,
                identity: Identity::Git(git.to_owned()),
                reference: RemoteRef::PinnedCommit(commit.clone()),
                digest: a.digest(),
                commit: Some(commit.clone()),
                now: Timestamp::from_system_time(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECONDS),
                ),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);
    let named = async |reference: String| {
        agent_inspect(
            &home.context(),
            InspectRequest {
                reference,
                form: InspectForm::Json,
            },
        )
        .await
        .expect("inspected")
        .named_reference
    };

    assert_eq!(
        named(format!("{x}:1.2.0")).await,
        Some(format!("{x}:1.2.0"))
    );
    assert_eq!(named(format!("{x}@{}", a.digest())).await, None);
    assert_eq!(named(x.clone()).await, None);
    assert_eq!(named(format!("{git}@{commit}")).await, None);
    assert_eq!(named(git.to_owned()).await, None);
}

/// `agent remove` of a bare OCI identity names its installed reference as the step, never a pin.
#[tokio::test]
async fn rm_of_a_bare_oci_identity_names_its_installed_reference() {
    let registry = Registry::new();
    let (a, b) = (simple("A\n").await, simple("B\n").await);
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    registry.registry.put_package("acme/x", Some("2.0.0"), &b);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    // A lockfile pins 1.2.0, which no command removes, while 2.0.0 is installed.
    pull_in(&home, &format!("{x}:1.2.0")).await;
    pin_pulled(&home, &x, "1.2.0").await;
    pull_in(&home, &format!("{x}:2.0.0")).await;

    let object = rm(&home, &[&x], Force::No)
        .await
        .expect_err("no tag named")
        .to_error_object();

    assert_eq!(object.code, ErrorCode::AgentNotFound);
    assert_eq!(
        object.details,
        Some(serde_json::json!({ "references": [format!("{x}:2.0.0")], "removed": [] }))
    );
    assert_eq!(
        steps(&object),
        [(Some(format!("pandra agent remove {x}:2.0.0")), false)]
    );
}

/// A package the bare Git identity holds only by its commit, which another reference also holds:
/// its step carries `--force`, which the removal of every holder needs, and is left to the user.
#[tokio::test]
async fn the_steps_of_a_bare_git_reference_force_a_shared_package() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    pull_in(&home, &format!("{}/acme/x:1.2.0", registry.host())).await;
    let git = "https://git.example.com/acme/agents.git//r";
    let commit = "c".repeat(40);
    let store = Store::open(home.context().dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &a.digest())),
                holder: pandra_state::FetchHolder::Installed,
                identity: Identity::Git(git.to_owned()),
                reference: RemoteRef::PinnedCommit(commit.clone()),
                digest: a.digest(),
                commit: Some(commit.clone()),
                now: Timestamp::from_system_time(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECONDS),
                ),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);

    let object = rm(&home, &[git], Force::No)
        .await
        .expect_err("no default branch")
        .to_error_object();

    assert_eq!(
        steps(&object),
        [(
            Some(format!("pandra agent remove {git}@{commit} --force")),
            true
        )]
    );
}

#[tokio::test]
async fn save_annotates_oci_tags_only() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await;
    let saved_tag = |reference: String, name: &'static str| {
        let cx = home.context();
        let output = home.path().join(name);
        async move {
            agent_save(
                &cx,
                SaveRequest {
                    reference,
                    output: output.clone(),
                },
            )
            .await
            .expect("saved");
            read_package_file(&fs::read(output).expect("file"), &Limits::default())
                .expect("a package file")
                .tag
        }
    };

    assert_eq!(
        saved_tag(format!("{x}:1.2.0"), "tag.tar").await.as_deref(),
        Some("1.2.0")
    );
    assert_eq!(
        saved_tag(format!("{x}@{}", a.digest()), "pin.tar").await,
        None
    );

    // A Git ref is no OCI tag: the same package under a Git identity's `v1` gets none.
    let git = "https://git.example.com/acme/agents.git//r";
    let store = Store::open(home.context().dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &a.digest())),
                holder: pandra_state::FetchHolder::Installed,
                identity: Identity::Git(git.to_owned()),
                reference: RemoteRef::GitRef("v1".to_owned()),
                digest: a.digest(),
                commit: Some("c".repeat(40)),
                now: Timestamp::from_system_time(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECONDS),
                ),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);
    assert_eq!(saved_tag(format!("{git}@v1"), "git.tar").await, None);
}

/// `agent inspect` of a digest a remote identity and a loaded name hold shows each identity's
/// approval as a run of it finds it, and no more consent than the least of them.
#[tokio::test]
async fn inspect_of_a_shared_digest_shows_each_identity_s_approval() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await;
    let file = home.path().join("x.agent.tar");
    agent_save(
        &home.context(),
        SaveRequest {
            reference: format!("{x}:1.2.0"),
            output: file.clone(),
        },
    )
    .await
    .expect("saved");
    agent_load(
        &home.context(),
        LoadRequest {
            file: file.clone(),
            name: Some("loaded".parse().expect("a name")),
        },
    )
    .await
    .expect("loaded");
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: "loaded".to_owned(),
        },
    )
    .await
    .expect("approved");

    let inspected = agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: a.digest().to_string(),
        },
    )
    .await
    .expect("inspected")
    .agent;

    let states: Vec<(String, ApprovalState)> = inspected
        .identities
        .iter()
        .map(|identity| (identity.agent.clone(), identity.approval.state))
        .collect();
    assert_eq!(
        states,
        [
            (x.clone(), ApprovalState::NotApproved),
            ("loaded".to_owned(), ApprovalState::Approved),
        ]
    );
    assert_eq!(inspected.approval.state, ApprovalState::NotApproved);
}

#[tokio::test]
async fn remote_not_in_store_asks_for_pull() {
    let registry = Registry::new();
    let home = Home::new();
    let reference = format!("{}/acme/x:9.9.9", registry.host());

    let inspect = agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: reference.clone(),
        },
    )
    .await
    .expect_err("not in the store");
    let save = agent_save(
        &home.context(),
        SaveRequest {
            reference: reference.clone(),
            output: home.path().join("out.tar"),
        },
    )
    .await
    .expect_err("not in the store");

    for error in [inspect, save] {
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::AgentNotFound);
        assert_eq!(
            object.remediation[0].command.as_deref().unwrap_or_default(),
            format!("pandra pull {reference}")
        );
    }
    assert_eq!(registry.request_count(), 0, "nothing is fetched");
}

#[tokio::test]
async fn agents_are_listed_in_natural_order_newest_first() {
    let registry = Registry::new();
    let (a, b, c) = (
        simple("A\n").await,
        simple("B\n").await,
        simple("C\n").await,
    );
    for (tag, package) in [("1", &a), ("2", &b), ("3", &c)] {
        registry.registry.put_package("acme/x", Some(tag), package);
    }
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    // Pinned by three lockfiles, so every package stays, and fetched again later, in an order
    // that is neither the pulls' nor the digests': B, then A, then C.
    for tag in ["1", "2", "3"] {
        pull_in(&home, &format!("{x}:{tag}")).await;
        pin_pulled(&home, &x, tag).await;
    }
    let store = Store::open(home.context().dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    for (tag, package, hours) in [("2", &b, 1), ("1", &a, 2), ("3", &c, 3)] {
        store
            .record_fetch(
                &lock,
                &RecordedFetch {
                    name: Some(crate::common::stored_name(&store, &package.digest())),
                    holder: pandra_state::FetchHolder::Pin {
                        lockfile: format!("/w{tag}/pandra-guild.lock").into(),
                    },
                    identity: Identity::Oci(x.clone()),
                    reference: RemoteRef::Tag(tag.to_owned()),
                    digest: package.digest(),
                    commit: None,
                    now: Timestamp::from_system_time(
                        std::time::UNIX_EPOCH
                            + std::time::Duration::from_secs(NOW_SECONDS + hours * 3600),
                    ),
                    registry_names: BTreeMap::new(),
                },
                &NoPackageUsers,
            )
            .expect("recorded");
    }
    drop(lock);
    // Local names whose numbers order differently as text, each on a package of its own, since
    // a load renames every name its digest has.
    for (name, package) in [("n-10", &a), ("n-2", &b), ("n-1", &c)] {
        let file = home.path().join(format!("{name}.agent.tar"));
        fs::write(
            &file,
            pandra_package::write_package_file(package, None).expect("file"),
        )
        .expect("file");
        agent_load(
            &home.context(),
            LoadRequest {
                file: file.clone(),
                name: Some(name.parse().expect("a name")),
            },
        )
        .await
        .expect("loaded");
    }

    let agents = agent_ls(&home.context(), pandra_ops::ListScope::All)
        .await
        .expect("listed")
        .agents;

    let rows: Vec<(String, _)> = agents
        .iter()
        .map(|entry| (entry.agent.clone(), entry.package_digest))
        .collect();
    assert_eq!(
        rows,
        [
            (x.clone(), c.digest()),
            (x.clone(), a.digest()),
            (x.clone(), b.digest()),
            ("n-1".to_owned(), c.digest()),
            ("n-2".to_owned(), b.digest()),
            ("n-10".to_owned(), a.digest()),
        ]
    );
}
