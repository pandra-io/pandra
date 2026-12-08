//! Fetching individual pinned commits with the host Git command.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, LockDir, NamedLock, NetworkMode};
use pandra_package::{Digest, Untrusted};
use pandra_protocol::{GitScheme, GitUrl};
use rustix::process::{Pid, Signal, kill_process_group};
use sha2::Digest as _;
use tokio::io::{AsyncRead, AsyncReadExt as _};

use crate::commit::MAX_OUTPUT_BYTES;
use crate::git::{Git, without_repository_vars};
use crate::{CommitId, FetchedCommit, GitError};

const DIRECTORY_MODE: u32 = 0o700;
const STDERR_TAIL_BYTES: usize = 4 * 1024;
const SHA256_HEX_LEN: usize = 64;
const MAX_PACK_BYTES: u64 = 512 * 1024 * 1024;
const PACK_POLL_INTERVAL: Duration = Duration::from_millis(50);
const NETWORK_CONFIG: [&str; 14] = [
    "-c",
    "http.lowSpeedLimit=1",
    "-c",
    "http.lowSpeedTime=30",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "fetch.writeCommitGraph=false",
    "-c",
    "fetch.unpackLimit=1",
    "-c",
    "protocol.http.allow=never",
];
const DEFAULT_SSH_COMMAND: &str = "ssh -o BatchMode=yes -o ControlMaster=no -o ConnectTimeout=30 -o ServerAliveInterval=15 -o ServerAliveCountMax=2";

/// The remote reference whose commit a source wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WantRef {
    /// The commit named by the remote's `HEAD`.
    DefaultBranch,
    /// A tag, compared after peeling annotated tags.
    Tag(String),
    /// A branch, without the `refs/heads/` prefix.
    Branch(String),
    /// A full commit identifier, which needs no resolution.
    Rev(CommitId),
}

impl WantRef {
    fn name(&self) -> &str {
        match self {
            Self::DefaultBranch => "HEAD",
            Self::Tag(name) | Self::Branch(name) => name,
            Self::Rev(commit) => commit.as_str(),
        }
    }

    fn reference(&self) -> Option<String> {
        match self {
            Self::DefaultBranch => Some("HEAD".to_owned()),
            Self::Tag(name) => Some(format!("refs/tags/{name}")),
            Self::Branch(name) => Some(format!("refs/heads/{name}")),
            Self::Rev(_) => None,
        }
    }
}

/// References advertised by a remote, with tag and branch names sorted by bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRefs {
    /// The default branch's name, without `refs/heads/`.
    pub head: Option<String>,
    /// Tags and their peeled commit identifiers, without `refs/tags/`.
    pub tags: Vec<(String, CommitId)>,
    /// Branches and their commit identifiers, without `refs/heads/`.
    pub branches: Vec<(String, CommitId)>,
}

impl RemoteRefs {
    /// The commit `want` names among these refs; `None` for a [`WantRef::Rev`], which needs no
    /// refs, and for a name the remote lacks.
    pub fn find(&self, want: &WantRef) -> Option<&CommitId> {
        let (entries, name) = match want {
            WantRef::DefaultBranch => (&self.branches, self.head.as_deref()?),
            WantRef::Tag(name) => (&self.tags, name.as_str()),
            WantRef::Branch(name) => (&self.branches, name.as_str()),
            WantRef::Rev(_) => return None,
        };
        entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, commit)| commit)
    }

    /// The full name of the ref `want` resolves to among these refs, such as `refs/heads/main`
    /// for the default branch; `None` for a [`WantRef::Rev`] and for a remote whose `HEAD` names
    /// no branch.
    pub fn full_name(&self, want: &WantRef) -> Option<String> {
        match want {
            WantRef::DefaultBranch => self.head.as_ref().map(|head| format!("refs/heads/{head}")),
            WantRef::Tag(_) | WantRef::Branch(_) => want.reference(),
            WantRef::Rev(_) => None,
        }
    }
}

/// The operation's environment, storage locations, and network controls.
#[derive(Debug)]
pub struct FetcherParts<'a> {
    /// The whole environment inherited by Git.
    pub env: &'a EnvVars,
    /// The directory containing cached Git repositories.
    pub cache_dir: &'a Path,
    /// The directory containing named repository locks.
    pub lock_dir: &'a Path,
    /// Whether remote commands may run.
    pub network: NetworkMode,
    /// The operation's cancellation token.
    pub cancel: &'a CancelToken,
}

