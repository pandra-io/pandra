//! Sessions as users of stored packages, and session names, over session records written as a
//! run writes them: under the store-wide lock, with the session's own lock held.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, EnvVars, LockDir, StoreLock};
use pandra_package::{Digest, FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{RunId, SessionId, SessionName, SessionState};
use pandra_state::testing::session_record;
use pandra_state::{
    AgentRef, Force, PackageUser, PackageUsers, Release, RemovalIntent, SessionError,
    SessionPackageUsers, SessionRecord, Sessions, Store, StoreError, UnusableRecord,
};
use pandra_test_support::TempDir;
use serde_json::json;

use crate::store_lock;

/// When the sessions in these tests were created.
const CREATED: &str = "2026-11-10T09:00:00Z";

/// A store and session records in a fresh home directory.
struct Fixture {
    _home: TempDir,
    dirs: Dirs,
    store: Store,
    locks: LockDir,
    sessions: Sessions,
}

impl Fixture {
    fn new() -> Self {
        let home = TempDir::new();
        let dirs = Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())]))
            .expect("dirs");
        let store = Store::open(&dirs).expect("open the store");
        let locks = store.lock_dir().expect("lock directory");
        let sessions = Sessions::open(&dirs).expect("open the sessions");
        Self {
            _home: home,
            dirs,
            store,
            locks,
            sessions,
        }
    }

    /// Takes the store-wide lock, which nothing else holds in a test's own data directory.
    fn lock(&self) -> StoreLock<'_> {
        store_lock(&self.locks)
    }

    /// Creates `record` as a run does, under the store-wide lock `lock`.
    fn create(&self, lock: &StoreLock<'_>, record: &SessionRecord) -> Result<(), SessionError> {
        let session_lock = self
            .sessions
            .lock_new_session(&record.id)
            .expect("lock the session");
        self.sessions.create_session(lock, &session_lock, record)
    }

    /// Creates the session `id` for `digest`, then moves it into `state` as its owner or a
    /// removal would.
    fn create_in(&self, lock: &StoreLock<'_>, id: SessionId, digest: Digest, state: SessionState) {
        let mut record = creating(&self.sessions, id, digest);
        let session_lock = self
            .sessions
            .lock_new_session(&id)
            .expect("lock the session");
        self.sessions
            .create_session(lock, &session_lock, &record)
            .expect("create");
        if state == SessionState::Creating {
            return;
        }
        record.state = state;
        record.owner = None;
        if state == SessionState::Removing {
            record.removal = Some(RemovalIntent {
                started_at: CREATED.parse().expect("a timestamp"),
                force: Force::No,
            });
        }
        self.sessions
            .update(&session_lock, &record)
            .expect("update");
    }

    /// The record file of the session `id`.
    fn session_file(&self, id: &SessionId) -> PathBuf {
        self.dirs
            .data_dir()
            .join("sessions")
            .join(id.to_string())
            .join("session.json")
    }
}

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

fn digest(byte: &str) -> Digest {
    format!("sha256:{}", byte.repeat(32))
        .parse()
        .expect("a digest")
}

/// A new session for `digest`, as its run records it before anything else exists.
fn creating(sessions: &Sessions, id: SessionId, digest: Digest) -> SessionRecord {
    let session = session_record(sessions.data_dir(), id);
    SessionRecord {
        state: SessionState::Creating,
        owner: Some(RunId::from_random_bytes([0xee; 16])),
        agent: AgentRef {
            package_digest: digest,
            ..session.agent
        },
        ..session
    }
}

fn user(id: SessionId) -> PackageUser {
    PackageUser {
        session_id: id.to_string(),
    }
}

/// A package with no name that only its `description` tells from others.
fn package(description: &str) -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "description": description,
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

#[test]
fn users_are_found_in_every_state() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let used = digest("ab");
    let states = [
        SessionState::Creating,
        SessionState::Idle,
        SessionState::Removing,
    ];
    for (byte, state) in (1..).zip(states) {
        fixture.create_in(&lock, session_id(byte), used, state);
    }

    let users = SessionPackageUsers::new(&fixture.dirs);
    assert_eq!(
        users.users_of(&lock, &used).expect("scan"),
        [
            user(session_id(1)),
            user(session_id(2)),
            user(session_id(3))
        ]
    );
    assert_eq!(users.users_of(&lock, &digest("cd")).expect("scan"), []);
}

/// Plants an unusable record at its path.
type Plant<'a> = &'a dyn Fn(&Fixture, &StoreLock<'_>, &Path);

/// A record that cannot be used may be the one that names the package, so the package is kept;
/// every record but one that a newer Pandra wrote names the session a forced removal clears it
/// with.
#[test]
fn unreadable_records_keep_packages() {
    let older_form = |fixture: &Fixture, lock: &StoreLock<'_>, file: &Path| {
        fixture.create_in(lock, session_id(1), digest("ab"), SessionState::Idle);
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(file).expect("read")).expect("JSON");
        record
            .as_object_mut()
            .expect("an object")
            .remove("added_instructions")
            .expect("the field");
        fs::write(file, record.to_string()).expect("plant");
    };
    let damaged = |_: &Fixture, _: &StoreLock<'_>, file: &Path| {
        fs::create_dir(file.parent().expect("the session's directory")).expect("create");
        fs::write(file, "{").expect("plant");
    };
    let newer = |_: &Fixture, _: &StoreLock<'_>, file: &Path| {
        fs::create_dir(file.parent().expect("the session's directory")).expect("create");
        fs::write(file, r#"{"version": 2}"#).expect("plant");
    };
    let rows: [(&str, Plant<'_>, Option<SessionId>); 3] = [
        ("damaged", &damaged, Some(session_id(1))),
        ("older form", &older_form, Some(session_id(1))),
        ("newer", &newer, None),
    ];
    for (row, plant, session) in rows {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let staged = fixture.store.stage(&package("one")).expect("stage");
        let digest = *fixture
            .store
            .publish(&lock, staged)
            .expect("publish")
            .digest();
        let file = fixture.session_file(&session_id(1));
        plant(&fixture, &lock, &file);
        let record = UnusableRecord {
            path: file,
            removable: session,
        };

        let users = SessionPackageUsers::new(&fixture.dirs);
        let error = users.users_of(&lock, &digest).expect_err("unreadable");
        assert!(
            matches!(&error, StoreError::SessionsUnreadable(found) if *found == record),
            "{row}: {error:?}"
        );
        let released = fixture
            .store
            .release_package(&lock, &digest, &users)
            .expect("released");
        assert!(
            matches!(&released, (Release::KeptForUnusableRecord(found), None) if *found == record),
            "{row}: {released:?}"
        );
        assert!(
            fixture.store.package(&digest).expect("look up").is_some(),
            "{row}: the package is kept"
        );
    }
}

#[test]
fn names_are_unique_across_sessions() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let named = |byte: u8, name: &str| SessionRecord {
        name: Some(SessionName::try_new(name).expect("a name")),
        ..creating(&fixture.sessions, session_id(byte), digest("ab"))
    };
    fixture.create(&lock, &named(1, "pr-12")).expect("create");

    let error = fixture
        .create(&lock, &named(2, "pr-12"))
        .expect_err("the name is taken");
    assert!(
        matches!(
            &error,
            SessionError::NameTaken { name, session }
                if name.as_str() == "pr-12" && *session == session_id(1)
        ),
        "{error:?}"
    );
    assert_eq!(fixture.sessions.read(&session_id(2)).expect("read"), None);

    fixture
        .create(&lock, &named(3, "pr-13"))
        .expect("another name");
}
