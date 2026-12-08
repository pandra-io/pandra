//! The project's own Git repository, read and changed through the host `git` command: discovery,
//! `HEAD`, the remotes that may name the source of a package, ignored entries, whether paths
//! differ from `HEAD`, the worktrees that sessions run in, and the main worktree that a linked
//! worktree stands for.
//!
//! Every run of `git` gets the operation's snapshot of the environment and turns off the
//! repository's hooks, file system monitor, and filter drivers, so no program that the repository
//! names runs. Git itself decides which repositories it trusts, with `safe.directory`.

mod changes;
mod commit;
mod fetch;
mod git;
mod identity;
mod local;
mod main_worktree;
mod repositories;
mod repository_root;
mod status;
mod worktree;

use std::path::PathBuf;

use pandra_package::{Escaped, Untrusted};
use thiserror::Error;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    commit::{CommitError, FetchedCommit, Unheld, UnheldKind},
    fetch::{FetchError, Fetcher, FetcherParts, RemoteRefs, WantRef, stop_fetches},
    identity::{GitIdentity, global_identity},
    local::{
        CommitId, Ignored, LocalRepository, MAX_EXCLUDED_BYTES, ParseCommitIdError, PathState,
        RemoteCandidate, RepositoryLocation, tracking_work_tree,
    },
    main_worktree::main_worktree_path,
    repositories::Repositories,
    repository_root::{RepositoryRoot, is_nested_repository, repository_root},
    status::WorkTreeStatus,
    worktree::{BRANCH_PREFIX, Work, Worktree, WorktreeError},
};

/// A failure to read or change a repository through `git`.
///
/// Messages show paths escaped and what `git` printed through [`Untrusted`], so they are safe to
/// print; the fields carry the exact values.
#[derive(Debug, Error)]
pub enum GitError {
    /// [`LocalRepository::discover`] was given a relative path, which `git` would resolve
    /// against the process's current directory.
    #[error("the path to search for a Git repository is not absolute: {}", Escaped(.path.display()))]
    RelativePath {
        /// The path as given.
        path: PathBuf,
    },
    /// No `git` command is on the snapshot's `PATH`.
    #[error("the git command was not found on PATH; install Git 2.17 or later")]
    CommandMissing,
    /// The repository found from `path` has its work tree elsewhere, as `core.worktree` can
    /// configure, so `path` is not part of it.
    #[error(
        "the Git repository found from {} has its work tree at {}, which does not contain it",
        Escaped(.path.display()),
        Escaped(.work_dir.display())
    )]
    WorkTreeElsewhere {
        /// The directory the search started from.
        path: PathBuf,
        /// The work tree the repository's configuration names.
        work_dir: PathBuf,
    },
    /// `git` failed in the repository.
    #[error("cannot read or change the Git repository at {}: {}", Escaped(.repository.display()), Untrusted(.message))]
    Repository {
        /// The directory `git` ran in.
        repository: PathBuf,
        /// What `git` or the operating system reported.
        message: String,
    },
}
