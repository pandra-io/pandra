//! The run's SSH channel to its guest: keys, a `known_hosts`, and an `ssh_config` of the run's
//! own, and the spec of the `/usr/bin/ssh` that runs a process in the guest through its launch
//! script, so the launch functions start guest processes unchanged.
//!
//! ssh's own messages go to a FIFO the run's owner drains while ssh runs, keeping the first
//! [`SSH_MESSAGE_BYTES`]: the guest can make ssh write without end, and ssh closes every inherited
//! descriptor above standard error at its start, so neither a file nor a passed descriptor would
//! do.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pandra_guest::boot::{GUEST_PID_DIR, GUEST_RUN_DIR, GuestSsh};
use pandra_guest::launch::{LaunchScript, launch_script, quote};
use pandra_harness::StdioMode;
use tokio::io::AsyncReadExt as _;
use tokio::net::unix::pipe;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::capture::{CaptureSpec, capture};
use crate::launch::{BackendError, ExitStatus, ProcessSpec, StopSignal};

/// The SSH client.
pub const SSH_PROGRAM: &str = "/usr/bin/ssh";
/// The key generator.
pub const SSH_KEYGEN_PROGRAM: &str = "/usr/bin/ssh-keygen";
/// The program ssh reaches the bridge's socket through.
pub const NC_PROGRAM: &str = "/usr/bin/nc";
/// The most of ssh's own messages a [`BackendError::Ssh`] keeps.
pub const SSH_MESSAGE_BYTES: usize = 4096;

/// The search path of every ssh and ssh-keygen the channel starts.
const CLIENT_PATH: &str = "/usr/bin:/bin";
/// The host alias of the guest user's connections.
const GUEST_HOST: &str = "pandra-guest";
/// The host alias of the stop key's connection.
const STOP_HOST: &str = "pandra-stop";
/// The permissions of the channel's directory and of what is written in it.
const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
/// How long `wait_ready` waits between attempts.
const READY_RETRY: Duration = Duration::from_millis(50);
/// What a captured ssh's standard output keeps: the connections run commands that print nothing.
const CAPTURED_OUTPUT: usize = 4096;
/// How much of ssh's messages one read takes.
const READ_BUFFER: usize = 4096;

/// One forward from a socket the guest's server binds to a socket on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    /// The socket's path in the guest.
    pub guest: PathBuf,
    /// The socket's path on the host.
    pub host: PathBuf,
}

/// Who the channel logs in as, and where the guest's own directory is.
#[derive(Debug, Clone, Copy)]
pub struct GuestSide<'a> {
    /// The guest user.
    pub user: &'a str,
    /// The user of the stop key.
    pub stop_user: &'a str,
    /// The guest's run directory, under which the launch scripts' pid files are.
    pub run_dir: &'a Path,
}

/// The run's SSH files, in a directory of the run that no share includes.
#[derive(Debug)]
pub struct GuestChannel {
    dir: PathBuf,
    config: PathBuf,
    run_dir: PathBuf,
}

/// What a guest process's ssh carries for its stop and its messages.
#[derive(Debug, Clone)]
pub(crate) struct GuestStop {
    config: PathBuf,
    log: PathBuf,
    pid_file: PathBuf,
}

impl GuestChannel {
    /// Makes the channel's directory `dir` with mode 0700, the server's host key and the two
    /// client keys with [`SSH_KEYGEN_PROGRAM`], each given the time left to `deadline`, and the
    /// `known_hosts` and `ssh_config` whose connections reach the guest through `bridge`; returns
    /// what the boot file carries.
    ///
    /// # Errors
    ///
    /// [`BackendError::SshPath`] for a path the configuration cannot hold,
    /// [`BackendError::LaunchFile`] when `dir` exists or a file cannot be written,
    /// [`BackendError::Timeout`] past `deadline`, and [`BackendError::Spawn`] when a key cannot be
    /// made.
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub async fn create(
        dir: &Path,
        bridge: &Path,
        guest: &GuestSide<'_>,
        deadline: Instant,
    ) -> Result<(GuestChannel, GuestSsh), BackendError> {
        make_channel(
            dir,
            bridge,
            guest,
            deadline,
            Path::new(SSH_KEYGEN_PROGRAM),
            &Instant::now,
        )
        .await
    }

