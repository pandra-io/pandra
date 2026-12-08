//! `Tree::from_directory` against real directories.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;
use std::process::Command;

use pandra_package::{
    EntryKind, FileMode, Limits, MAX_FILE_BYTES, Node, PathError, PathProblem, Tree, TreeError,
};
use pandra_test_support::TempDir;

fn write(dir: &Path, name: &str, mode: u32) {
    let path = dir.join(name);
    fs::write(&path, name).expect("write test file");
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("set test file mode");
}

fn mkfifo(path: &Path) {
    let status = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
}

#[test]
fn tree_from_directory_reads_files_dirs_and_exec_bits() {
    let dir = TempDir::new();
    write(dir.path(), "a.txt", 0o644);
    // Only the owner's execute bit counts.
    write(dir.path(), "group-exec", 0o654);
    write(dir.path(), "owner-exec", 0o744);
    fs::hard_link(dir.path().join("a.txt"), dir.path().join("b.txt")).unwrap();
    fs::create_dir(dir.path().join("empty")).unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    write(&dir.path().join("sub"), "nested.txt", 0o644);

    let tree = Tree::from_directory(dir.path(), &Limits::default()).unwrap();

    assert_eq!(tree.iter().count(), 7, "the root is not an entry");
    assert_eq!(tree.file("a.txt").unwrap().mode(), FileMode::Regular);
    assert_eq!(tree.file("a.txt").unwrap().contents(), b"a.txt");
    assert_eq!(tree.file("group-exec").unwrap().mode(), FileMode::Regular);
    assert_eq!(
        tree.file("owner-exec").unwrap().mode(),
        FileMode::Executable
    );
    assert_eq!(
        tree.file("b.txt").unwrap().contents(),
        b"a.txt",
        "a second hard link is another ordinary file"
    );
    assert!(matches!(tree.get("empty"), Some(Node::Directory)));
    assert!(matches!(tree.get("sub"), Some(Node::Directory)));
    assert_eq!(
        tree.file("sub/nested.txt").unwrap().contents(),
        b"nested.txt"
    );
}

#[test]
fn tree_from_directory_rejects_oversized_file_without_reading_it() {
    let dir = TempDir::new();
    let path = dir.path().join("huge");
    let file = fs::File::create(&path).unwrap();
    // Sparse, so it takes no disk space; reading it would take 8 GiB of memory.
    file.set_len(MAX_FILE_BYTES + 1).unwrap();
    // Unreadable, so that an attempt to read it fails with `Io`, while the size check still sees
    // the size in its metadata. A root user bypasses the mode, and then the test proves only the
    // size check.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();

    let err = Tree::from_directory(dir.path(), &Limits::default()).unwrap_err();

    assert!(
        matches!(&err, TreeError::TooLarge { path, .. } if path == "huge"),
        "{err:?}"
    );
}

// APFS and other macOS file systems refuse names that are not UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn tree_from_directory_rejects_non_utf8_name() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let dir = TempDir::new();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(
        dir.path().join("sub").join(OsStr::from_bytes(b"bad\xFF")),
        "",
    )
    .unwrap();

    let err = Tree::from_directory(dir.path(), &Limits::default()).unwrap_err();

    assert!(
        matches!(&err, TreeError::NonUtf8Name { parent, name } if parent == "sub" && name == "bad\u{FFFD}"),
        "{err:?}"
    );
}

#[test]
fn tree_from_directory_rejects_symlink() {
    let dir = TempDir::new();
    write(dir.path(), "target.txt", 0o644);
    symlink("target.txt", dir.path().join("link")).unwrap();

    let err = Tree::from_directory(dir.path(), &Limits::default()).unwrap_err();

    assert!(
        matches!(&err, TreeError::UnsupportedEntry { path, kind } if path == "link" && *kind == EntryKind::SymbolicLink),
        "{err:?}"
    );
}

#[test]
fn tree_from_directory_rejects_fifo() {
    let dir = TempDir::new();
    fs::create_dir(dir.path().join("sub")).unwrap();
    mkfifo(&dir.path().join("sub").join("pipe"));

    let err = Tree::from_directory(dir.path(), &Limits::default()).unwrap_err();

    assert!(
        matches!(&err, TreeError::UnsupportedEntry { path, kind } if path == "sub/pipe" && *kind == EntryKind::Fifo),
        "{err:?}"
    );
}

#[test]
fn tree_from_directory_rejects_non_nfc_name() {
    let dir = TempDir::new();
    write(dir.path(), "cafe\u{301}.md", 0o644);

    let err = Tree::from_directory(dir.path(), &Limits::default()).unwrap_err();

    assert!(
        matches!(
            err,
            TreeError::Path(PathError {
                problem: PathProblem::NotNfc,
                ..
            })
        ),
        "{err:?}"
    );
}

#[test]
fn tree_from_directory_reports_first_problem_in_name_order() {
    let dir = TempDir::new();
    mkfifo(&dir.path().join("b-pipe"));
    symlink("nowhere", dir.path().join("a-link")).unwrap();

    let err = Tree::from_directory(dir.path(), &Limits::default()).unwrap_err();

    assert!(
        matches!(&err, TreeError::UnsupportedEntry { path, .. } if path == "a-link"),
        "{err:?}"
    );
}

#[test]
fn from_directory_stops_at_the_entry_limit() {
    let dir = TempDir::new();
    for name in ["a", "b", "c"] {
        write(dir.path(), name, 0o644);
    }
    let limits = Limits {
        max_entries: 2,
        ..Limits::default()
    };

    let err = Tree::from_directory(dir.path(), &limits).unwrap_err();

    // Exactly at the limit is allowed.
    fs::remove_file(dir.path().join("c")).unwrap();
    assert_eq!(
        Tree::from_directory(dir.path(), &limits)
            .unwrap()
            .iter()
            .count(),
        2
    );
    assert!(
        matches!(err, TreeError::TooManyEntries { limit: 2 }),
        "{err:?}"
    );
}

#[test]
fn from_directory_stops_at_the_byte_limit() {
    let dir = TempDir::new();
    for name in ["a", "b"] {
        fs::write(dir.path().join(name), [0_u8; 600]).unwrap();
    }
    let limits = Limits {
        max_bytes: 1000,
        ..Limits::default()
    };

    let err = Tree::from_directory(dir.path(), &limits).unwrap_err();

    // Exactly at the limit is allowed.
    fs::write(dir.path().join("b"), [0_u8; 400]).unwrap();
    assert_eq!(
        Tree::from_directory(dir.path(), &limits)
            .unwrap()
            .iter()
            .count(),
        2
    );
    assert!(
        matches!(err, TreeError::TooManyBytes { limit: 1000 }),
        "{err:?}"
    );
}

#[test]
fn from_directory_handles_deep_nesting() {
    // Deep enough to show the walk keeps going, shallow enough for every platform's path length
    // limit; the walk keeps its directories on an explicit stack instead of recursing.
    const DEPTH: usize = 100;
    let dir = TempDir::new();
    let mut deepest = dir.path().to_path_buf();
    for _ in 0..DEPTH {
        deepest.push("d");
    }
    fs::create_dir_all(&deepest).unwrap();
    fs::write(deepest.join("leaf.txt"), "x").unwrap();

    let tree = Tree::from_directory(dir.path(), &Limits::default()).unwrap();

    assert_eq!(tree.iter().count(), DEPTH + 1);
    let leaf = format!("{}/leaf.txt", ["d"; DEPTH].join("/"));
    assert_eq!(tree.file(&leaf).unwrap().contents(), b"x");
}
