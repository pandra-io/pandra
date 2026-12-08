//! The repository a directory is in, as Pandra finds it without running Git.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;
use std::process::Command;

use pandra_fs::EnvVars;
use pandra_git::{RepositoryRoot, repository_root};
use pandra_test_support::TempDir;

/// A row of the table: the entries under the temporary directory, the start, the ceilings, and
/// the root expected. An entry ending in `/` is a directory, `P -> T` a link to `T` (absolute, or
/// else under the temporary directory), `P (fifo)` a FIFO, `P (unlistable)` makes the directory
/// `P` searchable but not readable, and any other a file. The ceilings are the variable's value
/// with paths under the temporary directory, and the temporary directory itself is always the
/// last entry, so no row reads above it.
struct Row {
    case: &'static str,
    entries: &'static [&'static str],
    start: &'static str,
    ceilings: &'static str,
    expected: Option<&'static str>,
}

const ROWS: &[Row] = &[
    Row {
        case: "a .git directory above",
        entries: &["R/.git/HEAD"],
        start: "R/a/b",
        ceilings: "",
        expected: Some("R"),
    },
    Row {
        case: "a nearer .git file",
        entries: &["R/.git/HEAD", "R/a/.git"],
        start: "R/a/b",
        ceilings: "",
        expected: Some("R/a"),
    },
    Row {
        case: "an empty .git directory is passed over",
        entries: &["R/.git/HEAD", "R/a/.git/"],
        start: "R/a",
        ceilings: "",
        expected: Some("R"),
    },
    Row {
        case: "the ceiling stops the search",
        entries: &["R/.git/HEAD"],
        start: "R/a",
        ceilings: "R",
        expected: None,
    },
    Row {
        case: "no .git at all",
        entries: &[],
        start: "R/a",
        ceilings: "",
        expected: None,
    },
    Row {
        case: "a .git directory without HEAD that is not empty",
        entries: &["R/.git/config"],
        start: "R/a",
        ceilings: "",
        expected: Some("R"),
    },
    Row {
        case: "a .git link counts as the directory it leads to, owned by the link",
        entries: &["R/.git -> /"],
        start: "R/a",
        ceilings: "",
        expected: Some("R"),
    },
    Row {
        case: "a .git link that leads nowhere is passed over",
        entries: &["R/.git -> nowhere"],
        start: "R/a",
        ceilings: "",
        expected: None,
    },
    Row {
        case: "a FIFO named .git is passed over",
        entries: &["R/.git/HEAD", "R/a/.git (fifo)"],
        start: "R/a",
        ceilings: "",
        expected: Some("R"),
    },
    Row {
        case: "a ceiling at the start stops nothing",
        entries: &["R/.git/HEAD"],
        start: "R/a",
        ceilings: "R/a",
        expected: Some("R"),
    },
    Row {
        case: "a ceiling reached through a link",
        entries: &["R/.git/HEAD", "L -> R"],
        start: "R/a",
        ceilings: "L",
        expected: None,
    },
    Row {
        case: "a ceiling written with ..",
        entries: &["R/.git/HEAD"],
        start: "R/a/b",
        ceilings: "R/a/..",
        expected: None,
    },
    Row {
        case: "a ceiling after an empty entry is not resolved",
        entries: &["R/.git/HEAD", "L -> R"],
        start: "R/a",
        ceilings: ":L",
        expected: Some("R"),
    },
    Row {
        case: "a ceiling after an empty entry keeps its ..",
        entries: &["R/.git/HEAD"],
        start: "R/a/b",
        ceilings: ":R/a/..",
        expected: Some("R"),
    },
    Row {
        case: "a ceiling after an empty entry with one trailing slash stops the search",
        entries: &["R/.git/HEAD"],
        start: "R/a",
        ceilings: ":R/",
        expected: None,
    },
    Row {
        case: "a ceiling after an empty entry with two trailing slashes stops nothing",
        entries: &["R/.git/HEAD"],
        start: "R/a",
        ceilings: ":R//",
        expected: Some("R"),
    },
    // Root lists the directory anyway, so this row tells only where the tests do not run as
    // root.
    Row {
        case: "a .git directory that cannot be listed counts",
        entries: &["R/.git/HEAD", "R/a/.git/HEAD", "R/a/.git (unlistable)"],
        start: "R/a",
        ceilings: "",
        expected: Some("R/a"),
    },
];

