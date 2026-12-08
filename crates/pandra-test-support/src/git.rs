//! Git repositories for tests, written with the `git` command.
//!
//! Every run gets only `PATH` from the test's environment, no system or global Git configuration,
//! and a fixed identity and time, so that the developer's Git setup (signing, hooks, templates)
//! never changes what a fixture writes, and commit ids depend only on content and history.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pandra_fs::EnvVars;

/// The author, committer, and time of every commit, 2026-01-01T00:00:00Z.
const IDENTITY: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "Pandra Test"),
    ("GIT_AUTHOR_EMAIL", "test@pandra.invalid"),
    ("GIT_AUTHOR_DATE", "1767225600 +0000"),
    ("GIT_COMMITTER_NAME", "Pandra Test"),
    ("GIT_COMMITTER_EMAIL", "test@pandra.invalid"),
    ("GIT_COMMITTER_DATE", "1767225600 +0000"),
];
/// The permissions of a file written with [`GitFixture::write_executable`].
const EXECUTABLE_PERMISSIONS: u32 = 0o755;

/// A non-bare Git repository whose initial branch is `main`.
#[derive(Debug)]
pub struct GitFixture {
    work_dir: PathBuf,
}

impl GitFixture {
    /// Creates a repository with its work tree at `dir`, which may already exist but must not
    /// contain `.git`.
    ///
    /// # Panics
    ///
    /// When the repository cannot be created.
    pub fn init(dir: &Path) -> Self {
        fs::create_dir_all(dir).expect("cannot create the work tree");
        let fixture = Self::open(dir);
        // `--initial-branch` needs Git 2.28; the oldest Git Pandra supports is 2.17.
        fixture.git(&["init", "--quiet"]);
        fixture.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        fixture
    }

    /// A fixture over the repository already checked out at `dir`, such as a linked worktree,
    /// so that files can be written and `git` run there.
    pub fn open(dir: &Path) -> Self {
        Self {
            work_dir: dir.to_owned(),
        }
    }

    /// The work tree.
    pub fn path(&self) -> &Path {
        &self.work_dir
    }

    /// Writes `contents` to the file at `rel`, a slash-separated path in the work tree, creating
    /// its parent directories.
    ///
    /// # Panics
    ///
    /// When the file cannot be written.
    pub fn write(&self, rel: &str, contents: &[u8]) {
        let path = self.work_dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("cannot create the parent directories");
        }
        fs::write(&path, contents).expect("cannot write the file");
    }

    /// Like [`write`](Self::write), and makes the file executable.
    ///
    /// # Panics
    ///
    /// When the file cannot be written.
    pub fn write_executable(&self, rel: &str, contents: &[u8]) {
        self.write(rel, contents);
        fs::set_permissions(
            self.work_dir.join(rel),
            fs::Permissions::from_mode(EXECUTABLE_PERMISSIONS),
        )
        .expect("cannot make the file executable");
    }

    /// Commits every file of the work tree that the ignore rules let through, with `git add
    /// --all`, and returns the commit id.
    ///
    /// # Panics
    ///
    /// When `git` fails.
    pub fn commit_all(&self, message: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Sets `key`, a dotted name such as `remote.origin.url`, to `value` in the repository's
    /// configuration.
    ///
    /// # Panics
    ///
    /// When `git` fails.
    pub fn set_config(&self, key: &str, value: &str) {
        self.git(&["config", key, value]);
    }

    /// Adds the file at `rel` to the index as it is in the work tree, without committing.
    ///
    /// # Panics
    ///
    /// When `git` fails.
    pub fn stage(&self, rel: &str) {
        self.git(&["add", "--", rel]);
    }

    /// Runs `git` with `args` in the work tree and returns its standard output without the line
    /// ending.
    ///
    /// # Panics
    ///
    /// When `git` cannot run or fails.
    pub fn git<S: AsRef<OsStr>>(&self, args: &[S]) -> String {
        let output = git_command()
            .arg("-C")
            .arg(&self.work_dir)
            .args(args)
            .envs(IDENTITY)
            .stdin(Stdio::null())
            .output()
            .expect("cannot run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git printed UTF-8")
            .trim_end()
            .to_owned()
    }
}

/// A `git` command with only `PATH` from the test's environment and no system or global
/// configuration.
pub fn git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // Git before 2.32 ignores this, and without `HOME` reads no global configuration.
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

/// The environment, as name and value pairs, of a test that runs Pandra's `git`: `PATH` from the
/// test's environment, no system configuration, then `extra`, whose `PATH` replaces the test's.
pub fn git_vars(extra: &[(&str, &OsStr)]) -> Vec<(OsString, OsString)> {
    std::env::var_os("PATH")
        .map(|path| (OsString::from("PATH"), path))
        .into_iter()
        .chain([(OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"))])
        .chain(
            extra
                .iter()
                .map(|(name, value)| (OsString::from(name), value.to_os_string())),
        )
        .collect()
}

/// Links the host's `git` into `dir`, so a test's `PATH` can be `dir` alone: the host's own
/// directories may hold real harnesses, which a run would then find beside the fake.
///
/// # Panics
///
/// When `PATH` has no `git`, or the link cannot be made.
pub fn link_git(dir: &Path) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let git = std::env::split_paths(&path)
        .map(|entry| entry.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH");
    std::os::unix::fs::symlink(&git, dir.join("git")).expect("link git");
}

/// The environment of a test whose files are all under `root`, its temporary directory:
/// `root/home` as `HOME` and `root` as `GIT_CEILING_DIRECTORIES`, as name and value pairs. No
/// variable of the test runner comes through, so neither the runner's home nor a repository above
/// `root` changes the result. A lookup of a repository that starts at `root` itself still goes on
/// above it, since Git and Pandra apply a ceiling only to a search that starts under it.
pub fn hermetic_env(root: &Path) -> Vec<(OsString, OsString)> {
    vec![
        (OsString::from("HOME"), root.join("home").into_os_string()),
        (
            OsString::from("GIT_CEILING_DIRECTORIES"),
            root.as_os_str().to_os_string(),
        ),
    ]
}

/// The environment of a test that looks up a repository from inside `dir`, its temporary
/// directory: the process's `PATH`, `dir` as `HOME` and as `GIT_CEILING_DIRECTORIES`, and no
/// system Git configuration. No other variable of the test runner comes through, such as a
/// `GIT_DIR` a hook sets, so neither a repository above `dir` nor the runner's Git setup changes
/// what the lookup finds. The lookup starts in a directory below `dir`: Git and Pandra apply a
/// ceiling only to a search that starts under it, so one that starts at `dir` goes on above it.
pub fn git_env(dir: &Path) -> EnvVars {
    EnvVars::from_vars(git_vars(&[
        ("HOME", dir.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", dir.as_os_str()),
    ]))
}
