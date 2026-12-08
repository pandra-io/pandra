//! Discovering the project's repository and reading `HEAD`, provenance remotes, ignored entries,
//! and whether paths differ from `HEAD`.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::ops::Bound;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::str::FromStr;
use std::sync::OnceLock;
use std::thread;

use pandra_fs::EnvVars;
use thiserror::Error;

use crate::changes::{
    MAX_LISTED_BYTES, MAX_REPOSITORIES, Read, Tracked, changed_submodules, index,
};
use crate::git::{Git, entries, line, without_repository_vars};
use crate::repository_root::{RepositoryRoot, is_nested_repository, repository_root};
use crate::status::{StatusListing, WorkTreeStatus, every_path_changed};
use crate::{FetchedCommit, GitError};

/// The remotes tried after the current branch's remote, in order.
const FALLBACK_REMOTES: [&str; 2] = ["origin", "upstream"];

/// The configuration keys that name where the source may be published, read on discovery with the
/// filter drivers' keys: each branch's remote and each remote's URLs.
const REMOTE_KEYS: &str = r"^(branch\..*\.remote|remote\..*\.url)$";

/// What `git status --branch` prints as the branch when `HEAD` is detached, and also for a branch
/// of that name.
const DETACHED: &[u8] = b"(detached)";

/// The `branch.<name>.remote` key of a branch named [`DETACHED`].
const DETACHED_REMOTE_KEY: &[u8] = b"branch.(detached).remote";

/// The first Git release whose `ls-files --directory` lists the ignored entries below an
/// untracked directory: its `dir: traverse into untracked directories if they may have ignored
/// subfiles`.
const LISTS_BELOW_UNTRACKED: (u32, u32) = (2, 32);

/// The most bytes of `git check-ignore` output that [`LocalRepository::excluded`] reads when a
/// caller asks about the files of a whole package.
pub const MAX_EXCLUDED_BYTES: usize = 16 * 1024 * 1024;

/// The full object name of a commit: 40 (SHA-1) or 64 (SHA-256) lowercase hexadecimal digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId(String);

/// The text given to [`CommitId::try_new`] is not a full lowercase object name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("not a commit id: 40 or 64 lowercase hexadecimal digits expected")]
pub struct ParseCommitIdError;

impl CommitId {
    /// Validates `hex` as a full object name, as a session record stores one.
    ///
    /// # Errors
    ///
    /// [`ParseCommitIdError`] unless `hex` is exactly 40 or 64 lowercase hexadecimal digits.
    pub fn try_new(hex: &str) -> Result<Self, ParseCommitIdError> {
        if pandra_package::is_full_commit(hex) {
            Ok(Self(hex.to_owned()))
        } else {
            Err(ParseCommitIdError)
        }
    }

    /// The object name in hexadecimal.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The commit `git` printed on one line, such as `rev-parse` does.
    pub(crate) fn from_output(git: &Git, output: &[u8]) -> Result<Self, GitError> {
        std::str::from_utf8(line(output))
            .ok()
            .and_then(|hex| Self::try_new(hex).ok())
            .ok_or_else(|| {
                git.error(format!(
                    "git printed {} instead of a commit",
                    String::from_utf8_lossy(output).trim_end()
                ))
            })
    }
}

impl FromStr for CommitId {
    type Err = ParseCommitIdError;

    fn from_str(hex: &str) -> Result<Self, Self::Err> {
        Self::try_new(hex)
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A configured remote that may name where the project's source is published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCandidate {
    /// The remote's name, such as `origin`.
    pub name: String,
    /// Its fetch URL exactly as configured, without `url.<base>.insteadOf` applied.
    pub url: String,
}

/// How a path relates to the commit `HEAD` points to, as `git status` and the index's marks show
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathState {
    /// `git status` lists no change.
    Clean,
    /// The file or the index differs from the commit: the file was changed, staged, added,
    /// deleted, had its executable bit changed, or is in conflict.
    Modified,
    /// The index marks the file assume-unchanged, so `git status` does not compare it, whatever
    /// its content.
    AssumeUnchanged,
    /// The index marks the file skip-worktree and the file is in the work tree, so `git status`
    /// does not compare it, whatever its content.
    SkipWorktree,
    /// The path is neither in the commit nor in the index, ignored or not.
    Untracked,
    /// The path is not below the work tree.
    Outside,
}

/// Where a repository is: its work tree and its common Git directory, with every symbolic link
/// resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryLocation {
    /// The work tree.
    pub work_dir: PathBuf,
    /// The common Git directory, which the repository's worktrees share: `.git` of the main work
    /// tree, also when this is a linked worktree.
    pub common_dir: PathBuf,
}

/// What Git's ignore rules exclude below a directory of the work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ignored {
    /// The rules exclude the directory or a directory above it, and Git tracks nothing below it,
    /// so every entry below it is excluded.
    Whole,
    /// The untracked entries below the directory that the rules exclude, relative to it, with a
    /// wholly excluded directory as one entry.
    Entries(BTreeSet<PathBuf>),
}

impl Default for Ignored {
    /// Nothing is excluded, as outside a repository.
    fn default() -> Self {
        Self::Entries(BTreeSet::new())
    }
}

impl Ignored {
    /// Whether the rules exclude the entry `relative`, a path below the directory.
    #[must_use]
    pub fn contains(&self, relative: &Path) -> bool {
        match self {
            Self::Whole => true,
            Self::Entries(entries) => entries.contains(relative),
        }
    }
}

/// What Git's ignore rules exclude below a directory of the work tree that they do not exclude
/// itself, read once, which answers for the directories below it too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IgnoredBelow {
    /// The untracked entries below the directory that the rules exclude, relative to it, with a
    /// wholly excluded directory as one entry.
    entries: BTreeSet<PathBuf>,
}

impl IgnoredBelow {
    /// What the rules exclude below the directory itself.
    #[must_use]
    pub(crate) fn ignored(&self) -> Ignored {
        Ignored::Entries(self.entries.clone())
    }

