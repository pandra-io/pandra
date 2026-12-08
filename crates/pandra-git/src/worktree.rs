//! Worktrees for sessions: created, checked for work, and removed through `git`, with the
//! repository's hooks and filter drivers off.
//!
//! Work is anything `git status` lists, including changes inside submodules, any
//! entry the index hides from it (assume-unchanged, or skip-worktree with its file present), and
//! any commit reachable from the worktree's `HEAD` or its branch that neither the start commit nor
//! any other branch or remote-tracking ref contains. Whatever cannot be determined counts as work.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use pandra_fs::{EnvVars, remove_tree};
use pandra_package::{Escaped, Untrusted};
use thiserror::Error;

use crate::changes::{MAX_LISTED_BYTES, MAX_REPOSITORIES, Read, changes};
use crate::git::Git;
use crate::{CommitId, GitError, LocalRepository};

/// The namespace of the branches that worktree sessions start on.
pub const BRANCH_PREFIX: &str = "pandra/";

/// A failure to create or remove a worktree.
#[derive(Debug, Error)]
pub enum WorktreeError {
    /// The repository has no commit to start from.
    #[error("the repository has no commits yet, so no worktree can start from it")]
    NoCommit,
    /// The session's branch exists already.
    #[error("the branch {} already exists", Untrusted(.branch))]
    BranchExists {
        /// The branch's short name.
        branch: String,
    },
    /// The worktree may hold work, so it was kept; force removes it anyway.
    #[error("the worktree may hold work: {0}")]
    Protected(Work),
    /// The worktree was removed, and then its branch could not be deleted, so the removal stopped
    /// part way; removing it again deletes the branch.
    #[error("the worktree was removed, and its branch {} could not be deleted: {source}", Untrusted(.branch))]
    BranchKept {
        /// The branch's short name.
        branch: String,
        /// Why it could not be deleted.
        source: GitError,
    },
    /// `git` is missing or failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// Why a worktree may hold work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Work {
    /// `git status` lists a change, such as this path relative to the worktree.
    Changes(String),
    /// This commit is on no other branch or remote-tracking ref.
    Commit(CommitId),
    /// What kept the state from being determined, with paths and `git`'s text already escaped.
    Unknown(String),
}

/// Shows the path through [`Untrusted`], since the agent chose it.
impl fmt::Display for Work {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changes(path) => write!(f, "{} has uncommitted changes", Untrusted(path)),
            Self::Commit(commit) => write!(f, "commit {commit} is on no other branch or remote"),
            Self::Unknown(reason) => write!(f, "its state is unknown: {reason}"),
        }
    }
}

/// A session's worktree, as its record keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// The repository's common Git directory, which its worktrees share.
    pub common_dir: PathBuf,
    /// The worktree's directory.
    pub path: PathBuf,
    /// The short name of the branch created for it, `pandra/<short session ID>`.
    pub branch: String,
    /// The commit it started at.
    pub start: CommitId,
}

impl LocalRepository {
    /// The worktree a session whose short ID is `short_id` gets at `dest`: on the new branch
    /// `pandra/<short_id>`, starting at this repository's `HEAD`, which is the linked worktree's
    /// own when the project is in one. Changes nothing, so a record can name the worktree before
    /// [`Worktree::create`] makes it.
    ///
    /// # Errors
    ///
    /// [`WorktreeError::NoCommit`] before the first commit, [`WorktreeError::BranchExists`] when
    /// the branch exists, and [`WorktreeError::Git`] when `git` is missing or fails.
    pub fn plan_worktree(&self, short_id: &str, dest: &Path) -> Result<Worktree, WorktreeError> {
        let start = self.head_commit()?.ok_or(WorktreeError::NoCommit)?;
        let branch = format!("{BRANCH_PREFIX}{short_id}");
        if branch_exists(self.git(), &branch)? {
            return Err(WorktreeError::BranchExists { branch });
        }
        Ok(Worktree {
            common_dir: self.common_dir().to_owned(),
            path: dest.to_owned(),
            branch,
            start,
        })
    }
}

