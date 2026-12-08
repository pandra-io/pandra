//! The changes in a work tree and its checked-out submodules, read within bounds of repositories
//! and bytes. Each checked-out submodule is read by a `git` of its own, which turns off the
//! filter drivers of its own configuration and allows no transport, since Git would read a
//! submodule's changes with its drivers on.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_package::Escaped;

use crate::GitError;
use crate::git::{Git, entries, without_repository_vars};
use crate::local::PathState;

/// The most repositories, a work tree and its checked-out submodules together, whose changes one
/// check reads.
pub(crate) const MAX_REPOSITORIES: usize = 64;

/// The most bytes of the filter configuration, `git status`, and `git ls-files` output one check
/// reads, over every repository together; past it, `git` is stopped.
pub(crate) const MAX_LISTED_BYTES: usize = 64 * 1024 * 1024;

/// What a check has read so far, which its bounds of repositories and bytes limit.
pub(crate) struct Read {
    repositories: usize,
    /// The most repositories it reads.
    max_repositories: usize,
    bytes: usize,
    /// The most bytes it reads.
    budget: usize,
}

impl Read {
    /// A check that has read nothing yet, of at most `max_repositories` repositories and `budget`
    /// bytes.
    pub(crate) fn new(max_repositories: usize, budget: usize) -> Self {
        Self {
            repositories: 0,
            max_repositories,
            bytes: 0,
            budget,
        }
    }

    /// Counts the repository `git` runs in.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] when it is one more than the check reads.
    pub(crate) fn enter(&mut self, git: &Git) -> Result<(), GitError> {
        self.repositories += 1;
        if self.repositories > self.max_repositories {
            return Err(git.error(format!(
                "the work tree has more than {} repositories with its submodules",
                self.max_repositories
            )));
        }
        Ok(())
    }

    /// Runs `git` with `args`, reading no more of its output than the bytes left, and charges
    /// what it read, also when it fails; `None` when it printed more, which spends the rest of
    /// the budget.
    ///
    /// # Errors
    ///
    /// As [`Git::output_capped`], and [`GitError::Repository`] with what `git` printed on
    /// standard error when it fails.
    pub(crate) fn run_within(
        &mut self,
        git: &Git,
        args: &[&str],
    ) -> Result<Option<Vec<u8>>, GitError> {
        let Some(output) = git.output_capped(args, None, self.budget - self.bytes)? else {
            self.bytes = self.budget;
            return Ok(None);
        };
        self.bytes += output.stdout.len();
        if !output.status.success() {
            return Err(git.failure(&output));
        }
        Ok(Some(output.stdout))
    }

    /// As [`run_within`](Self::run_within), failing when `git` printed more than the bytes left.
    pub(crate) fn run(&mut self, git: &Git, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.run_within(git, args)?.ok_or_else(|| self.over(git))
    }

    /// A `git` in `dir` with its filter drivers off and no transport, its repository counted
    /// before any `git` starts in it, and the configuration it read to turn them off charged,
    /// also when it fails.
    ///
    /// # Errors
    ///
    /// As [`enter`](Self::enter) and [`Git::new_within`], and [`GitError::Repository`] when the
    /// configuration lists more than the bytes left, which spends the rest of the budget.
    pub(crate) fn git(&mut self, dir: &Path, env: &EnvVars) -> Result<Git, GitError> {
        let plain = Git::plain(dir, env);
        self.enter(&plain)?;
        let (read, git) = Git::new_within(dir, env, self.budget - self.bytes);
        self.bytes += read;
        let Some(git) = git? else {
            self.bytes = self.budget;
            return Err(self.over(&plain));
        };
        Ok(git.without_transport())
    }

    /// The error of a check that would read more than its budget.
    fn over(&self, git: &Git) -> GitError {
        git.error(format!(
            "the work tree and its submodules list more than {} bytes",
            self.budget
        ))
    }
}

/// What the index of a repository holds that its `git status` does not read.
pub(crate) struct Index {
    /// The paths of its gitlinks, the submodules, as the index holds them.
    pub(crate) gitlinks: Vec<PathBuf>,
    /// The paths of the entries whose changes `git status` passes over, each with its mark:
    /// [`PathState::AssumeUnchanged`] for one marked assume-unchanged, also when it is marked
    /// skip-worktree too, and [`PathState::SkipWorktree`] for one marked skip-worktree whose file
    /// is in the work tree, which a sparse checkout leaves out.
    pub(crate) unchecked: Vec<(PathBuf, PathState)>,
    /// Every path it holds.
    pub(crate) tracked: Tracked,
}

