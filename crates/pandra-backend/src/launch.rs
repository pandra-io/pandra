//! Launching a harness: where a launch's files go, the process that is started with exactly the
//! run's environment, and the stop of a harness that a Pandra which died left running.
//!
//! Pandra starts the harness itself and reaps it. A Pandra that dies leaves the harness running
//! until it ends on its own or until the next run that takes the session stops it, which it does
//! only when the recorded process ID still names the recorded process: its start time, as the
//! operating system reports it, tells a reused ID from the harness.

use std::ffi::OsString;
use std::fmt;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Stdio};
use std::time::Duration;

use pandra_harness::{FileRole, LaunchArg, LaunchDescription, LaunchFile, RoleRef, StdioMode};
use rustix::process::{
    Pid, Signal, getpgid, getpgrp, getpid, kill_process, kill_process_group, test_kill_process,
    test_kill_process_group,
};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::ssh::{GuestProcess, GuestStop};

/// The permissions of the run's private directory and the directories in it: the user's only.
const RUN_DIR_MODE: u32 = 0o700;

/// How often a leftover harness is looked at while it has the grace to exit.
const LEFTOVER_POLL: Duration = Duration::from_millis(50);

/// Why a launch could not be prepared or started, or a program not captured.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// A launch names a path that cannot be placed: a role these locations lack, or a path that
    /// would leave its role's location.
    #[error("the launch names a path that cannot be placed")]
    UnresolvedPath {
        /// The role the path starts from.
        role: FileRole,
        /// The path, relative to the role's location.
        path: String,
    },
    /// The run's private directory or a launch file could not be created. Nothing already at its
    /// place is followed or replaced.
    #[error("cannot write the launch's files")]
    LaunchFile {
        /// The directory or file.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A program could not be started: the harness, or a captured program.
    #[error("cannot start the program")]
    Spawn {
        /// The program.
        program: PathBuf,
        /// Why, as the operating system put it.
        #[source]
        source: io::Error,
    },
    /// A captured program did not end within its time limit.
    #[error("nothing arrived within the time limit of {limit:?}")]
    Timeout {
        /// The limit.
        limit: Duration,
    },
    /// A JSON file of the harness home that a launch sets keys in cannot be updated.
    #[error("cannot update a JSON file of the harness home: {problem}")]
    HomeJson {
        /// The file.
        path: PathBuf,
        /// Why, for people.
        problem: String,
    },
    /// The SSH connection to the guest failed: ssh exited 255 and wrote a message.
    #[error("the SSH connection to the guest failed")]
    Ssh {
        /// ssh's own messages, at most [`SSH_MESSAGE_BYTES`](crate::SSH_MESSAGE_BYTES) of them
        /// and a line counting the rest; they can quote the guest.
        message: String,
    },
    /// A path that the run's SSH configuration cannot hold: one with `"`, `\`, `${`, or a
    /// control character.
    #[error("the SSH configuration cannot hold the path")]
    SshPath {
        /// The path.
        path: PathBuf,
    },
    /// Another failure of the operating system.
    #[error("cannot {operation}")]
    Io {
        /// What was being done, such as `wait for the harness`.
        operation: &'static str,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
}

/// Where the roles of a launch description are on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLocations {
    /// The generation of the agent environment, when the harness has one.
    pub generation: Option<PathBuf>,
    /// The session's harness home.
    pub home: PathBuf,
    /// The run's workspace.
    pub workspace: PathBuf,
    /// The running Pandra binary.
    pub pandra_bin: PathBuf,
    /// The run's private directory, which [`launch`] creates: nothing may be there yet, and its
    /// parent must exist.
    pub run: PathBuf,
    /// The Unix socket of an attached launch, which [`launch_attached`](crate::launch_attached)
    /// binds; `None` for every other launch.
    pub socket: Option<PathBuf>,
}