/// Fetches one commit into a bare cache repository, without checking out content.
#[derive(Debug)]
pub struct Fetcher<'a> {
    parts: FetcherParts<'a>,
}

/// A failure to resolve or fetch an external Git source.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// The requested commit is unavailable locally and the network is disabled.
    #[error("cannot fetch {} while offline", Untrusted(.url))]
    Offline {
        /// The source as written.
        url: String,
    },
    /// The remote does not advertise the requested reference.
    #[error("reference {} not found at {}", Untrusted(.name), Untrusted(.url))]
    RefNotFound {
        /// The source as written.
        url: String,
        /// The requested reference's name, or `HEAD`.
        name: String,
    },
    /// A pinned reference disappeared or changed to another commit.
    #[error("pinned revision {} is no longer available from {} at {}", Untrusted(.commit), Untrusted(.reference), Untrusted(.url))]
    RevisionNotFound {
        /// The source as written.
        url: String,
        /// The pinned commit identifier.
        commit: String,
        /// The declared reference.
        reference: String,
    },
    /// A network command failed.
    #[error("cannot fetch {}: {}", Untrusted(.url), Untrusted(.message))]
    Fetch {
        /// The source as written.
        url: String,
        /// The bounded tail of Git's standard error, or a parsing failure.
        message: String,
    },
    /// Over Git's protocol version 0 or 1, the server does not allow asking for a pinned commit
    /// that no ref points to. Pandra's explanation stays outside [`Untrusted`], which would cut it
    /// short.
    #[error("cannot fetch {}: {}", Untrusted(.url), unadvertised_text(.commit, .reference.as_deref()))]
    Unadvertised {
        /// The source as written.
        url: String,
        /// The pinned commit identifier.
        commit: CommitId,
        /// The declared reference, if any, which no longer points to the commit.
        reference: Option<String>,
    },
    /// SHA-256 repositories cannot be fetched into the SHA-1 cache yet.
    #[error("{} is a Git repository that uses SHA-256, which Pandra does not support yet", Untrusted(.url))]
    Sha256Unsupported {
        /// The source as written.
        url: String,
    },
    /// The operation was cancelled after stopping and reaping Git.
    #[error("git fetch cancelled")]
    Cancelled,
    /// Git's standard output or downloaded pack exceeded its bound.
    #[error("git transfer exceeds its size limit")]
    TooLarge,
    /// Starting Git or accessing the local repository failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

impl<'a> Fetcher<'a> {
    /// Creates a fetcher without performing I/O or looking for Git.
    pub fn new(parts: FetcherParts<'a>) -> Self {
        Self { parts }
    }

    /// Lists the remote's default branch, peeled tags, and branches.
    ///
    /// # Errors
    /// Returns an error when offline, cancelled, Git is missing, or listing fails.
    pub async fn list_refs(&self, url: &GitUrl) -> Result<RemoteRefs, FetchError> {
        self.require_online(url)?;
        let (git, lock) = self.repository(url).await?;
        drop(lock);
        self.remote_refs(&git, url).await
    }

    /// Resolves a reference, returning an explicit revision without any command.
    ///
    /// # Errors
    /// Returns listing errors or [`FetchError::RefNotFound`] for an absent reference.
    pub async fn resolve(&self, url: &GitUrl, want: &WantRef) -> Result<CommitId, FetchError> {
        Ok(self.resolve_named(url, want).await?.0)
    }

    /// Resolves a reference as [`Fetcher::resolve`] does, with the full name of the ref it
    /// resolved ([`RemoteRefs::full_name`]).
    ///
    /// # Errors
    /// Returns listing errors or [`FetchError::RefNotFound`] for an absent reference.
    pub async fn resolve_named(
        &self,
        url: &GitUrl,
        want: &WantRef,
    ) -> Result<(CommitId, Option<String>), FetchError> {
        if let WantRef::Rev(commit) = want {
            return Ok((commit.clone(), None));
        }
        let refs = self.list_refs(url).await?;
        let commit = refs
            .find(want)
            .cloned()
            .ok_or_else(|| FetchError::RefNotFound {
                url: url.as_written().to_owned(),
                name: want.name().to_owned(),
            })?;
        Ok((commit, refs.full_name(want)))
    }