    /// [`create`](Self::create) with `keygen` in place of [`SSH_KEYGEN_PROGRAM`], and `clock` in
    /// place of [`Instant::now`] for the time left to `deadline` before each key.
    ///
    /// # Errors
    ///
    /// Those of [`create`](Self::create).
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    #[cfg(feature = "failpoints")]
    pub async fn create_with_keygen(
        dir: &Path,
        bridge: &Path,
        guest: &GuestSide<'_>,
        deadline: Instant,
        keygen: &Path,
        clock: &(dyn Fn() -> Instant + Sync),
    ) -> Result<(GuestChannel, GuestSsh), BackendError> {
        make_channel(dir, bridge, guest, deadline, keygen, clock).await
    }

    /// Writes the launch script of `spec` into its run directory, which must exist, and returns
    /// the spec of the ssh that runs it in the guest as the process `index`, with `forwards`:
    /// on pipes for [`StdioMode::Pipes`], on a terminal of the guest's for
    /// [`StdioMode::Terminal`].
    ///
    /// # Errors
    ///
    /// [`BackendError::SshPath`] for a forward's path the configuration cannot hold,
    /// [`BackendError::Spawn`] for a launch the script cannot carry, and
    /// [`BackendError::LaunchFile`] when the script or ssh's FIFO cannot be made.
    pub fn spec(
        &self,
        spec: &ProcessSpec,
        index: u32,
        forwards: &[Forward],
    ) -> Result<ProcessSpec, BackendError> {
        let mut forward_args = Vec::new();
        for forward in forwards {
            let mut arg = b"RemoteForward \"".to_vec();
            arg.extend(escaped(&forward.guest)?);
            arg.extend_from_slice(b"\" \"");
            arg.extend(escaped(&forward.host)?);
            arg.push(b'"');
            forward_args.push(OsString::from("-o"));
            forward_args.push(OsString::from_vec(arg));
        }
        let pid_file = self.guest_path(GUEST_PID_DIR).join(index.to_string());
        let script = launch_script(&LaunchScript {
            cwd: &spec.cwd,
            env: &spec.env,
            program: &spec.program,
            args: &spec.args,
            pid_file: &pid_file,
        })
        .map_err(|refusal| BackendError::Spawn {
            program: spec.program.clone(),
            source: io::Error::new(io::ErrorKind::InvalidInput, refusal.to_string()),
        })?;
        let scripts = spec.run_dir.join("guest");
        match DirBuilder::new().mode(DIR_MODE).create(&scripts) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                return Err(launch_file(&scripts)(error));
            }
            _ => {}
        }
        let script_path = scripts.join(format!("{index}.sh"));
        write_new(&script_path, &script)?;
        let log = self.dir.join(format!("{index}.log"));
        make_log(&log)?;

        let tty = match spec.stdio {
            StdioMode::Pipes => "-T",
            StdioMode::Terminal => "-tt",
        };
        let mut args: Vec<OsString> = vec![
            "-F".into(),
            self.config.clone().into(),
            "-E".into(),
            log.clone().into(),
            tty.into(),
        ];
        args.extend(forward_args);
        args.push(GUEST_HOST.into());
        args.push(remote_command(b"exec sh ", &script_path, b""));
        Ok(ProcessSpec {
            program: PathBuf::from(SSH_PROGRAM),
            args,
            cwd: spec.cwd.clone(),
            env: client_env(),
            run_dir: spec.run_dir.clone(),
            files: spec.files.clone(),
            stdio: spec.stdio,
            guest: Some(Box::new(GuestStop {
                config: self.config.clone(),
                log,
                pid_file,
            })),
            written: spec.written,
        })
    }

    /// Connects as the guest user and runs `true` every 50 ms until one succeeds or `deadline`
    /// passes; no connection starts past the deadline.
    ///
    /// # Errors
    ///
    /// [`BackendError::Ssh`] at the deadline, with the last messages an attempt wrote, and
    /// [`BackendError::LaunchFile`] when ssh's FIFO cannot be opened.
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub async fn wait_ready(&self, deadline: Instant) -> Result<(), BackendError> {
        let limit = deadline.saturating_duration_since(Instant::now());
        let log = self.dir.join("ready.log");
        let mut last = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let timeout = BackendError::Timeout { limit };
                return Err(BackendError::Ssh {
                    message: last.unwrap_or_else(|| timeout.to_string()),
                });
            }
            let (ended, message) = self.connect(GUEST_HOST, &log, &["true"], left).await?;
            match ended {
                Ok(ExitStatus::Code(0)) => return Ok(()),
                Err(error) if !matches!(error, BackendError::Timeout { .. }) => return Err(error),
                _ => {}
            }
            // An attempt the deadline cut writes nothing, so the last message that says why stays.
            last = message.or(last);
            let left = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(READY_RETRY.min(left)).await;
        }
    }

    /// Connects with the stop key, whose forced command stops the guest.
    ///
    /// # Errors
    ///
    /// [`BackendError::Ssh`] when ssh does not exit 0, [`BackendError::Timeout`] when it has not
    /// ended within `timeout`, and [`BackendError::LaunchFile`] when ssh's FIFO cannot be opened.
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub async fn stop_guest(&self, timeout: Duration) -> Result<(), BackendError> {
        let (ended, message) = self
            .connect(STOP_HOST, &self.dir.join("stop.log"), &[], timeout)
            .await?;
        match ended? {
            ExitStatus::Code(0) => Ok(()),
            status => Err(BackendError::Ssh {
                message: message.unwrap_or_else(|| format!("ssh ended with {status:?}")),
            }),
        }
    }

    /// The guest's path `path`, one of `pandra_guest`'s paths under its run directory, as this
    /// guest has it: under [`GuestSide::run_dir`].
    pub fn guest_path(&self, path: &str) -> PathBuf {
        match Path::new(path).strip_prefix(GUEST_RUN_DIR) {
            Ok(below) => self.run_dir.join(below),
            Err(_) => PathBuf::from(path),
        }
    }

    /// Runs one ssh to `host` with `command`, its messages drained from the FIFO `log`; gives how
    /// it ended, or the capture's error, and its messages.
    async fn connect(
        &self,
        host: &str,
        log: &Path,
        command: &[&str],
        timeout: Duration,
    ) -> Result<(Result<ExitStatus, BackendError>, Option<String>), BackendError> {
        let mut drain = LogDrain::open(log)?;
        let mut args: Vec<OsString> = vec![
            "-F".into(),
            self.config.clone().into(),
            "-E".into(),
            log.into(),
            "-T".into(),
            host.into(),
        ];
        args.extend(command.iter().map(OsString::from));
        let ended = capture(&CaptureSpec {
            program: PathBuf::from(SSH_PROGRAM),
            args,
            env: client_env(),
            dir: None,
            timeout,
            max_output: CAPTURED_OUTPUT,
        })
        .await
        .map(|captured| captured.status);
        Ok((ended, drain.finish().await))
    }
}

