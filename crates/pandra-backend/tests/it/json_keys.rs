//! Keys merged into a JSON file of the harness home that the harness also writes: every other key
//! is kept, anything but a JSON object is refused and left as it is, and the file is read only as
//! a regular file of bounded size.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

use pandra_backend::apply_json_keys;
use pandra_harness::JsonKey;
use pandra_test_support::TempDir;
use serde_json::{Value, json};

/// The most bytes of the file read.
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

/// The keys a Claude Code TUI launch sets, for a workspace at `/w`.
fn keys() -> Vec<JsonKey> {
    vec![
        JsonKey {
            pointer: vec!["hasCompletedOnboarding".to_owned()],
            value: json!(true),
        },
        JsonKey {
            pointer: vec![
                "projects".to_owned(),
                "/w".to_owned(),
                "hasTrustDialogAccepted".to_owned(),
            ],
            value: json!(true),
        },
    ]
}

fn read(path: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read the file")).expect("JSON")
}

#[test]
fn json_keys_merge() {
    let merged = [
        (
            "a missing file is created",
            None,
            json!({"hasCompletedOnboarding": true, "projects": {"/w": {"hasTrustDialogAccepted": true}}}),
        ),
        (
            "other keys are kept",
            Some(
                json!({"a": 1, "hasCompletedOnboarding": false, "projects": {"/x": {"k": 2}, "/w": {"other": 3}}}),
            ),
            json!({"a": 1, "hasCompletedOnboarding": true, "projects": {"/x": {"k": 2}, "/w": {"other": 3, "hasTrustDialogAccepted": true}}}),
        ),
    ];
    for (name, before, after) in merged {
        let home = TempDir::new();
        let path = home.path().join(".claude.json");
        if let Some(before) = &before {
            fs::write(&path, serde_json::to_vec(before).expect("JSON")).expect("write");
        }
        apply_json_keys(home.path(), ".claude.json", &keys()).expect(name);
        assert_eq!(read(&path), after, "{name}");
    }

    let refused: [(&str, &[u8]); 3] = [
        ("an array", b"[1]"),
        (
            "an object whose key on the way is not one",
            br#"{"projects": 5}"#,
        ),
        ("not JSON", b"{\"a\":"),
    ];
    for (name, before) in refused {
        let home = TempDir::new();
        let path = home.path().join(".claude.json");
        fs::write(&path, before).expect("write");
        apply_json_keys(home.path(), ".claude.json", &keys()).expect_err(name);
        assert_eq!(
            fs::read(&path).expect("read"),
            before,
            "{name}: left as it was"
        );
    }
}

#[test]
fn json_file_reads_are_bounded() {
    let home = TempDir::new();
    let path = home.path().join(".claude.json");
    // A valid object that padding after it takes one byte past the bound.
    let mut text = br#"{"a":1}"#.to_vec();
    text.resize(MAX_FILE_BYTES + 1, b' ');
    fs::write(&path, &text).expect("write");
    apply_json_keys(home.path(), ".claude.json", &keys()).expect_err("too large");

    text.truncate(MAX_FILE_BYTES);
    fs::write(&path, &text).expect("write");
    apply_json_keys(home.path(), ".claude.json", &keys()).expect("at the bound");
    assert_eq!(read(&path)["a"], json!(1));
}

#[test]
fn matching_keys_leave_a_private_file_in_place() {
    let home = TempDir::new();
    let path = home.path().join(".claude.json");
    let original = br#"{"hasCompletedOnboarding":true,"projects":{"/w":{"hasTrustDialogAccepted":true}},"other":1}"#;
    fs::write(&path, original).expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("set private mode");
    let inode = fs::metadata(&path).expect("metadata").ino();

    apply_json_keys(home.path(), ".claude.json", &keys()).expect("keys already match");
    assert_eq!(fs::metadata(&path).expect("metadata").ino(), inode);
    assert_eq!(fs::read(&path).expect("read"), original);

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("set wider mode");
    apply_json_keys(home.path(), ".claude.json", &keys()).expect("make private");
    assert_eq!(fs::metadata(&path).expect("metadata").mode() & 0o777, 0o600);

    let linked = home.path().join("linked.json");
    fs::hard_link(&path, &linked).expect("plant a hard link");
    apply_json_keys(home.path(), ".claude.json", &keys()).expect("make an independent copy");
    assert_ne!(
        fs::metadata(&path).expect("metadata").ino(),
        fs::metadata(&linked).expect("linked metadata").ino(),
    );
}

#[test]
fn a_planted_link_is_not_followed() {
    let home = TempDir::new();
    let outside = home.path().join("outside.json");
    fs::write(&outside, b"{}").expect("write");
    let path = home.path().join("home");
    fs::create_dir(&path).expect("the home");
    symlink(&outside, path.join(".claude.json")).expect("plant a link");
    apply_json_keys(&path, ".claude.json", &keys()).expect_err("a link");
    assert_eq!(
        fs::read(&outside).expect("read"),
        b"{}",
        "the target is untouched"
    );
}

/// The key a credentialed Antigravity CLI launch sets, in a file below the home.
fn provider() -> Vec<JsonKey> {
    vec![JsonKey {
        pointer: vec!["modelProvider".to_owned()],
        value: json!("gemini"),
    }]
}

#[test]
fn a_file_below_the_home_keeps_its_other_keys() {
    let home = TempDir::new();
    let dir = home.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&dir).expect("the folders");
    fs::write(
        dir.join("settings.json"),
        br#"{"modelProvider":"vertex","gcp":{"project":"p"}}"#,
    )
    .expect("write");

    apply_json_keys(
        home.path(),
        ".gemini/antigravity-cli/settings.json",
        &provider(),
    )
    .expect("applied");

    assert_eq!(
        read(&dir.join("settings.json")),
        json!({"modelProvider": "gemini", "gcp": {"project": "p"}})
    );
}

#[test]
fn a_path_below_the_home_is_refused_through_a_link_or_out_of_it() {
    let temp = TempDir::new();
    let home = temp.path().join("home");
    let outside = temp.path().join("outside");
    fs::create_dir_all(outside.join("antigravity-cli")).expect("the outside folders");
    fs::write(outside.join("antigravity-cli/settings.json"), b"{}").expect("write");
    fs::create_dir(&home).expect("the home");
    symlink(&outside, home.join(".gemini")).expect("plant a link");
    fs::create_dir(home.join("real")).expect("a folder");

    for (name, case) in [
        (".gemini/antigravity-cli/settings.json", "a link on the way"),
        (
            "real/../.gemini/antigravity-cli/settings.json",
            "a parent part",
        ),
        ("missing/settings.json", "a missing folder"),
    ] {
        apply_json_keys(&home, name, &provider()).expect_err(case);
    }
    assert_eq!(
        fs::read(outside.join("antigravity-cli/settings.json")).expect("read"),
        b"{}",
        "the link's target is untouched"
    );
    assert!(!home.join("missing").exists(), "nothing is created");
}
