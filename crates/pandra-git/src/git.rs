//! Running the host `git` command so that no program the repository names runs.
//!
//! A repository's hooks, file system monitor, and filter drivers are commands that anything able
//! to write to it, an earlier agent included, could have set, so every run turns them off with
//! `-c` options, which Git also passes to the commands it runs itself. `git` gets the operation's
//! snapshot of the environment, never Pandra's own, with prompts off and standard input closed.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;

use pandra_fs::{EnvVars, find_program};

use crate::GitError;

/// The options of every run: no optional locks, such as the index refresh that `git status`
/// would write, no hooks, and no file system monitor, which can be a command too. The stat data a
/// status compares is Git's default, whatever the repository sets, so a file changed in place
/// with its size and modification time kept still reads as changed, and a checkout marks no file
/// assume-unchanged.
const SAFE_OPTIONS: [&str; 11] = [
    "--no-optional-locks",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.trustctime=true",
    "-c",
    "core.checkStat=default",
    "-c",
    "core.ignoreStat=false",
];

/// The most bytes of a capped run's standard error kept for its error message.
const STDERR_LIMIT: u64 = 64 * 1024;

/// The settings that turn a filter driver off: each command set to empty, which Git skips, and
/// not required, since a required driver that does not run would fail the command.
const FILTER_OFF: [&str; 4] = ["clean=", "smudge=", "process=", "required=false"];

/// The configuration keys of the filter drivers, as `git config --get-regexp` matches keys.
const FILTER_KEYS: &str = r"^filter\.";

/// `git` run in one directory with the repository's programs turned off.
#[derive(Debug, Clone)]
pub(crate) struct Git {
    dir: PathBuf,
    env: EnvVars,
    options: Vec<OsString>,
}

impl Git {
    /// `git` in `dir` with hooks and the file system monitor off; for commands that read no file
    /// contents, such as `rev-parse`, which no filter driver touches.
    pub(crate) fn plain(dir: &Path, env: &EnvVars) -> Self {
        Self {
            dir: dir.to_owned(),
            env: env.clone(),
            options: SAFE_OPTIONS.map(OsString::from).to_vec(),
        }
    }

    /// Uses a bare repository, ignoring repository locations inherited from a hook.
    pub(crate) fn bare(dir: &Path, env: &EnvVars) -> Self {
        let mut git = Self::plain(dir, &without_repository_vars(env));
        let mut option = OsString::from("--git-dir=");
        option.push(dir);
        git.options.push(option);
        git
    }

    /// This runner with no transport allowed and no lazy fetch of a partial clone's missing
    /// objects, for checks of a repository a guest may have written: a transport would run the
    /// command its configuration names, such as `core.sshCommand`, and a missing object is
    /// reported instead of fetched. The variables override the repository's `protocol.*`
    /// settings.
    pub(crate) fn without_transport(self) -> Self {
        self.with_var("GIT_ALLOW_PROTOCOL", "none")
            .with_var("GIT_NO_LAZY_FETCH", "1")
    }

    /// Overrides one variable for this runner.
    pub(crate) fn with_var(mut self, name: &str, value: &str) -> Self {
        self.env = EnvVars::from_vars(
            self.env
                .iter()
                .filter(|(key, _)| *key != OsStr::new(name))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .chain([(name.into(), value.into())]),
        );
        self
    }