impl FileLocations {
    /// The launch's arguments with every path placed.
    ///
    /// # Errors
    ///
    /// [`BackendError::UnresolvedPath`] for a path that cannot be placed.
    pub fn resolve_args(
        &self,
        description: &LaunchDescription,
    ) -> Result<Vec<OsString>, BackendError> {
        description
            .args
            .iter()
            .map(|arg| self.resolve(arg))
            .collect()
    }

    /// The variables the adapter sets, with every path placed, for the child environment.
    ///
    /// # Errors
    ///
    /// [`BackendError::UnresolvedPath`] for a path that cannot be placed.
    pub fn resolve_env(
        &self,
        description: &LaunchDescription,
    ) -> Result<Vec<(OsString, OsString)>, BackendError> {
        description
            .env
            .iter()
            .map(|(name, value)| Ok((name.clone(), self.resolve(value)?)))
            .collect()
    }

    fn resolve(&self, arg: &LaunchArg) -> Result<OsString, BackendError> {
        match arg {
            LaunchArg::Text(text) => Ok(text.clone()),
            LaunchArg::Path(reference) => Ok(self.place(reference)?.into_os_string()),
            LaunchArg::Prefixed { prefix, path } => {
                let mut text = prefix.clone();
                text.push(self.place(path)?);
                Ok(text)
            }
        }
    }

    /// Where the file `reference` names is on the host.
    ///
    /// # Errors
    ///
    /// [`BackendError::UnresolvedPath`] when it cannot be placed: its role has no location here,
    /// or its path would leave the role's location.
    pub fn place(&self, reference: &RoleRef) -> Result<PathBuf, BackendError> {
        let unresolved = || BackendError::UnresolvedPath {
            role: reference.role,
            path: reference.path.clone(),
        };
        let location = self.location(reference.role).ok_or_else(unresolved)?;
        // Joining an empty path would add a trailing separator.
        if reference.path.is_empty() {
            return Ok(location.to_path_buf());
        }
        let relative = relative_path(&reference.path).ok_or_else(unresolved)?;
        Ok(location.join(relative))
    }

    fn location(&self, role: FileRole) -> Option<&Path> {
        match role {
            FileRole::Generation => self.generation.as_deref(),
            FileRole::Home => Some(&self.home),
            FileRole::Workspace => Some(&self.workspace),
            FileRole::PandraBin => Some(&self.pandra_bin),
            FileRole::Run => Some(&self.run),
            FileRole::Socket => self.socket.as_deref(),
        }
    }
}

/// A `/`-separated relative path of ordinary names; `None` for anything that is empty, absolute,
/// or climbs with `..`.
fn relative_path(path: &str) -> Option<PathBuf> {
    path.split('/')
        .map(|name| (!matches!(name, "" | "." | "..")).then_some(name))
        .collect()
}

/// A launch with every role placed: the process to start, and the files written before it is.
pub struct ProcessSpec {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) cwd: PathBuf,
    pub(crate) env: Vec<(OsString, OsString)>,
    pub(crate) run_dir: PathBuf,
    pub(crate) files: Vec<LaunchFile>,
    pub(crate) stdio: StdioMode,
    /// For an ssh that runs a process in the guest: how to stop it and where its messages go;
    /// boxed, since the futures that hold a spec stay small.
    pub(crate) guest: Option<Box<GuestStop>>,
    /// Whether the launch's directory and files are in place already, so writing them writes
    /// nothing.
    pub(crate) written: bool,
}

impl ProcessSpec {
    /// Marks the launch's directory and files in place, written by the launch of an earlier spec
    /// of the same description, so the launch of this one writes nothing and starts on them.
    pub fn mark_written(&mut self) {
        self.written = true;
    }

    /// Appends `name` set to `value` to the environment, after every variable the spec has, so
    /// it wins over an earlier one of the same name.
    pub fn push_env(&mut self, name: impl Into<OsString>, value: impl Into<OsString>) {
        self.env.push((name.into(), value.into()));
    }
}

/// Shows the environment by variable name only: values can be credentials. Files show their
/// size only, as [`LaunchFile`] does.
impl fmt::Debug for ProcessSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("ProcessSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &env)
            .field("run_dir", &self.run_dir)
            .field("files", &self.files)
            .field("stdio", &self.stdio)
            .field("guest", &self.guest)
            .field("written", &self.written)
            .finish()
    }
}

