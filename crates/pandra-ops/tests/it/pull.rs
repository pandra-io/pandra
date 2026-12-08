//! `pandra pull`: the document's approval state and the refusal of local inputs; the routing of
//! remote references from their records; and nested invocations, which fetch and load as the user
//! does.

use pandra_ops::{
    ContextOptions, LoadRequest, OpError, PullRequest, ResolvedAgent, StoredAgent, TrustRequest,
    agent_load, agent_trust, pull, resolve_agent,
};
use pandra_package::Digest;
use pandra_protocol::{
    ApprovalState, ChangeKind, ErrorCode, Identity, IssueCode, PullDocument, SessionId, Timestamp,
};
use pandra_state::{ApprovalSubject, Approvals, NoPackageUsers, RecordedFetch, RemoteRef, Store};

use crate::common::sessions::{Unusable, plant_unusable_record};
use crate::remote;
use remote::{Home, Registry, artifact_of, project, simple};

async fn pull_in(home: &Home, reference: &str) -> Result<PullDocument, OpError> {
    pull(
        &home.context(),
        PullRequest {
            reference: reference.to_owned(),
        },
    )
    .await
}

#[tokio::test]
async fn pull_document_states_the_approval() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());

    let document = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");

    assert_eq!(
        document.pulled.package.approval.state,
        ApprovalState::NotApproved
    );
    assert_eq!(document.pulled.package.approval.changes, []);
    assert_eq!(document.pulled.package.approval.approved_digest, None);
    assert_eq!(document.pulled.package.reference, format!("{x}:1.2.0"));
    assert_eq!(document.pulled.package.agent, x);
    let subject = ApprovalSubject::Source(Identity::Oci(x.clone()));
    assert_eq!(
        Approvals::read_only(home.context().dirs())
            .get(&subject)
            .expect("read"),
        None,
        "pull approves nothing"
    );

    agent_trust(
        &home.context(),
        TrustRequest {
            reference: format!("{x}:1.2.0"),
        },
    )
    .await
    .expect("approved");
    let approved = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    assert_eq!(
        approved.pulled.package.approval.state,
        ApprovalState::Approved
    );
    assert_eq!(
        approved.pulled.package.approval.approved_digest,
        Some(a.digest())
    );

    let dir = pandra_test_support::TempDir::new();
    let b = artifact_of(&project(
        dir.path(),
        Some("1.2.0"),
        "Bash(git diff:*)",
        "A\n",
        "\n[mcp-servers.slack]\nurl = \"https://slack.example/mcp\"\n",
    ))
    .await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    let changed = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    assert_eq!(
        changed.pulled.package.approval.state,
        ApprovalState::NeedsApproval
    );
    assert_eq!(
        changed.pulled.package.approval.changes[0].kind,
        ChangeKind::ServerAdded
    );
    assert_eq!(
        changed.pulled.package.approval.changes[0].server.as_deref(),
        Some("slack")
    );
    let record = Approvals::read_only(home.context().dirs())
        .get(&subject)
        .expect("read")
        .expect("still approved at A");
    assert_eq!(record.approved_digest, a.digest());

    let c = simple("C\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &c);
    let covered = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    assert_eq!(
        covered.pulled.package.approval.state,
        ApprovalState::Covered
    );
    assert_eq!(
        covered.pulled.package.approval.approved_digest,
        Some(a.digest())
    );
}

#[tokio::test]
async fn pull_refuses_local_inputs() {
    let home = Home::new();
    for input in [
        "reviewer",
        "reviewer@sha256:0000000000000000000000000000000000000000000000000000000000000000",
        "./reviewer",
    ] {
        let error = pull_in(&home, input).await.expect_err(input);
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::UsageError, "{input}");
        assert!(
            object.message.contains("pandra build") && object.message.contains("pandra agent load"),
            "{input}: {}",
            object.message
        );
    }
}

async fn record(
    home: &Home,
    identity: Identity,
    reference: RemoteRef,
    digest: Digest,
    commit: Option<&str>,
) {
    let cx = home.context();
    let store = Store::open(cx.dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = locks.store(|| {}).await.expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &digest)),
                holder: pandra_state::FetchHolder::Installed,
                identity,
                reference,
                digest,
                commit: commit.map(str::to_owned),
                now: Timestamp::from_system_time(std::time::SystemTime::UNIX_EPOCH),
                registry_names: std::collections::BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("record");
}

fn stored(resolved: ResolvedAgent) -> StoredAgent {
    match resolved {
        ResolvedAgent::Stored(agent) => agent,
        other => panic!("not stored: {other:?}"),
    }
}