    /// Reuses a cached commit or fetches it at depth one, checking a declared fallback ref.
    ///
    /// # Errors
    /// Returns an error for unsupported SHA-256 commits, missing Git, local I/O failures,
    /// offline misses, cancellation, bounded output, unreachable sources, or moved pins.
    pub async fn fetch(
        &self,
        url: &GitUrl,
        commit: &CommitId,
        fallback: Option<&WantRef>,
    ) -> Result<FetchedCommit, FetchError> {
        if commit.as_str().len() == SHA256_HEX_LEN {
            return Err(FetchError::Sha256Unsupported {
                url: url.as_written().to_owned(),
            });
        }
        let repo = repository_dir(self.parts.cache_dir, url);
        if self.parts.network == NetworkMode::Offline
            && !repo
                .join("HEAD")
                .try_exists()
                .map_err(|error| repository_error(&repo, error))?
        {
            self.require_online(url)?;
        }
        let (git, _lock) = self.repository(url).await?;
        if has_commit(&git, commit)? {
            return Ok(FetchedCommit::new(git, commit.clone()));
        }
        self.require_online(url)?;
        remove_stale_locks(&repo)?;
        let destination = format!("refs/pandra/source/{commit}");
        let by_id = fetch_args(url, &format!("+{commit}:{destination}"));
        let fallback = fallback.and_then(|want| Some((want, want.reference()?)));
        let by_id = self.network(&git, url, by_id).await;
        let unadvertised = by_id.as_ref().is_err_and(refused_unadvertised);
        let (want, reference) = match (by_id, fallback) {
            (Ok(_), _) => return Ok(FetchedCommit::new(git, commit.clone())),
            (Err(_), None) if unadvertised => return Err(unadvertised_error(url, commit, None)),
            (Err(FetchError::Fetch { .. }), Some(pair)) => pair,
            (Err(error), _) => return Err(error),
        };
        let moved = || FetchError::RevisionNotFound {
            url: url.as_written().to_owned(),
            commit: commit.to_string(),
            reference: reference.clone(),
        };
        let listed = self.remote_refs(&git, url).await?;
        if listed.find(want) != Some(commit) {
            return Err(if unadvertised {
                unadvertised_error(url, commit, Some(&reference))
            } else {
                moved()
            });
        }
        self.network(
            &git,
            url,
            fetch_args(url, &format!("+{reference}:{destination}")),
        )
        .await?;
        if !has_commit(&git, commit)? {
            return Err(moved());
        }
        Ok(FetchedCommit::new(git, commit.clone()))
    }

    fn require_online(&self, url: &GitUrl) -> Result<(), FetchError> {
        if self.parts.network == NetworkMode::Offline {
            return Err(FetchError::Offline {
                url: url.as_written().to_owned(),
            });
        }
        Ok(())
    }

    async fn repository(&self, url: &GitUrl) -> Result<(Git, NamedLock), FetchError> {
        let repo = repository_dir(self.parts.cache_dir, url);
        let mut locks =
            LockDir::open(self.parts.lock_dir).map_err(|error| repository_error(&repo, error))?;
        let name = format!("git-{}", identity_hash(url));
        let lock = tokio::select! {
            () = self.parts.cancel.cancelled() => return Err(FetchError::Cancelled),
            result = locks.named(&name, || {}) => result.map_err(|error| repository_error(&repo, error))?,
        };
        fs::DirBuilder::new()
            .recursive(true)
            .mode(DIRECTORY_MODE)
            .create(self.parts.cache_dir)
            .map_err(|error| repository_error(&repo, error))?;
        if !repo
            .join("HEAD")
            .try_exists()
            .map_err(|error| repository_error(&repo, error))?
        {
            let env = without_repository_vars(self.parts.env);
            Git::plain(self.parts.cache_dir, &env).run([
                OsString::from("-c"),
                "init.defaultObjectFormat=sha1".into(),
                "-c".into(),
                "init.defaultRefFormat=files".into(),
                "init".into(),
                "--bare".into(),
                "--quiet".into(),
                "--template=".into(),
                "--".into(),
                repo.as_os_str().to_owned(),
            ])?;
        }
        Ok((Git::bare(&repo, self.parts.env), lock))
    }