/// Places the roles of `description` and makes the process that runs `program` with exactly
/// `env`: the run's environment with the adapter's variables, which the caller builds from
/// [`FileLocations::resolve_env`]. `stdio` says how its streams are connected: pipes for a
/// harness Pandra drives, the terminal for one that takes it over.
///
/// # Errors
///
/// [`BackendError::UnresolvedPath`] for an argument, the working directory, or a launch file that
/// cannot be placed.
pub fn process_spec(
    program: &Path,
    description: &LaunchDescription,
    locations: &FileLocations,
    env: Vec<(OsString, OsString)>,
    stdio: StdioMode,
) -> Result<ProcessSpec, BackendError> {
    if let Some(file) = description
        .files
        .iter()
        .find(|file| relative_path(&file.path).is_none())
    {
        return Err(BackendError::UnresolvedPath {
            role: FileRole::Run,
            path: file.path.clone(),
        });
    }
    let cwd = locations.place(&RoleRef {
        role: description.cwd,
        path: String::new(),
    })?;
    Ok(ProcessSpec {
        program: program.to_path_buf(),
        args: locations.resolve_args(description)?,
        cwd,
        env,
        run_dir: locations.run.clone(),
        files: description.files.clone(),
        stdio,
        guest: None,
        written: false,
    })
}

impl ProcessSpec {
    /// Creates the run's private directory and the launch's files in it. Creating fails on any
    /// entry already in place, a link included, so nothing is followed or overwritten, and only
    /// the user can enter the new directory. For a process in the guest the directory exists,
    /// made before the machine started, and only the files are created. A spec marked written
    /// writes nothing.
    pub(crate) fn write_files(&self) -> Result<(), BackendError> {
        if self.written {
            return Ok(());
        }
        let failed = |path: &Path| {
            let path = path.to_path_buf();
            move |source| BackendError::LaunchFile { path, source }
        };
        if self.guest.is_none() {
            DirBuilder::new()
                .mode(RUN_DIR_MODE)
                .create(&self.run_dir)
                .map_err(failed(&self.run_dir))?;
        }
        for file in &self.files {
            // The path was checked to be relative names joined by `/`, the separator here too.
            let path = self.run_dir.join(&file.path);
            if let Some(parent) = path.parent() {
                DirBuilder::new()
                    .recursive(true)
                    .mode(RUN_DIR_MODE)
                    .create(parent)
                    .map_err(failed(parent))?;
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(file.mode)
                .open(&path)
                .and_then(|mut created| created.write_all(&file.contents))
                .map_err(failed(&path))?;
        }
        Ok(())
    }
}

/// Writes the launch's files and starts the harness of `spec` with exactly its environment. With
/// pipes, it runs in a process group of its own with its standard streams piped; on the terminal,
/// it inherits Pandra's standard streams and stays in Pandra's process group, which holds the
/// terminal's foreground, as an editor needs. The process is not killed when the handle is
/// dropped: Pandra stops it through [`HarnessProcess::signal`].
///
/// # Errors
///
/// [`BackendError::LaunchFile`] when the run's private directory exists or a file cannot be
/// written, and [`BackendError::Spawn`] when the harness cannot be started.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub fn launch(spec: &ProcessSpec) -> Result<HarnessProcess, BackendError> {
    spec.write_files()?;
    spawn(spec)
}