impl Worktree {
    /// Creates the worktree, locked, at its path, an empty or missing directory, on its new
    /// branch at its start commit. When `git` fails, what it left behind is removed.
    ///
    /// # Errors
    ///
    /// [`WorktreeError::BranchExists`] when the branch exists, and [`WorktreeError::Git`] when
    /// `git` is missing or fails, as for a partial clone that lacks an object of the start
    /// commit, which is never fetched.
    pub fn create(&self, env: &EnvVars) -> Result<(), WorktreeError> {
        // The checkout of a partial clone would fetch a missing object through the transport the
        // repository's configuration names, which a guest could have set. Neither this check nor
        // `worktree add --no-checkout` reads file content, so no filter driver needs turning off.
        let git = Git::plain(&self.common_dir, env).without_transport();
        // Checked again, so that the cleanup below never deletes a branch it did not create.
        if branch_exists(&git, &self.branch)? {
            return Err(WorktreeError::BranchExists {
                branch: self.branch.clone(),
            });
        }
        let mut add = vec!["worktree", "add"];
        // Git before 2.19 has no `--quiet` here.
        if git.version().is_some_and(|version| version >= ADD_QUIET) {
            add.push("--quiet");
        }
        add.extend(["--no-checkout", "--lock", "-b", &self.branch, "--"]);
        let mut add = with_path(&add, &self.path);
        add.push(OsStr::new(self.start.as_str()));
        if let Err(error) = git.run(add).and_then(|_| self.check_out(env)) {
            // Git keeps the new branch, and can keep the registration, when the checkout fails.
            let _ = remove_registered(&git, &self.path);
            let _ = git.run(["branch", "-D", "--", &self.branch]);
            return Err(error.into());
        }
        Ok(())
    }

    /// Checks the new worktree out with the filter drivers listed inside it, where a conditional
    /// include on its branch or its Git directory matches as the checkout reads it. The command
    /// is the one `git worktree add` runs itself.
    fn check_out(&self, env: &EnvVars) -> Result<Vec<u8>, GitError> {
        Git::new(&self.path, &without_hook_location(env))?
            .without_transport()
            .run(["reset", "--hard", "--quiet", "--no-recurse-submodules"])
    }

    /// Why removing the worktree could lose work, or `None` when it holds none. When its
    /// directory is gone or empty, as an interrupted creation can leave it, only its branch can
    /// hold work.
    pub fn work(&self, env: &EnvVars) -> Option<Work> {
        self.work_within(env, MAX_REPOSITORIES, MAX_LISTED_BYTES)
    }

    /// As [`work`](Self::work), reading the changes of at most `max_repositories` repositories,
    /// the worktree and its checked-out submodules together, and at most `budget` bytes of what
    /// `git` lists for them together; past either, the work is unknown.
    pub(crate) fn work_within(
        &self,
        env: &EnvVars,
        max_repositories: usize,
        budget: usize,
    ) -> Option<Work> {
        self.find_work(
            &without_hook_location(env),
            Read::new(max_repositories, budget),
        )
        .unwrap_or_else(|error| Some(Work::Unknown(error.to_string())))
    }

    fn find_work(&self, env: &EnvVars, mut read: Read) -> Result<Option<Work>, GitError> {
        let mut tips = vec![format!("refs/heads/{}", self.branch)];
        // Without its `.git` file, `git` would find a repository around the directory.
        let git = if self.path.join(".git").symlink_metadata().is_ok() {
            let git = read.git(&self.path, env)?;
            if let Some(path) = changes(&git, &self.path, env, &mut read)? {
                return Ok(Some(Work::Changes(path)));
            }
            tips.insert(0, "HEAD".to_owned());
            git
        } else {
            match fs::read_dir(&self.path).map(|mut listed| listed.next()) {
                Ok(None) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                _ => {
                    return Ok(Some(Work::Unknown(format!(
                        "{} has no .git and is not empty or cannot be read",
                        Escaped(self.path.display())
                    ))));
                }
            }
            // `rev-list` reads no file contents, so no filter driver needs turning off.
            Git::plain(&self.common_dir, env).without_transport()
        };
        // `--exclude` names a branch without `refs/heads/` when it comes before `--branches`.
        let exclude = format!("--exclude={}", self.branch);
        let start = self.start.to_string();
        let mut args = vec!["rev-list", "-n1", "--ignore-missing"];
        args.extend(tips.iter().map(String::as_str));
        args.extend([
            "--not",
            start.as_str(),
            exclude.as_str(),
            "--branches",
            "--remotes",
        ]);
        let found = read.run(&git, &args)?;
        if found.is_empty() {
            return Ok(None);
        }
        CommitId::from_output(&git, &found).map(|commit| Some(Work::Commit(commit)))
    }

    /// Removes the worktree and deletes its branch, when [`work`](Self::work) finds no work.
    ///
    /// # Errors
    ///
    /// [`WorktreeError::Protected`] when the worktree may hold work, and as for
    /// [`remove_forced`](Self::remove_forced).
    pub fn remove(&self, env: &EnvVars) -> Result<(), WorktreeError> {
        if let Some(work) = self.work(env) {
            return Err(WorktreeError::Protected(work));
        }
        self.remove_forced(env)
    }