/// The repository root is the nearest directory, from the start up, whose `.git` leads to a
/// regular file or a directory not known to be empty, and `GIT_CEILING_DIRECTORIES` stops the
/// search as Git compares its entries.
#[test]
fn the_repository_root_is_the_nearest_git_entry() {
    for &Row {
        case,
        entries,
        start,
        ceilings,
        expected,
    } in ROWS
    {
        let dir = TempDir::new();
        let top = fs::canonicalize(dir.path()).expect("canonicalize");
        for entry in entries {
            make_entry(&top, entry);
        }
        fs::create_dir_all(top.join(start)).expect("create the start");
        let env = EnvVars::from_vars([(
            OsString::from("GIT_CEILING_DIRECTORIES"),
            ceiling_value(&top, ceilings),
        )]);
        let expected = expected.map(|found| top.join(found));
        assert_eq!(
            repository_root(&top.join(start), &env),
            expected.map(RepositoryRoot::Owned),
            "{case}"
        );
    }
}

/// `RepositoryRoot::find` searches from the path with its links resolved, so a link into a
/// repository finds that repository, and finds none for a path that cannot be resolved, even
/// inside one.
#[test]
fn find_searches_from_the_resolved_path() {
    let dir = TempDir::new();
    let top = fs::canonicalize(dir.path()).expect("canonicalize");
    for entry in ["R/.git/HEAD", "R/sub/", "O/link -> R/sub"] {
        make_entry(&top, entry);
    }
    let env = EnvVars::from_vars([(
        OsString::from("GIT_CEILING_DIRECTORIES"),
        top.clone().into(),
    )]);
    let rows = [
        (
            "a link into a repository from outside it",
            "O/link",
            Some(top.join("R")),
        ),
        (
            "a path that does not exist inside a repository",
            "R/missing",
            None,
        ),
    ];
    for (case, start, expected) in rows {
        assert_eq!(
            RepositoryRoot::find(&top.join(start), &env),
            expected.map(RepositoryRoot::Owned),
            "{case}"
        );
    }
}

/// Makes one entry of a row under `top`, as the row's table describes the forms.
fn make_entry(top: &Path, entry: &str) {
    let create_parent = |path: &Path| {
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the parents");
    };
    if let Some((link, target)) = entry.split_once(" -> ") {
        let path = top.join(link);
        create_parent(&path);
        symlink(top.join(target), &path).expect("create the link");
    } else if let Some(fifo) = entry.strip_suffix(" (fifo)") {
        let path = top.join(fifo);
        create_parent(&path);
        let status = Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo failed");
    } else if let Some(unlistable) = entry.strip_suffix(" (unlistable)") {
        fs::set_permissions(top.join(unlistable), fs::Permissions::from_mode(0o100))
            .expect("make the directory unlistable");
    } else if entry.ends_with('/') {
        fs::create_dir_all(top.join(entry)).expect("create the directory");
    } else {
        let path = top.join(entry);
        create_parent(&path);
        fs::write(&path, "").expect("write the file");
    }
}

/// `GIT_CEILING_DIRECTORIES` for a row: each entry of `ceilings` that is not empty under `top`,
/// written as it is, and then `top` itself.
fn ceiling_value(top: &Path, ceilings: &str) -> OsString {
    let mut value = OsString::new();
    for entry in ceilings.split(':').filter(|_| !ceilings.is_empty()) {
        if !entry.is_empty() {
            value.push(top);
            value.push("/");
            value.push(entry);
        }
        value.push(":");
    }
    value.push(top);
    value
}