/// Starts the harness of `spec` as [`launch`] does, without writing the launch's files: for the
/// second process of a launch whose files the first one's spec wrote.
pub(crate) fn spawn(spec: &ProcessSpec) -> Result<HarnessProcess, BackendError> {
    let guest = spec
        .guest
        .as_ref()
        .map(|stop| GuestProcess::open(stop).map(Box::new))
        .transpose()?;
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&spec.cwd)
        .kill_on_drop(false);
    if spec.stdio == StdioMode::Pipes {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
    }
    let child = command.spawn().map_err(|source| BackendError::Spawn {
        program: spec.program.clone(),
        source,
    })?;
    let pid = child
        .id()
        .expect("a child that was never waited for has an ID");
    // Read now, while the ID cannot have been reused: the harness is reaped only by `wait`.
    let started_at = process_start_time(pid).unwrap_or_default();
    Ok(HarnessProcess {
        child,
        pid,
        started_at,
        signalled: false,
        own_group: spec.stdio == StdioMode::Pipes,
        guest,
    })
}

/// A started harness, which Pandra signals and reaps.
#[derive(Debug)]
pub struct HarnessProcess {
    child: Child,
    pid: u32,
    started_at: String,
    signalled: bool,
    /// Whether it leads a process group of its own, as on pipes; on the terminal it is a member
    /// of Pandra's.
    own_group: bool,
    /// For an ssh that runs a process in the guest: its stop, and its own messages; boxed, since
    /// the futures that hold a process stay small.
    guest: Option<Box<GuestProcess>>,
}

/// A signal Pandra sends the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    /// SIGTERM, which a harness handles by stopping its tools and exiting.
    Term,
    /// SIGKILL.
    Kill,
}

/// How a reaped process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// It exited with this code.
    Code(i32),
    /// It was killed by this signal.
    Signal(i32),
}

impl ExitStatus {
    /// How a reaped process ended, from the status that waiting for it returned.
    pub(crate) fn from_std(status: process::ExitStatus) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Code(code),
            (None, Some(signal)) => Self::Signal(signal),
            // Waiting never asks about stopped processes, so this is not reached; the raw status
            // is kept rather than invented.
            (None, None) => Self::Code(status.into_raw()),
        }
    }
}

/// How a harness ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    /// Its exit code, or the signal that killed it.
    pub status: ExitStatus,
    /// Whether Pandra signalled it, which tells a signal Pandra sent from one it did not.
    pub signalled_by_pandra: bool,
}

impl HarnessProcess {
    /// The harness's process ID, which is also the ID of its process group when it runs on pipes.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The harness's start time as the operating system reports it, for the run record; empty
    /// when it could not be read, and then never matched by [`stop_leftover`].
    pub fn started_at(&self) -> &str {
        &self.started_at
    }

    /// The harness's standard input, the first time it is asked for.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// The harness's standard output, the first time it is asked for.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// The harness's standard error, the first time it is asked for.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Sends `signal` to the harness and every process left in its group, or to the harness
    /// alone when it leads no group, as a harness on the terminal shares Pandra's. A harness that
    /// is gone already is no error: [`wait`](Self::wait) reports how it ended.
    ///
    /// For a process in the guest, the signal goes to the launch script's process group through
    /// a connection of its own, started without waiting for it; SIGKILL then also kills the
    /// local ssh, so [`wait`](Self::wait) returns however the guest answers.
    pub fn signal(&mut self, signal: StopSignal) {
        self.signalled = true;
        if let Some(guest) = &mut self.guest {
            guest.signal(signal);
            if signal == StopSignal::Term {
                return;
            }
        }
        let signal = match signal {
            StopSignal::Term => Signal::TERM,
            StopSignal::Kill => Signal::KILL,
        };
        if self.own_group {
            // The group outlives its reaped leader while any member is left.
            if let Some(pid) = process_id(self.pid) {
                let _ = kill_process_group(pid, signal);
            }
        } else if let Some(pid) = self.child.id().and_then(process_id) {
            // Only until the harness is reaped: then its ID may name another process.
            let _ = kill_process(pid, signal);
        }
    }

