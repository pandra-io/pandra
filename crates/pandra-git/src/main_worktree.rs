//! The main worktree that a linked worktree stands for, read from Git's own files without running
//! `git`, as Codex and mise read them, so a local project keeps its identity in every worktree of
//! its repository.
//!
//! A `.git` file is ordinary content that an archive or another program can plant, so a directory
//! counts as a worktree only when the repository's own entry for it names it back.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::{EnvVars, OpenMode, Opened, open_regular, read_capped};

use crate::repository_root::repository_root;

/// The most bytes of a file that names a Git directory (`.git`, `gitdir`, `commondir`), as
/// Codex reads them.
const MAX_POINTER_BYTES: u64 = 64 * 1024;

/// The same path in the repository's main worktree when `path`, a canonical path, lies in a
/// linked worktree that the repository registered: `path` below the worktree, joined to the main
/// worktree. The worktree is the [`repository_root`] of `path`, or of its directory when `path`
/// is a file, found with `GIT_CEILING_DIRECTORIES` and `SUDO_UID` from `env`.
///
/// `None` in every other case: outside a repository, in one whose `.git` another user owns, in
/// the main worktree, in a submodule, in a
/// worktree of a bare repository or of one whose Git directory is not its main worktree's `.git`,
/// when one of the worktree's files is missing, larger than 64 KiB, not a regular file, or names
/// something else, and when that path exists in the main worktree and leads through a link,
/// which would give it another directory's identity.
#[must_use]
pub fn main_worktree_path(path: &Path, env: &EnvVars) -> Option<PathBuf> {
    // A package file's repository is its directory's, so the search starts there, as Git's
    // would, and a ceiling naming that directory does not stop it.
    let dir = if path.is_dir() { path } else { path.parent()? };
    let worktree = repository_root(dir, env)?.owned()?;
    let gitdir = pointer(&worktree.join(".git"))?;
    let entry = fs::canonicalize(worktree.join(gitdir.strip_prefix("gitdir:")?.trim())).ok()?;
    let entries = entry.parent()?;
    if entries.file_name() != Some(OsStr::new("worktrees")) {
        return None;
    }
    // Git records the worktree's `.git` file in its entry; only the repository writes there.
    let back = entry.join(pointer(&entry.join("gitdir"))?.trim());
    if back.file_name() != Some(OsStr::new(".git"))
        || fs::canonicalize(back.parent()?).ok()? != worktree
    {
        return None;
    }
    let common = fs::canonicalize(entry.join(pointer(&entry.join("commondir"))?.trim())).ok()?;
    if Some(common.as_path()) != entries.parent() || common.file_name() != Some(OsStr::new(".git"))
    {
        return None;
    }
    let below = path.strip_prefix(worktree).ok()?;
    // Collected rather than joined, which would end the main worktree itself with a slash.
    let same: PathBuf = common
        .parent()?
        .components()
        .chain(below.components())
        .collect();
    match fs::canonicalize(&same) {
        Ok(real) if real != same => None,
        _ => Some(same),
    }
}

/// The text of the Git file at `path` when it is a regular file of at most
/// [`MAX_POINTER_BYTES`]: a link is not followed and a FIFO not waited on.
fn pointer(path: &Path) -> Option<String> {
    let Ok(Opened::File(file)) = open_regular(path, OpenMode::Read) else {
        return None;
    };
    let bytes = read_capped(file, MAX_POINTER_BYTES).ok()??;
    String::from_utf8(bytes).ok()
}