/// A started guest process's stop and the drain of its ssh's messages.
#[derive(Debug)]
pub(crate) struct GuestProcess {
    stop: GuestStop,
    log: LogDrain,
    sent_term: bool,
    sent_kill: bool,
}

impl GuestProcess {
    /// Opens the drain of `stop`'s FIFO; before ssh starts.
    pub(crate) fn open(stop: &GuestStop) -> Result<GuestProcess, BackendError> {
        Ok(GuestProcess {
            log: LogDrain::open(&stop.log)?,
            stop: stop.clone(),
            sent_term: false,
            sent_kill: false,
        })
    }

    /// Starts, without waiting for it, the ssh that sends `signal` to the launch script's
    /// process group in the guest.
    pub(crate) fn signal(&mut self, signal: StopSignal) {
        let command: &[u8] = match signal {
            StopSignal::Term => {
                self.sent_term = true;
                b"kill -TERM -$(cat "
            }
            StopSignal::Kill => {
                self.sent_kill = true;
                b"kill -KILL -$(cat "
            }
        };
        let mut ssh = tokio::process::Command::new(SSH_PROGRAM);
        ssh.arg("-F")
            .arg(&self.stop.config)
            .args(["-q", "-T", GUEST_HOST])
            .arg(remote_command(command, &self.stop.pid_file, b")"))
            .env_clear()
            .envs(client_env())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(false);
        // Not waited for: the process's own end tells how the stop went, and tokio reaps it.
        let _ = ssh.spawn();
    }