    /// Waits for the harness's exit and reaps it.
    ///
    /// For a process in the guest, an exit of 255 with a message of ssh's own is ssh's failure,
    /// and the 128 plus N of a signal N that Pandra sent is that signal, as on the host.
    ///
    /// Dropping the future and waiting again loses nothing.
    ///
    /// # Errors
    ///
    /// [`BackendError::Io`] when the harness cannot be waited for, and [`BackendError::Ssh`] when
    /// the guest's ssh failed.
    pub async fn wait(&mut self) -> Result<ExitInfo, BackendError> {
        let status = self
            .child
            .wait()
            .await
            .map_err(io_error("wait for the harness"))?;
        let mut status = ExitStatus::from_std(status);
        if let Some(guest) = &mut self.guest {
            status = guest.status(status).await?;
        }
        Ok(ExitInfo {
            status,
            signalled_by_pandra: self.signalled,
        })
    }
}

/// `pid` as a process ID to signal; `None` for IDs beyond `i32` and for 0 and 1, which no harness
/// can have: `kill` reads -0 as the caller's group and -1 as every process the caller may signal.
pub(crate) fn process_id(pid: u32) -> Option<Pid> {
    if pid <= 1 {
        return None;
    }
    i32::try_from(pid).ok().and_then(Pid::from_raw)
}

/// The start time of the process `pid` as the operating system reports it, which tells the
/// process from an earlier one that had the same ID: the clock ticks since boot that `/proc`
/// gives on Linux, the date `ps` prints elsewhere. It is only ever compared, never interpreted.
/// `None` when there is no such process or its start time cannot be read.
pub fn process_start_time(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        /// The start time among the fields after the command name, which is field 22 of the
        /// whole line.
        const START_TIME: usize = 19;
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name is in parentheses and can hold spaces; the fields after it are fixed.
        let fields = &stat[stat.rfind(')')? + 1..];
        fields.split_whitespace().nth(START_TIME).map(str::to_owned)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = process::Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .env_clear()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let line = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        (!line.is_empty()).then_some(line)
    }
}

/// What [`stop_leftover`] found under a recorded launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leftover {
    /// The recorded process still ran, and was sent SIGTERM.
    Stopped,
    /// No process with that ID and start time ran, or it was Pandra itself or its group.
    Absent,
}

/// Stops the harness `pid` that an earlier run left running, when the process with that ID is
/// still the one that started at `started_at`: SIGTERM, then SIGKILL when it has not ended within
/// `grace`. A harness that leads its process group is signalled with its group; one that does
/// not, as a harness on the terminal does not, is signalled alone, so the group it shared with
/// a shell job is left alone. A process with another start time, or one whose start time cannot
/// be read, has reused the ID and is left alone.
pub async fn stop_leftover(pid: u32, started_at: &str, grace: Duration) -> Leftover {
    let Some(target) = process_id(pid) else {
        return Leftover::Absent;
    };
    // A rewritten record could target Pandra itself or the group it shares with its parent
    // script.
    if target == getpid() || target == getpgrp() {
        return Leftover::Absent;
    }
    if process_start_time(pid).as_deref() != Some(started_at) {
        return Leftover::Absent;
    }
    // A harness on pipes leads its group; one on the terminal is a member of Pandra's.
    let group = getpgid(Some(target)).is_ok_and(|leader| leader == target);
    let send = |signal| {
        let _ = if group {
            kill_process_group(target, signal)
        } else {
            kill_process(target, signal)
        };
    };
    send(Signal::TERM);
    let deadline = tokio::time::Instant::now() + grace;
    // Group members can outlive the leader, so wait for the whole group to disappear.
    let alive = || {
        if group {
            test_kill_process_group(target).is_ok()
        } else {
            test_kill_process(target).is_ok()
        }
    };
    while alive() {
        if tokio::time::Instant::now() >= deadline {
            // A process alone may have ended and its ID been reused since the last look; a
            // group outlives its leader, so it is killed whoever leads it.
            if group || process_start_time(pid).as_deref() == Some(started_at) {
                send(Signal::KILL);
            }
            return Leftover::Stopped;
        }
        tokio::time::sleep(LEFTOVER_POLL).await;
    }
    Leftover::Stopped
}

pub(crate) fn io_error(operation: &'static str) -> impl FnOnce(io::Error) -> BackendError {
    move |source| BackendError::Io { operation, source }
}
