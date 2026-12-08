//! Removes what killed tests left in the temporary directories before a test run starts.
//!
//! A test's `TempDir` is `pandra-PID-N`, named for the test's process, and is removed when the
//! test drops it. A test that nextest kills at its timeout, or that is killed any other way,
//! never drops it, so the directories of processes that are gone are removed here. Some tests
//! put theirs under `/tmp` instead of the temporary directory, since the latter is too long on
//! macOS for the sockets and titles they make, so both are swept.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::Duration;

use rustix::process::geteuid;

use crate::say;

/// How old a test's directory must be, by its modification time, before the sweep removes it:
/// nextest stops a test after 60 s (`.config/nextest.toml`), so no live test's directory is this
/// old, and a directory a test made after the process list was read is too young to be removed.
const MIN_AGE: Duration = Duration::from_mins(10);

/// Removes the test directories the user owns in each of `roots` whose process is gone and that
/// are older than [`MIN_AGE`], and leaves the others. A root is swept only when no other user can
/// change its path or its entries. Says why it skips a root, and when it cannot tell which
/// processes live, removes nothing.
pub(crate) fn sweep(roots: &[PathBuf]) {
    let user = geteuid().as_raw();
    let mut found = Vec::new();
    for root in roots {
        let Ok(root) = fs::canonicalize(root) else {
            continue;
        };
        // The path has no link once canonical, so each directory on it is read as it is.
        let path_guarded = root
            .ancestors()
            .all(|dir| fs::symlink_metadata(dir).is_ok_and(|metadata| guarded(&metadata, user)));
        if !path_guarded {
            say(&format!(
                "xtask: not removing killed tests' directories in {}: another user can change its path or its entries",
                root.display()
            ));
            continue;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        found.extend(entries.flatten().filter_map(|entry| {
            let pid = entry.file_name().to_str().and_then(test_pid)?;
            Some((entry.path(), pid))
        }));
    }
    if found.is_empty() {
        return;
    }
    let live = match live_pids() {
        Ok(live) => live,
        Err(reason) => {
            say(&format!(
                "xtask: skipping the removal of killed tests' directories: {reason}"
            ));
            return;
        }
    };
    for (path, pid) in found {
        if live.contains(&pid) {
            continue;
        }
        // Another sweep could remove this directory between this one's check and its removal,
        // freeing the name for another user's directory, so each sweep holds the root's lock
        // across both, and skips a directory while another sweep holds it.
        let Some(lock) = path.parent().and_then(|root| File::open(root).ok()) else {
            continue;
        };
        if lock.try_lock().is_ok() && stale(&path, user) {
            remove(&path, user);
        }
    }
}

/// Whether `path`, read as it is now and without following a link, is a directory `user` owns
/// that is older than [`MIN_AGE`]. In a guarded root nobody else can put another entry there
/// before it is removed.
fn stale(path: &Path, user: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_dir()
            && metadata.uid() == user
            && metadata
                .modified()
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > MIN_AGE)
    })
}

/// Whether only `user` and root can replace the entries of a directory with `metadata`: one that
/// either of them owns and that is sticky, or that neither the group nor others can write.
fn guarded(metadata: &fs::Metadata, user: u32) -> bool {
    const STICKY: u32 = 0o1000;
    const GROUP_OR_OTHERS_WRITE: u32 = 0o022;
    let mode = metadata.mode();
    (metadata.uid() == user || metadata.uid() == 0)
        && (mode & STICKY != 0 || mode & GROUP_OR_OTHERS_WRITE == 0)
}

/// The PID in the name of a test's directory, `pandra-PID-N`, where PID is never 0.
fn test_pid(name: &str) -> Option<u32> {
    let (pid, count) = name.strip_prefix("pandra-")?.split_once('-')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(pid) || !digits(count) {
        return None;
    }
    pid.parse().ok().filter(|&pid| pid != 0)
}