    /// How the guest process ended, from the status of its reaped ssh: an exit of 255 with a
    /// message of ssh's own is ssh's failure, and the 128 plus N of a signal N Pandra sent is
    /// that signal.
    pub(crate) async fn status(&mut self, status: ExitStatus) -> Result<ExitStatus, BackendError> {
        Ok(match (status, self.log.finish().await) {
            (ExitStatus::Code(255), Some(message)) => return Err(BackendError::Ssh { message }),
            (ExitStatus::Code(143), _) if self.sent_term => ExitStatus::Signal(15),
            (ExitStatus::Code(137), _) if self.sent_kill => ExitStatus::Signal(9),
            (status, _) => status,
        })
    }
}

async fn make_channel(
    dir: &Path,
    bridge: &Path,
    guest: &GuestSide<'_>,
    deadline: Instant,
    keygen: &Path,
    clock: &(dyn Fn() -> Instant + Sync),
) -> Result<(GuestChannel, GuestSsh), BackendError> {
    let quoted_dir = escaped(dir)?;
    let mut quoted_bridge = Vec::new();
    quote(&mut quoted_bridge, OsStr::from_bytes(&escaped(bridge)?));
    DirBuilder::new()
        .mode(DIR_MODE)
        .create(dir)
        .map_err(launch_file(dir))?;
    for name in ["host_key", "user_key", "stop_key"] {
        let left = deadline.saturating_duration_since(clock());
        make_key(keygen, &dir.join(name), left).await?;
    }
    let read = |name: &str| {
        let path = dir.join(name);
        fs::read_to_string(&path).map_err(launch_file(&path))
    };
    let host_key = read("host_key")?;
    let host_public = read("host_key.pub")?;
    let user_key = read("user_key.pub")?.trim_end().to_owned();
    let stop_key = read("stop_key.pub")?.trim_end().to_owned();
    write_new(
        &dir.join("known_hosts"),
        format!("{GUEST_HOST} {}\n", host_public.trim_end()).as_bytes(),
    )?;
    make_log(&dir.join("ready.log"))?;
    make_log(&dir.join("stop.log"))?;

    let mut config = Vec::new();
    let mut line = |parts: &[&[u8]]| {
        config.extend(parts.concat());
        config.push(b'\n');
    };
    line(&[b"Host ", GUEST_HOST.as_bytes()]);
    line(&[b"  User ", guest.user.as_bytes()]);
    line(&[b"  IdentityFile \"", &quoted_dir, b"/user_key\""]);
    line(&[b"Host ", STOP_HOST.as_bytes()]);
    line(&[b"  User ", guest.stop_user.as_bytes()]);
    line(&[b"  IdentityFile \"", &quoted_dir, b"/stop_key\""]);
    line(&[b"Host *"]);
    line(&[b"  HostKeyAlias ", GUEST_HOST.as_bytes()]);
    line(&[
        b"  ProxyCommand ",
        NC_PROGRAM.as_bytes(),
        b" -U ",
        &quoted_bridge,
    ]);
    line(&[b"  UserKnownHostsFile \"", &quoted_dir, b"/known_hosts\""]);
    for setting in [
        "GlobalKnownHostsFile /dev/null",
        "StrictHostKeyChecking yes",
        "UpdateHostKeys no",
        "IdentitiesOnly yes",
        "IdentityAgent none",
        "BatchMode yes",
        "EscapeChar none",
        "ExitOnForwardFailure yes",
        "LogLevel ERROR",
    ] {
        line(&[b"  ", setting.as_bytes()]);
    }
    let config_path = dir.join("ssh_config");
    write_new(&config_path, &config)?;
    Ok((
        GuestChannel {
            dir: dir.to_owned(),
            config: config_path,
            run_dir: guest.run_dir.to_owned(),
        },
        GuestSsh {
            host_key,
            user_key,
            stop_key,
        },
    ))
}

