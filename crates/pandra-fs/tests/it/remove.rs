//! Tree removal and random bytes against real directories.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};

use pandra_fs::{random_bytes, remove_tree};
use pandra_test_support::TempDir;

#[test]
fn removes_read_only_directories() {
    let temp = TempDir::new();
    let tree = temp.path().join("tree");
    let nested = tree.join("a/b");
    fs::create_dir_all(&nested).expect("create tree");
    let file = nested.join("file");
    fs::write(&file, "x").expect("write file");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).expect("lock file");
    for dir in [&nested, &tree.join("a")] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).expect("lock directory");
    }

    remove_tree(&tree).expect("remove tree");

    assert!(!tree.exists());
}

#[test]
fn never_follows_links() {
    let temp = TempDir::new();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).expect("create outside");
    fs::write(outside.join("keep"), "x").expect("write outside file");
    let tree = temp.path().join("tree");
    fs::create_dir(&tree).expect("create tree");
    symlink(&outside, tree.join("link")).expect("create link");
    let locked = tree.join("locked");
    fs::create_dir(&locked).expect("create locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("lock directory");

    remove_tree(&tree).expect("remove tree");

    assert!(!tree.exists());
    assert!(outside.join("keep").exists());
}

#[test]
fn random_bytes_differ() {
    // 16 random bytes colliding is not chance: it means the source is broken.
    assert_ne!(
        random_bytes::<16>().expect("first"),
        random_bytes::<16>().expect("second")
    );
}
