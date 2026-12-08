//! What `git` found for a whole command: the repository of each directory, each work tree's
//! ignore rules listed once at its root, and each work tree's status and `HEAD` read once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use pandra_fs::EnvVars;

use crate::GitError;
use crate::local::{CommitId, Ignored, IgnoredBelow, LocalRepository};
use crate::repository_root::{RepositoryRoot, repository_root};
use crate::status::WorkTreeStatus;

/// The variables with which `git` run in a directory may find another work tree than the one
/// around it: `GIT_DIR` moves the search, and a relative `GIT_WORK_TREE` names another work tree
/// from each directory.
const MOVING_VARS: [&str; 2] = ["GIT_DIR", "GIT_WORK_TREE"];

/// Repositories found as [`LocalRepository::discover`] finds them, for a whole command: each
/// directory is looked up once, a directory of a work tree found before is placed in it without
/// `git` when `git` run there would find the same one, and each work tree's configuration, ignore
/// rules at its root, status, and `HEAD` are read once. A command's builds look up their project
/// directories and the directories of their local sources, often in one repository, and change
/// none.
///
/// What it holds grows with the work trees a command reads; a failure is never kept, so a later
/// lookup runs `git` again.
#[derive(Debug)]
pub struct Repositories {
    env: EnvVars,
    /// What each directory looked up found, by the directory.
    found: RefCell<HashMap<PathBuf, Option<LocalRepository>>>,
    /// What was read of each work tree, by its directory.
    trees: RefCell<HashMap<PathBuf, WorkTree>>,
}

/// What was read of one work tree.
#[derive(Debug, Default)]
struct WorkTree {
    /// The repository, once `git` found it.
    repository: Option<LocalRepository>,
    /// Whether `git` found it from a directory where a directory below the work tree gets the
    /// same answer from `git` as from the placement.
    placeable: bool,
    /// What the rules exclude below the root, listed there.
    listing: Option<Arc<IgnoredBelow>>,
    status: Option<Arc<WorkTreeStatus>>,
    head: Option<Head>,
}

/// The commit `HEAD` points to, or `None` before the first commit.
#[derive(Debug, Clone)]
struct Head(Option<CommitId>);

impl Repositories {
    /// Finds repositories with `git` run in a copy of the environment `env`.
    pub fn new(env: &EnvVars) -> Self {
        Self {
            env: env.clone(),
            found: RefCell::default(),
            trees: RefCell::default(),
        }
    }

    /// The environment `git` runs in.
    pub fn env(&self) -> &EnvVars {
        &self.env
    }

    /// The repository whose work tree contains the absolute directory `path`, as
    /// [`LocalRepository::discover`] finds it, from what was found before when it can be.
    ///
    /// # Errors
    ///
    /// As [`LocalRepository::discover`]; a failure is not kept, so a later lookup runs again.
    pub fn discover(&self, path: &Path) -> Result<Option<LocalRepository>, GitError> {
        if let Some(found) = self.found.borrow().get(path) {
            return Ok(found.clone());
        }
        if let Some(placed) = self.placed(path) {
            self.found
                .borrow_mut()
                .insert(path.to_owned(), Some(placed.clone()));
            return Ok(Some(placed));
        }
        let found = LocalRepository::discover_reusing(path, &self.env, |work_dir| {
            self.trees
                .borrow()
                .get(work_dir)
                .and_then(|tree| tree.repository.clone())
        })?;
        if let Some(repository) = &found {
            let work_dir = repository.work_dir();
            let placeable = self.root_of(path).as_deref() == Some(work_dir);
            let mut trees = self.trees.borrow_mut();
            let tree = trees.entry(work_dir.to_owned()).or_default();
            tree.repository.get_or_insert_with(|| repository.clone());
            tree.placeable |= placeable;
        }
        self.found
            .borrow_mut()
            .insert(path.to_owned(), found.clone());
        Ok(found)
    }

    /// What Git's ignore rules exclude below the absolute, canonical directory `dir`, as
    /// [`LocalRepository::ignored`] of the repository [`discover`](Self::discover) finds gives
    /// it, and nothing outside any repository. The root of a work tree is answered from one
    /// listing at the root; a directory placed in a work tree is answered from that listing when
    /// it can tell; any other directory runs `git` there.
    ///
    /// # Errors
    ///
    /// As [`discover`](Self::discover), and [`GitError::Repository`] when `git` fails.
    pub fn ignored(&self, dir: &Path) -> Result<Ignored, GitError> {
        let Some(repository) = self.discover(dir)? else {
            return Ok(Ignored::default());
        };
        let work_dir = repository.work_dir();
        if dir == work_dir {
            return Ok(self.listing(&repository)?.ignored());
        }
        if self
            .placed(dir)
            .is_some_and(|placed| placed.work_dir() == work_dir)
            && let Ok(relative) = dir.strip_prefix(work_dir)
            // With `core.precomposeunicode`, as on macOS, Git lists names in NFC while the file
            // system may spell `dir` in NFD, so a path that is not ASCII is asked in place.
            && relative.as_os_str().is_ascii()
            && let Some(ignored) = self.listing(&repository)?.within(relative)
        {
            return Ok(ignored);
        }
        repository.ignored(dir)
    }

