//! The bounded walk against real directories: entry kinds, links, modes, and the budget.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use pandra_fs::{
    Budget, EntryType, FileRead, SpecialKind, Visit, WalkError, WalkItem, read_file_no_follow, walk,
};
use pandra_test_support::TempDir;

use crate::mkfifo;

/// A budget with room for every tree in these tests.
fn ample() -> Budget {
    Budget::new(100, 10_000)
}

fn include_all(_: &Path, _: EntryType) -> Visit {
    Visit::Include
}

fn write(path: &Path, contents: &str, mode: u32) {
    fs::write(path, contents).expect("write test file");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set test file mode");
}

fn plain(contents: &str) -> WalkItem {
    WalkItem::File {
        contents: contents.as_bytes().to_vec(),
        executable: false,
    }
}

fn executable(contents: &str) -> WalkItem {
    WalkItem::File {
        contents: contents.as_bytes().to_vec(),
        executable: true,
    }
}

#[test]
fn walk_reads_files_and_directories_in_order() {
    let dir = TempDir::new();
    let root = dir.path();
    fs::create_dir(root.join("a")).expect("create a");
    write(&root.join("a").join("b.txt"), "b", 0o644);
    // Byte-wise, `a.md` sorts between `a` and `a/b.txt` ('.' is below '/'); component-wise after both.
    write(&root.join("a.md"), "md", 0o644);
    fs::create_dir(root.join("empty")).expect("create empty");
    write(&root.join("run.sh"), "run", 0o755);
    // Any execute bit makes a file executable, not only the owner's.
    write(&root.join("tool"), "tool", 0o654);

    let items = walk(root, &mut ample(), &mut include_all).expect("walk");

    let expected = [
        (PathBuf::from("a"), WalkItem::Dir),
        (PathBuf::from("a.md"), plain("md")),
        (PathBuf::from("a/b.txt"), plain("b")),
        (PathBuf::from("empty"), WalkItem::Dir),
        (PathBuf::from("run.sh"), executable("run")),
        (PathBuf::from("tool"), executable("tool")),
    ];
    assert_eq!(items, expected);
}

#[test]
fn walk_lists_every_link_and_follows_none() {
    let outside = TempDir::new();
    write(&outside.path().join("secret.txt"), &"s".repeat(100), 0o644);
    write(&outside.path().join("other.txt"), "o", 0o644);
    let dir = TempDir::new();
    let root = dir.path();
    write(&root.join("file.txt"), "hello", 0o644);
    symlink(outside.path(), root.join("t-dir-link")).expect("link to a directory");
    fs::create_dir(root.join("sub")).expect("create sub");
    symlink(
        outside.path().join("secret.txt"),
        root.join("sub").join("a-file-link"),
    )
    .expect("link to a file");

    // Exactly the tree's own four entries, two of them links, and five bytes: entering the linked
    // directory or reading the linked file would exceed the budget, and that error would win.
    let error =
        walk(root, &mut Budget::new(4, 5), &mut include_all).expect_err("links are refused");
    let WalkError::Links { links } = &error else {
        panic!("expected Links, got {error:?}");
    };
    assert_eq!(
        links,
        &[
            PathBuf::from("sub/a-file-link"),
            PathBuf::from("t-dir-link")
        ],
        "sorted byte-wise, not in the order the walk met them"
    );

    // Links count as entries, so a tree of links cannot grow the list past the budget.
    let error = walk(root, &mut Budget::new(3, 5), &mut include_all).expect_err("one entry short");
    assert!(
        matches!(error, WalkError::TooManyEntries { limit: 3 }),
        "{error:?}"
    );
}

#[test]
fn walk_skips_filtered_entries_before_checks() {
    let dir = TempDir::new();
    let root = dir.path();
    write(&root.join("keep.txt"), "keep", 0o644);
    let modules = root.join("node_modules");
    fs::create_dir(&modules).expect("create node_modules");
    symlink("/tmp/x", modules.join("bin")).expect("link inside");
    mkfifo(&modules.join("pipe"));
    // A link to a directory is offered to the filter as a file, as Git's ignore rules see it.
    symlink(&modules, root.join("cache")).expect("link");

    let mut seen = Vec::new();
    let mut filter = |path: &Path, entry_type: EntryType| {
        seen.push((path.to_path_buf(), entry_type));
        if path == Path::new("node_modules") || path == Path::new("cache") {
            Visit::Skip
        } else {
            Visit::Include
        }
    };
    // Room for `keep.txt` alone: skipped entries are not counted.
    let items = walk(root, &mut Budget::new(1, 4), &mut filter)
        .expect("skipped entries are neither checked nor counted");

    assert_eq!(items, [(PathBuf::from("keep.txt"), plain("keep"))]);
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        seen,
        [
            (PathBuf::from("cache"), EntryType::File),
            (PathBuf::from("keep.txt"), EntryType::File),
            (PathBuf::from("node_modules"), EntryType::Dir),
        ],
        "a skipped directory is not entered"
    );
}