/// The paths an index holds, kept as `git ls-files` listed them, in the byte order of the paths,
/// which is the index's own.
#[derive(Clone, Default)]
pub(crate) struct Tracked {
    listed: Vec<u8>,
    paths: Vec<Range<usize>>,
}

impl Tracked {
    /// Whether the index holds `path`, spelled exactly so.
    pub(crate) fn contains(&self, path: &[u8]) -> bool {
        self.paths
            .binary_search_by(|range| self.listed[range.clone()].cmp(path))
            .is_ok()
    }
}

impl fmt::Debug for Tracked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tracked({} paths)", self.paths.len())
    }
}

/// What the index of the repository `git` runs in, which is `dir`, holds that its status does not
/// read, or `None` when its listing passes the budget.
///
/// # Errors
///
/// [`GitError::Repository`] when `git ls-files` fails.
pub(crate) fn index(git: &Git, dir: &Path, read: &mut Read) -> Result<Option<Index>, GitError> {
    let Some(listed) = read.run_within(git, &["ls-files", "--stage", "-v", "-z"])? else {
        return Ok(None);
    };
    let mut gitlinks = Vec::new();
    let mut unchecked = Vec::new();
    let mut paths = Vec::new();
    // `<tag> <mode> <object> <stage>\t<path>`: the tag is lowercase for an entry marked
    // assume-unchanged and `S` for one marked skip-worktree, and a submodule's mode is 160000.
    // The path's bytes are kept as they are, so a name that is not UTF-8 finds its directory.
    let mut start = 0;
    for entry in listed.split(|byte| *byte == 0) {
        let end = start + entry.len();
        let entry_start = start;
        start = end + 1;
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        paths.push(entry_start + tab + 1..end);
        let path = PathBuf::from(OsStr::from_bytes(&entry[tab + 1..]));
        let mark = match entry.first() {
            Some(tag) if tag.is_ascii_lowercase() => Some(PathState::AssumeUnchanged),
            Some(b'S') if dir.join(&path).symlink_metadata().is_ok() => {
                Some(PathState::SkipWorktree)
            }
            _ => None,
        };
        if entry[..tab]
            .get(2..)
            .is_some_and(|fields| fields.starts_with(b"160000 "))
        {
            gitlinks.push(path.clone());
        }
        if let Some(mark) = mark {
            unchecked.push((path, mark));
        }
    }
    Ok(Some(Index {
        gitlinks,
        unchecked,
        tracked: Tracked { listed, paths },
    }))
}

/// Whether the submodule at `sub` is checked out, which its `.git` shows.
///
/// # Errors
///
/// What the file system reported, other than that `.git` is missing.
pub(crate) fn checked_out(sub: &Path) -> io::Result<bool> {
    match sub.join(".git").symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// The first change in the work tree that `git` runs in, which is `dir`, as `git status` names
/// it, or the submodule it is in. A checked-out submodule is checked with a `git` of its own; the
/// status of `dir` leaves out what changed inside one. Whoever made `git` counted its repository
/// in `read`, as [`Read::git`] does.
///
/// # Errors
///
/// [`GitError::Repository`] when `git` fails, or the check passes its bounds.
pub(crate) fn changes(
    git: &Git,
    dir: &Path,
    env: &EnvVars,
    read: &mut Read,
) -> Result<Option<String>, GitError> {
    // Explicit options, so that no setting of the repository hides a change.
    let status = read.run(
        git,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=dirty",
        ],
    )?;
    if let Some(entry) = entries(&status).next() {
        let path = entry.get(3..).unwrap_or(entry);
        return Ok(Some(String::from_utf8_lossy(path).into_owned()));
    }
    let Some(index) = index(git, dir, read)? else {
        return Err(read.over(git));
    };
    if let Some((path, _)) = index.unchecked.first() {
        return Ok(Some(path.to_string_lossy().into_owned()));
    }
    // A submodule's `git` finds its own repository, as Git's own does, not the one a variable
    // names for this one.
    let sub_env = without_repository_vars(env);
    for path in index.gitlinks {
        let sub = dir.join(&path);
        if !checked_out(&sub)
            .map_err(|error| git.error(format!("{}: {error}", Escaped(sub.display()))))?
        {
            continue;
        }
        let sub_git = read.git(&sub, &sub_env)?;
        if changes(&sub_git, &sub, &sub_env, read)?.is_some() {
            return Ok(Some(path.to_string_lossy().into_owned()));
        }
    }
    Ok(None)
}