    /// What the rules exclude below `relative`, a directory below the one read in the same
    /// repository, as [`LocalRepository::ignored`] run there finds it; `None` when only that run
    /// can tell: when the listing shows `relative` or a directory above it as one entry, which
    /// the rules may exclude or whose entries they may all exclude.
    #[must_use]
    pub(crate) fn within(&self, relative: &Path) -> Option<Ignored> {
        let entries = &self.entries;
        if relative.as_os_str().is_empty() {
            return Some(self.ignored());
        }
        if relative
            .ancestors()
            .filter(|dir| !dir.as_os_str().is_empty())
            .any(|dir| entries.contains(dir))
        {
            return None;
        }
        // Paths order by their components, so the entries below `relative` follow it.
        Some(Ignored::Entries(
            entries
                .range::<Path, _>((Bound::Excluded(relative), Bound::Unbounded))
                .map_while(|entry| entry.strip_prefix(relative).ok())
                .map(Path::to_owned)
                .collect(),
        ))
    }
}

/// The Git repository whose work tree holds a project, read through the `git` command.
#[derive(Debug, Clone)]
pub struct LocalRepository {
    work_dir: PathBuf,
    common_dir: PathBuf,
    /// `git` in the work tree with its filter drivers off and no transport.
    git: Git,
    /// The branches' remotes and the remotes' URLs, as the configuration had them on discovery.
    remotes: RemoteConfig,
    /// Whether `git` is Git 2.32 or later, read when first needed.
    lists_below_untracked: OnceLock<bool>,
}

impl LocalRepository {
    /// Finds the repository whose work tree contains the absolute directory `path`, as `git`
    /// finds it from there with the environment `env`.
    ///
    /// Returns `None` when no repository contains `path`, also when `git` is missing or fails
    /// and no directory from `path` up has a `.git` entry, and when the repository found has no
    /// work tree there.
    ///
    /// # Errors
    ///
    /// [`GitError::RelativePath`] for a relative `path`; [`GitError::CommandMissing`] when a
    /// `.git` entry shows a repository but `git` is missing; [`GitError::WorkTreeElsewhere`]
    /// when the repository's configuration moves its work tree away from `path`; and
    /// [`GitError::Repository`] when `git` fails, for example on a repository another user owns.
    pub fn discover(path: &Path, env: &EnvVars) -> Result<Option<Self>, GitError> {
        Self::discover_reusing(path, env, |_| None)
    }

    /// Where the repository whose work tree contains the absolute directory `path` is, as
    /// [`discover`](Self::discover) finds it, without reading its configuration: one `git` run.
    ///
    /// # Errors
    ///
    /// As [`discover`](Self::discover).
    pub fn locate(path: &Path, env: &EnvVars) -> Result<Option<RepositoryLocation>, GitError> {
        if !path.is_absolute() {
            return Err(GitError::RelativePath {
                path: path.to_owned(),
            });
        }
        let git = Git::plain(path, env);
        let found = match git.output(["rev-parse", "--show-toplevel", "--git-common-dir"]) {
            Ok(output) if output.status.success() => output.stdout,
            // Outside a repository and in one it refuses to read, `git` fails alike, and its
            // message may be translated; a repository root, of any owner, tells the two apart.
            _ if RepositoryRoot::find(path, env).is_none() => return Ok(None),
            Ok(output) => return Err(git.failure(&output)),
            Err(error) => return Err(error),
        };
        let mut lines = found.split(|byte| *byte == b'\n');
        let (Some(top), Some(common)) = (lines.next(), lines.next()) else {
            return Err(git.error("git printed no work tree".to_owned()));
        };
        let canonical = |relative: &[u8]| {
            // `--git-common-dir` prints a path relative to `path` unless it is elsewhere.
            fs::canonicalize(path.join(Path::new(OsStr::from_bytes(relative))))
                .map_err(|error| git.error(error.to_string()))
        };
        let work_dir = canonical(top)?;
        let common_dir = canonical(common)?;
        let start = fs::canonicalize(path).map_err(|error| git.error(error.to_string()))?;
        if !start.starts_with(&work_dir) {
            return Err(GitError::WorkTreeElsewhere {
                path: path.to_owned(),
                work_dir,
            });
        }
        Ok(Some(RepositoryLocation {
            work_dir,
            common_dir,
        }))
    }

    /// As [`discover`](Self::discover), with `known` giving the repository of a work tree found
    /// before, whose configuration is then not read again.
    pub(crate) fn discover_reusing(
        path: &Path,
        env: &EnvVars,
        known: impl FnOnce(&Path) -> Option<Self>,
    ) -> Result<Option<Self>, GitError> {
        let Some(RepositoryLocation {
            work_dir,
            common_dir,
        }) = Self::locate(path, env)?
        else {
            return Ok(None);
        };
        if let Some(found) = known(&work_dir) {
            return Ok(Some(found));
        }
        let (git, listed) = Git::reading(&work_dir, env, REMOTE_KEYS)?;
        Ok(Some(Self {
            work_dir,
            common_dir,
            // A guest can plant a partial clone whose lazy fetch runs a transport it configured.
            git: git.without_transport(),
            remotes: RemoteConfig::parse(&listed),
            lists_below_untracked: OnceLock::new(),
        }))
    }

    /// The work tree, with every symbolic link resolved.
    pub fn work_dir(&self) -> &Path {
        &self.work_dir
    }

