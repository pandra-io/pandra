//! What Git leaves out of a local directory: `.git`, and inside a repository what its ignore
//! rules exclude, read through the command's lookups of each work tree.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_git::{GitError, Ignored, Repositories};

use crate::error::BuildError;
use crate::project::Project;

/// Git's own directory, which never goes into a package.
const GIT_DIR: &str = ".git";

/// What Git leaves out below a directory: `.git` everywhere and, inside a repository, what its
/// ignore rules exclude. Below a repository nested below the directory, a submodule or a clone,
/// the rules are those `git` run there applies: its own, or those of the work tree above it that
/// its `core.worktree` names; the outer repository does not list what those exclude.
pub(crate) struct IgnoreRules<'e> {
    dir: PathBuf,
    /// Where the repositories are found.
    found: &'e Repositories,
    /// What each repository met so far excludes, by its directory relative to `dir` (empty for
    /// the one around `dir`), relative to that directory; an ignored directory stands for all of
    /// it.
    repositories: RefCell<Vec<(PathBuf, Ignored)>>,
    /// The first nested repository that could not be read; from then on everything is ignored
    /// until [`check`](Self::check) reports it.
    failure: RefCell<Option<GitError>>,
    /// Whether `git` reads the rules: never for files fetched from a server, which may be shaped
    /// as a repository whose configuration names programs Git runs.
    reads_git: bool,
}

impl<'e> IgnoreRules<'e> {
    /// The rules below the canonical directory `dir`, which `git` reads in the repositories `found` finds. Inside a
    /// repository a missing `git` fails the build, since packaging what the rules exclude could
    /// publish secrets such as `.env` files.
    pub(crate) fn read(dir: &Path, found: &'e Repositories) -> Result<Self, BuildError> {
        let ignored = match found.discover(dir)? {
            Some(repository) => repository.ignored(dir)?,
            None => Ignored::default(),
        };
        Ok(Self::with(dir, found, ignored))
    }

    /// The rules below `dir`, where the repository around it excludes `ignored`.
    fn with(dir: &Path, found: &'e Repositories, ignored: Ignored) -> Self {
        Self {
            dir: dir.to_owned(),
            found,
            repositories: RefCell::new(vec![(PathBuf::new(), ignored)]),
            failure: RefCell::new(None),
            reads_git: true,
        }
    }

    /// The rules below `dir`, written out of a fetched commit: only `.git` is left out, as
    /// outside a repository, and `git` never runs there.
    fn fetched(dir: &Path, found: &'e Repositories) -> Self {
        Self {
            reads_git: false,
            ..Self::with(dir, found, Ignored::default())
        }
    }

    /// Whether Git leaves out the entry `relative`, below the directory, whose parent
    /// directories it does not leave out. Entries are asked about parents first, so a nested
    /// repository's rules are read when its directory is.
    pub(crate) fn ignores(&self, relative: &Path) -> bool {
        if relative.file_name() == Some(OsStr::new(GIT_DIR)) || self.failure.borrow().is_some() {
            return true;
        }
        // The innermost repository around the entry decides, as `git` run in its directory does:
        // an outer one whose index holds a file below it lists entries there by its own rules.
        let ignored = self
            .repositories
            .borrow()
            .iter()
            .filter_map(|(top, ignored)| Some((top, ignored, relative.strip_prefix(top).ok()?)))
            .max_by_key(|(top, ..)| top.components().count())
            .is_some_and(|(_, ignored, rest)| ignored.contains(rest));
        if ignored {
            return true;
        }
        let path = self.dir.join(relative);
        let nested = self.reads_git
            && fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir())
            && pandra_git::is_nested_repository(&path);
        if nested {
            match self.found.ignored(&path) {
                // Its rules exclude its own directory, as they can only when its work tree is
                // above it, since Git never excludes a work tree's root.
                Ok(Ignored::Whole) => return true,
                Ok(ignored) => self
                    .repositories
                    .borrow_mut()
                    .push((relative.to_owned(), ignored)),
                Err(error) => {
                    *self.failure.borrow_mut() = Some(error);
                    return true;
                }
            }
        }
        false
    }

    /// Whether the rules exclude the directory itself, so that every entry below it is left out.
    pub(crate) fn exclude_all(&self) -> bool {
        self.repositories
            .borrow()
            .first()
            .is_some_and(|(_, ignored)| *ignored == Ignored::Whole)
    }

    /// Fails when a nested repository could not be read, since its rules may exclude secrets.
    pub(crate) fn check(&self) -> Result<(), BuildError> {
        self.failure
            .borrow_mut()
            .take()
            .map_or(Ok(()), |error| Err(error.into()))
    }
}

/// The ignore rules of a project's directories, which `git` reads through the command's
/// lookups: a directory in a work tree found before is answered from the listing at its root, so
/// a build of many local skills runs `git` a few times rather than a few times for each.
pub(crate) struct ProjectRules<'p, 'e> {
    pub(crate) project: &'p Project,
    found: &'e Repositories,
}

impl<'p, 'e> ProjectRules<'p, 'e> {
    pub(crate) fn new(project: &'p Project, found: &'e Repositories) -> Self {
        Self { project, found }
    }

    /// The rules below the canonical directory `dir` of the project. For a confined project,
    /// written out of a fetched commit, only `.git` is left out, as outside a repository, and
    /// `git` never runs there.
    pub(crate) fn below(&self, dir: &Path) -> Result<IgnoreRules<'e>, BuildError> {
        if self.project.confinement().is_some() {
            return Ok(IgnoreRules::fetched(dir, self.found));
        }
        Ok(IgnoreRules::with(dir, self.found, self.found.ignored(dir)?))
    }
}
