//! The store's agents while sessions use their packages: a package keeps living after its last
//! identity, until its last session goes.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Context, InitRequest, LockfileMode, OpError,
    agent_rm, build, init, resolve_agent,
};
use pandra_package::Digest;
use pandra_protocol::{ErrorCode, Identity, IssueCode, LocalName, RemovedReference, SessionId};
use pandra_state::testing::session_record;
use pandra_state::{
    AgentRef, ApprovalRecord, ApprovalSubject, Approvals, Force, NoPackageUsers, RecordedFetch,
    RemoteRef, SessionRecord, Sessions, Store,
};
use pandra_test_support::{TempDir, hermetic_env};

use crate::common::block_on;
use crate::common::sessions::{Unusable, plant_unusable_record};
use crate::common::steps;

fn home(temp: &TempDir) -> PathBuf {
    temp.path().join("home")
}

fn context(temp: &TempDir, dir: &Path) -> Context {
    ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set")
}

/// A project named `reviewer` made by `pandra init`, with the context to work in it.
fn project(temp: &TempDir) -> (PathBuf, Context) {
    let dir = temp.path().join("reviewer");
    fs::create_dir(&dir).expect("create the project directory");
    let cx = context(temp, &dir);
    block_on(init(&cx, InitRequest::default())).expect("init");
    (dir, cx)
}

