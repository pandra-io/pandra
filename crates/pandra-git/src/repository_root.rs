//! The repository a directory is in, decided without running Git: the one place Pandra decides a
//! repository root itself.
//!
//! The search starts from the directory with its links resolved and goes up to the nearest
//! directory whose `.git` leads to a regular file, such as a linked worktree's or a submodule's,
//! or to a directory that is not known to be empty. A link counts as what it leads to; an empty
//! directory, a link that leads nowhere, and any other kind of entry are passed over, as Git
//! passes over them. `GIT_CEILING_DIRECTORIES` stops the search as it stops Git's. A `.git` file
//! is not followed, and no Git configuration is read.
//!
//! The search stops at the first such `.git` whatever its owner, so a repository Git would refuse
//! is never passed over for one above it; the answer says whether the current user owns both the
//! entry and the directory that holds it, as Git compares owners, and each caller decides what
//! another user's repository means to it.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use rustix::process::geteuid;

/// The root of the repository a directory is in, with whether the current user owns it and its
/// `.git`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryRoot {
    /// The current user owns the root and its `.git` entry.
    Owned(PathBuf),
    /// Another user owns it or its `.git` entry: Pandra counts the directory as in no repository,
    /// and `git` refuses the repository unless `safe.directory` names it.
    OtherOwner(PathBuf),
}

impl RepositoryRoot {
    /// The root of the repository the directory `path` is in, searched from `path` with its links
    /// resolved, as [`repository_root`] searches; `None` when `path` cannot be resolved or lies in
    /// no repository.
    #[must_use]
    pub fn find(path: &Path, env: &EnvVars) -> Option<Self> {
        Self::resolve(path, env)?.1
    }

    /// `path` with its links resolved, and the root [`find`](Self::find) gives for it, both from
    /// one resolution; `None` when `path` cannot be resolved.
    #[must_use]
    pub fn resolve(path: &Path, env: &EnvVars) -> Option<(PathBuf, Option<Self>)> {
        let canonical = fs::canonicalize(path).ok()?;
        let root = repository_root(&canonical, env);
        Some((canonical, root))
    }

    /// The root, whoever owns it.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Owned(path) | Self::OtherOwner(path) => path,
        }
    }

    /// The root when the current user owns it.
    #[must_use]
    pub fn owned(self) -> Option<PathBuf> {
        match self {
            Self::Owned(path) => Some(path),
            Self::OtherOwner(_) => None,
        }
    }
}

/// The root of the repository the canonical directory `path` is in, as the module describes the
/// search, with `GIT_CEILING_DIRECTORIES` and `SUDO_UID` read from `env`; `None` outside any.
#[must_use]
pub fn repository_root(path: &Path, env: &EnvVars) -> Option<RepositoryRoot> {
    let ceilings = ceilings(env);
    // A ceiling stops the search only above `path`, as Git takes only a strict ancestor.
    let above = path.ancestors().skip(1).take_while(|dir| {
        let dir = without_trailing_slash(dir.as_os_str());
        !ceilings
            .iter()
            .any(|ceiling| without_trailing_slash(ceiling.as_os_str()) == dir)
    });
    let root = std::iter::once(path)
        .chain(above)
        .find(|dir| leads_to_repository(&dir.join(".git")))?;
    // The directory too, as Git compares the work tree's owner: a `.git` file hard-linked into a
    // directory both users can write keeps the owner of the file it links to.
    Some(
        if owned_by_current_user(&root.join(".git"), env) && owned_by_current_user(root, env) {
            RepositoryRoot::Owned(root.to_owned())
        } else {
            RepositoryRoot::OtherOwner(root.to_owned())
        },
    )
}

/// The entries of `GIT_CEILING_DIRECTORIES` as Git compares them: relative entries are dropped;
/// before an empty entry, each is resolved, or dropped when it cannot be; after one, each is kept
/// as written.
fn ceilings(env: &EnvVars) -> Vec<PathBuf> {
    let Some(value) = env.get("GIT_CEILING_DIRECTORIES") else {
        return Vec::new();
    };
    let mut resolve = true;
    // `split_paths` only parses the value it is given; it reads nothing from the process.
    std::env::split_paths(value)
        .filter_map(|entry| {
            if entry.as_os_str().is_empty() {
                resolve = false;
                None
            } else if !entry.is_absolute() {
                None
            } else if resolve {
                fs::canonicalize(entry).ok()
            } else {
                Some(entry)
            }
        })
        .collect()
}

/// `path`'s bytes without one trailing `/`, as Git compares a ceiling, so `/` compares as empty
/// and a ceiling written with two trailing slashes matches nothing.
fn without_trailing_slash(path: &OsStr) -> &[u8] {
    let bytes = path.as_bytes();
    bytes.strip_suffix(b"/").unwrap_or(bytes)
}

/// Whether the `.git` entry `entry` leads to a regular file or to a directory that is not known
/// to be empty. A directory that cannot be listed counts, since Git can read a repository it may
/// search but not list; an entry that cannot be read at all is passed over, as Git passes over
/// what it cannot `stat`.
fn leads_to_repository(entry: &Path) -> bool {
    match fs::metadata(entry) {
        Ok(found) if found.is_dir() => {
            fs::read_dir(entry).map_or(true, |mut entries| entries.next().is_some())
        }
        Ok(found) => found.is_file(),
        Err(_) => false,
    }
}

/// Whether the current user owns the entry `entry` itself, not what a link leads to, as Git
/// compares owners: the effective user, and, for root, also root or the user `SUDO_UID` names.
fn owned_by_current_user(entry: &Path, env: &EnvVars) -> bool {
    let Ok(found) = fs::symlink_metadata(entry) else {
        return false;
    };
    let owner = found.uid();
    let user = geteuid();
    owner == user.as_raw() || (user.is_root() && sudo_user_owns(owner, env))
}

/// Whether `SUDO_UID` in `env` names `owner`; an empty or unparsable value names no one, as Git's
/// `extract_id_from_env` ignores it, and leading white space is skipped, as its `strtoul` skips it.
fn sudo_user_owns(owner: u32, env: &EnvVars) -> bool {
    env.get_str("SUDO_UID")
        .map(|value| value.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']))
        .and_then(|value| value.parse::<u32>().ok())
        .is_some_and(|sudo_user| sudo_user == owner)
}

/// Whether the directory `dir` holds a repository, as `git ls-files` tells a nested one while it
/// lists files: a `.git` file, or a `.git` directory with a `HEAD`. The `.git` is followed through
/// links, as Git's `stat` follows it, and the `HEAD` is not, as Git's `lstat` takes a link to a
/// ref that does not exist yet, on an unborn branch. It decides what a listing holds, not where a
/// repository starts, which is [`repository_root`]'s rule.
#[must_use]
pub fn is_nested_repository(dir: &Path) -> bool {
    let entry = dir.join(".git");
    match entry.metadata() {
        Ok(found) if found.is_dir() => fs::symlink_metadata(entry.join("HEAD")).is_ok(),
        Ok(found) => found.is_file(),
        Err(_) => false,
    }
}