    /// The common Git directory, which the repository's worktrees share, with every symbolic
    /// link resolved: `.git` of the main work tree, also when this is a linked worktree.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    pub(crate) fn git(&self) -> &Git {
        &self.git
    }

    /// The commit `id` of this repository, read as a fetched commit is: with no transport and no
    /// lazy fetch of a partial clone's missing objects, as the repository's `git` always runs, so
    /// reading it never reaches a remote.
    pub fn commit(&self, id: &CommitId) -> FetchedCommit {
        FetchedCommit::new(self.git.clone(), id.clone())
    }

    /// The commit `HEAD` points to, or `None` before the first commit.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] when `git` cannot read `HEAD`.
    pub fn head_commit(&self) -> Result<Option<CommitId>, GitError> {
        let output = self
            .git
            .output(["rev-parse", "-q", "--verify", "HEAD^{commit}"])?;
        // `--verify -q` exits with 1, silently, when `HEAD` names no commit yet.
        self.git
            .answer(output)?
            .map(|stdout| CommitId::from_output(&self.git, &stdout))
            .transpose()
    }

    /// Whether the configuration, as discovery read it, gives any remote a URL; without one, no
    /// remote can name where the project's source is published.
    pub fn has_remote_urls(&self) -> bool {
        self.remotes.has_urls()
    }

    /// What Git's ignore rules exclude below `dir`, a directory in the work tree, as
    /// `git status --ignored` sees it: every untracked entry when the rules exclude `dir` itself
    /// or a directory above it and Git tracks nothing below it, which they never do at the work
    /// tree's root, and otherwise what
    /// `git ls-files --others --ignored --exclude-standard --directory` lists there in Git 2.32
    /// and later, also with an earlier Git.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] when `git` fails.
    pub fn ignored(&self, dir: &Path) -> Result<Ignored, GitError> {
        // Git never excludes a work tree's root, where `git check-ignore .` still matches `*`.
        if dir != self.work_dir && self.excludes_itself(dir)? {
            return Ok(Ignored::Whole);
        }
        Ok(Ignored::Entries(self.listed(dir)?))
    }

    /// Which of `paths`, relative to the work tree, its ignore rules exclude, as
    /// `git check-ignore --no-index` answers in one run, also for a path that does not exist yet.
    /// It reads at most `limit` bytes of what `git` prints, and returns `None` when `git` prints
    /// more, stopping it.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] when `git` fails, such as for a path outside the work tree.
    pub fn excluded(
        &self,
        paths: &[PathBuf],
        limit: usize,
    ) -> Result<Option<BTreeSet<PathBuf>>, GitError> {
        let input = check_ignore_input(paths.iter().map(PathBuf::as_path));
        if input.is_empty() {
            return Ok(Some(BTreeSet::new()));
        }
        let Some(output) = self.git.output_capped(CHECK_IGNORE, Some(input), limit)? else {
            return Ok(None);
        };
        check_ignore_answer(&self.git, &output).map(Some)
    }

    /// Whether the rules exclude `dir` itself or a directory above it and Git tracks nothing below
    /// it, as `git check-ignore` run in `dir` answers.
    fn excludes_itself(&self, dir: &Path) -> Result<bool, GitError> {
        let git = self.git.at(dir);
        // `ls-files` lists the entries of an excluded directory it starts in one by one in
        // Git 2.17, prints `./` in Git 2.43, or fails there with an internal error when the
        // directory is below an excluded one; `check-ignore` asks about the directory itself and
        // answers no when a tracked file is below it, since the pathspec then matches the index.
        let excluded = git.output(["check-ignore", "-q", "--", "."])?;
        // `check-ignore -q` exits with 1, silently, when the path is not ignored.
        Ok(git.answer(excluded)?.is_some())
    }

    /// The untracked entries below `dir` that the rules exclude, relative to it, as
    /// `git ls-files --others --ignored --exclude-standard --directory` lists them there in
    /// Git 2.32 and later, also with an earlier Git; meaningless for a `dir` the rules exclude.
    pub(crate) fn listed(&self, dir: &Path) -> Result<BTreeSet<PathBuf>, GitError> {
        let git = self.git.at(dir);
        let listed = git.run([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])?;
        let mut ignored: BTreeSet<PathBuf> = entries(&listed).map(path_of).collect();
        // Git before 2.32 lists nothing below an untracked directory.
        if !self.lists_below_untracked() {
            add_below_untracked(&git, &mut ignored)?;
        }
        Ok(ignored)
    }

    /// What the rules exclude below the work tree's root, which they never exclude itself, listed
    /// there, which answers for the directories below it too.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] when `git` fails.
    pub(crate) fn listing_at_root(&self) -> Result<IgnoredBelow, GitError> {
        Ok(IgnoredBelow {
            entries: self.listed(&self.work_dir)?,
        })
    }

    /// Whether `git` is Git 2.32 or later; an earlier one, or one whose version cannot be read,
    /// lists nothing below an untracked directory, except the one it starts in in some releases.
    fn lists_below_untracked(&self) -> bool {
        *self.lists_below_untracked.get_or_init(|| {
            self.git
                .version()
                .is_some_and(|version| version >= LISTS_BELOW_UNTRACKED)
        })
    }

    /// What `git status` shows of the whole work tree: the commit `HEAD` points to, the remotes
    /// that may name the project's published source, and the paths that differ from the commit.
    /// Each checked-out submodule is read by a `git` of its own, which turns off the filter
    /// drivers of its own configuration.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] when `git status` or `git ls-files` fails, `git status` prints no
    /// commit, or `git` cannot read `HEAD`.
    pub fn status(&self) -> Result<WorkTreeStatus, GitError> {
        self.status_within(MAX_REPOSITORIES, MAX_LISTED_BYTES)
    }

    /// As [`status`](Self::status), reading at most `max_repositories` repositories, the work
    /// tree and its checked-out submodules together, and at most `budget` bytes of what `git`
    /// lists for them together. A submodule past either bound counts as changed, and when the
    /// work tree's own status or index listing passes the budget, every path does.
    pub(crate) fn status_within(
        &self,
        max_repositories: usize,
        budget: usize,
    ) -> Result<WorkTreeStatus, GitError> {
        let mut read = Read::new(max_repositories, budget);
        read.enter(&self.git)?;
        // The whole work tree, so that no path list grows past the limit of a command line;
        // untracked and ignored directories are listed as one entry each. Counting the commits
        // ahead of and behind the upstream would walk the history for nothing. A submodule is
        // listed only when its commit differs: what changed inside one is read below, as is what
        // the index hides from the status.
        let output = read.run_within(
            &self.git,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--no-ahead-behind",
                "--untracked-files=normal",
                "--ignored=matching",
                "--ignore-submodules=dirty",
            ],
        )?;
        let Some(output) = output else {
            let branch = self.symbolic_branch()?;
            return Ok(WorkTreeStatus {
                work_dir: self.work_dir.clone(),
                head: self.head_commit()?,
                remotes: self.remotes.candidates(branch.as_deref()),
                changes: every_path_changed(),
                tracked: Tracked::default(),
            });
        };
        let listing = StatusListing::parse(&output);
        let head = match listing.oid {
            Some(b"(initial)") => None,
            Some(oid) => Some(CommitId::from_output(&self.git, oid)?),
            None => return Err(self.git.error("git status printed no commit".to_owned())),
        };
        let branch = match listing.branch {
            // Only a branch of that name has this key, and only `HEAD` tells the two apart.
            Some(DETACHED) if self.remotes.has(DETACHED_REMOTE_KEY) => self.symbolic_branch()?,
            Some(DETACHED) | None => None,
            Some(name) => Some(name.to_vec()),
        };
        let (changes, tracked) = match index(&self.git, &self.work_dir, &mut read)? {
            Some(index) => {
                let submodules =
                    changed_submodules(&self.git, &self.work_dir, index.gitlinks, &mut read);
                // The marks first, so that a change `git status` lists of a marked file, such
                // as a staged one, replaces its mark: clearing the mark alone would not clear it.
                let marks = index
                    .unchecked
                    .into_iter()
                    .map(|(path, state)| (path.into_os_string().into_vec(), state));
                let listed = listing
                    .changes
                    .into_iter()
                    .map(|(path, state)| (path.to_vec(), state));
                let submodules = submodules
                    .into_iter()
                    .map(|path| (path.into_os_string().into_vec(), PathState::Modified));
                let changes = marks.chain(listed).chain(submodules).collect();
                (changes, index.tracked)
            }
            None => (every_path_changed(), Tracked::default()),
        };
        Ok(WorkTreeStatus {
            work_dir: self.work_dir.clone(),
            head,
            remotes: self.remotes.candidates(branch.as_deref()),
            changes,
            tracked,
        })
    }

    /// The branch `HEAD` names, or `None` when it is detached.
    fn symbolic_branch(&self) -> Result<Option<Vec<u8>>, GitError> {
        let head = self.git.output(["symbolic-ref", "-q", "HEAD"])?;
        // `symbolic-ref -q` exits with 1, silently, when `HEAD` is detached.
        Ok(self.git.answer(head)?.and_then(|stdout| {
            line(&stdout)
                .strip_prefix(b"refs/heads/")
                .map(<[u8]>::to_vec)
        }))
    }
}