/// The paths of `gitlinks`, submodules of the repository `git` runs in, which is `dir`, relative
/// to `dir` with the index's bytes kept, that are checked out and have a change, or that the
/// check cannot read, a submodule past the bounds included. Each is read by a `git` of its own,
/// as [`changes`] reads it.
pub(crate) fn changed_submodules(
    git: &Git,
    dir: &Path,
    gitlinks: Vec<PathBuf>,
    read: &mut Read,
) -> Vec<PathBuf> {
    // A submodule's `git` finds its own repository, as Git's own does, not the one a variable
    // names for this one.
    let env = without_repository_vars(git.env());
    let mut changed = Vec::new();
    for path in gitlinks {
        let sub = dir.join(&path);
        // What the check cannot read counts as changed.
        let has_change = match checked_out(&sub) {
            Ok(false) => false,
            Ok(true) => read
                .git(&sub, &env)
                .and_then(|sub_git| changes(&sub_git, &sub, &env, read))
                .map_or(true, |change| change.is_some()),
            Err(_) => true,
        };
        if has_change {
            changed.push(path);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use pandra_test_support::{GitFixture, TempDir, git_vars};

    use super::*;

    /// An environment whose `PATH` starts with a `git` that runs the shell `before` and then the
    /// real `git`.
    fn wrapped_git(root: &Path, before: &str) -> EnvVars {
        let path = std::env::var_os("PATH").expect("PATH is set");
        let bin = root.join("bin");
        fs::create_dir(&bin).expect("create bin");
        fs::write(
            bin.join("git"),
            format!(
                "#!/bin/sh\n{before}\nPATH='{}' exec git \"$@\"\n",
                path.to_str().expect("a UTF-8 PATH"),
            ),
        )
        .expect("write the git");
        fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755))
            .expect("make it executable");
        let mut search = OsString::from(&bin);
        search.push(":");
        search.push(&path);
        EnvVars::from_vars(git_vars(&[
            ("PATH", search.as_os_str()),
            ("HOME", root.as_os_str()),
            ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
        ]))
    }

    #[test]
    fn a_repository_past_the_bound_starts_no_git() {
        let dir = TempDir::new();
        let repo = GitFixture::init(&dir.path().join("repo"));
        let sub = repo.path().join("sub");
        GitFixture::init(&sub);
        let log = dir.path().join("git.log");
        let env = wrapped_git(
            dir.path(),
            &format!("printf '%s\\n' \"$*\" >> '{}'", log.display()),
        );
        let mut read = Read::new(1, MAX_LISTED_BYTES);

        read.enter(&Git::plain(repo.path(), &env))
            .expect("the first");
        let entered = read.git(&sub, &env);

        assert!(entered.is_err(), "{entered:?}");
        let logged = fs::read_to_string(&log).unwrap_or_default();
        let option = format!("-C {} ", sub.display());
        assert!(!logged.contains(&option), "{logged}");
    }

    #[test]
    fn a_failed_read_is_charged_what_it_printed() {
        // `git ls-files --stage -z` lists the empty file `a` in 52 bytes.
        let listed = 52;
        for (case, command) in [("status", "status"), ("config", "config")] {
            for (budget, fits) in [(64 + listed, true), (64 + listed - 1, false)] {
                let dir = TempDir::new();
                let repo = GitFixture::init(&dir.path().join("repo"));
                repo.write("a", b"");
                repo.commit_all("first");
                let env = wrapped_git(
                    dir.path(),
                    &format!(
                        "case \" $* \" in *' {command} '*) printf '{}'; exit 128;; esac",
                        "x".repeat(64)
                    ),
                );
                let git = Git::plain(repo.path(), &env);
                let mut read = Read::new(MAX_REPOSITORIES, budget);

                let failed = match case {
                    "status" => read.run_within(&git, &["status"]).map(|_| ()),
                    _ => read.git(repo.path(), &env).map(|_| ()),
                };
                assert!(failed.is_err(), "{case}: {failed:?}");
                let after = read
                    .run_within(&git, &["ls-files", "--stage", "-z"])
                    .expect("ls-files");

                assert_eq!(after.is_some(), fits, "{case} at {budget}");
            }
        }
    }
}