    async fn remote_refs(&self, git: &Git, url: &GitUrl) -> Result<RemoteRefs, FetchError> {
        let output = self.network(git, url, ls_remote_args(url)).await?;
        parse_refs(&output).map_err(|message| FetchError::Fetch {
            url: url.as_written().to_owned(),
            message,
        })
    }

    async fn network(
        &self,
        git: &Git,
        url: &GitUrl,
        args: Vec<OsString>,
    ) -> Result<Vec<u8>, FetchError> {
        let mut git = git.clone();
        // Over HTTPS, Git's remote helper and the `fetch-pack` it starts would outlive a killed
        // `git` and go on writing to the repository, as an SSH transport and `index-pack` would;
        // so the command leads a group of its own, stopped with it. Only an SSH command the user
        // configured keeps the terminal's group, where it may ask for a passphrase: the default
        // one never asks.
        let mut group = ProcessGroup::Own;
        if url.scheme() == GitScheme::Ssh {
            let output = git.output(["config", "--get", "core.sshCommand"])?;
            let configured = match git.answer(output)? {
                Some(_) => SshCommand::Configured,
                None => SshCommand::Unset,
            };
            match default_ssh_command(self.parts.env, configured) {
                Some(command) => git = git.with_var("GIT_SSH_COMMAND", command),
                None => group = ProcessGroup::Inherited,
            }
        }
        run_network(
            git.command(args)?,
            group,
            MAX_OUTPUT_BYTES,
            &repository_dir(self.parts.cache_dir, url).join("objects/pack"),
            MAX_PACK_BYTES,
            self.parts.cancel,
        )
        .await
        .map_err(|error| match error {
            NetworkFailure::Failed { stderr_tail } => FetchError::Fetch {
                url: url.as_written().to_owned(),
                message: stderr_tail,
            },
            NetworkFailure::OutputTooLarge => FetchError::TooLarge,
            NetworkFailure::Cancelled => FetchError::Cancelled,
        })
    }
}

/// Git before 2.26, or `protocol.version` set to 0 or 1: whether `error` is the client's refusal
/// to ask for a commit no ref points to, which it makes over protocol version 0 or 1 unless the
/// server allows such requests, as GitHub does. Protocol version 2, the default from Git 2.26,
/// asks any server.
fn refused_unadvertised(error: &FetchError) -> bool {
    matches!(error, FetchError::Fetch { message, .. }
        if message.contains("Server does not allow request for unadvertised object"))
}

/// Why the server refused `commit`, which the declared `reference`, if any, no longer names, and
/// what fetches it.
fn unadvertised_text(commit: &CommitId, reference: Option<&str>) -> String {
    let (on, remedy) = match reference {
        Some(reference) => (
            format!("which {} no longer points to", Untrusted(reference)),
            ", or pin the source again with `pandra lock --upgrade`",
        ),
        None => ("which no branch or tag points to".to_owned(), ""),
    };
    format!(
        "the server does not allow asking for pinned revision {commit}, {on}, over Git's protocol \
         version 0 or 1; Git 2.26 or later asks for it over protocol version 2, its default when \
         `protocol.version` is not set{remedy}"
    )
}

/// The error for that refusal of `commit`, which the declared `reference`, if any, no longer
/// names.
fn unadvertised_error(url: &GitUrl, commit: &CommitId, reference: Option<&str>) -> FetchError {
    FetchError::Unadvertised {
        url: url.as_written().to_owned(),
        commit: commit.clone(),
        reference: reference.map(str::to_owned),
    }
}

fn identity_hash(url: &GitUrl) -> String {
    Digest::from_bytes(sha2::Sha256::digest(url.identity_key().as_bytes()).into()).hex()
}

/// Whether the repository of `git` holds the commit `commit`.
fn has_commit(git: &Git, commit: &CommitId) -> Result<bool, GitError> {
    Ok(git
        .output(["cat-file", "-e", &format!("{commit}^{{commit}}")])?
        .status
        .success())
}

/// The bare repository cached for this URL's identity.
fn repository_dir(cache_dir: &Path, url: &GitUrl) -> PathBuf {
    cache_dir.join(identity_hash(url))
}

