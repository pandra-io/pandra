//! Generated and external workspaces.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;

use pandra_fs::{Dirs, EnvVars, LockDir};
use pandra_protocol::SessionId;
use pandra_state::{
    SessionError, Sessions, WorkspaceError, WorkspaceOwner, external_workspace, has_content,
};
use pandra_test_support::TempDir;

use crate::store_lock;

struct Fixture {
    home: TempDir,
    sessions: Sessions,
}

fn fixture() -> Fixture {
    let home = TempDir::new();
    let dirs =
        Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs");
    let sessions = Sessions::open(&dirs).expect("open");
    Fixture { home, sessions }
}

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

fn names(dir: &std::path::Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("read_dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect()
}

#[test]
fn generated_workspaces_are_never_reused() {
    let fixture = fixture();
    let id = session_id(1);
    let path = fixture
        .sessions
        .create_generated(&WorkspaceOwner::Session(id))
        .expect("create");
    assert_eq!(path, fixture.sessions.workspaces_dir().join(id.short()));
    let mode = fs::metadata(&path).expect("metadata").permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    fixture
        .sessions
        .create_generated(&WorkspaceOwner::Session(id))
        .expect_err("the second creation");
}

#[test]
fn external_workspace_rules() {
    let fixture = fixture();
    let data = fixture.sessions.data_dir();
    let outside = fixture.home.path().join("outside");
    fs::create_dir(&outside).expect("mkdir");
    fs::write(outside.join("file"), "").expect("file");
    let inside = fixture
        .sessions
        .create_generated(&WorkspaceOwner::Session(session_id(2)))
        .expect("create");
    symlink(&outside, fixture.home.path().join("link")).expect("link");
    let into_data = fixture.home.path().join("into-data");
    symlink(&inside, &into_data).expect("link");

    assert!(matches!(
        external_workspace(&outside.join("missing"), data),
        Err(WorkspaceError::NotFound { .. })
    ));
    assert!(matches!(
        external_workspace(&outside.join("file"), data),
        Err(WorkspaceError::NotDirectory { .. })
    ));
    assert!(matches!(
        external_workspace(&inside, data),
        Err(WorkspaceError::InsideDataDir { .. })
    ));
    // A link into the data directory is judged by where it leads.
    assert!(matches!(
        external_workspace(&into_data, data),
        Err(WorkspaceError::InsideDataDir { .. })
    ));
    let canonical = fs::canonicalize(&outside).expect("canonicalize");
    assert_eq!(
        external_workspace(&fixture.home.path().join("link"), data).expect("through the link"),
        canonical
    );
    // Before a machine's first run the data directory does not exist, and holds nothing.
    assert_eq!(
        external_workspace(&outside, &fixture.home.path().join("no-data-yet"))
            .expect("no data directory yet"),
        canonical
    );
}

#[test]
fn taking_a_workspace_renames_before_deleting() {
    let fixture = fixture();
    let locks = LockDir::open(&fixture.sessions.data_dir().join("locks")).expect("locks");
    let tmp = fixture.sessions.data_dir().join("tmp");
    // A read-only top directory with a read-only directory inside, as a package's files could be.
    let rows: [(&str, u32); 2] = [("writable", 0o700), ("read-only top directory", 0o555)];
    for (index, (row, mode)) in rows.into_iter().enumerate() {
        let id = session_id(10 + u8::try_from(index).expect("small"));
        let path = fixture
            .sessions
            .create_generated(&WorkspaceOwner::Session(id))
            .expect("create");
        fs::create_dir(path.join("sub")).expect("mkdir");
        fs::write(path.join("sub").join("file"), "x").expect("file");
        fs::set_permissions(path.join("sub"), fs::Permissions::from_mode(0o555)).expect("chmod");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod");

        let pending = {
            let held = store_lock(&locks);
            fixture
                .sessions
                .take_workspace(&held, &WorkspaceOwner::Session(id))
                .expect(row)
                .expect("a workspace to take")
        };
        assert!(!path.exists(), "{row}: gone at once");
        assert_eq!(names(&tmp).len(), 1, "{row}: waiting in tmp");
        pending.finish().expect(row);
        assert!(names(&tmp).is_empty(), "{row}: tmp is empty again");

        let held = store_lock(&locks);
        assert!(
            fixture
                .sessions
                .take_workspace(&held, &WorkspaceOwner::Session(id))
                .expect(row)
                .is_none(),
            "{row}: already gone"
        );
    }
}

#[test]
fn a_link_in_a_workspaces_place_is_refused_and_its_target_left_as_it_was() {
    let fixture = fixture();
    let locks = LockDir::open(&fixture.sessions.data_dir().join("locks")).expect("locks");
    let tmp = fixture.sessions.data_dir().join("tmp");
    let owner = WorkspaceOwner::Session(session_id(1));
    let path = fixture.sessions.create_generated(&owner).expect("create");
    fs::remove_dir(&path).expect("make room for the link");
    let outside = fixture.home.path().join("outside");
    fs::create_dir(&outside).expect("mkdir");
    fs::write(outside.join("file"), "x").expect("file");
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).expect("chmod");
    symlink(&outside, &path).expect("plant a link");

    let taken = {
        let held = store_lock(&locks);
        fixture.sessions.take_workspace(&held, &owner)
    };

    assert!(
        matches!(taken, Err(SessionError::Io { .. })),
        "{:?}",
        taken.map(|pending| pending.map(|pending| pending.dir().to_path_buf()))
    );
    assert_eq!(fs::read_link(&path).expect("the link stays"), outside);
    let mode = fs::metadata(&outside).expect("stat").permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700, "the link's target keeps its mode");
    assert_eq!(fs::read(outside.join("file")).expect("read"), b"x");
    assert!(names(&tmp).is_empty(), "nothing waits in tmp");
}

#[test]
fn has_content_counts_any_entry() {
    let fixture = fixture();
    let dir: PathBuf = fixture.home.path().join("dir");
    fs::create_dir(&dir).expect("mkdir");
    assert!(!has_content(&dir).expect("empty"));
    fs::write(dir.join(".hidden"), "").expect("file");
    assert!(has_content(&dir).expect("one entry"));
}