/// The configuration entries that name remotes, as discovery read them: each key, with its section
/// and variable names lowercased and its branch or remote name as written, and its value, in the
/// order Git lists them.
#[derive(Clone, Default)]
struct RemoteConfig(Vec<(Vec<u8>, Vec<u8>)>);

impl RemoteConfig {
    /// The entries of `listed`, the output of `git config -z --get-regexp`, whose keys are not a
    /// filter driver's.
    fn parse(listed: &[u8]) -> Self {
        Self(
            entries(listed)
                .filter_map(|entry| {
                    let mut parts = entry.splitn(2, |byte| *byte == b'\n');
                    let key = parts.next()?;
                    // A key set without `=` has no value, which reads as empty.
                    let value = parts.next().unwrap_or_default();
                    (!key.starts_with(b"filter.")).then(|| (key.to_vec(), value.to_vec()))
                })
                .collect(),
        )
    }

    /// The values of `key`, in the order Git lists them.
    fn values<'s>(&'s self, key: &'s [u8]) -> impl Iterator<Item = &'s [u8]> + 's {
        self.0
            .iter()
            .filter(move |(found, _)| found.as_slice() == key)
            .map(|(_, value)| value.as_slice())
    }

    fn has(&self, key: &[u8]) -> bool {
        self.values(key).next().is_some()
    }

    /// Whether any remote has a URL: its last URL is not empty, which would clear those before.
    fn has_urls(&self) -> bool {
        self.0.iter().any(|(key, _)| {
            key.starts_with(b"remote.")
                && key.ends_with(b".url")
                && self.values(key).last().is_some_and(|url| !url.is_empty())
        })
    }

    /// The remotes that may name the published source with `branch` as the current branch: its
    /// `branch.<name>.remote`, then `origin`, then `upstream`, each once, with its fetch URL.
    fn candidates(&self, branch: Option<&[u8]>) -> Vec<RemoteCandidate> {
        let branch_remote = branch
            .and_then(|branch| {
                let key = [b"branch.", branch, b".remote"].concat();
                self.values(&key).last().map(<[u8]>::to_vec)
            })
            .and_then(|name| String::from_utf8(name).ok());
        let names = branch_remote
            .into_iter()
            .chain(FALLBACK_REMOTES.map(String::from));
        let mut candidates: Vec<RemoteCandidate> = Vec::new();
        for name in names {
            if candidates.iter().any(|candidate| candidate.name == name) {
                continue;
            }
            let key = format!("remote.{name}.url");
            let urls: Vec<&[u8]> = self.values(key.as_bytes()).collect();
            // `git fetch` uses the first URL after the last empty one, which clears those before.
            let first = urls
                .iter()
                .rposition(|url| url.is_empty())
                .map_or(0, |cleared| cleared + 1);
            let url = urls
                .get(first)
                .and_then(|url| String::from_utf8(url.to_vec()).ok());
            if let Some(url) = url {
                candidates.push(RemoteCandidate { name, url });
            }
        }
        candidates
    }
}

impl fmt::Debug for RemoteConfig {
    /// The keys only: a URL can hold a credential.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(key, _)| String::from_utf8_lossy(key)))
            .finish()
    }
}

/// Git before 2.32: adds to `ignored`, the listing of an earlier Git run by `git`, what Git 2.32
/// lists below each untracked directory but a nested repository, read from the file system and
/// `git check-ignore`.
fn add_below_untracked(git: &Git, ignored: &mut BTreeSet<PathBuf>) -> Result<(), GitError> {
    // Every untracked directory that holds no tracked file and is not excluded, as one entry, in
    // every release; Git 2.26 to 2.31 print `./` for the one they start in when it is one.
    let listed = git.run([
        "ls-files",
        "-z",
        "--others",
        "--exclude-standard",
        "--directory",
    ])?;
    let tops: Vec<PathBuf> = entries(&listed)
        .filter(|entry| entry.ends_with(b"/"))
        .map(|entry| match entry {
            b"./" => PathBuf::new(),
            _ => path_of(entry),
        })
        .filter(|top| top.as_os_str().is_empty() || !is_nested_repository(&git.dir().join(top)))
        .collect();
    // An earlier Git lists nothing below them; before 2.26, it lists the entries of an untracked
    // directory it starts in, which is then none of them.
    ignored.extend(ignored_below_untracked(git, tops)?);
    Ok(())
}