/// Network options followed by the exact remote-listing arguments.
fn ls_remote_args(url: &GitUrl) -> Vec<OsString> {
    NETWORK_CONFIG
        .into_iter()
        .chain(["ls-remote", "--symref", "--", url.as_written()])
        .map(OsString::from)
        .collect()
}

/// Network options followed by the exact depth-one fetch arguments.
fn fetch_args(url: &GitUrl, refspec: &str) -> Vec<OsString> {
    NETWORK_CONFIG
        .into_iter()
        .chain([
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "--recurse-submodules=no",
            "--",
            url.as_written(),
            refspec,
        ])
        .map(OsString::from)
        .collect()
}

/// SSH defaults apply only when neither the environment nor Git config chooses a command.
fn default_ssh_command(env: &EnvVars, configured: SshCommand) -> Option<&'static str> {
    if configured == SshCommand::Configured
        || env.get("GIT_SSH_COMMAND").is_some()
        || env.get("GIT_SSH").is_some()
    {
        None
    } else {
        Some(DEFAULT_SSH_COMMAND)
    }
}

/// Whether Git configuration already chooses an SSH command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SshCommand {
    /// `core.sshCommand` is set.
    Configured,
    /// No `core.sshCommand` is set.
    Unset,
}

fn repository_error(repo: &Path, error: impl std::fmt::Display) -> GitError {
    GitError::Repository {
        repository: repo.to_owned(),
        message: error.to_string(),
    }
}

fn remove_stale_locks(repo: &Path) -> Result<(), GitError> {
    for dir in [repo.to_owned(), repo.join("refs/pandra/source")] {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(repository_error(repo, error)),
        };
        let failed = |error: io::Error| repository_error(repo, error);
        for entry in entries {
            let entry = entry.map_err(failed)?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "lock")
                && entry.file_type().map_err(failed)?.is_file()
            {
                fs::remove_file(path).map_err(failed)?;
            }
        }
    }
    Ok(())
}

fn parse_refs(bytes: &[u8]) -> Result<RemoteRefs, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let mut head = None;
    let mut tags = BTreeMap::new();
    let mut peeled = BTreeMap::new();
    let mut branches = BTreeMap::new();
    for line in text.lines() {
        let Some((value, reference)) = line.split_once('\t') else {
            continue;
        };
        if let Some(name) = value.strip_prefix("ref: refs/heads/") {
            if reference == "HEAD" {
                head = Some(name.to_owned());
            }
            continue;
        }
        if !reference.starts_with("refs/heads/") && !reference.starts_with("refs/tags/") {
            continue;
        }
        let commit = CommitId::try_new(value).map_err(|error| error.to_string())?;
        if let Some(name) = reference.strip_prefix("refs/heads/") {
            branches.insert(name.to_owned(), commit);
        } else if let Some(name) = reference.strip_prefix("refs/tags/") {
            if let Some(name) = name.strip_suffix("^{}") {
                peeled.insert(name.to_owned(), commit);
            } else {
                tags.insert(name.to_owned(), commit);
            }
        }
    }
    tags.extend(peeled);
    Ok(RemoteRefs {
        head,
        tags: tags.into_iter().collect(),
        branches: branches.into_iter().collect(),
    })
}

/// Why a network command did not return its standard output.
#[derive(Debug)]
enum NetworkFailure {
    /// Git failed, or its streams could not be read.
    Failed { stderr_tail: String },
    /// Standard output or newly downloaded pack files passed their limit.
    OutputTooLarge,
    /// Cancellation stopped and reaped Git.
    Cancelled,
}

fn network_io(error: &io::Error) -> NetworkFailure {
    NetworkFailure::Failed {
        stderr_tail: error.to_string(),
    }
}