/// Runs the key generator for an ed25519 key at `path` within `left`; none when nothing is left.
async fn make_key(keygen: &Path, path: &Path, left: Duration) -> Result<(), BackendError> {
    if left.is_zero() {
        return Err(BackendError::Timeout { limit: left });
    }
    let captured = capture(&CaptureSpec {
        program: keygen.to_owned(),
        args: ["-q", "-t", "ed25519", "-N", "", "-C", "pandra", "-f"]
            .into_iter()
            .map(OsString::from)
            .chain([path.into()])
            .collect(),
        env: client_env(),
        dir: None,
        timeout: left,
        max_output: CAPTURED_OUTPUT,
    })
    .await?;
    match captured.status {
        ExitStatus::Code(0) => Ok(()),
        status => Err(BackendError::Spawn {
            program: keygen.to_owned(),
            source: io::Error::other(format!("it ended with {status:?}")),
        }),
    }
}

fn client_env() -> Vec<(OsString, OsString)> {
    vec![("PATH".into(), CLIENT_PATH.into())]
}

/// `path` as ssh's configuration reads it between double quotes, with `%` doubled; a path that
/// holds `"`, `\`, `${`, or a control character is refused, since ssh would read it otherwise.
fn escaped(path: &Path) -> Result<Vec<u8>, BackendError> {
    let bytes = path.as_os_str().as_bytes();
    let refused = bytes
        .iter()
        .any(|&byte| matches!(byte, b'"' | b'\\' | 0..=0x1f | 0x7f))
        || bytes.windows(2).any(|pair| pair == b"${");
    if refused {
        return Err(BackendError::SshPath {
            path: path.to_owned(),
        });
    }
    let mut out = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        out.push(byte);
        if byte == b'%' {
            out.push(b'%');
        }
    }
    Ok(out)
}

/// A remote command: `before`, `path` single-quoted, then `after`.
fn remote_command(before: &[u8], path: &Path, after: &[u8]) -> OsString {
    let mut out = before.to_vec();
    quote(&mut out, path.as_os_str());
    out.extend_from_slice(after);
    OsString::from_vec(out)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), BackendError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(launch_file(path))
}

fn launch_file(path: &Path) -> impl FnOnce(io::Error) -> BackendError {
    let path = path.to_owned();
    move |source| BackendError::LaunchFile { path, source }
}

/// Makes a FIFO of mode 0600 at `path`, failing when anything is there.
fn make_log(path: &Path) -> Result<(), BackendError> {
    #[cfg(target_os = "macos")]
    let made = nix::unistd::mkfifo(path, nix::sys::stat::Mode::from_bits_truncate(0o600))
        .map_err(io::Error::from);
    #[cfg(not(target_os = "macos"))]
    let made = rustix::fs::mkfifoat(
        rustix::fs::CWD,
        path,
        rustix::fs::Mode::from_raw_mode(0o600),
    )
    .map_err(io::Error::from);
    made.map_err(launch_file(path))
}

