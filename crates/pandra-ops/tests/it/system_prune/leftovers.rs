//! What prune removes from the data directory and the cache by age, and that it never follows a link.

use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::Duration;

use pandra_fs::LockDir;
use pandra_http::DownloadCache;
use pandra_ops::{PruneRequest, socket_path, system_prune_in};
use pandra_protocol::{ErrorCode, IssueCode, RunId, SessionId};
use pandra_test_support::TempDir;

use super::{Entry, Fixture, age, package, plant, run_record};

/// A day, the age from which a staging entry or a temporary file counts as a leftover.
const DAY: Duration = Duration::from_hours(24);

/// A minute less than [`DAY`].
const ALMOST_A_DAY: Duration = Duration::from_mins(24 * 60 - 1);

/// A minute more than [`DAY`].
const OVER_A_DAY: Duration = Duration::from_mins(24 * 60 + 1);

/// Whether prune removes a planted entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Removed,
    Kept,
}

/// A run whose owner listens on its socket and one whose owner died, with their sockets in the
/// socket directory or its fallback and their run records written.
struct Owners {
    live_run: RunId,
    dead_run: RunId,
    /// A run whose record names a socket outside the socket directories, as an owner that spelled
    /// the data directory another way would.
    elsewhere_run: RunId,
    live_socket: PathBuf,
    dead_socket: PathBuf,
    _listener: UnixListener,
}

impl Owners {
    fn new(fixture: &Fixture) -> Self {
        let sockets = fixture.data().join("run/sock");
        fs::create_dir_all(&sockets).expect("create the socket directory");
        let live_socket = socket_path(
            fixture.data(),
            fixture.fallback_root.path(),
            "00000000000a.sock",
        )
        .expect("a live socket path");
        let listener = UnixListener::bind(&live_socket).expect("listen");
        let dead_socket = socket_path(
            fixture.data(),
            fixture.fallback_root.path(),
            "00000000000b.sock",
        )
        .expect("a dead socket path");
        drop(UnixListener::bind(&dead_socket).expect("listen"));
        let live_run = RunId::from_random_bytes([1; 16]);
        let dead_run = RunId::from_random_bytes([2; 16]);
        let elsewhere_run = RunId::from_random_bytes([4; 16]);
        let elsewhere = fixture.data().join("elsewhere/00000000000d.sock");
        for (run, socket) in [
            (live_run, &live_socket),
            (dead_run, &dead_socket),
            (elsewhere_run, &elsewhere),
        ] {
            fixture
                .sessions
                .write_run(&run_record(run, socket))
                .expect("write the run record");
        }
        Self {
            live_run,
            dead_run,
            elsewhere_run,
            live_socket,
            dead_socket,
            _listener: listener,
        }
    }
}

#[tokio::test]
async fn leftovers() {
    use Entry::{Dir, File};
    use Fate::{Kept, Removed};
    let fixture = Fixture::new();
    let owners = Owners::new(&fixture);
    let data = fixture.data().to_owned();
    let tmp = data.join("tmp");
    let orphan = RunId::from_random_bytes([3; 16]);
    let new = Duration::ZERO;
    // (case, entry, what it is, its age, what prune does with it)
    let rows = [
        (
            "a removed package",
            tmp.join("remove-1-0"),
            Dir,
            new,
            Removed,
        ),
        (
            "a removed workspace",
            tmp.join("workspace-remove-1-0"),
            Dir,
            new,
            Removed,
        ),
        (
            "an old staging entry",
            tmp.join("stage-1-0"),
            Dir,
            OVER_A_DAY,
            Removed,
        ),
        (
            "a fresh staging entry",
            tmp.join("stage-1-1"),
            Dir,
            ALMOST_A_DAY,
            Kept,
        ),
        (
            "a dead run's launch",
            tmp.join(format!("launch-{}", owners.dead_run)),
            Dir,
            new,
            Removed,
        ),
        (
            "a live run's launch",
            tmp.join(format!("launch-{}", owners.live_run)),
            Dir,
            DAY * 2,
            Kept,
        ),
        (
            "an old launch without a run",
            tmp.join(format!("launch-{orphan}")),
            Dir,
            DAY * 2,
            Removed,
        ),
        ("an unknown entry", tmp.join("mine"), Dir, DAY * 2, Kept),
        (
            "a fresh launch whose socket is elsewhere",
            tmp.join(format!("launch-{}", owners.elsewhere_run)),
            Dir,
            new,
            Kept,
        ),
        (
            "an old temporary record",
            data.join("store/.names.json.1.0.tmp"),
            File,
            DAY * 2,
            Removed,
        ),
        (
            "a temporary file in a workspace",
            data.join("workspaces/x/.a.md.1.0.tmp"),
            File,
            DAY * 2,
            Kept,
        ),
        (
            "a temporary file in a home",
            data.join("environments/homes/x/.b.json.1.0.tmp"),
            File,
            DAY * 2,
            Kept,
        ),
    ];
    for (_, path, entry, entry_age, _) in &rows {
        plant(path, *entry, *entry_age);
    }

    let removed = fixture.prune().await;

    for (case, path, _, _, fate) in &rows {
        let gone = fs::symlink_metadata(path).is_err();
        assert_eq!(gone, *fate == Removed, "{case}");
    }
    assert!(owners.live_socket.exists(), "a live owner's socket");
    assert!(!owners.dead_socket.exists(), "a dead owner's socket");
    assert_eq!(removed.leftovers, 7);
}

