//! Ownership locks that are only ever tried, and the state a reader derives for a session whose
//! owner died.
//!
//! A lock held "elsewhere" is held through a second `Sessions` value. Every attempt opens its own
//! file description, which `flock` excludes even inside one process, as it would another process.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pandra_fs::{Dirs, EnvVars};
use pandra_protocol::{RunId, SessionId, SessionState, Timestamp};
use pandra_state::testing::session_record;
use pandra_state::{
    LockAttempt, NativeConversation, SessionError, SessionLock, SessionRecord, SessionRun,
    Sessions, home_dir, is_socket_path,
};
use pandra_test_support::TempDir;

/// How long a lock attempt may take before the test fails instead of hanging on a wait.
const TIMEOUT: Duration = Duration::from_secs(10);

/// When the runs in these tests started.
const STARTED: &str = "2026-11-10T09:00:00Z";

/// When the session of a test changes under a reader.
const NOW: &str = "2026-11-10T10:00:00Z";

/// A control socket's name as owners choose it.
const SOCKET_NAME: &str = "0123456789ab.sock";

/// A data directory in a fresh home, with the `Sessions` this process uses on it.
struct Fixture {
    _home: TempDir,
    dirs: Dirs,
    sessions: Sessions,
}

fn fixture() -> Fixture {
    // Under `/tmp`, since a socket's path under the data directory must stay under 104 bytes on
    // macOS, where the temporary directory is long.
    let home = TempDir::new_in(Path::new("/tmp"));
    let dirs =
        Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs");
    let sessions = Sessions::open(&dirs).expect("open");
    Fixture {
        _home: home,
        dirs,
        sessions,
    }
}

impl Fixture {
    /// Another view of the same data directory, as another process would have.
    fn elsewhere(&self) -> Sessions {
        Sessions::open(&self.dirs).expect("open")
    }

    fn data(&self) -> &Path {
        self.sessions.data_dir()
    }

    fn session_file(&self, id: &SessionId) -> PathBuf {
        self.data()
            .join("sessions")
            .join(id.to_string())
            .join("session.json")
    }

    fn sockets(&self) -> PathBuf {
        self.data().join("run").join("sock")
    }

    /// Creates a session as its owner does: its lock, then its record.
    fn create_session(&self, record: &SessionRecord) -> SessionLock {
        let lock = self
            .sessions
            .lock_new_session(&record.id)
            .expect("lock the session");
        // Creating the session's directory is the step of creation that the store-wide lock
        // guards; updates only replace the record in it.
        fs::create_dir(self.session_file(&record.id).parent().expect("a directory"))
            .expect("create the session's directory");
        self.sessions
            .update(&lock, record)
            .expect("write the session");
        lock
    }
}

fn time(text: &str) -> Timestamp {
    text.parse().expect("a timestamp")
}

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

fn run_id(byte: u8) -> RunId {
    RunId::from_random_bytes([byte; 16])
}

fn utf8(path: &Path) -> String {
    path.to_str().expect("a UTF-8 path").to_owned()
}

/// An active session that `owner` took at the start.
fn owned_session(data: &Path, id: SessionId, owner: RunId) -> SessionRecord {
    let run = SessionRun {
        run_id: owner,
        activated_at: time(STARTED),
    };
    SessionRecord {
        state: SessionState::Active,
        owner: Some(owner),
        runs: vec![run],
        ..session_record(data, id)
    }
}

/// Runs `work` on its own thread and returns its result, failing the test if it does not finish,
/// so that an attempt that waits for a lock fails instead of hanging.
fn within_bound<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(work()));
    receiver
        .recv_timeout(TIMEOUT)
        .expect("the attempt returns without waiting")
}

#[test]
fn locks_are_try_only() {
    let fixture = fixture();
    let id = session_id(1);
    drop(fixture.create_session(&owned_session(fixture.data(), id, run_id(1))));

    let held = fixture.sessions.try_lock_session(&id).expect("try");
    assert!(matches!(held, LockAttempt::Acquired(_)), "{held:?}");
    let elsewhere = fixture.elsewhere();
    let (elsewhere, attempt) = within_bound(move || {
        let attempt = elsewhere.try_lock_session(&id);
        (elsewhere, attempt)
    });
    assert!(matches!(attempt, Ok(LockAttempt::Busy)), "{attempt:?}");
    drop(held);
    let again = elsewhere.try_lock_session(&id).expect("try");
    assert!(matches!(again, LockAttempt::Acquired(_)), "{again:?}");

    // A harness home has no record, and its lock file is created by the first attempt.
    let home = fixture.sessions.try_lock_home(&id).expect("try");
    assert!(home.is_some(), "the home lock is free");
    let (elsewhere, attempt) = within_bound(move || {
        let attempt = elsewhere.try_lock_home(&id).map(|lock| lock.is_some());
        (elsewhere, attempt)
    });
    assert!(matches!(attempt, Ok(false)), "{attempt:?}");
    drop(home);
    assert!(elsewhere.try_lock_home(&id).expect("try").is_some());
}