/// Runs a network command with bounded output, stopping and reaping it on overflow or cancellation.
/// With [`ProcessGroup::Own`], it runs in a process group of its own, which is stopped with it.
///
/// # Errors
/// Returns a bounded command failure, output overflow, or cancellation.
async fn run_network(
    command: Command,
    group: ProcessGroup,
    max_stdout: u64,
    pack_dir: &Path,
    max_pack_bytes: u64,
    cancel: &CancelToken,
) -> Result<Vec<u8>, NetworkFailure> {
    let initial_pack_bytes = pack_bytes(pack_dir).map_err(|error| network_io(&error))?;
    let pack_limit = initial_pack_bytes.saturating_add(max_pack_bytes);
    let mut running = Running::spawn(tokio::process::Command::from(command), group)?;
    let stdout = running
        .child
        .stdout
        .take()
        .expect("standard output is piped");
    let stderr = running
        .child
        .stderr
        .take()
        .expect("standard error is piped");
    let result = tokio::select! {
        result = async {
            let mut poll = tokio::time::interval(PACK_POLL_INTERVAL);
            loop {
                poll.tick().await;
                if pack_bytes(pack_dir).map_err(|error| network_io(&error))? > pack_limit {
                    return Err(NetworkFailure::OutputTooLarge);
                }
            }
        } => result,
        () = cancel.cancelled() => Err(NetworkFailure::Cancelled),
        result = async {
            let (stdout, stderr) =
                tokio::try_join!(read_stdout(stdout, max_stdout), read_stderr(stderr))?;
            let status = running.reap().await.map_err(|error| network_io(&error))?;
            if pack_bytes(pack_dir).map_err(|error| network_io(&error))? > pack_limit {
                return Err(NetworkFailure::OutputTooLarge);
            }
            if status.success() {
                return Ok(stdout);
            }
            let stderr_tail = String::from_utf8_lossy(&stderr).trim_end().to_owned();
            Err(NetworkFailure::Failed { stderr_tail })
        } => result,
    };
    if result.is_err() {
        // Reaping here keeps the repository lock held until Git can no longer write lock files.
        running.kill();
        let _ = running.reap().await;
    }
    result
}

/// A network command, killed with its process group, when it leads one, if it is dropped before
/// it was reaped.
struct Running {
    child: tokio::process::Child,
    /// The process group the command leads while it is listed in [`FETCH_GROUPS`]: from its spawn
    /// until it is reaped, so its ID is the group's own.
    leader: Option<Pid>,
}

/// The process group a network command runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessGroup {
    /// A group of its own, which the command leads and which is stopped with it.
    Own,
    /// Pandra's group, and so the terminal's.
    Inherited,
}

/// How often a command that leads its own group is checked for having exited.
const REAP_POLL_INTERVAL: Duration = Duration::from_millis(5);

impl Running {
    /// Starts `command` in `group`. A command that leads its own group is started and listed in
    /// one step under [`FETCH_GROUPS`]'s lock, and not at all once [`stop_fetches`] ran, so a
    /// sweep reaches every group started before it.
    fn spawn(
        mut command: tokio::process::Command,
        group: ProcessGroup,
    ) -> Result<Self, NetworkFailure> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let spawn = |command: &mut tokio::process::Command| {
            command.spawn().map_err(|error| network_io(&error))
        };
        if group == ProcessGroup::Inherited {
            let child = spawn(&mut command)?;
            return Ok(Self {
                child,
                leader: None,
            });
        }
        command.process_group(0);
        let mut groups = fetch_groups();
        if groups.stopping {
            return Err(NetworkFailure::Cancelled);
        }
        let child = spawn(&mut command)?;
        let leader = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw);
        groups.leaders.extend(leader);
        Ok(Self { child, leader })
    }

    /// Waits for the command to exit and reaps it. A listed command is reaped and delisted in one
    /// step under [`FETCH_GROUPS`]'s lock, so a sweep never signals a group ID that its reaped
    /// leader freed for reuse.
    async fn reap(&mut self) -> io::Result<ExitStatus> {
        let Some(leader) = self.leader else {
            return self.child.wait().await;
        };
        loop {
            {
                let mut groups = fetch_groups();
                if let Some(status) = self.child.try_wait()? {
                    groups.leaders.retain(|listed| *listed != leader);
                    self.leader = None;
                    return Ok(status);
                }
            }
            tokio::time::sleep(REAP_POLL_INTERVAL).await;
        }
    }

    /// Kills the command, and its process group when it leads one: only this command reaps its
    /// leader, so while it is listed the group ID is its own.
    fn kill(&mut self) {
        if let Some(leader) = self.leader {
            // A group that is gone already is no error.
            let _ = kill_process_group(leader, Signal::KILL);
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
        // Tokio reaps a dropped child later, outside the lock, so it leaves the list first.
        if let Some(leader) = self.leader.take() {
            fetch_groups().leaders.retain(|listed| *listed != leader);
        }
    }
}