/// The PIDs of every live process, as `ps` lists them. An answer that is not whole (a failed
/// `ps`, a row that is not a PID, or one without this process) is a failed lookup rather than
/// processes gone.
fn live_pids() -> Result<HashSet<u32>, String> {
    let output = Command::new("ps")
        .args(["-A", "-o", "pid="])
        .output()
        .map_err(|error| format!("cannot run ps: {error}"))?;
    if !output.status.success() {
        return Err(format!("ps failed ({})", output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let live = text
        .lines()
        .map(|line| {
            line.trim()
                .parse()
                .map_err(|_| format!("ps printed a row that is not a PID: {:?}", line.trim()))
        })
        .collect::<Result<HashSet<u32>, String>>()?;
    if live.contains(&process::id()) {
        Ok(live)
    } else {
        Err("ps did not list this process".to_owned())
    }
}

/// Removes `path` with everything in it, after making the directories in it that `user` owns
/// writable when a test left one read-only, and says so when it cannot. A path already gone is not
/// an error.
fn remove(path: &Path, user: u32) {
    match fs::remove_dir_all(path) {
        Ok(()) => return,
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(_) => {}
    }
    make_writable(path, user);
    if let Err(error) = fs::remove_dir_all(path) {
        say(&format!("xtask: cannot remove {}: {error}", path.display()));
    }
}

/// Gives the owner read, write, and search on `dir` and every directory below it that `user`
/// owns, without following links. `dir` is the user's, and once it is 0700 nobody else can change
/// what is in it before it is read.
fn make_writable(dir: &Path, user: u32) {
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .metadata()
            .is_ok_and(|metadata| metadata.is_dir() && metadata.uid() == user)
        {
            make_writable(&entry.path(), user);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs::{self, File};
    use std::os::unix::fs::{PermissionsExt as _, chown, symlink};
    use std::path::Path;
    use std::process::{self, Command};
    use std::time::{Duration, SystemTime};

    use pandra_test_support::TempDir;

    use rustix::io::Errno;

    use super::sweep;

    const EINVAL: i32 = Errno::INVAL.raw_os_error();
    const EPERM: i32 = Errno::PERM.raw_os_error();

    /// A directory under `/tmp`, whose path only root can change, with `mode`, whatever the
    /// temporary directory and the umask are.
    fn root_with(mode: u32) -> TempDir {
        let root = TempDir::new_in(Path::new("/tmp"));
        fs::set_permissions(root.path(), fs::Permissions::from_mode(mode)).unwrap();
        root
    }

    /// Gives the directory at `path` the modification time of 11 minutes ago, older than any
    /// live test's.
    fn age(path: &Path) {
        let old = SystemTime::now() - Duration::from_mins(11);
        File::open(path).unwrap().set_modified(old).unwrap();
    }

    /// The PID of a process that has ended.
    fn gone_pid() -> u32 {
        let mut child = Command::new("true").spawn().expect("start a process");
        let gone = child.id();
        child.wait().expect("the process ends");
        gone
    }

    #[test]
    fn removes_the_directories_of_gone_processes_only() {
        let root = root_with(0o700);
        let other_root = root_with(0o700);
        let gone = gone_pid();
        let live = process::id();
        let make = |root: &TempDir, name: &str| {
            let path = root.path().join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("file"), "").unwrap();
            age(&path);
        };
        make(&root, &format!("pandra-{live}-7"));
        make(&root, &format!("pandra-{gone}-0"));
        // A test killed while a directory in its own was read-only.
        let read_only = root.path().join(format!("pandra-{gone}-0/read-only"));
        fs::create_dir_all(read_only.join("inner")).unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500)).unwrap();
        age(&root.path().join(format!("pandra-{gone}-0")));
        // A gone process's directory made since a live test could have made it.
        let young = root.path().join(format!("pandra-{gone}-3"));
        fs::create_dir(&young).unwrap();
        make(&other_root, &format!("pandra-{gone}-1"));
        // Names that are not a test's directory, PID 0, which no test has, and a link named as
        // a test's directory.
        make(&root, &format!("pandra-xtask-{gone}"));
        make(&root, "pandra-0-0");
        make(&root, &format!("pandra-{gone}-x"));
        make(&root, &format!("other-{gone}-0"));
        symlink(
            other_root.path().join(format!("pandra-{gone}-1")),
            root.path().join(format!("pandra-{gone}-2")),
        )
        .unwrap();

        sweep(&[root.path().to_path_buf(), other_root.path().to_path_buf()]);

        let names = |root: &TempDir| -> BTreeSet<String> {
            fs::read_dir(root.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        };
        assert_eq!(
            names(&root),
            BTreeSet::from([
                format!("pandra-{live}-7"),
                format!("pandra-xtask-{gone}"),
                "pandra-0-0".to_owned(),
                format!("pandra-{gone}-x"),
                format!("other-{gone}-0"),
                format!("pandra-{gone}-2"),
                format!("pandra-{gone}-3"),
            ])
        );
        assert_eq!(names(&other_root), BTreeSet::new());
        assert!(
            root.path().join(format!("pandra-{live}-7/file")).exists(),
            "a live process keeps its files"
        );
    }

    #[test]
    fn leaves_the_directories_of_other_users() {
        // Only root can give a directory to another user.
        if !rustix::process::geteuid().is_root() {
            return;
        }
        let root = root_with(0o700);
        let gone = gone_pid();
        let theirs = root.path().join(format!("pandra-{gone}-0"));
        fs::create_dir(&theirs).unwrap();
        fs::write(theirs.join("file"), "").unwrap();
        age(&theirs);
        for path in [theirs.join("file"), theirs.clone()] {
            match chown(&path, Some(1), Some(1)) {
                Ok(()) => {}
                // A user namespace that maps no other user, where root cannot give a file away.
                Err(error) if matches!(error.raw_os_error(), Some(EINVAL | EPERM)) => return,
                Err(error) => panic!("cannot give {} away: {error}", path.display()),
            }
        }

        sweep(&[root.path().to_path_buf()]);

        assert!(theirs.join("file").exists(), "another user's file is kept");
    }

    #[test]
    fn sweeps_only_a_root_whose_path_other_users_cannot_change() {
        let rows = [
            ("not writable by others", 0o700, 0o755, false),
            ("sticky and writable by all", 0o700, 0o1777, false),
            ("writable by all", 0o700, 0o777, true),
            ("writable by the group", 0o700, 0o775, true),
            ("in a parent writable by all", 0o777, 0o700, true),
            ("in a sticky parent writable by all", 0o1777, 0o700, false),
        ];
        for (name, parent_mode, root_mode, kept) in rows {
            let parent = root_with(0o700);
            let root = parent.path().join("root");
            let left = root.join(format!("pandra-{}-0", gone_pid()));
            fs::create_dir_all(&left).unwrap();
            age(&left);
            fs::set_permissions(&root, fs::Permissions::from_mode(root_mode)).unwrap();
            fs::set_permissions(parent.path(), fs::Permissions::from_mode(parent_mode)).unwrap();

            sweep(&[root]);

            assert_eq!(left.exists(), kept, "{name}");
        }
    }

    #[test]
    fn leaves_a_directory_while_another_sweep_holds_its_root() {
        let root = root_with(0o700);
        let left = root.path().join(format!("pandra-{}-0", gone_pid()));
        fs::create_dir(&left).unwrap();
        age(&left);
        let held = File::open(root.path()).unwrap();
        held.lock().unwrap();

        sweep(&[root.path().to_path_buf()]);
        assert!(left.exists(), "kept while another sweep holds the root");
        drop(held);
        sweep(&[root.path().to_path_buf()]);

        assert!(!left.exists(), "removed once the root is free");
    }
}