    /// The command `output` runs, before its standard streams are set.
    ///
    /// # Errors
    ///
    /// [`GitError::CommandMissing`] when no `git` is on the snapshot's `PATH`.
    pub(crate) fn command<I, S>(&self, args: I) -> Result<Command, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        // Found on the snapshot's `PATH` and started by its absolute path, which lets the standard
        // library use `posix_spawn` instead of `fork` and `exec`: a forked child holds a copy of
        // every descriptor, other threads' lock files included, until it execs.
        let program = self.program().ok_or(GitError::CommandMissing)?;
        let mut command = Command::new(program);
        command
            .arg("-C")
            .arg(&self.dir)
            .args(&self.options)
            .args(args)
            .env_clear()
            .envs(self.env.iter())
            .env("GIT_TERMINAL_PROMPT", "0");
        Ok(command)
    }

    /// `git` in `dir` with hooks, the file system monitor, and every filter driver that the
    /// configuration seen from `dir` names turned off.
    ///
    /// # Errors
    ///
    /// [`GitError::CommandMissing`] without `git`, and [`GitError::Repository`] when the
    /// configuration cannot be read or names a driver that cannot be turned off.
    pub(crate) fn new(dir: &Path, env: &EnvVars) -> Result<Self, GitError> {
        Self::listing(dir, env, FILTER_KEYS).map(|(git, _)| git)
    }

    /// As [`new`](Self::new), and the entries of the configuration whose keys match `keys`, a
    /// regular expression, as `git config -z --get-regexp` prints them, read in the same run;
    /// the filter drivers' entries are among them.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub(crate) fn reading(
        dir: &Path,
        env: &EnvVars,
        keys: &str,
    ) -> Result<(Self, Vec<u8>), GitError> {
        Self::listing(dir, env, &format!("{FILTER_KEYS}|{keys}"))
    }

    /// `git` in `dir` with the filter drivers turned off, and the configuration entries whose keys
    /// match `pattern`, which matches the drivers' keys.
    fn listing(dir: &Path, env: &EnvVars, pattern: &str) -> Result<(Self, Vec<u8>), GitError> {
        let git = Self::plain(dir, env);
        let output = git.output(["config", "-z", "--get-regexp", pattern])?;
        let listed = git.config_listed(output)?;
        Ok((git.with_filters_off(&listed)?, listed))
    }

    /// As [`new`](Self::new), reading no more than `limit` bytes of the configuration, or `None`
    /// when the configuration lists more; beside it, the bytes of the listing that `git` printed,
    /// whatever the outcome, and `limit` when it printed more.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub(crate) fn new_within(
        dir: &Path,
        env: &EnvVars,
        limit: usize,
    ) -> (usize, Result<Option<Self>, GitError>) {
        let git = Self::plain(dir, env);
        let output =
            match git.output_capped(["config", "-z", "--get-regexp", FILTER_KEYS], None, limit) {
                Ok(Some(output)) => output,
                Ok(None) => return (limit, Ok(None)),
                Err(error) => return (0, Err(error)),
            };
        let read = output.stdout.len();
        let git = git
            .config_listed(output)
            .and_then(|listed| git.with_filters_off(&listed));
        (read, git.map(Some))
    }

    /// What `git config --get-regexp` printed: its entries, none when no key matched.
    fn config_listed(&self, output: Output) -> Result<Vec<u8>, GitError> {
        // `git config` exits with 1 when no key matches.
        Ok(self.answer(output)?.unwrap_or_default())
    }

    /// The standard output of a `git` that answers yes by exiting with 0, or `None` when it
    /// answered no by exiting with 1.
    ///
    /// # Errors
    ///
    /// [`GitError::Repository`] for any other exit.
    pub(crate) fn answer(&self, output: Output) -> Result<Option<Vec<u8>>, GitError> {
        match output.status.code() {
            Some(0) => Ok(Some(output.stdout)),
            Some(1) => Ok(None),
            _ => Err(self.failure(&output)),
        }
    }

    /// This runner with every filter driver that `listed`, configuration entries, names turned
    /// off.
    fn with_filters_off(mut self, listed: &[u8]) -> Result<Self, GitError> {
        let git = &mut self;
        for name in filter_names(listed) {
            // `-c` splits at the first `=`, so such a name would set another key.
            if name.contains(&b'=') {
                return Err(git.error(format!(
                    "the filter driver {} cannot be turned off, because its name contains `=`",
                    String::from_utf8_lossy(name)
                )));
            }
            for setting in FILTER_OFF {
                let mut option = OsString::from("filter.");
                option.push(OsStr::from_bytes(name));
                option.push(".");
                option.push(setting);
                git.options.extend([OsString::from("-c"), option]);
            }
        }
        Ok(self)
    }

    /// The `git` program found on the snapshot's `PATH`, which every run starts.
    fn program(&self) -> Option<PathBuf> {
        find_program("git", &self.env)
    }

    /// The snapshot of the environment each run gets, with the variables this runner set.
    pub(crate) fn env(&self) -> &EnvVars {
        &self.env
    }

    /// The directory `git` runs in.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The same `git` run in `dir` instead, for a directory of the same repository.
    pub(crate) fn at(&self, dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            ..self.clone()
        }
    }

    /// Runs `git` with `args` and returns what it printed and how it exited.
    ///
    /// # Errors
    ///
    /// [`GitError::CommandMissing`] when no `git` is found, and [`GitError::Repository`] when it
    /// cannot be started.
    pub(crate) fn output<I, S>(&self, args: I) -> Result<Output, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command(args)?
            .stdin(Stdio::null())
            .output()
            .map_err(|error| self.spawn_error(&error))
    }

    /// The error for a `git` that could not be started.
    pub(crate) fn spawn_error(&self, error: &std::io::Error) -> GitError {
        match error.kind() {
            ErrorKind::NotFound => GitError::CommandMissing,
            _ => self.error(format!("cannot run git: {error}")),
        }
    }

    /// Runs `git` with `args` and returns its standard output.
    ///
    /// # Errors
    ///
    /// As [`output`](Self::output), and [`GitError::Repository`] with what `git` printed on
    /// standard error when it fails.
    pub(crate) fn run<I, S>(&self, args: I) -> Result<Vec<u8>, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self.output(args)?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(self.failure(&output))
        }
    }

    /// As [`output`](Self::output), with at most `limit` bytes of standard output and `input`
    /// written to standard input from a thread of its own, so that neither side waits on a full
    /// pipe; `None` when `git` wrote more than `limit` bytes there: `git` is then stopped, so no
    /// more than `limit` bytes of it are ever held. Standard error is kept up to
    /// [`STDERR_LIMIT`] for the error message, and the rest is read and dropped, so `git` never
    /// waits on a full pipe.
    pub(crate) fn output_capped<I, S>(
        &self,
        args: I,
        input: Option<Vec<u8>>,
        limit: usize,
    ) -> Result<Option<Output>, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let stdin = if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        let mut child = self
            .command(args)?
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| self.spawn_error(&error))?;
        // A write fails only when `git` exits early or is stopped, which its status or the limit
        // reports.
        let writer = input.map(|input| {
            let mut stdin = child.stdin.take().expect("standard input is piped");
            thread::spawn(move || {
                let _ = stdin.write_all(&input);
            })
        });
        let mut stderr = child.stderr.take().expect("standard error is piped");
        let errors = thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = (&mut stderr).take(STDERR_LIMIT).read_to_end(&mut kept);
            let _ = io::copy(&mut stderr, &mut io::sink());
            kept
        });
        let mut stdout = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("standard output is piped")
            .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
            .read_to_end(&mut stdout);
        let over = stdout.len() > limit;
        if over {
            // Best effort: it may have ended on its own.
            let _ = child.kill();
        }
        let status = child.wait();
        let kept = errors.join().unwrap_or_default();
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        if over {
            return Ok(None);
        }
        read.map_err(|error| self.error(format!("cannot read what git printed: {error}")))?;
        let status = status.map_err(|error| self.error(format!("cannot wait for git: {error}")))?;
        Ok(Some(Output {
            status,
            stdout,
            stderr: kept,
        }))
    }

    /// The error for a run that failed, with what `git` printed on standard error.
    pub(crate) fn failure(&self, output: &Output) -> GitError {
        let message = String::from_utf8_lossy(&output.stderr);
        self.error(message.trim_end().to_owned())
    }

    /// An error about the repository in this directory.
    pub(crate) fn error(&self, message: String) -> GitError {
        GitError::Repository {
            repository: self.dir.clone(),
            message,
        }
    }

    /// The major and minor version of `git`, read once for each program and `GIT_EXEC_PATH` in a
    /// process, since a run opens the same repository more than once; `None` when it cannot be read.
    pub(crate) fn version(&self) -> Option<(u32, u32)> {
        /// What each program printed, by its path and the `GIT_EXEC_PATH` it ran with.
        type Versions = BTreeMap<(PathBuf, Option<OsString>), Option<(u32, u32)>>;
        static VERSIONS: Mutex<Versions> = Mutex::new(BTreeMap::new());
        let versions = || VERSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        let key = self
            .program()
            .map(|program| (program, self.env.get("GIT_EXEC_PATH").map(OsStr::to_owned)));
        if let Some(version) = key.as_ref().and_then(|key| versions().get(key).copied()) {
            return version;
        }
        // A `git` that cannot run is not remembered, so that a later one is asked again.
        let output = self.run(["version"]).ok()?;
        let version = git_version(&output);
        if let Some(key) = key {
            versions().insert(key, version);
        }
        version
    }
}