/// The process groups that running network commands lead, and whether [`stop_fetches`] ran. A
/// group is listed as its leader is spawned and delisted as it is reaped, each under this lock,
/// and the sweep signals under it too.
static FETCH_GROUPS: Mutex<FetchGroups> = Mutex::new(FetchGroups {
    stopping: false,
    leaders: Vec::new(),
});

/// What [`FETCH_GROUPS`] holds.
struct FetchGroups {
    /// Whether the process is ending: no command that would lead its own group starts.
    stopping: bool,
    /// The leaders of the groups started and not reaped yet.
    leaders: Vec<Pid>,
}

fn fetch_groups() -> MutexGuard<'static, FetchGroups> {
    FETCH_GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Kills the process group of every network command running now and starts no other, for a
/// process that exits at once, without cancelling its fetches: a fetch over HTTPS, or over SSH
/// with Pandra's own SSH command, runs in a group of its own, which a terminal's signal to
/// Pandra's group does not reach, so its `git` and transport would go on writing to the Git cache
/// after the process and its locks are gone.
pub fn stop_fetches() {
    let mut groups = fetch_groups();
    groups.stopping = true;
    for leader in &groups.leaders {
        // A group that is gone already is no error.
        let _ = kill_process_group(*leader, Signal::KILL);
    }
}

fn pack_bytes(dir: &Path) -> io::Result<u64> {
    fs::read_dir(dir)?.try_fold(0u64, |total, entry| {
        let bytes = match entry?.metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error),
        };
        Ok(total.saturating_add(bytes))
    })
}

async fn read_stdout(stdout: impl AsyncRead + Unpin, max: u64) -> Result<Vec<u8>, NetworkFailure> {
    let mut bytes = Vec::new();
    stdout
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| network_io(&error))?;
    if u64::try_from(bytes.len()).expect("output length fits u64") > max {
        Err(NetworkFailure::OutputTooLarge)
    } else {
        Ok(bytes)
    }
}