    /// Removes the worktree, whatever it holds, and deletes its branch wherever it points. A
    /// worktree or branch that is already gone is left as it is, and when the repository is
    /// gone, only the directory is removed.
    ///
    /// # Errors
    ///
    /// [`WorktreeError::Git`] when `git` is missing or fails, for example on a directory that is
    /// not a registered worktree, or a branch checked out elsewhere.
    pub fn remove_forced(&self, env: &EnvVars) -> Result<(), WorktreeError> {
        // With the repository deleted, its branch and registration went with it.
        if let Err(error) = self.common_dir.symlink_metadata()
            && error.kind() == ErrorKind::NotFound
        {
            if self.path.symlink_metadata().is_ok() {
                remove_tree(&self.path).map_err(|error| GitError::Repository {
                    repository: self.path.clone(),
                    message: error.to_string(),
                })?;
            }
            return Ok(());
        }
        // `show-ref --verify` and `branch -D` read the branch's tip, which a partial clone would
        // fetch when it is missing. Forced twice, `worktree remove` runs no `git status`, and none
        // of them reads file content.
        let git = Git::plain(&self.common_dir, &without_hook_location(env)).without_transport();
        // This also prunes the registration of a directory that is gone.
        let removed = remove_registered(&git, &self.path);
        let mut removed_now = removed.is_ok();
        if let Err(error) = removed {
            // `git` knows no worktree there: a directory that is gone, or empty, holds nothing.
            match fs::remove_dir(&self.path) {
                Ok(()) => removed_now = true,
                Err(missing) if missing.kind() == ErrorKind::NotFound => {}
                Err(_) => return Err(error.into()),
            }
        }
        let deleted = branch_exists(&git, &self.branch).and_then(|exists| {
            if exists {
                git.run(["branch", "-D", "--", &self.branch])?;
            }
            Ok(())
        });
        match deleted {
            Err(source) if removed_now => Err(WorktreeError::BranchKept {
                branch: self.branch.clone(),
                source,
            }),
            deleted => Ok(deleted?),
        }
    }
}

/// `git worktree remove` forced twice, so that the session's own lock does not stop it.
const REMOVE: &[&str] = &["worktree", "remove", "--force", "--force", "--"];

/// The first Git with `git worktree add --quiet`; an earlier one tells what it prepares.
const ADD_QUIET: (u32, u32) = (2, 19);

/// The first Git whose `git worktree remove`, forced twice, removes a locked worktree.
const REMOVE_LOCKED: (u32, u32) = (2, 20);

/// Removes the worktree registered at `path`, also when it is locked, with `git worktree remove`,
/// which also prunes the registration of a directory that is gone.
fn remove_registered(git: &Git, path: &Path) -> Result<Vec<u8>, GitError> {
    // Git before 2.20 removes no locked worktree, however forced. Unlocking fails, harmlessly,
    // for a worktree that is not locked or not registered.
    if git.version().is_none_or(|version| version < REMOVE_LOCKED) {
        let _ = git.run(with_path(&["worktree", "unlock", "--"], path));
    }
    git.run(with_path(REMOVE, path))
}

/// The arguments `command` followed by `path`.
fn with_path<'a>(command: &[&'a str], path: &'a Path) -> Vec<&'a OsStr> {
    let mut args: Vec<&OsStr> = command.iter().copied().map(OsStr::new).collect();
    args.push(path.as_os_str());
    args
}

/// `env` without the repository's location and index that a hook passed down, so that a `git`
/// reads the repository and the worktree the session names and not those the hook names. The
/// object store's variables stay, since the repository can read its objects there.
fn without_hook_location(env: &EnvVars) -> EnvVars {
    const LOCATION: [&str; 4] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ];
    EnvVars::from_vars(
        env.iter()
            .filter(|(name, _)| !LOCATION.iter().any(|key| name == key))
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    )
}

/// Whether the local branch `branch` exists.
fn branch_exists(git: &Git, branch: &str) -> Result<bool, GitError> {
    let reference = format!("refs/heads/{branch}");
    let output = git.output(["show-ref", "--verify", "-q", &reference])?;
    // `show-ref --verify -q` exits with 1, silently, for a missing reference.
    Ok(git.answer(output)?.is_some())
}

#[cfg(test)]
mod tests {
    use pandra_test_support::{GitFixture, TempDir, git_vars};

    use super::*;

    /// A clean worktree of a repository with one empty file, whose configuration names one
    /// filter driver: `git config -z --get-regexp ^filter\.` lists 19 bytes for it, and
    /// `git ls-files --stage -v -z` 54 bytes, while `git status` lists nothing.
    fn worktree(dir: &TempDir) -> (Worktree, EnvVars) {
        let repo = GitFixture::init(&dir.path().join("repo"));
        repo.write("a", b"");
        repo.commit_all("first");
        repo.set_config("filter.x.clean", "cat");
        let env = EnvVars::from_vars(git_vars(&[("HOME", dir.path().as_os_str())]));
        let worktree = LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository")
            .plan_worktree("abc12345", &dir.path().join("workspaces/abc12345"))
            .expect("plan");
        worktree.create(&env).expect("create");
        (worktree, env)
    }