/// What Git 2.32's `ls-files --others --ignored --exclude-standard --directory` lists below the
/// untracked directories `tops`, relative to the directory `git` runs in, with the empty path for
/// that directory itself: each entry the rules exclude, and each other directory whose entries
/// are all listed, and not empty, as one entry instead of its own. The directory `git` runs in is
/// never one entry, and a nested repository is an entry the rules do not exclude, as in Git.
///
/// The walk follows no symbolic link, reads an unreadable directory as empty, as Git does, and
/// runs `git check-ignore` once for the entries at each depth.
fn ignored_below_untracked(git: &Git, tops: Vec<PathBuf>) -> Result<Vec<PathBuf>, GitError> {
    enum Kind {
        Excluded,
        Kept,
        Dir,
    }
    struct Node {
        path: PathBuf,
        parent: Option<usize>,
        kind: Kind,
    }
    let mut nodes: Vec<Node> = tops
        .into_iter()
        .map(|path| Node {
            path,
            parent: None,
            kind: Kind::Dir,
        })
        .collect();
    // Breadth first, so that each node follows its parent.
    let mut level: Vec<usize> = (0..nodes.len()).collect();
    while !level.is_empty() {
        let mut children = Vec::new();
        for &parent in &level {
            let Ok(read) = fs::read_dir(git.dir().join(&nodes[parent].path)) else {
                continue;
            };
            for entry in read.flatten() {
                let (name, Ok(file_type)) = (entry.file_name(), entry.file_type()) else {
                    continue;
                };
                // Git sees regular files, symbolic links, and directories, never `.git`.
                if name == ".git"
                    || !(file_type.is_file() || file_type.is_symlink() || file_type.is_dir())
                {
                    continue;
                }
                children.push((parent, nodes[parent].path.join(name), file_type.is_dir()));
            }
        }
        let excluded = check_ignore(git, children.iter().map(|(_, path, _)| path.as_path()))?;
        level.clear();
        for (parent, path, is_dir) in children {
            let kind = if excluded.contains(&path) {
                Kind::Excluded
            } else if is_dir && !is_nested_repository(&git.dir().join(&path)) {
                level.push(nodes.len());
                Kind::Dir
            } else {
                Kind::Kept
            };
            nodes.push(Node {
                path,
                parent: Some(parent),
                kind,
            });
        }
    }
    // Children before parents: whether each directory has entries, whether all are listed, and
    // what it lists.
    let mut below: Vec<(bool, bool, Vec<PathBuf>)> =
        nodes.iter().map(|_| (false, true, Vec::new())).collect();
    let mut listed = Vec::new();
    for (index, node) in nodes.iter().enumerate().rev() {
        let (whole, entries) = match node.kind {
            Kind::Excluded => (true, vec![node.path.clone()]),
            Kind::Kept => (false, Vec::new()),
            Kind::Dir => {
                let (filled, all, entries) = std::mem::take(&mut below[index]);
                if filled && all && !node.path.as_os_str().is_empty() {
                    (true, vec![node.path.clone()])
                } else {
                    (false, entries)
                }
            }
        };
        match node.parent {
            Some(parent) => {
                let (filled, all, listed) = &mut below[parent];
                *filled = true;
                *all &= whole;
                listed.extend(entries);
            }
            None => listed.extend(entries),
        }
    }
    Ok(listed)
}

/// The arguments of `git check-ignore` that read the paths from standard input. Without the
/// index, a wildcard in a name cannot match a tracked file elsewhere, which would read the path as
/// not ignored; the paths asked about are never tracked.
const CHECK_IGNORE: [&str; 5] = ["check-ignore", "-z", "-v", "--stdin", "--no-index"];

/// Which of `paths`, relative to the directory `git` runs in, its ignore rules exclude, as
/// `git check-ignore` answers.
fn check_ignore<'p>(
    git: &Git,
    paths: impl Iterator<Item = &'p Path>,
) -> Result<BTreeSet<PathBuf>, GitError> {
    let input = check_ignore_input(paths);
    if input.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut child = git
        .command(CHECK_IGNORE)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| git.spawn_error(&error))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    // Written from another thread, so that neither side waits on a full pipe; a write fails only
    // when `git` exits early, which its status reports.
    let output = thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(&input));
        child.wait_with_output()
    })
    .map_err(|error| git.error(format!("cannot run git: {error}")))?;
    check_ignore_answer(git, &output)
}

/// What `git check-ignore` is given on standard input for `paths`: each after `./`, which keeps a
/// name that starts with `:` from reading as pathspec magic, which `check-ignore` takes no
/// `--literal-pathspecs` to turn off, and ended with a NUL.
fn check_ignore_input<'p>(paths: impl Iterator<Item = &'p Path>) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(b"./");
        input.extend_from_slice(path.as_os_str().as_bytes());
        input.push(0);
    }
    input
}

/// The paths a finished `git check-ignore` named as excluded, or its failure.
fn check_ignore_answer(git: &Git, output: &Output) -> Result<BTreeSet<PathBuf>, GitError> {
    match output.status.code() {
        // `check-ignore` exits with 1 when no path is ignored.
        Some(0 | 1) => Ok(excluded(&output.stdout)),
        _ => Err(git.failure(output)),
    }
}

/// The paths that `git check-ignore -z -v` output names with a pattern that excludes them.
///
/// Each path comes with the last pattern that matches it, which starts with `!` when it is a
/// negation and keeps the path: Git 2.22 and earlier print such a path without `-v` too.
fn excluded(output: &[u8]) -> BTreeSet<PathBuf> {
    // Each record is four fields: the pattern's source, its line, the pattern, and the path.
    let fields: Vec<&[u8]> = output.split(|byte| *byte == 0).collect();
    let (records, _) = fields.as_chunks::<4>();
    records
        .iter()
        .filter(|[_, _, pattern, _]| !pattern.starts_with(b"!"))
        .map(|[_, _, _, path]| path_of(path.strip_prefix(b"./").unwrap_or(path)))
        .collect()
}

/// The path an `ls-files -z` entry names, without the `/` that ends a directory.
fn path_of(entry: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(entry.trim_suffix(b"/")))
}