/// Ignores repository locations inherited from a hook when using the cache repository.
pub(crate) fn without_repository_vars(env: &EnvVars) -> EnvVars {
    let removed = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_DEFAULT_HASH",
        "GIT_DEFAULT_REF_FORMAT",
    ];
    EnvVars::from_vars(
        env.iter()
            .filter(|(name, _)| !removed.iter().any(|key| *name == OsStr::new(key)))
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    )
}

/// The names of the filter drivers in `listed`, the output of `git config -z --get-regexp`: a key
/// followed by a newline and the value, each entry ending in NUL, where a driver's keys are
/// `filter.<name>.<key>` and other keys are skipped. A name can contain dots.
fn filter_names(listed: &[u8]) -> BTreeSet<&[u8]> {
    listed
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let key = entry.split(|byte| *byte == b'\n').next()?;
            let rest = key.strip_prefix(b"filter.")?;
            let dot = rest.iter().rposition(|byte| *byte == b'.')?;
            Some(&rest[..dot])
        })
        .collect()
}

/// The entries of `-z` output: NUL-terminated, without the empty one after the last NUL.
pub(crate) fn entries(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
}

/// The output of a command that prints one line, without its line ending.
pub(crate) fn line(output: &[u8]) -> &[u8] {
    output.trim_suffix(b"\n")
}

/// The major and minor version `git version` printed, as `git version 2.43.0` or
/// `git version 2.39.5 (Apple Git-154)` reads.
fn git_version(output: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(line(output)).ok()?;
    let mut numbers = text.strip_prefix("git version ")?.split('.');
    let major = numbers.next()?.parse().ok()?;
    let minor = numbers.next()?.split(' ').next()?.parse().ok()?;
    Some((major, minor))
}

#[cfg(test)]
mod tests {
    use super::git_version;

    #[test]
    fn git_version_reads_major_and_minor() {
        let cases = [
            ("git version 2.43.0\n", Some((2, 43))),
            ("git version 2.17.1\n", Some((2, 17))),
            ("git version 2.39.5 (Apple Git-154)\n", Some((2, 39))),
            ("git version 2.45.2.windows.1\n", Some((2, 45))),
            ("git version 3.0\n", Some((3, 0))),
            ("git version 2\n", None),
            ("hub version 2.14.2\n", None),
        ];
        for (output, version) in cases {
            assert_eq!(git_version(output.as_bytes()), version, "{output}");
        }
    }
}