async fn read_stderr(mut stderr: impl AsyncRead + Unpin) -> Result<Vec<u8>, NetworkFailure> {
    let mut tail = VecDeque::with_capacity(STDERR_TAIL_BYTES);
    let mut chunk = [0; STDERR_TAIL_BYTES];
    loop {
        let count = stderr
            .read(&mut chunk)
            .await
            .map_err(|error| network_io(&error))?;
        if count == 0 {
            return Ok(tail.into());
        }
        let discard = (tail.len() + count).saturating_sub(STDERR_TAIL_BYTES);
        tail.drain(..discard);
        tail.extend(&chunk[..count]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::Git;
    use pandra_fs::{CancelToken, EnvVars};
    use pandra_protocol::{GitUrl, GitUrlInput};
    use pandra_test_support::{CHILD_ENV, ChildTest, TempDir};
    use std::ffi::{OsStr, OsString};
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn network_commands_are_exact() {
        let url =
            GitUrl::parse("https://localhost/a.git", GitUrlInput::Definition).expect("Git URL");
        let ls: Vec<OsString> = [
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=30",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "fetch.writeCommitGraph=false",
            "-c",
            "fetch.unpackLimit=1",
            "-c",
            "protocol.http.allow=never",
            "ls-remote",
            "--symref",
            "--",
            "https://localhost/a.git",
        ]
        .map(Into::into)
        .to_vec();
        assert_eq!(ls_remote_args(&url), ls);
        let fetch: Vec<OsString> = [
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=30",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "fetch.writeCommitGraph=false",
            "-c",
            "fetch.unpackLimit=1",
            "-c",
            "protocol.http.allow=never",
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "--recurse-submodules=no",
            "--",
            "https://localhost/a.git",
            "+abc:refs/pandra/source/abc",
        ]
        .map(Into::into)
        .to_vec();
        assert_eq!(fetch_args(&url, "+abc:refs/pandra/source/abc"), fetch);
        assert_eq!(
            default_ssh_command(&EnvVars::default(), SshCommand::Unset),
            Some(
                "ssh -o BatchMode=yes -o ControlMaster=no -o ConnectTimeout=30 -o ServerAliveInterval=15 -o ServerAliveCountMax=2"
            )
        );
        for (name, configured) in [
            ("GIT_SSH_COMMAND", SshCommand::Unset),
            ("GIT_SSH", SshCommand::Unset),
            ("", SshCommand::Configured),
        ] {
            let env = EnvVars::from_vars([(name.into(), "custom".into())]);
            assert_eq!(
                default_ssh_command(&env, configured),
                None,
                "{name}, {configured:?}"
            );
        }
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
        let env = EnvVars::from_vars(
            removed
                .map(|key| (key.into(), "elsewhere".into()))
                .into_iter()
                .chain([("PATH".into(), std::env::var_os("PATH").expect("PATH"))]),
        );
        let dir = TempDir::new();
        let command = Git::bare(dir.path(), &env)
            .command(ls_remote_args(&url))
            .expect("git exists");
        for key in removed {
            assert!(
                !command
                    .get_envs()
                    .any(|(name, value)| name == OsStr::new(key) && value.is_some()),
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn output_over_the_bound_stops_git() {
        let dir = TempDir::new();
        for (name, script, stdout_limit, pack_limit) in [
            ("stdout", "exec yes", 1024, MAX_PACK_BYTES),
            (
                "pack",
                "printf 12345678901 > \"$1/pack\"; exec yes >&2",
                MAX_OUTPUT_BYTES,
                10,
            ),
        ] {
            let mut command = Command::new("sh");
            command.args(["-c", script, "sh"]).arg(dir.path());
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                run_network(
                    command,
                    ProcessGroup::Inherited,
                    stdout_limit,
                    dir.path(),
                    pack_limit,
                    &CancelToken::new(),
                ),
            )
            .await
            .expect("output overflow stops the child without waiting for EOF");
            assert!(
                matches!(result, Err(NetworkFailure::OutputTooLarge)),
                "{name}: {result:?}"
            );
        }
    }

    /// `sh -c script`, run as a network command that leads its own group.
    async fn own_group(
        script: &str,
        dir: &Path,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, NetworkFailure> {
        let mut command = Command::new("sh");
        command.args(["-c", script, "sh"]).arg(dir);
        run_network(
            command,
            ProcessGroup::Own,
            MAX_OUTPUT_BYTES,
            dir,
            MAX_PACK_BYTES,
            cancel,
        )
        .await
    }

    /// The sweep marks its process as ending for good, so it runs in a child process of its own.
    #[test]
    fn a_fetch_started_after_the_sweep_is_refused() {
        let dir = TempDir::new();

        let mut child = ChildTest::spawn(
            "fetch::tests::sweep_then_fetch",
            "sweep",
            &[(SWEEP_DIR, dir.path().as_os_str())],
        );
        child.wait_line("refused");

        assert!(child.wait().success(), "the helper failed");
        assert!(!dir.path().join("started").exists(), "the command ran");
    }

    /// Where [`sweep_then_fetch`] lets its command write.
    const SWEEP_DIR: &str = "PANDRA_TEST_SWEEP_DIR";

    /// The helper of [`a_fetch_started_after_the_sweep_is_refused`]: sweeps, then starts a
    /// command that would lead its own group, which must be refused before it runs.
    #[tokio::test]
    #[ignore = "a helper that a_fetch_started_after_the_sweep_is_refused runs in its own process"]
    async fn sweep_then_fetch() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        let dir = PathBuf::from(std::env::var_os(SWEEP_DIR).expect("the directory"));
        stop_fetches();

        let result = own_group(": > \"$1/started\"", &dir, &CancelToken::new()).await;

        assert!(
            matches!(result, Err(NetworkFailure::Cancelled)),
            "{result:?}"
        );
        println!("refused");
    }

    #[tokio::test]
    async fn a_reaped_command_leaves_the_list() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();

        own_group("exit 0", dir.path(), &cancel).await.expect("ran");
        let failed = own_group("exit 1", dir.path(), &cancel).await;
        let running = own_group("exec sleep 300", dir.path(), &cancel);
        let stopped = async {
            while fetch_groups().leaders.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            cancel.cancel();
        };
        let (cancelled, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(running, stopped)
        })
        .await
        .expect("the cancelled command ends");

        assert!(
            matches!(failed, Err(NetworkFailure::Failed { .. })),
            "{failed:?}"
        );
        assert!(
            matches!(cancelled, Err(NetworkFailure::Cancelled)),
            "{cancelled:?}"
        );
        assert_eq!(fetch_groups().leaders, Vec::<Pid>::new());
    }
}