#[tokio::test]
async fn resolve_reads_the_records() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let cx = home.context();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");

    let tagged = stored(
        resolve_agent(&cx, &format!("{x}:1.2.0"))
            .await
            .expect("resolves"),
    );
    assert_eq!(tagged.identity, Identity::Oci(x.clone()));
    assert_eq!(tagged.reference, format!("{x}@{}", a.digest()));
    let pinned = stored(
        resolve_agent(&cx, &format!("{x}@{}", a.digest()))
            .await
            .expect("the printed pin resolves without a digest key"),
    );
    assert_eq!(*pinned.package.digest(), a.digest());
    assert!(matches!(
        resolve_agent(&cx, &format!("{x}:9.9.9"))
            .await
            .expect("resolves"),
        ResolvedAgent::Remote { .. }
    ));
    let bare = resolve_agent(&cx, &x).await.expect_err("no tag");
    let object = bare.to_error_object();
    assert_eq!(object.code, ErrorCode::ReferenceWithoutTag);
    assert_eq!(
        object.message,
        format!("{x} names no tag or digest; add one, for example {x}:1.2.0")
    );
    assert_eq!(object.remediation, []);

    // A bare digest with one remote identity runs under it.
    let by_digest = stored(
        resolve_agent(&cx, &a.digest().to_string())
            .await
            .expect("one identity"),
    );
    assert_eq!(by_digest.identity, Identity::Oci(x.clone()));
    assert_eq!(by_digest.reference, format!("{x}@{}", a.digest()));

    // A Git branch recorded with its commit resolves by the branch and by the printed commit.
    let git = "https://git.example.com/acme/agents.git//reviewer";
    let commit = "c".repeat(40);
    record(
        &home,
        Identity::Git(git.to_owned()),
        RemoteRef::DefaultBranch,
        a.digest(),
        Some(&commit),
    )
    .await;
    let branch = stored(resolve_agent(&cx, git).await.expect("the default branch"));
    assert_eq!(branch.reference, format!("{git}@{commit}"));
    let by_commit = stored(
        resolve_agent(&cx, &format!("{git}@{commit}"))
            .await
            .expect("the commit without a commit key"),
    );
    assert_eq!(by_commit.identity, Identity::Git(git.to_owned()));

    // Two identities now hold the digest: a bare digest names neither.
    let error = resolve_agent(&cx, &a.digest().to_string())
        .await
        .expect_err("ambiguous");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::AmbiguousDigest);
    for listed in [format!("{x}@{}", a.digest()), format!("{git}@{commit}")] {
        assert!(object.message.contains(&listed), "{}", object.message);
    }

    // A registry on a Git host keeps `oci://` in the references it prints, and they resolve.
    let codeberg = Identity::Oci("codeberg.org/acme/x".to_owned());
    record(
        &home,
        codeberg.clone(),
        RemoteRef::Tag("1".to_owned()),
        a.digest(),
        None,
    )
    .await;
    let printed = format!("oci://codeberg.org/acme/x@{}", a.digest());
    let routed = stored(resolve_agent(&cx, &printed).await.expect("routes to OCI"));
    assert_eq!(routed.identity, codeberg);
    assert_eq!(routed.reference, printed);
}

#[tokio::test]
async fn a_nested_pull_fetches_as_a_top_level_pull_does() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    // The recorded tag moves, and a tag the store lacks appears.
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    registry.registry.put_package("acme/x", Some("2.0.0"), &b);
    let nested = home.context_with(ContextOptions::default(), &[("PANDRA_RUN_ID", "run-x")]);

    let new = pull(
        &nested,
        PullRequest {
            reference: format!("{x}:2.0.0"),
        },
    )
    .await
    .expect("a tag the store lacks");
    let moved = pull(
        &nested,
        PullRequest {
            reference: format!("{x}:1.2.0"),
        },
    )
    .await
    .expect("a recorded tag");

    assert_eq!(new.pulled.package.package_digest, b.digest());
    assert_eq!(
        (
            moved.pulled.package.package_digest,
            moved.pulled.package.unchanged
        ),
        (b.digest(), false),
        "the registry was asked where the tag points"
    );
}

#[tokio::test]
async fn a_nested_load_stores_the_package_file() {
    let a = simple("A\n").await;
    let home = Home::new();
    let file = home.path().join("x.agent.tar");
    std::fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("package file");
    let nested = home.context_with(ContextOptions::default(), &[("PANDRA_RUN_ID", "run-x")]);

    let loaded = agent_load(&nested, LoadRequest { file, name: None })
        .await
        .expect("loaded");

    assert_eq!(loaded.package.package_digest, a.digest());
}

#[tokio::test]
async fn a_moved_tag_keeps_the_package_while_a_record_cannot_be_used() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    let session = SessionId::from_random_bytes([9; 16]);
    plant_unusable_record(&home.context(), session, Unusable::OlderForm);
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);

    let moved = pull_in(&home, &format!("{x}:1.2.0"))
        .await
        .expect("the tag moves");

    let store = Store::open(home.context().dirs()).expect("open the store");
    let identity = Identity::Oci(x.clone());
    assert_eq!(store.identities(&b.digest()).expect("read"), [identity]);
    assert_eq!(store.identities(&a.digest()).expect("read"), []);
    assert!(
        store.package(&a.digest()).expect("look up").is_some(),
        "the old revision stays"
    );
    let [warning] = moved.warnings.as_slice() else {
        panic!("one warning: {:?}", moved.warnings);
    };
    assert_eq!(warning.code, IssueCode::PackageKept);
    assert!(
        warning.message.starts_with(&a.digest().to_string()),
        "{}",
        warning.message
    );
    let details = warning.details.as_ref().expect("details");
    assert_eq!(
        details["remediation"][0]["command"].as_str(),
        Some(format!("pandra session remove --force {session}").as_str()),
        "{details}"
    );
}
