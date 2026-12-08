//! The read-only listings completion reads: they create nothing and skip what they cannot read.

use std::collections::BTreeMap;
use std::fs;

use pandra_fs::{Dirs, EnvVars};
use pandra_package::{Digest, FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{Identity, LocalName, RunId, SessionId, SessionName, SessionState};
use pandra_state::testing::session_record;
use pandra_state::{
    AgentRef, BindRequest, ConfigUse, FetchHolder, ListedSession, NameChoice, NameOrigin,
    NoPackageUsers, PackageApproval, RecordedFetch, RemoteRef, SessionRecord, Sessions, Store,
    list_local_names, list_references, list_short_names, listed_sessions,
};
use pandra_test_support::TempDir;
use serde_json::json;

use crate::store_lock;

const NOW: &str = "2026-11-12T09:00:00Z";

fn dirs(home: &TempDir) -> Dirs {
    Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs")
}

fn package() -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        manifest,
        FileMode::Regular,
    )
    .expect("insert");
    Package::from_tree(tree).expect("package")
}

/// The record of the session `review` of the local name `reviewer`, as its run creates it.
fn session(sessions: &Sessions, id: SessionId, digest: Digest) -> SessionRecord {
    SessionRecord {
        name: Some(SessionName::try_new("review").expect("a name")),
        state: SessionState::Creating,
        owner: Some(RunId::from_random_bytes([0xee; 16])),
        agent: AgentRef {
            identity: Identity::LocalName(LocalName::try_new("reviewer").expect("a name")),
            package_digest: digest,
            approval: PackageApproval::default(),
        },
        ..session_record(sessions.data_dir(), id)
    }
}

/// A data directory with the local name `reviewer`, the reference `ghcr.io/acme/x:1.0`, and one
/// session named `review`, written as the commands write them.
fn populated(dirs: &Dirs) -> SessionId {
    let store = Store::open(dirs).expect("open the store");
    let locks = store.lock_dir().expect("lock directory");
    let lock = store_lock(&locks);
    let staged = store.stage(&package()).expect("stage");
    let digest = *store.publish(&lock, staged).expect("publish").digest();
    store
        .bind_name(
            &lock,
            &BindRequest {
                manifest_name: "reviewer".parse().expect("a name"),
                name: NameChoice::FromManifest(LocalName::try_new("reviewer").expect("a name")),
                digest,
                origin: NameOrigin::Build {
                    project_dir: "/p".to_owned(),
                },
                config: ConfigUse::Unused,
                now: NOW.parse().expect("a timestamp"),
                builder: "pandra 0.1.0".to_owned(),
            },
            &NoPackageUsers,
        )
        .expect("bind");
    store
        .record_fetch(
            &lock,
            &RecordedFetch {
                identity: Identity::Oci("ghcr.io/acme/x".to_owned()),
                reference: RemoteRef::Tag("1.0".to_owned()),
                digest,
                name: Some("reviewer".parse().expect("a name")),
                commit: None,
                now: NOW.parse().expect("a timestamp"),
                registry_names: BTreeMap::new(),
                holder: FetchHolder::Installed,
            },
            &NoPackageUsers,
        )
        .expect("record");
    let sessions = Sessions::open(dirs).expect("open the sessions");
    let id = SessionId::from_random_bytes([1; 16]);
    let session_lock = sessions.lock_new_session(&id).expect("lock the session");
    sessions
        .create_session(&lock, &session_lock, &session(&sessions, id, digest))
        .expect("create");
    id
}

fn reviewer_session(id: SessionId) -> ListedSession {
    ListedSession {
        id,
        name: Some(SessionName::try_new("review").expect("a name")),
        agent: Identity::LocalName(LocalName::try_new("reviewer").expect("a name")),
    }
}

#[test]
fn a_missing_data_directory_stays_missing() {
    let home = TempDir::new();
    let dirs = dirs(&home);

    assert_eq!(list_local_names(&dirs), Vec::<String>::new());
    assert_eq!(list_references(&dirs), Vec::<String>::new());
    assert_eq!(list_short_names(&dirs), Vec::<String>::new());
    assert_eq!(listed_sessions(&dirs), Vec::new());

    assert_eq!(
        fs::read_dir(home.path()).expect("list the home").count(),
        0,
        "nothing is created in the home"
    );
}

#[test]
fn unreadable_records_are_skipped() {
    let other_session = SessionId::from_random_bytes([2; 16]).to_string();
    // (case, file under the data directory, its content)
    let rows = [
        (
            "a stray file among references",
            "store/references/stray.json",
            "{}",
        ),
        (
            "a reference that is not JSON",
            "store/references/broken.json",
            "{",
        ),
        (
            "a session record that is not JSON",
            "sessions/ID/session.json",
            "{",
        ),
    ];
    for (case, file, content) in rows {
        let home = TempDir::new();
        let dirs = dirs(&home);
        let id = populated(&dirs);
        let path = dirs.data_dir().join(file.replace("ID", &other_session));
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the parent");
        fs::write(&path, content).expect("plant");

        assert_eq!(list_references(&dirs), ["ghcr.io/acme/x:1.0"], "{case}");
        assert_eq!(listed_sessions(&dirs), [reviewer_session(id)], "{case}");
    }
}

#[test]
fn a_record_filed_under_another_identity_is_skipped() {
    let home = TempDir::new();
    let dirs = dirs(&home);
    populated(&dirs);
    let references = dirs.data_dir().join("store/references");
    let [record]: [std::path::PathBuf; 1] = fs::read_dir(&references)
        .expect("the records")
        .map(|entry| entry.expect("an entry").path())
        .collect::<Vec<_>>()
        .try_into()
        .expect("one record");
    fs::rename(&record, references.join(format!("{}.json", "0".repeat(64)))).expect("misfile");

    assert_eq!(list_references(&dirs), Vec::<String>::new());
}

#[test]
fn an_unreadable_names_record_lists_no_names() {
    let home = TempDir::new();
    let dirs = dirs(&home);
    populated(&dirs);
    fs::write(dirs.data_dir().join("store/names.json"), "{").expect("plant");

    assert_eq!(list_local_names(&dirs), Vec::<String>::new());
    assert_eq!(list_references(&dirs), ["ghcr.io/acme/x:1.0"]);
}

#[test]
fn a_short_name_that_a_local_name_has_is_listed_once() {
    let home = TempDir::new();
    let dirs = dirs(&home);
    // `ghcr.io/acme/x:1.0` is installed with the manifest name `reviewer`, which is also the local
    // name of the same package.
    populated(&dirs);

    assert_eq!(list_local_names(&dirs), ["reviewer"]);
    assert_eq!(list_short_names(&dirs), Vec::<String>::new());
}