#[test]
fn walk_rejects_special_files() {
    let dir = TempDir::new();
    let root = dir.path();
    fs::create_dir(root.join("sub")).expect("create sub");
    mkfifo(&root.join("sub").join("pipe"));

    let error = walk(root, &mut ample(), &mut include_all).expect_err("a FIFO is refused");

    assert!(
        matches!(&error, WalkError::Unsupported { path, kind: SpecialKind::Fifo } if path == Path::new("sub/pipe")),
        "{error:?}"
    );
}

#[test]
fn walk_reports_a_root_link_with_its_target() {
    let dir = TempDir::new();
    let link = dir.path().join("skill-link");
    // Never followed, so it does not matter whether the target exists.
    symlink("/tmp/x", &link).expect("link");

    // `join("")` adds a trailing separator; the operating system resolves a link spelled with one,
    // or with `/.`, unless the walk checks the path without them.
    for spelled in [link.clone(), link.join(""), link.join(".")] {
        let error =
            walk(&spelled, &mut ample(), &mut include_all).expect_err("a root link is refused");
        assert!(
            matches!(&error, WalkError::RootIsLink { root, target } if *root == link && target == Path::new("/tmp/x")),
            "{}: {error:?}",
            spelled.display()
        );
        let message = error.to_string();
        assert!(
            !message.contains("skill-link") && !message.contains("/tmp/x"),
            "{message}"
        );
    }

    // A root that does not end in a name cannot be checked for a link.
    let parent = dir.path().join("..");
    let error = walk(&parent, &mut ample(), &mut include_all).expect_err("a root ending in ..");
    assert!(
        matches!(&error, WalkError::RootInvalid { root } if *root == parent),
        "{error:?}"
    );

    // A root that is a file is not a directory to walk.
    let file_root = dir.path().join("file.txt");
    write(&file_root, "x", 0o644);
    let error = walk(&file_root, &mut ample(), &mut include_all).expect_err("a file root");
    assert!(
        matches!(&error, WalkError::RootNotDirectory { root } if *root == file_root),
        "{error:?}"
    );
}

#[test]
fn walk_stops_when_the_budget_is_exhausted() {
    // Three entries holding eight bytes.
    let dir = TempDir::new();
    let root = dir.path();
    write(&root.join("a.txt"), "abcd", 0o644);
    write(&root.join("b.txt"), "efgh", 0o644);
    fs::create_dir(root.join("c")).expect("create c");

    let rows = [(3, 8, None), (2, 8, Some("entries")), (3, 7, Some("bytes"))];
    for (max_entries, max_bytes, refused) in rows {
        let result = walk(
            root,
            &mut Budget::new(max_entries, max_bytes),
            &mut include_all,
        );
        match (result, refused) {
            (Ok(items), None) => assert_eq!(items.len(), 3),
            (Err(WalkError::TooManyEntries { limit }), Some("entries")) => {
                assert_eq!(limit, max_entries);
            }
            (Err(WalkError::TooManyBytes { limit }), Some("bytes")) => {
                assert_eq!(limit, max_bytes);
            }
            (other, _) => panic!("{max_entries} entries, {max_bytes} bytes: {other:?}"),
        }
    }

    // One budget across two walks: the second finds what the first left.
    let mut shared = Budget::new(6, 12);
    walk(root, &mut shared, &mut include_all).expect("the first walk fits");
    assert_eq!(
        (shared.remaining_entries(), shared.remaining_bytes()),
        (3, 4)
    );
    let error = walk(root, &mut shared, &mut include_all).expect_err("the second does not");
    assert!(
        matches!(error, WalkError::TooManyBytes { limit: 12 }),
        "{error:?}"
    );
}

#[test]
fn read_file_no_follow_reads_only_a_regular_file() {
    let dir = TempDir::new();
    let script = dir.path().join("run.sh");
    write(&script, "run", 0o755);

    let mut budget = Budget::new(5, 10);
    let read = read_file_no_follow(&script, &mut budget).expect("read");
    assert_eq!(
        read,
        FileRead {
            contents: b"run".to_vec(),
            executable: true,
        }
    );
    assert_eq!(
        (budget.remaining_entries(), budget.remaining_bytes()),
        (4, 7),
        "one entry and its bytes"
    );

    let licenses = dir.path().join("LICENSES");
    fs::create_dir(&licenses).expect("create LICENSES");
    let error = read_file_no_follow(&licenses, &mut ample()).expect_err("a directory");
    assert!(
        matches!(&error, WalkError::IsDirectory { path } if *path == licenses),
        "{error:?}"
    );

    // A link to a directory, spelled with a trailing separator so the operating system would
    // resolve it.
    let link = dir.path().join("LICENSE");
    symlink(&licenses, &link).expect("link");
    let error = read_file_no_follow(&link.join(""), &mut ample()).expect_err("a link");
    assert!(
        matches!(&error, WalkError::RootIsLink { root, target } if *root == link && *target == licenses),
        "{error:?}"
    );

    // Refused before it is opened: opening a FIFO with no writer would block.
    let pipe = dir.path().join("pipe");
    mkfifo(&pipe);
    let error = read_file_no_follow(&pipe, &mut ample()).expect_err("a FIFO");
    assert!(
        matches!(&error, WalkError::Unsupported { path, kind: SpecialKind::Fifo } if *path == pipe),
        "{error:?}"
    );
}