/// The drain of one ssh's messages from its FIFO: it keeps the first [`SSH_MESSAGE_BYTES`] and
/// counts the rest, so neither the disk nor the memory grows with what ssh writes.
#[derive(Debug)]
pub(crate) struct LogDrain {
    /// A write end of the owner's own, so the read end sees no end of file before
    /// [`finish`](Self::finish), whatever ssh and its proxy command do with theirs.
    writer: Option<pipe::Sender>,
    stop: Option<oneshot::Sender<()>>,
    /// The drain's task, until it has finished.
    task: Option<JoinHandle<(Vec<u8>, u64)>>,
    answer: Option<String>,
}

impl LogDrain {
    /// Opens the FIFO `log`'s read end, then a write end of its own, and starts draining it;
    /// before ssh starts.
    ///
    /// # Errors
    ///
    /// [`BackendError::LaunchFile`] when `log` is not a FIFO or cannot be opened.
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub(crate) fn open(log: &Path) -> Result<LogDrain, BackendError> {
        let receiver = pipe::OpenOptions::new()
            .open_receiver(log)
            .map_err(launch_file(log))?;
        let writer = pipe::OpenOptions::new()
            .open_sender(log)
            .map_err(launch_file(log))?;
        let (stop, stopped) = oneshot::channel();
        Ok(LogDrain {
            writer: Some(writer),
            stop: Some(stop),
            task: Some(tokio::spawn(drain(receiver, stopped))),
            answer: None,
        })
    }

    /// Once ssh is reaped: reads what the FIFO still holds without waiting, and gives the
    /// messages, `None` when there were none. A later call gives the same.
    pub(crate) async fn finish(&mut self) -> Option<String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = &mut self.task {
            let (kept, more) = task.await.unwrap_or_default();
            self.task = None;
            self.writer = None;
            self.answer = message(&kept, more);
        }
        self.answer.clone()
    }
}

/// Reads `receiver` until `stopped` says ssh is reaped or is dropped, then what is left without
/// waiting; gives the first [`SSH_MESSAGE_BYTES`] and the count of the rest.
async fn drain(mut receiver: pipe::Receiver, mut stopped: oneshot::Receiver<()>) -> (Vec<u8>, u64) {
    let mut kept = Vec::new();
    let mut more = 0u64;
    let mut buffer = vec![0; READ_BUFFER];
    let mut keep = |bytes: &[u8]| {
        let taken = bytes.len().min(SSH_MESSAGE_BYTES - kept.len());
        kept.extend_from_slice(&bytes[..taken]);
        more += u64::try_from(bytes.len() - taken).unwrap_or(u64::MAX);
    };
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            read = receiver.read(&mut buffer) => match read {
                Ok(0) | Err(_) => break,
                Ok(read) => keep(&buffer[..read]),
            },
        }
    }
    // Read the descriptor itself, not through the reactor's view of it, which may not have seen
    // ssh's last writes yet.
    if let Ok(fd) = receiver.into_nonblocking_fd() {
        let mut file = fs::File::from(fd);
        while let Ok(read @ 1..) = file.read(&mut buffer) {
            keep(&buffer[..read]);
        }
    }
    (kept, more)
}

/// The kept bytes cut at a character boundary, decoded, and trimmed, with a line counting the
/// rest; `None` when nothing is left.
fn message(kept: &[u8], mut more: u64) -> Option<String> {
    let mut end = kept.len();
    if more > 0 {
        // A character the cut split is counted with the rest.
        let split = kept
            .utf8_chunks()
            .last()
            .map_or(0, |chunk| chunk.invalid().len());
        end -= split;
        more += u64::try_from(split).unwrap_or(0);
    }
    let text = String::from_utf8_lossy(&kept[..end]).trim().to_owned();
    match (text.is_empty(), more) {
        (true, 0) => None,
        (_, 0) => Some(text),
        _ => Some(format!("{text}\n({more} more bytes)")),
    }
}