    /// What `git status` shows of `repository`'s work tree, read once for it.
    ///
    /// # Errors
    ///
    /// As [`LocalRepository::status`].
    pub fn status(&self, repository: &LocalRepository) -> Result<Arc<WorkTreeStatus>, GitError> {
        self.cached(
            repository.work_dir(),
            |tree| &mut tree.status,
            || repository.status().map(Arc::new),
        )
    }

    /// The commit `HEAD` of `repository`'s work tree points to, read once for it.
    ///
    /// # Errors
    ///
    /// As [`LocalRepository::head_commit`].
    pub fn head_commit(&self, repository: &LocalRepository) -> Result<Option<CommitId>, GitError> {
        self.cached(
            repository.work_dir(),
            |tree| &mut tree.head,
            || repository.head_commit().map(Head),
        )
        .map(|Head(commit)| commit)
    }

    /// The listing of the rules at the root of `repository`'s work tree, read once for it.
    fn listing(&self, repository: &LocalRepository) -> Result<Arc<IgnoredBelow>, GitError> {
        self.cached(
            repository.work_dir(),
            |tree| &mut tree.listing,
            || repository.listing_at_root().map(Arc::new),
        )
    }

    /// What `slot` of the work tree `work_dir` holds, or what `read` reads, kept there for the
    /// next call unless it failed. No borrow is held while `read` runs `git`.
    fn cached<T: Clone>(
        &self,
        work_dir: &Path,
        slot: fn(&mut WorkTree) -> &mut Option<T>,
        read: impl FnOnce() -> Result<T, GitError>,
    ) -> Result<T, GitError> {
        let kept = self
            .trees
            .borrow_mut()
            .get_mut(work_dir)
            .and_then(|tree| slot(tree).clone());
        if let Some(kept) = kept {
            return Ok(kept);
        }
        let value = read()?;
        let mut trees = self.trees.borrow_mut();
        *slot(trees.entry(work_dir.to_owned()).or_default()) = Some(value.clone());
        Ok(value)
    }

    /// The repository of a work tree found before that `path` is placed in without `git`, as
    /// [`root_of`](Self::root_of) decides.
    fn placed(&self, path: &Path) -> Option<LocalRepository> {
        let root = self.root_of(path)?;
        let trees = self.trees.borrow();
        let tree = trees.get(&root)?;
        tree.placeable.then(|| tree.repository.clone()).flatten()
    }

    /// The work tree `git` run in the directory `path` finds when no `git` run is needed to tell,
    /// and `None` when only `git` can tell: no variable moves the search, the current user owns
    /// the [`repository_root`] of `path`, no component of `path` below it is `.git`, no directory
    /// from `path` up to the one below the root may be a Git directory, which `git` would take as a
    /// bare repository, and every directory from `path` up to the root is on the file system of
    /// `path`, where Git's search stops.
    fn root_of(&self, path: &Path) -> Option<PathBuf> {
        if MOVING_VARS.iter().any(|name| self.env.get(name).is_some()) {
            return None;
        }
        let RepositoryRoot::Owned(root) = repository_root(path, &self.env)? else {
            return None;
        };
        let relative = path.strip_prefix(&root).ok()?;
        if relative
            .components()
            .any(|component| component == Component::Normal(".git".as_ref()))
        {
            return None;
        }
        let device = fs::metadata(path).ok()?.dev();
        let mut dirs = path.ancestors().take(relative.components().count() + 1);
        let shared = dirs.all(|dir| {
            fs::metadata(dir).is_ok_and(|meta| meta.dev() == device)
                && (dir == root || !is_git_directory(dir))
        });
        shared.then_some(root)
    }
}

/// Whether `dir` may be a Git directory: it holds `HEAD`, which Git's `is_git_directory` checks
/// first. Its `objects` and `refs` can be in the directory its `commondir` names, so only `git`
/// can tell.
fn is_git_directory(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join("HEAD")).is_ok()
}