#[tokio::test]
async fn links_are_never_followed() {
    let fixture = Fixture::new();
    let outside = TempDir::new();
    fs::write(outside.path().join("precious"), vec![b'x'; 4096]).expect("write a file");
    let data = fixture.data().to_owned();
    let tmp_link = data.join("tmp/remove-1-0");
    symlink(outside.path(), &tmp_link).expect("link from tmp/");
    let session_link = data
        .join("sessions")
        .join(SessionId::from_random_bytes([1; 16]).to_string());
    symlink(outside.path(), &session_link).expect("link a session directory");
    fs::write(outside.path().join(".session.json.1.0.tmp"), b"x").expect("write a file");
    age(&outside.path().join(".session.json.1.0.tmp"), DAY * 2);

    let document = fixture.prune_document().await;

    assert!(
        fs::symlink_metadata(&tmp_link).is_err(),
        "the link in tmp/ is removed"
    );
    assert!(
        fs::symlink_metadata(&session_link).is_ok(),
        "the session link stays"
    );
    assert!(outside.path().join("precious").is_file());
    assert!(outside.path().join(".session.json.1.0.tmp").is_file());
    assert_eq!(document.removed.leftovers, 1);
    assert_eq!(document.reclaimed_bytes, 0);

    // A session directory moved out and replaced by a link, its record still valid: prune with
    // `--sessions` leaves the record it points at alone.
    let fixture = Fixture::new();
    let digest = fixture.publish(&package("used"));
    let id = fixture.session_after(2, digest, None, None);
    let session_dir = fixture.data().join("sessions").join(id.to_string());
    let moved = outside.path().join("session");
    fs::rename(&session_dir, &moved).expect("move the session directory out");
    symlink(&moved, &session_dir).expect("link it back");

    let document = system_prune_in(
        &fixture.cx,
        PruneRequest { sessions: true },
        fixture.fallback_root.path(),
    )
    .await
    .expect("pruned");

    assert_eq!(document.sessions.expect("the sessions").removed, []);
    assert!(
        moved.join("session.json").is_file(),
        "the record behind the link stays"
    );
    assert!(fs::symlink_metadata(&session_dir).is_ok(), "the link stays");

    // A directory a step looks into, or one of its parents below the data or cache directory,
    // replaced by a link: the step is refused and reported, and nothing behind the link goes.
    let blob = "a".repeat(64);
    let nested = format!("sha256/{blob}");
    // (case, below the data or cache directory, the directory replaced by a link, what the link's
    // target holds)
    let rows = [
        ("a linked tmp/", Root::Data, "tmp", "my-remove-list"),
        (
            "a linked blob directory",
            Root::Data,
            "sources/sha256",
            blob.as_str(),
        ),
        (
            "a linked parent in the data directory",
            Root::Data,
            "sources",
            nested.as_str(),
        ),
        (
            "a linked parent in the cache directory",
            Root::Cache,
            "downloads",
            nested.as_str(),
        ),
    ];
    for (case, root, linked, planted) in rows {
        let fixture = Fixture::new();
        let target = TempDir::new();
        let planted = target.path().join(planted);
        fs::create_dir_all(planted.parent().expect("a parent")).expect("create the parent");
        fs::write(&planted, b"content").expect("plant a file");
        let root = match root {
            Root::Data => fixture.data().to_owned(),
            Root::Cache => fixture.cx.dirs().cache_dir().to_owned(),
        };
        let link = root.join(linked);
        fs::create_dir_all(link.parent().expect("a parent")).expect("create the parent");
        let _ = fs::remove_dir(&link);
        symlink(target.path(), &link).expect("plant the link");

        let error = system_prune_in(
            &fixture.cx,
            PruneRequest::default(),
            fixture.fallback_root.path(),
        )
        .await
        .expect_err(case);

        assert_eq!(
            error.to_error_object().code,
            ErrorCode::RemovalIncomplete,
            "{case}"
        );
        assert!(planted.exists(), "{case}: what the link points at stays");
    }
}

/// Which of Pandra's directories a row is below.
#[derive(Debug, Clone, Copy)]
enum Root {
    Data,
    Cache,
}

#[tokio::test]
async fn cache() {
    let fixture = Fixture::new();
    let downloads = DownloadCache::new(fixture.cx.dirs());
    downloads.put(b"one archive").expect("cache a download");
    downloads.put(b"another archive").expect("cache a download");
    let git = fixture.cx.dirs().cache_dir().join("git");
    let (fetched, idle) = (git.join("aa"), git.join("bb"));
    for repository in [&fetched, &idle] {
        fs::create_dir_all(repository.join("objects")).expect("create a Git cache");
    }
    // A fetch of the first one is in progress.
    let mut locks = LockDir::open(&fixture.data().join("locks")).expect("lock directory");
    let _fetching = locks.named("git-aa", || {}).await.expect("lock");
    let fnox = fixture.data().join("tools/fnox");
    for version in [pandra_secrets::FNOX_VERSION, "1.47.0"] {
        fs::create_dir_all(fnox.join(version)).expect("create a version");
        fs::write(fnox.join(version).join("fnox"), b"binary").expect("install fnox");
    }

    let document = fixture.prune_document().await;

    let removed = document.removed;
    assert_eq!(
        (
            removed.cached_downloads,
            removed.git_caches,
            removed.tool_versions
        ),
        (2, 1, 1)
    );
    assert!(fetched.is_dir(), "a Git cache being fetched stays");
    assert!(!idle.exists());
    assert_eq!(
        document
            .skipped
            .iter()
            .map(|issue| issue.code)
            .collect::<Vec<_>>(),
        [IssueCode::CacheInUse]
    );
    assert!(
        fnox.join(pandra_secrets::FNOX_VERSION)
            .join("fnox")
            .is_file()
    );
    assert!(!fnox.join("1.47.0").exists());
}
