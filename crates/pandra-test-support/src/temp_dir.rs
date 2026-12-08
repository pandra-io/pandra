//! A temporary directory for a test, removed when it is dropped.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs};

/// A new, empty directory under the system's temporary directory, removed with its contents when
/// dropped, even when a test made it or a directory inside it read-only.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    /// Creates a directory that no other test, in this process or another, uses. Its path has no
    /// symbolic link in it, since Pandra refuses linked paths and compares resolved ones, and the
    /// temporary directory on macOS is under `/var`, a link to `/private/var`.
    ///
    /// # Panics
    ///
    /// When the temporary directory cannot be resolved or the directory cannot be created.
    #[expect(
        clippy::new_without_default,
        reason = "creating a directory is a side effect that Default should not have"
    )]
    pub fn new() -> Self {
        Self::new_in(&env::temp_dir())
    }

    /// Creates such a directory in `root` instead, such as `/tmp` for a test whose paths must
    /// stay short wherever the temporary directory is.
    ///
    /// # Panics
    ///
    /// When `root` cannot be resolved or the directory cannot be created.
    pub fn new_in(root: &Path) -> Self {
        static CREATED: AtomicU64 = AtomicU64::new(0);
        let root = fs::canonicalize(root)
            .unwrap_or_else(|error| panic!("cannot resolve {}: {error}", root.display()));
        loop {
            let count = CREATED.fetch_add(1, Ordering::Relaxed);
            // A short name, since tests put control sockets a few levels below it and a socket's
            // path must stay under 104 bytes on macOS, where `/private/var/folders/...` is long.
            let path = root.join(format!("pandra-{}-{count}", process::id()));
            // `create_dir` fails on any existing entry, a stale directory or a planted link alike.
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create {}: {error}", path.display()),
            }
        }
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Best effort: a directory left behind holds only test files.
        let _ = pandra_fs::remove_tree(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::TempDir;

    #[test]
    fn drop_removes_read_only_directories() {
        let dir = TempDir::new();
        let root = dir.path().to_owned();
        fs::create_dir_all(root.join("a/b")).expect("create directories");
        fs::write(root.join("a/b/file"), b"x").expect("write file");
        // Innermost first, so each directory is still writable when its child is changed.
        for read_only in [root.join("a/b"), root.join("a"), root.clone()] {
            fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555))
                .expect("make read-only");
        }
        drop(dir);
        assert!(!root.exists(), "{} is left behind", root.display());
    }
}
