//! Opening a file below a directory without following a link below it.

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::symlink;
use std::path::Path;

use pandra_fs::{Opened, dirs_in_own_dir, open_regular_below};
use pandra_test_support::TempDir;

use crate::mkfifo;

/// What `open_regular_below` found, with a file's text, so that rows compare whole values.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    File(String),
    Missing,
    NotRegular,
}

fn open(root: &Path, path: &Path) -> Found {
    match open_regular_below(root, path).expect("open") {
        Opened::File(mut file) => {
            let mut text = String::new();
            file.read_to_string(&mut text).expect("read");
            Found::File(text)
        }
        Opened::Missing => Found::Missing,
        Opened::NotRegular => Found::NotRegular,
    }
}

#[test]
fn open_regular_below_follows_no_link_below_the_root() {
    let temp = TempDir::new();
    let outside = temp.path().join("outside");
    fs::create_dir_all(outside.join("d")).expect("create outside");
    fs::write(outside.join("d/f"), "outside").expect("write outside");
    let root = temp.path().join("root");
    fs::create_dir_all(root.join("a/b")).expect("create root");
    fs::write(root.join("a/b/f"), "inside").expect("write inside");
    symlink(outside.join("d"), root.join("a/linked")).expect("link a directory");
    symlink(outside.join("d/f"), root.join("a/b/link")).expect("link a file");
    mkfifo(&root.join("a/fifo"));
    // The root itself may be reached through a link.
    symlink(&root, temp.path().join("root-link")).expect("link the root");

    let rows = [
        ("a file", "a/b/f", Found::File("inside".to_owned())),
        (
            "a directory that is a link",
            "a/linked/f",
            Found::NotRegular,
        ),
        ("a file that is a link", "a/b/link", Found::NotRegular),
        ("a FIFO", "a/fifo", Found::NotRegular),
        ("a FIFO as a directory", "a/fifo/x", Found::NotRegular),
        ("a file as a directory", "a/b/f/x", Found::NotRegular),
        ("a missing file", "a/b/g", Found::Missing),
        ("a missing directory", "a/c/f", Found::Missing),
    ];
    for (case, below, expected) in rows {
        assert_eq!(open(&root, &root.join(below)), expected, "{case}");
    }
    let root_link = temp.path().join("root-link");
    assert_eq!(
        open(&root_link, &root_link.join("a/b/f")),
        Found::File("inside".to_owned()),
        "a root reached through a link"
    );
}

#[test]
fn open_regular_below_refuses_a_path_outside_the_root() {
    let temp = TempDir::new();
    let root = temp.path().join("root");
    fs::create_dir_all(&root).expect("create root");
    fs::write(temp.path().join("f"), "outside").expect("write outside");
    for (case, path) in [
        ("a path beside the root", temp.path().join("f")),
        ("a path through ..", root.join("../f")),
    ] {
        assert!(open_regular_below(&root, &path).is_err(), "{case}");
    }
}

/// The directories found in a directory below the root, which is reached without a link, and whose
/// names are looked up without following one.
#[test]
fn dirs_in_own_dir_follows_no_link() {
    let temp = TempDir::new();
    let outside = temp.path().join("outside");
    fs::create_dir_all(outside.join("s")).expect("create outside");
    let root = temp.path().join("root");
    fs::create_dir_all(root.join("a/status/one")).expect("create the status folder");
    fs::write(root.join("a/status/file"), "").expect("write a file");
    symlink(outside.join("s"), root.join("a/status/linked")).expect("link a folder");
    symlink(&outside, root.join("a/linked")).expect("link the status folder");
    fs::write(root.join("a/plain"), "").expect("write a file");
    let names = ["one", "file", "linked", "missing"];

    let found = |dir: &str| dirs_in_own_dir(&root, &root.join(dir), &names);

    assert_eq!(
        found("a/status").expect("readable"),
        Some(vec![true, false, false, false])
    );
    assert_eq!(found("a/gone").expect("readable"), None, "a missing folder");
    assert_eq!(
        found("gone/status").expect("readable"),
        None,
        "a missing parent"
    );
    for (case, dir) in [
        ("a folder that is a link", "a/linked"),
        ("a folder below a link", "a/linked/s"),
        ("a file", "a/plain"),
        ("a path outside the root", "../outside"),
    ] {
        assert!(found(dir).is_err(), "{case}");
    }
}