#[test]
fn creation_and_gone_are_distinct() {
    let fixture = fixture();
    let new = session_id(1);
    drop(
        fixture
            .sessions
            .lock_new_session(&new)
            .expect("a new session is locked before its record exists"),
    );
    // IDs are never reused, so the lock file of an earlier creation refuses a second one.
    let again = fixture.sessions.lock_new_session(&new);
    assert!(
        matches!(again, Err(SessionError::LockExists { .. })),
        "{again:?}"
    );
    let run = run_id(1);

    // A removal deletes the record before the lock file, so an attempt in between takes the lock
    // and finds no session.
    let removed = session_id(2);
    drop(fixture.create_session(&owned_session(fixture.data(), removed, run)));
    fs::remove_file(fixture.session_file(&removed)).expect("delete the record");
    let attempt = fixture.sessions.try_lock_session(&removed).expect("try");
    assert!(matches!(attempt, LockAttempt::Gone), "{attempt:?}");

    // Without a lock file there is nothing to lock, and none is left behind.
    let never = session_id(3);
    let attempt = fixture.sessions.try_lock_session(&never).expect("try");
    assert!(matches!(attempt, LockAttempt::Gone), "{attempt:?}");
    let lock_file = fixture
        .data()
        .join("locks")
        .join(format!("session-{never}.lock"));
    assert!(!lock_file.exists(), "no stray lock file");
}

type Update = fn(&Sessions, &SessionLock, &SessionRecord) -> Result<(), SessionError>;

#[test]
fn durable_and_ordered_updates_need_the_matching_lock() {
    let rows: [(&str, Update); 2] = [
        ("update", Sessions::update),
        ("update_ordered", Sessions::update_ordered),
    ];
    for (name, update) in rows {
        let fixture = fixture();
        let data = fixture.data().to_owned();
        let other = fixture.create_session(&owned_session(&data, session_id(1), run_id(1)));
        let record = owned_session(&data, session_id(2), run_id(1));
        let own = fixture.create_session(&record);
        let mut changed = record.clone();
        changed.updated_at = time(NOW);

        let error = update(&fixture.sessions, &other, &changed);
        assert!(
            matches!(error, Err(SessionError::WrongLock)),
            "{name}: {error:?}"
        );
        assert_eq!(
            fixture.sessions.read(&record.id).expect("read"),
            Some(record),
            "{name}"
        );
        update(&fixture.sessions, &own, &changed).expect(name);
        assert_eq!(
            fixture.sessions.read(&changed.id).expect("read"),
            Some(changed),
            "{name}"
        );
    }
}

/// Where a session's record says its harness keeps the transcript.
#[derive(Debug, Clone, Copy)]
enum Transcript {
    /// The record names none.
    Unrecorded,
    /// A file in the session's harness home.
    InHome,
    /// A file outside it, named through the home.
    OutsideHome,
}

#[test]
fn effective_state_is_derived_and_never_written() {
    struct Row {
        state: SessionState,
        resumable: bool,
        transcript: Transcript,
        expected: SessionState,
    }
    let rows = [
        Row {
            state: SessionState::Active,
            resumable: true,
            transcript: Transcript::Unrecorded,
            expected: SessionState::Idle,
        },
        // The owner died before the harness confirmed a conversation.
        Row {
            state: SessionState::Creating,
            resumable: false,
            transcript: Transcript::Unrecorded,
            expected: SessionState::Unavailable,
        },
        // The harness persisted the conversation, but the owner died before recording that.
        Row {
            state: SessionState::Active,
            resumable: false,
            transcript: Transcript::InHome,
            expected: SessionState::Idle,
        },
        Row {
            state: SessionState::Active,
            resumable: false,
            transcript: Transcript::OutsideHome,
            expected: SessionState::Unavailable,
        },
    ];
    let fixture = fixture();
    for (byte, row) in (1..).zip(rows) {
        let id = session_id(byte);
        let mut record = owned_session(fixture.data(), id, run_id(byte));
        record.state = row.state;
        record.resumable = row.resumable;
        let home = home_dir(fixture.data(), &id);
        fs::create_dir_all(&home).expect("create the harness home");
        let transcript = match row.transcript {
            Transcript::Unrecorded => None,
            Transcript::InHome => Some(home.join("transcript.jsonl")),
            // Lexically inside the home, but the file is in the directory of every home.
            Transcript::OutsideHome => Some(home.join("..").join("transcript.jsonl")),
        };
        if let Some(path) = &transcript {
            fs::write(path, "{}\n").expect("write the transcript");
        }
        record.conversation = Some(NativeConversation {
            id: "6f1c2a8e-0d4b-4c1e-9a7f-3b2d1e0c9f8a".to_owned(),
            path: transcript.as_deref().map(utf8),
        });
        let lock = fixture.create_session(&record);
        let before = fs::read(fixture.session_file(&id)).expect("read");

        // While the owner holds the lock, the record's state stands.
        let live = fixture.elsewhere().effective_state(&record).expect("state");
        assert_eq!(live, row.state, "{:?}", row.transcript);
        drop(lock);

        let derived = fixture.elsewhere().effective_state(&record).expect("state");
        assert_eq!(derived, row.expected, "{:?}", row.transcript);
        assert_eq!(
            fs::read(fixture.session_file(&id)).expect("read"),
            before,
            "a reader writes nothing"
        );
    }
}

