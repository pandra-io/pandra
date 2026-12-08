//! Finding a program on the snapshot's `PATH`.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::EnvVars;

/// The permission bits that let someone execute a file.
const EXECUTE_BITS: u32 = 0o111;

/// Returns the first executable regular file named `name` in the `PATH` of `env`, or `None`.
///
/// Empty and relative entries are skipped, because they would make the program depend on the
/// current directory. Links are followed to decide what the entry is, but the path is returned as
/// `PATH` names it, not canonicalized, so a run records what was found. A file counts as executable
/// when any of its execute bits is set.
pub fn find_program(name: &str, env: &EnvVars) -> Option<PathBuf> {
    let path = env.get("PATH")?;
    // `split_paths` only parses the value it is given; it reads nothing from the process.
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
}

/// Reports whether `path` is, after following links, a regular file with an execute bit set.
pub fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.permissions().mode() & EXECUTE_BITS != 0
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use pandra_test_support::TempDir;

    use super::*;

    /// Writes a program at `path` with the permission bits `mode`.
    fn program(path: &Path, mode: u32) {
        fs::write(path, b"#!/bin/sh\n").expect("write program");
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set mode");
    }

    #[test]
    fn the_first_executable_file_is_found_as_path_names_it() {
        let temp = TempDir::new();
        let dir = |name: &str| {
            let dir = temp.path().join(name);
            fs::create_dir(&dir).expect("create directory");
            dir
        };
        let not_executable = dir("not-executable");
        program(&not_executable.join("claude"), 0o644);
        let directory = dir("directory");
        fs::create_dir(directory.join("claude")).expect("create a directory named claude");
        let relative = dir("relative");
        program(&relative.join("claude"), 0o755);
        let target = dir("target");
        program(&target.join("claude"), 0o755);
        let linked = temp.path().join("linked");
        symlink(&target, &linked).expect("link the directory");

        // A relative entry that reaches `relative` from the current directory: enough `..` to
        // climb to the root, then the rest of the absolute path.
        let current = std::env::current_dir().expect("current directory");
        let up: PathBuf = current.components().skip(1).map(|_| "..").collect();
        let relative_entry = up.join(relative.strip_prefix("/").expect("absolute"));
        assert!(
            relative_entry.join("claude").is_file(),
            "the relative entry names a program, so only the rule skips it"
        );

        let entries = [
            not_executable,
            directory,
            PathBuf::new(),
            relative_entry,
            linked.clone(),
        ];
        let path = std::env::join_paths(entries).expect("join PATH");
        let env = EnvVars::from_vars([("PATH".into(), path)]);

        assert_eq!(find_program("claude", &env), Some(linked.join("claude")));
        assert_eq!(find_program("codex", &env), None);
    }
}