    /// Commits a submodule at each of `paths` in `worktree`, each checked out clean, since its
    /// `.git` file names the repository `shared` at its commit, and keeps the commit on the branch
    /// `kept`, so that it is no work.
    fn add_submodules(worktree: &Worktree, shared: &GitFixture, paths: &[&str]) {
        let head = shared.git(&["rev-parse", "HEAD"]);
        let checkout = GitFixture::open(&worktree.path);
        for path in paths {
            let dir = worktree.path.join(path);
            fs::create_dir(&dir).expect("a submodule's directory");
            fs::write(
                dir.join(".git"),
                format!("gitdir: {}\n", shared.path().join(".git").display()),
            )
            .expect("its .git file");
            let entry = format!("160000,{head},{path}");
            checkout.git(&["update-index", "--add", "--cacheinfo", &entry]);
        }
        checkout.git(&["commit", "--quiet", "-m", "submodules"]);
        checkout.git(&["branch", "--force", "kept"]);
    }

    #[test]
    fn a_worktree_with_too_many_submodules_has_unknown_work() {
        let dir = TempDir::new();
        let (worktree, env) = worktree(&dir);
        let shared = GitFixture::init(&dir.path().join("shared"));
        shared.git(&["commit", "--quiet", "--allow-empty", "-m", "empty"]);

        // With its 2 submodules, the worktree is 3 repositories, the most this check reads.
        add_submodules(&worktree, &shared, &["sub0", "sub1"]);
        assert_eq!(
            worktree.work_within(&env, 3, MAX_LISTED_BYTES),
            None,
            "3 repositories"
        );
        add_submodules(&worktree, &shared, &["sub2"]);
        let found = worktree.work_within(&env, 3, MAX_LISTED_BYTES);

        assert!(matches!(found, Some(Work::Unknown(_))), "{found:?}");
    }

    #[test]
    fn the_work_checks_reads_share_one_budget() {
        let dir = TempDir::new();
        let (worktree, env) = worktree(&dir);

        // Everything fits; the configuration alone does not; each fits but not together.
        assert_eq!(worktree.work_within(&env, MAX_REPOSITORIES, 73), None);
        assert!(matches!(
            worktree.work_within(&env, MAX_REPOSITORIES, 18),
            Some(Work::Unknown(_))
        ));
        assert!(matches!(
            worktree.work_within(&env, MAX_REPOSITORIES, 60),
            Some(Work::Unknown(_))
        ));
    }

    #[test]
    fn a_submodules_configuration_is_charged_to_what_the_worktree_left() {
        let dir = TempDir::new();
        let (worktree, env) = worktree(&dir);
        let source = GitFixture::init(&dir.path().join("source"));
        source.write("b", b"");
        source.commit_all("first");
        let checkout = GitFixture::open(&worktree.path);
        checkout.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            source.path().to_str().expect("UTF-8"),
            "sub",
        ]);
        checkout.commit_all("the submodule");
        GitFixture::open(&worktree.path.join("sub")).set_config("filter.sub.clean", "cat");

        // The worktree's configuration and `ls-files` list 19 and 174 bytes, the submodule's 21
        // and 54, and `rev-list` names the commit in 41.
        assert!(matches!(
            worktree.work_within(&env, MAX_REPOSITORIES, 309),
            Some(Work::Commit(_))
        ));
        // The submodule's configuration does not fit in the 20 bytes the worktree left.
        assert!(matches!(
            worktree.work_within(&env, MAX_REPOSITORIES, 213),
            Some(Work::Unknown(_))
        ));
    }

    #[test]
    fn a_branch_without_its_directory_is_checked_within_the_budget() {
        let dir = TempDir::new();
        let (worktree, env) = worktree(&dir);
        let checkout = GitFixture::open(&worktree.path);
        checkout.write("b", b"");
        checkout.commit_all("the agent's");
        fs::remove_dir_all(&worktree.path).expect("remove the directory");

        // `rev-list -n1` lists one commit ID and its newline, 41 bytes.
        assert!(matches!(
            worktree.work_within(&env, MAX_REPOSITORIES, 41),
            Some(Work::Commit(_))
        ));
        assert!(matches!(
            worktree.work_within(&env, MAX_REPOSITORIES, 40),
            Some(Work::Unknown(_))
        ));
    }
}
