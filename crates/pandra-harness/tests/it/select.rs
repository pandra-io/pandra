//! The order in which a run selects a harness installation.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use pandra_harness::managed::{
    ManagedHarness, Pin, ReleaseVersion, Selected, SelectionInput, SelectionProblem,
    release_version, select_installation,
};
use pandra_protocol::HarnessKind;
use pandra_test_support::TempDir;

fn m(version: &str) -> ManagedHarness {
    let dir = PathBuf::from("/data/harnesses/claude-code").join(version);
    ManagedHarness {
        harness: HarnessKind::ClaudeCode,
        version: release_version(version).expect("a release"),
        entry: dir.join("claude"),
        dir,
    }
}

/// What a row expects: the managed version and whether it was pinned, a path, or a problem.
#[derive(Debug, PartialEq, Eq)]
enum Expect {
    Managed(String, bool),
    PinnedPath(PathBuf),
    SearchPath(PathBuf),
    Problem(SelectionProblem),
}

fn shape(result: Result<Selected, SelectionProblem>) -> Expect {
    match result {
        Ok(Selected::Managed {
            installation,
            pinned,
        }) => Expect::Managed(installation.version.as_str().to_owned(), pinned),
        Ok(Selected::PinnedPath { path }) => Expect::PinnedPath(path),
        Ok(Selected::SearchPath { path }) => Expect::SearchPath(path),
        Err(problem) => Expect::Problem(problem),
    }
}

/// A row: its name, `--harness-version`, the pin, whether `claude` is on `PATH`, the managed
/// installations, and what is selected.
type Row<'a> = (
    &'static str,
    Option<&'a ReleaseVersion>,
    Option<&'a Pin>,
    bool,
    Vec<ManagedHarness>,
    Expect,
);

#[test]
fn the_order_is_flag_pin_path_then_newest_managed() {
    let temp = TempDir::new();
    let q = temp.path().join("pinned-claude");
    fs::write(&q, b"#!/bin/sh\n").expect("write");
    fs::set_permissions(&q, fs::Permissions::from_mode(0o755)).expect("chmod");
    let p = temp.path().join("bin/claude");
    let missing = temp.path().join("nonexistent/claude");
    let v = |text| release_version(text).expect("a release");
    let (v311, v300) = (v("2.1.311"), v("2.1.300"));
    let pin_path = Pin::Path(q.clone());
    let pin_missing = Pin::Path(missing.clone());
    let pin_300 = Pin::Version(v300);
    let rows: [Row<'_>; 8] = [
        (
            "the flag over the file's path",
            Some(&v311),
            Some(&pin_path),
            true,
            vec![m("2.1.311")],
            Expect::Managed("2.1.311".to_owned(), true),
        ),
        (
            "a flag version not installed",
            Some(&v311),
            None,
            true,
            vec![],
            Expect::Problem(SelectionProblem::PinnedVersionMissing {
                version: v311.clone(),
            }),
        ),
        (
            "the pin, not the newest",
            None,
            Some(&pin_300),
            true,
            vec![m("2.1.300"), m("2.1.311")],
            Expect::Managed("2.1.300".to_owned(), true),
        ),
        (
            "a path pin over PATH",
            None,
            Some(&pin_path),
            true,
            vec![m("2.1.311")],
            Expect::PinnedPath(q),
        ),
        (
            "a missing path pin",
            None,
            Some(&pin_missing),
            true,
            vec![m("2.1.311")],
            Expect::Problem(SelectionProblem::PinnedPathMissing { path: missing }),
        ),
        (
            "PATH over managed",
            None,
            None,
            true,
            vec![m("2.1.311")],
            Expect::SearchPath(p.clone()),
        ),
        (
            "the numerically newest managed",
            None,
            None,
            false,
            // 2.1.99 is the maximum as text; the numbers make 2.1.100 the newest.
            vec![m("2.1.99"), m("2.1.100"), m("2.1.98")],
            Expect::Managed("2.1.100".to_owned(), false),
        ),
        (
            "nothing",
            None,
            None,
            false,
            vec![],
            Expect::Problem(SelectionProblem::NotInstalled),
        ),
    ];
    for (name, flag_version, pin, on_path, managed, expected) in rows {
        let input = SelectionInput {
            flag_version,
            pin,
            on_path: on_path.then_some(p.as_path()),
            managed: &managed,
        };
        assert_eq!(shape(select_installation(&input)), expected, "{name}");
    }
}