/// Builds the project into the store under its manifest name and returns the digest.
fn build_into_store(cx: &Context) -> Digest {
    block_on(build(
        cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store { name: None },
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build")
    .package
    .package_digest
}

/// The hex digits of the packages in the store, sorted.
fn stored(temp: &TempDir) -> Vec<String> {
    let dir = home(temp).join(".local/share/pandra/store/packages/sha256");
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("the store exists")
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

/// Records a session of `reviewer` that uses `digest` and has ended, as a run leaves it: created
/// under the store-wide lock with its own lock held.
fn record_session(cx: &Context, digest: Digest) -> SessionId {
    let id = SessionId::from_random_bytes([7; 16]);
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let store = Store::open(cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("lock directory");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let session_lock = sessions.lock_new_session(&id).expect("lock the session");
    let record = SessionRecord {
        agent: AgentRef {
            identity: Identity::LocalName(LocalName::try_new("reviewer").expect("a name")),
            package_digest: digest,
            approval: pandra_state::PackageApproval::default(),
        },
        ..session_record(sessions.data_dir(), id)
    };
    sessions
        .create_session(&lock, &session_lock, &record)
        .expect("create the session");
    id
}

fn reviewer() -> Identity {
    Identity::LocalName(LocalName::try_new("reviewer").expect("a name"))
}

/// The identities the store holds the package `digest` under.
fn identities(cx: &Context, digest: Digest) -> Vec<Identity> {
    Store::open(cx.dirs())
        .expect("open the store")
        .identities(&digest)
        .expect("read the identities")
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

#[test]
fn rm_refuses_the_last_identity_a_session_uses() {
    let temp = TempDir::new();
    let (_dir, cx) = project(&temp);
    let digest = build_into_store(&cx);
    let session = record_session(&cx, digest);

    let error = remove(&cx, "reviewer", Force::No).expect_err("a session uses the package");
    assert_eq!(error.code(), ErrorCode::PackageInUse);
    assert!(
        error.to_string().contains(&session.to_string()),
        "the session is listed: {error}"
    );
    assert_eq!(
        steps(&error.to_error_object()),
        [(
            Some("pandra agent remove reviewer --force".to_owned()),
            false
        )]
    );

    let removed = remove(&cx, "reviewer", Force::Yes).expect("forced");
    assert_eq!(
        removed,
        [RemovedReference {
            reference: "reviewer".to_owned(),
            agent: "reviewer".to_owned(),
            name: "reviewer".to_owned(),
            version: Some("0.1.0".to_owned()),
            package_digest: Some(digest),
            package_deleted: false,
            approval_removed: None,
        }]
    );
    assert_eq!(stored(&temp), [digest.hex()]);
}

/// A Git identity that holds a package only by one reference, a commit or a branch, which a
/// session uses: the refusal of the bare identity gives that reference's removal with
/// `--force`, as the removal would need it.
#[test]
fn the_steps_of_a_bare_git_reference_force_a_package_sessions_use() {
    let git = "https://git.example.com/acme/agents.git//r";
    let commit = "c".repeat(40);
    for (reference, shown) in [
        (
            RemoteRef::PinnedCommit(commit.clone()),
            format!("{git}@{commit}"),
        ),
        (RemoteRef::GitRef("main".to_owned()), format!("{git}@main")),
    ] {
        let temp = TempDir::new();
        let (_dir, cx) = project(&temp);
        let digest = build_into_store(&cx);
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
                    reference,
                    digest,
                    commit: Some(commit.clone()),
                    now: "2026-11-10T09:00:00Z".parse().expect("a timestamp"),
                    registry_names: BTreeMap::new(),
                },
                &NoPackageUsers,
            )
            .expect("recorded");
        drop(lock);
        record_session(&cx, digest);
        // The local name goes; the Git reference is the package's last holder.
        remove(&cx, "reviewer", Force::No).expect("another holder remains");

        let object = remove(&cx, git, Force::No)
            .expect_err("no default branch")
            .to_error_object();

        assert_eq!(
            steps(&object),
            [(Some(format!("pandra agent remove {shown} --force")), false)],
            "{shown}"
        );
    }
}

#[test]
fn rm_force_takes_the_approval_of_a_package_sessions_keep() {
    let temp = TempDir::new();
    let (_dir, cx) = project(&temp);
    let digest = build_into_store(&cx);
    let source = Identity::Oci("ghcr.io/acme/reviewer".to_owned());
    let subject = ApprovalSubject::Source(source.clone());
    let store = Store::open(cx.dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = block_on(locks.store(|| {})).expect("lock");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                name: Some(crate::common::stored_name(&store, &digest)),
                holder: pandra_state::FetchHolder::Installed,
                identity: source,
                reference: RemoteRef::Tag("1.2.0".to_owned()),
                digest,
                commit: None,
                now: "2026-11-10T09:00:00Z".parse().expect("a timestamp"),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);
    record_session(&cx, digest);
    // The local name goes; the tag is the package's last holder.
    remove(&cx, "reviewer", Force::No).expect("another holder remains");
    let lock = block_on(locks.store(|| {})).expect("lock");
    Approvals::open(cx.dirs())
        .expect("approvals")
        .put(
            &lock,
            &ApprovalRecord {
                subject: subject.clone(),
                approved_digest: digest,
                servers: BTreeMap::new(),
                tools: BTreeMap::new(),
                hooks: Vec::new(),
                hook_dirs: BTreeMap::new(),
                approved_at: "2026-11-10T10:00:00Z".parse().expect("a timestamp"),
            },
        )
        .expect("approve");
    drop(lock);
    let approval = || {
        Approvals::read_only(cx.dirs())
            .get(&subject)
            .expect("read the approval")
    };

    let error = remove(&cx, "ghcr.io/acme/reviewer:1.2.0", Force::No).expect_err("in use");
    assert_eq!(error.code(), ErrorCode::PackageInUse);
    assert!(approval().is_some(), "a refusal keeps the approval");

    let removed = remove(&cx, "ghcr.io/acme/reviewer:1.2.0", Force::Yes).expect("forced");
    assert_eq!(
        removed
            .iter()
            .map(|removed| (
                removed.package_deleted,
                removed
                    .approval_removed
                    .as_ref()
                    .map(|entry| entry.subject.as_str())
            ))
            .collect::<Vec<_>>(),
        [(false, Some("ghcr.io/acme/reviewer"))]
    );
    assert_eq!(approval(), None);
    assert_eq!(stored(&temp), [digest.hex()]);
    // The record keeps the session's package for a pull, but the identity holds no agent.
    let selected = pandra_ops::selected_package_digest(&cx, "ghcr.io/acme/reviewer")
        .expect_err("only a session holds it");
    assert_eq!(selected.code(), ErrorCode::AgentNotFound);
    let written = crate::config_set::set(
        &cx,
        pandra_ops::Scope::Agent("ghcr.io/acme/reviewer".to_owned()),
        "env.X",
        "1",
    )
    .expect_err("only a session holds it");
    assert_eq!(written.code(), ErrorCode::AgentNotFound);
}

#[test]
fn name_move_keeps_a_used_package() {
    let temp = TempDir::new();
    let (dir, cx) = project(&temp);
    let first = build_into_store(&cx);
    record_session(&cx, first);
    fs::write(dir.join("instructions.md"), "Review the diff.\n").expect("edit the instructions");

    let second = build_into_store(&cx);
    let mut both = [first.hex(), second.hex()];
    both.sort();
    assert_eq!(stored(&temp), both);
}

#[test]
fn bare_digest_lists_its_sessions() {
    let temp = TempDir::new();
    let (_dir, cx) = project(&temp);
    let digest = build_into_store(&cx);
    let session = record_session(&cx, digest);
    remove(&cx, "reviewer", Force::Yes).expect("forced");

    let error = block_on(resolve_agent(&cx, &digest.to_string())).expect_err("no identity");
    assert_eq!(error.code(), ErrorCode::PackageWithoutIdentity);
    let object = error.to_error_object();
    assert!(
        object.message.contains(&session.to_string()),
        "the session is listed: {}",
        object.message
    );
    assert_eq!(
        object.details.expect("details")["sessions"],
        serde_json::json!([session.to_string()])
    );
}

/// A session record that cannot be used could name the package a name moves away from, so the
/// package stays and the build warns; only a record of an older form gets the step that removes
/// its session.
#[test]
fn a_name_move_keeps_the_package_while_a_record_cannot_be_used() {
    let session = SessionId::from_random_bytes([9; 16]);
    let rows = [
        (
            "older form",
            Unusable::OlderForm,
            Some(format!("pandra session remove --force {session}")),
        ),
        (
            "damaged",
            Unusable::Damaged,
            Some(format!("pandra session remove --force {session}")),
        ),
    ];
    for (row, unusable, step) in rows {
        let temp = TempDir::new();
        let (dir, cx) = project(&temp);
        let first = build_into_store(&cx);
        let record = plant_unusable_record(&cx, session, unusable);
        fs::write(dir.join("instructions.md"), "Review the diff.\n").expect("edit");

        let built = block_on(build(
            &cx,
            BuildRequest {
                project: None,
                output: BuildOutput::Store { name: None },
                lockfile: LockfileMode::Frozen,
            },
        ))
        .unwrap_or_else(|error| panic!("{row}: the name moves: {error}"));

        let second = built.package.package_digest;
        assert_eq!(
            identities(&cx, second),
            [reviewer()],
            "{row}: the name moved"
        );
        let mut both = [first.hex(), second.hex()];
        both.sort();
        assert_eq!(stored(&temp), both, "{row}: the old package stays");
        let [warning] = built.warnings.as_slice() else {
            panic!("{row}: one warning: {:?}", built.warnings);
        };
        assert_eq!(warning.code, IssueCode::PackageKept, "{row}");
        assert!(
            warning.message.contains(&first.to_string()),
            "{row}: the old package is named: {}",
            warning.message
        );
        assert!(
            warning.message.contains(&record.display().to_string()),
            "{row}: the record is named: {}",
            warning.message
        );
        assert!(
            warning
                .message
                .ends_with("so no package it may name is deleted"),
            "{row}: {}",
            warning.message
        );
        let details = warning.details.as_ref().expect("details");
        assert_eq!(
            details["remediation"][0]["command"].as_str(),
            step.as_deref(),
            "{row}: {details}"
        );
    }
}

/// The last name of a package is removed only with `--force` while a session record cannot be
/// used; the package then stays with a warning.
#[test]
fn rm_of_the_last_name_while_a_record_cannot_be_used_needs_force() {
    let session = SessionId::from_random_bytes([9; 16]);
    let remove_session = format!("pandra session remove --force {session}");
    let rows: [fn(Digest) -> String; 2] = [
        |_| "reviewer".to_owned(),
        |digest| format!("reviewer@{digest}"),
    ];
    for reference_of in rows {
        let temp = TempDir::new();
        let (_dir, cx) = project(&temp);
        let digest = build_into_store(&cx);
        plant_unusable_record(&cx, session, Unusable::OlderForm);
        let reference = reference_of(digest);
        let request = |force| AgentRemoveRequest {
            references: vec![reference.clone()],
            force,
        };

        let error = block_on(agent_rm(&cx, request(Force::No))).expect_err("refused");
        assert_eq!(error.code(), ErrorCode::RecordInvalid, "{reference}");
        assert_eq!(
            steps(&error.to_error_object()),
            [
                (
                    Some(format!("pandra agent remove {reference} --force")),
                    false
                ),
                (Some(remove_session.clone()), true),
            ],
            "{reference}"
        );
        assert_eq!(identities(&cx, digest), [reviewer()], "{reference}: kept");

        let removed = block_on(agent_rm(&cx, request(Force::Yes))).expect("forced");
        assert_eq!(identities(&cx, digest), [], "{reference}: the name is gone");
        assert_eq!(
            stored(&temp),
            [digest.hex()],
            "{reference}: the package stays"
        );
        let [warning] = removed.warnings.as_slice() else {
            panic!("{reference}: one warning: {:?}", removed.warnings);
        };
        assert_eq!(warning.code, IssueCode::PackageKept, "{reference}");
        let details = warning.details.as_ref().expect("details");
        assert_eq!(
            details["remediation"][0]["command"].as_str(),
            Some(remove_session.as_str()),
            "{reference}: {details}"
        );
    }
}

/// A bare Git identity whose only holder is a pinned commit, while a session record cannot be
/// used: the refusal gives the pinned reference with `--force`, which removes it.
#[test]
fn the_step_of_a_bare_identity_names_its_pinned_holder() {
    let git = "https://git.example.com/acme/agents.git//r";
    let commit = "c".repeat(40);
    let temp = TempDir::new();
    let (_dir, cx) = project(&temp);
    let digest = build_into_store(&cx);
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
                reference: RemoteRef::PinnedCommit(commit.clone()),
                digest,
                commit: Some(commit.clone()),
                now: "2026-11-10T09:00:00Z".parse().expect("a timestamp"),
                registry_names: BTreeMap::new(),
            },
            &NoPackageUsers,
        )
        .expect("recorded");
    drop(lock);
    remove(&cx, "reviewer", Force::No).expect("the Git reference still holds it");
    let session = SessionId::from_random_bytes([9; 16]);
    plant_unusable_record(&cx, session, Unusable::OlderForm);
    let pinned = format!("{git}@{commit}");

    let object = remove(&cx, git, Force::No)
        .expect_err("no default branch")
        .to_error_object();

    assert_eq!(
        steps(&object),
        [(Some(format!("pandra agent remove {pinned} --force")), false)]
    );
    let printed = steps(&object)[0].0.clone().expect("a command");
    let words = shlex::split(&printed).expect("a shell command line");
    let [_, _, _, reference, _] = words.as_slice() else {
        panic!("five words: {words:?}");
    };
    remove(&cx, reference, Force::Yes).expect("the printed step removes it");
    assert_eq!(identities(&cx, digest), [], "nothing holds the package");
    assert_eq!(stored(&temp), [digest.hex()], "the package stays");
}

/// Two names refused together by one session record that cannot be used: the error gives the
/// session's removal once and each name's removal with `--force`.
#[test]
fn a_refusal_of_several_names_keeps_each_step() {
    let temp = TempDir::new();
    let (_, cx) = project(&temp);
    build_into_store(&cx);
    // Another project, so each name is its package's last.
    let observer = temp.path().join("observer");
    fs::create_dir(&observer).expect("create the second project directory");
    let other = context(&temp, &observer);
    block_on(init(&other, InitRequest::default())).expect("init");
    build_into_store(&other);
    let session = SessionId::from_random_bytes([9; 16]);
    plant_unusable_record(&cx, session, Unusable::OlderForm);

    let error = block_on(agent_rm(
        &cx,
        AgentRemoveRequest {
            references: vec!["reviewer".to_owned(), "observer".to_owned()],
            force: Force::No,
        },
    ))
    .expect_err("both refused");

    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    assert_eq!(
        steps(&error.to_error_object()),
        [
            (
                Some("pandra agent remove reviewer --force".to_owned()),
                false
            ),
            (
                Some(format!("pandra session remove --force {session}")),
                true
            ),
            (
                Some("pandra agent remove observer --force".to_owned()),
                false
            ),
        ]
    );
}
