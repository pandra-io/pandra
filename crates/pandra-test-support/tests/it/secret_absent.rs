//! `assert_secret_absent` finds a canary in file contents and in file names, so a later absence
//! check proves something.

use std::fs;

use pandra_test_support::{TempDir, assert_secret_absent};

const CANARY: &str = "canary-6f1c2a";

fn tree_without_canary() -> TempDir {
    let dir = TempDir::new();
    fs::create_dir_all(dir.path().join("a/b")).expect("create the tree");
    fs::write(
        dir.path().join("a/b/state.json"),
        "{\"token\":\"pandra-ph-0\"}",
    )
    .expect("write a file");
    fs::write(dir.path().join("top.txt"), "nothing here").expect("write a file");
    dir
}

#[test]
#[should_panic(expected = "state.json")]
fn assert_secret_absent_finds_values() {
    let dir = tree_without_canary();
    fs::write(
        dir.path().join("a/b/state.json"),
        format!("{{\"token\":\"{CANARY}\"}}"),
    )
    .unwrap();
    assert_secret_absent(dir.path(), CANARY);
}

#[test]
#[should_panic(expected = "canary-6f1c2a.log")]
fn assert_secret_absent_finds_names() {
    let dir = tree_without_canary();
    fs::write(dir.path().join("a/canary-6f1c2a.log"), "").unwrap();
    assert_secret_absent(dir.path(), CANARY);
}