/// The root of the work tree whose repository holds the canonical directory `path`: the
/// [`repository_root`] of `path` when the current user owns it and it is `path` itself or its
/// `HEAD` commit has `path` as a directory, and `None` otherwise: for an untracked or ignored
/// directory, a submodule's directory without its own `.git`, a repository without commits, a
/// repository another user owns, also one `safe.directory` lets `git` read, and when `git` is
/// missing or refuses the repository.
pub fn tracking_work_tree(path: &Path, env: &EnvVars) -> Option<PathBuf> {
    let root = repository_root(path, env)?.owned()?;
    if root == path {
        return Some(root);
    }
    // `HEAD:<path>` takes the rest of the argument as a path, whatever it holds.
    let mut object = OsString::from("HEAD:");
    object.push(path.strip_prefix(&root).ok()?);
    // The repository of the `.git` found, not one a variable names or one above a `.git` that
    // `git` would pass over.
    let mut git_dir = OsString::from("--git-dir=");
    git_dir.push(root.join(".git"));
    let output = Git::plain(&root, &without_repository_vars(env))
        .without_transport()
        .output([&git_dir, OsStr::new("cat-file"), OsStr::new("-t"), &object])
        .ok()?;
    (output.status.success() && output.stdout == b"tree\n").then_some(root)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use pandra_fs::EnvVars;
    use pandra_test_support::{GitFixture, TempDir, git_vars};

    use super::{
        CommitId, Ignored, LocalRepository, ParseCommitIdError, PathState, ignored_below_untracked,
    };
    use crate::changes::{MAX_LISTED_BYTES, MAX_REPOSITORIES};

    #[test]
    fn status_counts_a_submodule_past_the_bounds_as_changed() {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let shared = GitFixture::init(&root.join("shared"));
        shared.git(&["commit", "--quiet", "--allow-empty", "-m", "empty"]);
        let head = shared.git(&["rev-parse", "HEAD"]);
        let repo = GitFixture::init(&root.join("repo"));
        // Two submodules, each checked out clean, since its `.git` file names the repository
        // `shared` at its commit.
        for path in ["s1", "s2"] {
            fs::create_dir(repo.path().join(path)).expect("a submodule's directory");
            fs::write(
                repo.path().join(path).join(".git"),
                format!("gitdir: {}\n", shared.path().join(".git").display()),
            )
            .expect("its .git file");
            let entry = format!("160000,{},{path}", head.trim());
            repo.git(&["update-index", "--add", "--cacheinfo", &entry]);
        }
        repo.git(&["commit", "--quiet", "-m", "submodules"]);
        let env = EnvVars::from_vars(git_vars(&[
            ("HOME", root.as_os_str()),
            ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
        ]));
        let repository = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        let files = [repo.path().join("s1/f"), repo.path().join("s2/f")];

        // The repository and `s1` fill the bound.
        for (max, states) in [
            (2, [PathState::Clean, PathState::Modified]),
            (MAX_REPOSITORIES, [PathState::Clean, PathState::Clean]),
        ] {
            let status = repository
                .status_within(max, MAX_LISTED_BYTES)
                .expect("status");
            assert_eq!(status.path_states(&files), states, "{max} repositories");
        }
    }

    #[test]
    fn a_status_past_its_budget_counts_every_path_changed() {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let repo = GitFixture::init(&root.join("repo"));
        repo.write("a.md", b"a\n");
        let head = repo.commit_all("first");
        repo.set_config("remote.origin.url", "https://example.com/repo.git");
        let env = EnvVars::from_vars(git_vars(&[
            ("HOME", root.as_os_str()),
            ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
        ]));
        let repository = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        let file = [repo.path().join("a.md")];

        // `git status` prints the `branch.oid` and `branch.head` headers in 73 bytes, and
        // `git ls-files --stage -v -z` lists `a.md` in 57.
        for (case, budget, state) in [
            ("both fit", 130, PathState::Clean),
            ("past the index listing", 129, PathState::Modified),
            ("past the status", 72, PathState::Modified),
        ] {
            let status = repository
                .status_within(MAX_REPOSITORIES, budget)
                .expect(case);
            assert_eq!(status.path_states(&file), [state], "{case}");
            assert_eq!(
                status.head().map(ToString::to_string),
                Some(head.trim().to_owned()),
                "{case}"
            );
            let remotes: Vec<&str> = status
                .remotes()
                .iter()
                .map(|remote| remote.name.as_str())
                .collect();
            assert_eq!(remotes, ["origin"], "{case}");
        }
    }

    /// Each `git` program is asked its version once, however many repositories a run opens, and
    /// another program, or the same one with another `GIT_EXEC_PATH`, is asked its own.
    #[test]
    fn each_git_is_asked_its_version_once() {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let repo = GitFixture::init(&root.join("repo"));
        repo.write(".gitignore", b"*.log\n");
        repo.commit_all("ignore");
        repo.write("u/x.log", b"x");
        repo.write("u/keep.md", b"x");
        let path = std::env::var_os("PATH").expect("PATH is set");
        let real = pandra_fs::find_program(
            "git",
            &EnvVars::from_vars([(OsString::from("PATH"), path.clone())]),
        )
        .expect("git is installed");
        // A `git` that logs each run and answers `version` itself, whatever Git is installed.
        let wrapper = |name: &str, answer: &str| {
            let bin = root.join(name);
            fs::create_dir(&bin).expect("create bin");
            let log = root.join(format!("{name}.log"));
            let script = format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\nfor arg; do [ \"$arg\" = version ] && {{ echo '{answer}'; exit 0; }}; done\nexec '{real}' \"$@\"\n",
                log = log.display(),
                real = real.display(),
            );
            let program = bin.join("git");
            fs::write(&program, script).expect("write git");
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
                .expect("make executable");
            let mut search = OsString::from(bin);
            search.push(":");
            search.push(&path);
            (search, log)
        };
        let env = |search: &OsString, extra: &[(&str, &str)]| {
            let mut vars = git_vars(&[("PATH", search.as_os_str()), ("HOME", root.as_os_str())]);
            vars.extend(
                extra
                    .iter()
                    .map(|(name, value)| (OsString::from(name), OsString::from(value))),
            );
            EnvVars::from_vars(vars)
        };
        let listing = |env: &EnvVars| {
            let repository = LocalRepository::discover(repo.path(), env)
                .expect("discover")
                .expect("a repository");
            repository.ignored(repo.path()).expect("the listing")
        };
        let runs = |log: &Path, ending: &str| {
            fs::read_to_string(log)
                .expect("read the log")
                .lines()
                .filter(|line| line.ends_with(ending))
                .count()
        };
        let (current, current_log) = wrapper("current", "git version 2.43.0");
        let (earlier, earlier_log) = wrapper("earlier", "git version 2.17.1");
        // Only the listing as Git 2.17 gives the same entries on any installed Git.
        let expected = Ignored::Entries(BTreeSet::from([PathBuf::from("u/x.log")]));

        for _ in 0..2 {
            listing(&env(&current, &[]));
        }
        assert_eq!(runs(&current_log, " version"), 1, "one program, read once");
        assert_eq!(
            runs(&current_log, " --others --exclude-standard --directory"),
            0
        );

        assert_eq!(listing(&env(&earlier, &[])), expected);
        assert_eq!(
            runs(&earlier_log, " version"),
            1,
            "another program reads its own"
        );
        assert_eq!(
            runs(&earlier_log, " --others --exclude-standard --directory"),
            1,
            "and lists as Git 2.17"
        );

        let exec_path = repo.git(&["--exec-path"]);
        listing(&env(&current, &[("GIT_EXEC_PATH", exec_path.trim_end())]));
        assert_eq!(
            runs(&current_log, " version"),
            2,
            "another GIT_EXEC_PATH reads its own"
        );
    }

    #[test]
    fn commit_id_accepts_only_full_lowercase_hex() {
        for valid in ["01".repeat(20), "ab".repeat(32)] {
            assert_eq!(
                CommitId::try_new(&valid).map(|id| id.as_str().to_owned()),
                Ok(valid.clone())
            );
        }
        let invalid = [
            ("", "empty"),
            ("0123456789abcdef0123456789abcdef0123456", "39 digits"),
            ("0123456789abcdef0123456789abcdef012345678", "41 digits"),
            ("0123456789ABCDEF0123456789abcdef01234567", "uppercase"),
            (
                "0123456789abcdefg123456789abcdef01234567",
                "not hexadecimal",
            ),
            (
                "0123456789abcdef0123456789abcdef0123456\u{00e9}",
                "a multibyte character",
            ),
        ];
        for (text, case) in invalid {
            assert_eq!(text.parse::<CommitId>(), Err(ParseCommitIdError), "{case}");
        }
    }

    /// Below an untracked directory, the entries the rules exclude, and the directories all of
    /// whose entries they do, are listed as Git 2.32 and later list them, also with an earlier Git,
    /// which lists nothing there unless it starts there: as `git` lists them, and as the listing
    /// for an earlier Git finds them with any `git`.
    #[test]
    fn below_an_untracked_directory_the_listing_is_the_same_in_every_git() {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
        let repo = untracked_fixture(&root.join("repo"));
        let installed = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        let earlier = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        earlier
            .lists_below_untracked
            .set(false)
            .expect("not read yet");
        for (repository, git) in [(&installed, "installed"), (&earlier, "earlier")] {
            let topmost = |relative: &str| topmost(repository, &repo.path().join(relative), git);
            let below = [
                "c1",
                "c10",
                "c11/v",
                "c12/x.log",
                "c13/:(exclude)x.log",
                "c14/y.log",
                "c15",
                "c3/x.log",
                "c4",
                "c5/x.log",
                "c6",
                "c7/v",
                "c8",
                "c9/excl",
            ];
            let set = |prefix: &str, names: &[&str]| {
                names
                    .iter()
                    .map(|name| format!("{prefix}{name}"))
                    .collect::<BTreeSet<_>>()
            };
            let mut from_top = set("a/", &below);
            from_top.extend(set("u/", &below));
            assert_eq!(topmost(""), from_top, "{git}: from the top");
            for top in ["a", "u"] {
                assert_eq!(topmost(top), set("", &below), "{git}: {top}");
                for (start, expected) in [
                    ("c1", &["x.log"][..]),
                    ("c2", &[]),
                    ("c3", &["x.log"]),
                    ("c4", &["v", "x.log"]),
                    ("c4/v", &["y.log"]),
                    ("c7", &["v"]),
                    ("c10", &["excl"]),
                    ("c12", &["x.log"]),
                    ("c13", &[":(exclude)x.log"]),
                ] {
                    let start = format!("{top}/{start}");
                    assert_eq!(topmost(&start), set("", expected), "{git}: {start}");
                }
            }
            let listing = repository.listing_at_root().expect("the listing");
            for relative in ["a", "u", "a/c3", "u/c7", "u/c12"] {
                let within = listing.within(Path::new(relative)).expect(relative);
                let run = repository
                    .ignored(&repo.path().join(relative))
                    .expect(relative);
                assert_eq!(within, run, "{git}: {relative}");
            }
        }
    }

    /// A wildcard in the name of an untracked directory matches no tracked path, so the excluded
    /// entries below it are listed as Git 2.32 lists them, by `git` and by the listing for an
    /// earlier Git.
    #[test]
    fn a_wildcard_in_an_untracked_name_matches_no_tracked_path() {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
        let repo = GitFixture::init(&root.join("repo"));
        repo.write(".gitignore", b"*.log\n");
        repo.write("skill/SKILL.md", b"s\n");
        // `u*` and `u?o` match the tracked `ufoo`, and `u[f]oo` its file.
        repo.write("skill/ufoo/secret.log", b"s\n");
        repo.git(&[
            "add",
            "-f",
            ".gitignore",
            "skill/SKILL.md",
            "skill/ufoo/secret.log",
        ]);
        for name in ["u*", "u?oo", "u[f]oo"] {
            repo.write(&format!("skill/{name}/keep.md"), b"k\n");
            repo.write(&format!("skill/{name}/secret.log"), b"s\n");
        }
        let installed = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        let earlier = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        earlier
            .lists_below_untracked
            .set(false)
            .expect("not read yet");
        for (repository, git) in [(&installed, "installed"), (&earlier, "earlier")] {
            let topmost = |relative: &str| topmost(repository, &repo.path().join(relative), git);
            let names = |prefix: &str| {
                ["u*", "u?oo", "u[f]oo"]
                    .map(|name| format!("{prefix}{name}/secret.log"))
                    .into_iter()
                    .collect::<BTreeSet<_>>()
            };
            assert_eq!(topmost(""), names("skill/"), "{git}: from the top");
            assert_eq!(topmost("skill"), names(""), "{git}: skill");
            for name in ["u*", "u?oo", "u[f]oo"] {
                let expected = BTreeSet::from(["secret.log".to_owned()]);
                assert_eq!(topmost(&format!("skill/{name}")), expected, "{git}: {name}");
            }
        }
        // The walk alone, which a Git that lists below untracked directories itself would hide.
        let tops = ["u*", "u?oo", "u[f]oo"].map(PathBuf::from).to_vec();
        let walked: BTreeSet<PathBuf> =
            ignored_below_untracked(&installed.git.at(&repo.path().join("skill")), tops)
                .expect("the walk")
                .into_iter()
                .collect();
        let expected = ["u*", "u?oo", "u[f]oo"].map(|name| PathBuf::from(name).join("secret.log"));
        assert_eq!(walked, BTreeSet::from(expected));
    }

    /// A negated pattern keeps the entries it matches below an untracked directory, from a
    /// `.gitignore` above it or inside it, from `.git/info/exclude`, and from `core.excludesFile`,
    /// as `git` lists them and as the listing for an earlier Git finds them.
    #[test]
    fn a_negated_pattern_keeps_what_it_matches_below_an_untracked_directory() {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
        let repo = GitFixture::init(&root.join("repo"));
        repo.write(".gitignore", b"*.log\n!keep.log\n");
        repo.write("skill/SKILL.md", b"s\n");
        repo.commit_all("skill");
        repo.write(".git/info/exclude", b"*.tmp\n!info.tmp\n");
        fs::write(root.join("excludes"), b"*.bak\n!core.bak\n").expect("write excludes");
        let excludes = root.join("excludes");
        repo.git(&[
            "config",
            "core.excludesFile",
            excludes.to_str().expect("UTF-8"),
        ]);
        for name in [
            "keep.log", "drop.log", "info.tmp", "drop.tmp", "core.bak", "drop.bak",
        ] {
            repo.write(&format!("skill/plain/{name}"), b"x\n");
        }
        repo.write("skill/nested/.gitignore", b"!nested.log\n");
        repo.write("skill/nested/nested.log", b"x\n");
        repo.write("skill/nested/drop.log", b"x\n");
        let installed = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        let earlier = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository");
        earlier
            .lists_below_untracked
            .set(false)
            .expect("not read yet");
        let dropped = [
            "nested/drop.log",
            "plain/drop.bak",
            "plain/drop.log",
            "plain/drop.tmp",
        ];
        for (repository, git) in [(&installed, "installed"), (&earlier, "earlier")] {
            let expected: BTreeSet<String> =
                dropped.iter().map(|name| format!("skill/{name}")).collect();
            assert_eq!(
                topmost(repository, repo.path(), git),
                expected,
                "{git}: from the top"
            );
        }
        // The walk alone, which a Git that lists below untracked directories itself would hide.
        let tops = vec![PathBuf::from("nested"), PathBuf::from("plain")];
        let walked: BTreeSet<PathBuf> =
            ignored_below_untracked(&installed.git.at(&repo.path().join("skill")), tops)
                .expect("the walk")
                .into_iter()
                .collect();
        assert_eq!(walked, dropped.map(PathBuf::from).into_iter().collect());
    }

    /// The tracked `a` and the untracked `u` in a new repository at `dir`, each with the same
    /// entries below it, and the untracked nested repository `vendor`.
    fn untracked_fixture(dir: &Path) -> GitFixture {
        let repo = GitFixture::init(dir);
        repo.write(".gitignore", b"*.log\nexcl/\n");
        repo.write("a/SKILL.md", b"a\n");
        repo.git(&["add", ".gitignore", "a/SKILL.md"]);
        // The same entries below the tracked `a` and the untracked `u`.
        for top in ["a", "u"] {
            let empty = |relative: &str| {
                fs::create_dir_all(repo.path().join(top).join(relative)).expect("mkdir");
            };
            let write = |relative: &str| repo.write(&format!("{top}/{relative}"), b"x\n");
            // Only excluded entries.
            write("c1/x.log");
            empty("c2");
            // An empty directory keeps its parent from being one entry.
            write("c3/x.log");
            empty("c3/e");
            write("c4/x.log");
            write("c4/v/y.log");
            write("c5/x.log");
            write("c5/keep.md");
            write("c6/v/y.log");
            write("c7/v/y.log");
            write("c7/w/k.md");
            write("c8/excl/f.md");
            write("c9/excl/f.md");
            write("c9/k.md");
            // An empty excluded directory is an excluded entry.
            empty("c10/excl");
            write("c11/v/y.log");
            empty("c11/e");
            // A nested repository is an entry the rules do not exclude, and is not walked.
            write("c12/x.log");
            GitFixture::init(&repo.path().join(top).join("c12/nested"));
            write("c12/nested/inner.log");
            // A name that would read as pathspec magic.
            write("c13/:(exclude)x.log");
            write("c13/k.md");
            // A symbolic link is an entry, not followed.
            write("c14/y.log");
            std::os::unix::fs::symlink("../c1", repo.path().join(top).join("c14/link"))
                .expect("symlink");
            // An empty `.git` directory holds no repository, and Git never lists a `.git` entry.
            write("c15/x.log");
            empty("c15/.git");
        }
        // An untracked nested repository, which Git does not walk.
        GitFixture::init(&repo.path().join("vendor"));
        repo.write("vendor/x.log", b"x\n");
        repo
    }

    /// The topmost entries `repository` finds excluded below `dir`, which are what the rules
    /// exclude: Git 2.32 also lists `./` for an untracked directory it starts in whose entries are
    /// all excluded, and the entries below an entry.
    fn topmost(repository: &LocalRepository, dir: &Path, git: &str) -> BTreeSet<String> {
        let ignored = repository.ignored(dir).expect("the listing");
        let Ignored::Entries(entries) = ignored else {
            panic!("{git}: {}: {ignored:?}", dir.display());
        };
        let entries: BTreeSet<&Path> = entries
            .iter()
            .map(PathBuf::as_path)
            .filter(|entry| *entry != Path::new("."))
            .collect();
        entries
            .iter()
            .filter(|entry| !entry.ancestors().skip(1).any(|dir| entries.contains(dir)))
            .map(|entry| entry.to_str().expect("UTF-8").to_owned())
            .collect()
    }
}