#[test]
fn control_sockets_are_only_where_owners_put_them() {
    let fixture = fixture();
    let sockets = fixture.sockets();
    let root = TempDir::new();
    let rows = [
        (sockets.join(SOCKET_NAME), true),
        // Outside the socket directory, though lexically under it.
        (sockets.join("..").join(SOCKET_NAME), false),
        (sockets.join("keep-me-here.sock"), false),
    ];
    for (socket, accepted) in rows {
        assert_eq!(
            is_socket_path(fixture.data(), root.path(), &socket),
            accepted,
            "{}",
            socket.display()
        );
    }
}

#[test]
fn fallback_sockets_need_a_private_directory() {
    let fixture = fixture();
    let root = TempDir::new();
    let uid = fs::metadata(fixture.data()).expect("metadata").uid();
    let fallback = root.path().join(format!("pandra-{uid}"));
    let socket = fallback.join(SOCKET_NAME);
    fs::create_dir(&fallback).expect("create the fallback directory");
    let accepted = |mode| {
        fs::set_permissions(&fallback, fs::Permissions::from_mode(mode)).expect("chmod");
        is_socket_path(fixture.data(), root.path(), &socket)
    };
    assert!(accepted(0o700), "the owner's private directory");
    assert!(!accepted(0o755), "a directory others can read");
    assert!(accepted(0o700));

    // A link in the fallback's place, even to a private directory, is not the fallback.
    let target = root.path().join("private");
    fs::rename(&fallback, &target).expect("move the directory");
    symlink(&target, &fallback).expect("link");
    assert!(!is_socket_path(fixture.data(), root.path(), &socket));
}

#[test]
fn a_link_on_the_way_to_a_socket_is_refused() {
    let fixture = fixture();
    // Beside the fixture's home, since the run directory is renamed into it.
    let root = TempDir::new_in(Path::new("/tmp"));
    let sockets = fixture.sockets();
    let socket = sockets.join(SOCKET_NAME);
    let elsewhere = root.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create a directory elsewhere");
    let _listener = UnixListener::bind(elsewhere.join(SOCKET_NAME)).expect("bind a socket");
    let accepted = || is_socket_path(fixture.data(), root.path(), &socket);

    fs::create_dir_all(&sockets).expect("create the socket directory");
    let _owner = UnixListener::bind(&socket).expect("bind the owner's socket");
    assert!(accepted(), "an owner's socket");
    fs::remove_file(&socket).expect("remove the socket");
    assert!(accepted(), "a socket an owner has yet to bind");

    symlink(elsewhere.join(SOCKET_NAME), &socket).expect("link the socket");
    assert!(!accepted(), "a link in the socket's place");
    fs::remove_file(&socket).expect("remove the link");
    fs::write(&socket, "").expect("write a file");
    assert!(!accepted(), "a file that is not a socket");
    fs::remove_file(&socket).expect("remove the file");

    fs::remove_dir(&sockets).expect("remove the socket directory");
    symlink(&elsewhere, &sockets).expect("link the socket directory");
    assert!(!accepted(), "a link in the socket directory's place");
    fs::remove_file(&sockets).expect("remove the link");

    let run = sockets.parent().expect("the run directory");
    fs::rename(run, root.path().join("run")).expect("move the run directory");
    symlink(root.path().join("run"), run).expect("link the run directory");
    assert!(!accepted(), "a link in the run directory's place");
}
