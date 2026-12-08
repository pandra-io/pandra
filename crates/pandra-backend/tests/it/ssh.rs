//! Guest processes over the run's SSH channel, against a real `sshd -i` that the bridge's
//! connector starts per connection on this machine, which plays the guest: the guest's paths are
//! the host's, and its user is the test's.
//!
//! The server's configuration is `sshd_config`'s, with only what a test user needs changed: the
//! key files under the test's directory, `AllowUsers` naming the test user, `StrictModes no`,
//! since the keys lie under the temporary directory, and `PermitRootLogin prohibit-password` as
//! root, whose user key `forced-commands-only` would refuse. The stop key's forced command
//! touches a marker.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt as _, FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pandra_backend::{
    BackendError, ExitInfo, ExitStatus, FileLocations, Forward, GuestChannel, GuestSide,
    HarnessProcess, NC_PROGRAM, ProcessSpec, SSH_KEYGEN_PROGRAM, SSH_MESSAGE_BYTES, SSH_PROGRAM,
    StopSignal, TerminalSession, bind_bridge, launch, process_spec, serve_bridge,
};
use pandra_guest::boot::{
    GUEST_PID_DIR, GUEST_SOCKET_DIR, GuestSsh, sshd_config, user_authorized_keys,
};
use pandra_harness::{FileRole, LaunchArg, LaunchDescription, StdioMode};
use pandra_test_support::{TempDir, workspace_bin};
use rustix::process::{Pid, test_kill_process_group};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::terminal::{helper_dir, is_helper, run_helper, settable, take_terminal};
use crate::{LIMIT, POLL, eventually};

const SSHD_PROGRAM: &str = "/usr/sbin/sshd";
const SEARCH_PATH: &str = "/usr/bin:/bin";

/// Which host key the guest's server presents.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostKey {
    /// The one the channel made, which its `known_hosts` pins.
    Channel,
    /// One the test made apart.
    Other,
}

/// A channel and the server behind its bridge.
struct Guest {
    /// Holds the test's tree until the guest is dropped.
    _dir: TempDir,
    /// The test's own files: the server's configuration and keys, scripts, and markers.
    scratch: PathBuf,
    /// Where the channel's directory, the bridge, and the run's directory are.
    base: PathBuf,
    channel: GuestChannel,
    /// The run's private directory, which the guest sees at the same path.
    run_dir: PathBuf,
    /// What the stop key's forced command touches.
    marker: PathBuf,
    bridge: JoinHandle<()>,
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.bridge.abort();
    }
}

fn output(program: &str, args: &[&str]) -> String {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .expect(program);
    String::from_utf8(output.stdout)
        .expect("text")
        .trim()
        .to_owned()
}

/// The test user's name.
fn user() -> String {
    output("/usr/bin/id", &["-un"])
}

fn is_root() -> bool {
    output("/usr/bin/id", &["-u"]) == "0"
}

/// The server's configuration as `sshd_config` writes it, with the test's changes.
fn server_config(user: &str, keys: &Path) -> String {
    let lines: Vec<String> = sshd_config(user)
        .lines()
        .map(|line| match line.split_once(' ') {
            Some(("HostKey", _)) => format!("HostKey {}", keys.join("host_key").display()),
            Some(("AuthorizedKeysFile", _)) => {
                format!(
                    "AuthorizedKeysFile {}/%u",
                    keys.join("authorized").display()
                )
            }
            Some(("AllowUsers", _)) => format!("AllowUsers {user}"),
            Some(("PermitRootLogin", _)) if is_root() => {
                "PermitRootLogin prohibit-password".to_owned()
            }
            _ => line.to_owned(),
        })
        .collect();
    format!("{}\nStrictModes no\n", lines.join("\n"))
}

/// One end of a pair whose other end is the standard input and output of an `sshd -i`.
fn start_sshd(config: &Path) -> std::future::Ready<io::Result<UnixStream>> {
    let started = (|| {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        let theirs = OwnedFd::from(theirs);
        tokio::process::Command::new(SSHD_PROGRAM)
            .arg("-i")
            .arg("-f")
            .arg(config)
            .stdin(Stdio::from(theirs.try_clone()?))
            .stdout(Stdio::from(theirs))
            .stderr(Stdio::null())
            .kill_on_drop(false)
            .spawn()?;
        ours.set_nonblocking(true)?;
        UnixStream::from_std(ours)
    })();
    std::future::ready(started)
}

async fn make_key(path: &Path) {
    let status = tokio::process::Command::new(SSH_KEYGEN_PROGRAM)
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .status()
        .await
        .expect("ssh-keygen");
    assert!(status.success(), "ssh-keygen for {}", path.display());
}

impl Guest {
    async fn start() -> Guest {
        let scratch = TempDir::new();
        Guest::start_in(scratch, "", HostKey::Channel).await
    }

    /// A guest whose channel, bridge, and run directory are in `scratch/below`.
    async fn start_in(scratch: TempDir, below: &str, host_key: HostKey) -> Guest {
        for tool in [SSHD_PROGRAM, SSH_PROGRAM, SSH_KEYGEN_PROGRAM, NC_PROGRAM] {
            assert!(
                Path::new(tool).exists(),
                "{tool} is missing: these tests need OpenSSH's client and server and OpenBSD's netcat"
            );
        }
        if is_root() {
            // sshd started as root needs its privilege separation directory, which the
            // openssh-server package's service makes at its start.
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create("/run/sshd")
                .expect("/run/sshd");
        }
        let dir = scratch;
        let scratch = dir.path().to_owned();
        let base = scratch.join(below);
        let user = user();
        let guest_run = base.join("guest");
        for dir in [GUEST_PID_DIR, GUEST_SOCKET_DIR] {
            let dir = guest_run.join(Path::new(dir).file_name().expect("a name"));
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .expect("a guest directory");
        }
        let (channel, ssh) = GuestChannel::create(
            &base.join("channel"),
            &base.join("bridge.sock"),
            &GuestSide {
                user: &user,
                stop_user: &user,
                run_dir: &guest_run,
            },
            Instant::now() + Duration::from_secs(30),
        )
        .await
        .expect("the channel");

        let keys = scratch.join("sshd");
        fs::create_dir_all(keys.join("authorized")).expect("the server's directory");
        match host_key {
            HostKey::Channel => {
                fs::write(keys.join("host_key"), &ssh.host_key).expect("the host key");
            }
            HostKey::Other => make_key(&keys.join("host_key")).await,
        }
        fs::set_permissions(keys.join("host_key"), fs::Permissions::from_mode(0o600))
            .expect("mode");
        let marker = scratch.join("stopped");
        let stop_line = format!(
            "restrict,command=\"touch '{}'\" {}\n",
            marker.display(),
            ssh.stop_key
        );
        fs::write(
            keys.join("authorized").join(&user),
            format!("{}{stop_line}", user_authorized_keys(&ssh.user_key)),
        )
        .expect("the authorized keys");
        let config = keys.join("sshd_config");
        fs::write(&config, server_config(&user, &keys)).expect("the server's configuration");

        let run_dir = base.join("run");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&run_dir)
            .expect("the run's directory");
        let listener = bind_bridge(&base.join("bridge.sock")).expect("the bridge");
        let bridge = tokio::spawn(serve_bridge(listener, move || start_sshd(&config)));
        Guest {
            _dir: dir,
            scratch,
            base,
            channel,
            run_dir,
            marker,
            bridge,
        }
    }

    /// The spec of `program` with `args` as the guest process `index`.
    fn program(
        &self,
        index: u32,
        program: &str,
        args: &[&str],
        stdio: StdioMode,
        forwards: &[Forward],
    ) -> ProcessSpec {
        let description = LaunchDescription {
            args: args.iter().map(|arg| LaunchArg::Text(arg.into())).collect(),
            env: Vec::new(),
            files: Vec::new(),
            cwd: FileRole::Workspace,
            home_updates: Vec::new(),
            sign_in: None,
            credential_variable: None,
        };
        let locations = FileLocations {
            generation: None,
            home: self.scratch.join("home"),
            workspace: self.scratch.clone(),
            pandra_bin: workspace_bin("pandra"),
            run: self.run_dir.clone(),
            socket: None,
        };
        let env: Vec<(OsString, OsString)> = vec![
            ("DIR".into(), self.scratch.clone().into()),
            ("PATH".into(), SEARCH_PATH.into()),
        ];
        let spec = process_spec(Path::new(program), &description, &locations, env, stdio)
            .expect("a process spec");
        self.channel
            .spec(&spec, index, forwards)
            .expect("the guest's spec")
    }

    /// The spec of a `/bin/sh` script as the guest process `index`.
    fn script(
        &self,
        index: u32,
        script: &str,
        stdio: StdioMode,
        forwards: &[Forward],
    ) -> ProcessSpec {
        let path = self.scratch.join(format!("harness-{index}.sh"));
        fs::write(&path, script).expect("write the script");
        self.program(
            index,
            "/bin/sh",
            &[path.to_str().expect("a path")],
            stdio,
            forwards,
        )
    }

    /// The launch script's process group of the guest process `index`.
    fn group(&self, index: u32) -> Pid {
        let file = self
            .channel
            .guest_path(GUEST_PID_DIR)
            .join(index.to_string());
        let text = fs::read_to_string(file).expect("the pid file");
        Pid::from_raw(text.trim().parse().expect("a process ID")).expect("a process ID")
    }
}

async fn rest(reader: impl AsyncRead + Unpin) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut reader = reader;
    reader.read_to_end(&mut bytes).await.expect("read");
    bytes
}

async fn wait(process: &mut HarnessProcess) -> Result<ExitInfo, BackendError> {
    tokio::time::timeout(LIMIT, process.wait())
        .await
        .expect("the process ends in time")
}

/// Reads the process's standard output until the line `expected`.
async fn line(
    process: &mut HarnessProcess,
    expected: &str,
) -> BufReader<tokio::process::ChildStdout> {
    let mut stdout = BufReader::new(process.take_stdout().expect("stdout"));
    let mut line = String::new();
    tokio::time::timeout(LIMIT, stdout.read_line(&mut line))
        .await
        .expect("a line in time")
        .expect("read a line");
    assert_eq!(line, format!("{expected}\n"), "the line the program prints");
    stdout
}

#[tokio::test]
async fn a_guest_process_runs_as_on_the_host() {
    let guest = Guest::start().await;
    let spec = guest.script(0, "cat\necho err >&2\nexit 3\n", StdioMode::Pipes, &[]);
    let mut process = launch(&spec).expect("launched");
    let mut stdin = process.take_stdin().expect("stdin");
    stdin.write_all(b"hello\n").await.expect("write");
    // Once the program answered, ssh certainly runs.
    let mut stdout = line(&mut process, "hello").await;

    let environ = fs::read(format!("/proc/{}/environ", process.pid())).expect("ssh's environment");
    assert_eq!(environ, b"PATH=/usr/bin:/bin\0", "ssh's own environment");
    stdin.write_all(b"world").await.expect("write");
    drop(stdin);
    let (stdout, stderr) = tokio::join!(
        rest(&mut stdout),
        rest(process.take_stderr().expect("stderr"))
    );
    let exit = wait(&mut process).await.expect("waited");

    assert_eq!((stdout, stderr), (b"world".to_vec(), b"err\n".to_vec()));
    assert_eq!(
        exit,
        ExitInfo {
            status: ExitStatus::Code(3),
            signalled_by_pandra: false
        }
    );
}

#[tokio::test]
async fn exit_codes() {
    let guest = Guest::start().await;
    let rows: [(&str, &str, &str, ExitStatus); 4] = [
        (
            "SIGKILL in the guest",
            "/bin/sh",
            "kill -KILL $$\n",
            ExitStatus::Code(137),
        ),
        (
            "SIGTERM in the guest",
            "/bin/sh",
            "kill -TERM $$\n",
            ExitStatus::Code(143),
        ),
        (
            "a program that does not exist",
            "/nonexistent/harness",
            "",
            ExitStatus::Code(127),
        ),
        (
            "the harness's own exit 255",
            "/bin/sh",
            "exit 255\n",
            ExitStatus::Code(255),
        ),
    ];
    for (index, (name, program, script, expected)) in (0..).zip(rows) {
        let path = guest.scratch.join(format!("row-{index}.sh"));
        fs::write(&path, script).expect("the script");
        let spec = guest.program(
            index,
            program,
            &[path.to_str().expect("a path")],
            StdioMode::Pipes,
            &[],
        );
        let mut process = launch(&spec).expect("launched");
        let exit = wait(&mut process)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert_eq!(
            exit,
            ExitInfo {
                status: expected,
                signalled_by_pandra: false
            },
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_guest_cannot_grow_the_log() {
    /// Over 64 KiB of ssh's lines, even at half the line of about 155 bytes this test makes.
    const CONNECTIONS: usize = 900;
    let guest = Guest::start().await;
    // A host path near the socket address's limit, for long lines.
    let host = guest.scratch.join(format!(
        "{}.sock",
        "h".repeat(100 - guest.scratch.as_os_str().len() - 6)
    ));
    let socket = guest.channel.guest_path(GUEST_SOCKET_DIR).join("log.sock");
    // One connection first to another refusing path, so the log's head differs from its tail.
    let head = guest.channel.guest_path(GUEST_SOCKET_DIR).join("head.sock");
    let script = format!(
        "echo started\n/usr/bin/nc -U '{}' </dev/null\ni=0\nwhile [ $i -lt {CONNECTIONS} ]; do /usr/bin/nc -U '{}' </dev/null; i=$((i+1)); done\necho $i > \"$DIR/connections\"\nexit 255\n",
        head.display(),
        socket.display()
    );
    let forwards = [
        Forward {
            guest: head,
            host: guest.scratch.join("head.sock"),
        },
        Forward {
            guest: socket,
            host,
        },
    ];
    let spec = guest.script(0, &script, StdioMode::Pipes, &forwards);
    let mut process = launch(&spec).expect("launched");
    let stdout = line(&mut process, "started").await;

    let cmdline = fs::read(format!("/proc/{}/cmdline", process.pid())).expect("ssh's arguments");
    let args: Vec<&[u8]> = cmdline.split(|&byte| byte == 0).collect();
    let log = args.iter().position(|&arg| arg == b"-E").map_or_else(
        || panic!("-E in {:?}", String::from_utf8_lossy(&cmdline)),
        |at| args[at + 1],
    );
    let log = Path::new(std::str::from_utf8(log).expect("a path"));
    assert!(
        fs::metadata(log).expect("the log").file_type().is_fifo(),
        "the log is a FIFO"
    );
    let output = tokio::spawn(rest(stdout));
    let errors = tokio::spawn(rest(process.take_stderr().expect("stderr")));
    let Err(BackendError::Ssh { message }) = wait(&mut process).await else {
        panic!("ssh's failure");
    };
    drop((output, errors));

    let connections: usize = fs::read_to_string(guest.scratch.join("connections"))
        .expect("the count")
        .trim()
        .parse()
        .expect("a number");
    let mut lines = message.split_inclusive('\n');
    let first = lines.next().expect("the head's line");
    let repeated = lines.next().expect("a line of the loop");
    assert!(first.contains("head.sock"), "{first}");
    let log = format!("{first}{}", repeated.repeat(connections));
    let more = log.len() - SSH_MESSAGE_BYTES;
    assert_eq!(
        message,
        format!("{}\n({more} more bytes)", log[..SSH_MESSAGE_BYTES].trim())
    );
}

#[tokio::test]
async fn a_long_launch_reaches_the_guest() {
    let guest = Guest::start().await;
    let first = format!("first{}", "0123456789".repeat(10 * 1024));
    let second = format!("second{}", "9876543210".repeat(10 * 1024));
    let spec = guest.program(
        0,
        "/usr/bin/printf",
        &["%s\\n", &first, &second],
        StdioMode::Pipes,
        &[],
    );
    let mut process = launch(&spec).expect("launched");
    let stdout = rest(process.take_stdout().expect("stdout")).await;
    let exit = wait(&mut process).await.expect("waited");

    assert_eq!(exit.status, ExitStatus::Code(0));
    assert!(
        stdout == format!("{first}\n{second}\n").as_bytes(),
        "both arguments arrived whole"
    );
}

/// Serves `path` on the host: each connection gets `bytes`.
fn serve(path: &Path, bytes: &'static [u8]) -> JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("a host socket");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.write_all(bytes).await;
        }
    })
}

#[tokio::test]
async fn forwards() {
    let guest = Guest::start().await;
    let host = guest.scratch.join("hook.sock");
    let _host = serve(&host, b"from the host");
    let socket = guest.channel.guest_path(GUEST_SOCKET_DIR).join("hook.sock");
    let forward = Forward {
        guest: socket.clone(),
        host,
    };

    let mut first = launch(&guest.script(
        0,
        "echo ready\ncat >/dev/null\n",
        StdioMode::Pipes,
        std::slice::from_ref(&forward),
    ))
    .expect("the first forward");
    let _first_stdout = line(&mut first, "ready").await;
    let reader = format!("/usr/bin/nc -U '{}' </dev/null\n", socket.display());
    let mut second =
        launch(&guest.script(1, &reader, StdioMode::Pipes, &[forward])).expect("the second");
    let read = rest(second.take_stdout().expect("stdout")).await;
    let second_exit = wait(&mut second).await.expect("waited");
    assert_eq!(
        (read, second_exit.status),
        (b"from the host".to_vec(), ExitStatus::Code(0)),
        "a second forward"
    );
    drop(first.take_stdin());
    assert_eq!(
        wait(&mut first).await.expect("waited").status,
        ExitStatus::Code(0)
    );

    let config = guest.base.join("channel/ssh_config");
    let tcp = tokio::process::Command::new(SSH_PROGRAM)
        .arg("-F")
        .arg(&config)
        .args(["-T", "-R", "0:127.0.0.1:9", "pandra-guest", "true"])
        .stdin(Stdio::null())
        .output()
        .await
        .expect("ssh");
    assert_eq!(
        tcp.status.code(),
        Some(255),
        "a TCP forward from the guest is refused"
    );

    let secret = guest.scratch.join("secret.sock");
    let _secret = serve(&secret, b"secret");
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a TCP listener");
    let tcp_target = tcp.local_addr().expect("its address");
    let _tcp = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp.accept().await {
            let _ = stream.write_all(b"secret").await;
        }
    });
    let targets = [
        ("a Unix socket", secret.display().to_string()),
        ("a TCP port", tcp_target.to_string()),
    ];
    for (index, (name, target)) in targets.into_iter().enumerate() {
        let local = guest.scratch.join(format!("local-{index}.sock"));
        let mut ssh = tokio::process::Command::new(SSH_PROGRAM)
            .arg("-F")
            .arg(&config)
            .arg("-T")
            .arg("-L")
            .arg(format!("{}:{target}", local.display()))
            .args(["pandra-guest", "sleep 30"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("ssh");
        // `ssh -L` binds the socket, which creates its file, before it listens, and a connect
        // between the two is refused.
        let deadline = Instant::now() + LIMIT;
        let mut stream = loop {
            match UnixStream::connect(&local).await {
                Ok(stream) => break stream,
                Err(error) => assert!(Instant::now() < deadline, "the local forward: {error}"),
            }
            tokio::time::sleep(POLL).await;
        };
        let carried = tokio::time::timeout(LIMIT, rest(&mut stream))
            .await
            .expect("closed in time");
        assert_eq!(
            carried, b"",
            "a forward from the host to {name} carries nothing"
        );
        ssh.kill().await.expect("stop ssh");
    }
}

#[tokio::test]
async fn the_stopper_reaches_the_guest_on_pipes() {
    let guest = Guest::start().await;
    let mut process =
        launch(&guest.script(0, "echo started\n/bin/sleep 60\n", StdioMode::Pipes, &[]))
            .expect("launched");
    let _stdout = line(&mut process, "started").await;
    let group = guest.group(0);

    process.signal(StopSignal::Term);

    let exit = wait(&mut process).await.expect("waited");
    assert_eq!(
        exit,
        ExitInfo {
            status: ExitStatus::Signal(15),
            signalled_by_pandra: true
        }
    );
    eventually("the guest's group gone", || {
        test_kill_process_group(group).is_err()
    })
    .await;
}

#[tokio::test]
async fn a_kill_ends_the_guest_group() {
    let guest = Guest::start().await;
    let mut process =
        launch(&guest.script(0, "echo started\n/bin/sleep 60\n", StdioMode::Pipes, &[]))
            .expect("launched");
    let _stdout = line(&mut process, "started").await;
    let group = guest.group(0);

    process.signal(StopSignal::Kill);

    let exit = wait(&mut process).await.expect("waited");
    assert_eq!(
        exit,
        ExitInfo {
            status: ExitStatus::Signal(9),
            signalled_by_pandra: true
        }
    );
    eventually("the guest's group gone", || {
        test_kill_process_group(group).is_err()
    })
    .await;
}

#[test]
fn the_stopper_reaches_the_guest_on_the_terminal() {
    // An sshd that is not root cannot give the client's terminal to the group `tty`, and refuses
    // it; the guest's sshd runs as root.
    if !is_root() {
        eprintln!("skipped: a terminal from sshd -i needs root");
        return;
    }
    run_helper("ssh", "stops_on_the_terminal");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "runs only as a child of the_stopper_reaches_the_guest_on_the_terminal"]
async fn stops_on_the_terminal() {
    if !is_helper("stops_on_the_terminal") {
        return;
    }
    let _master = take_terminal();
    let guest = Guest::start_in(TempDir::new_in(&helper_dir()), "", HostKey::Channel).await;
    let started = guest.scratch.join("started");
    let spec = guest.script(
        0,
        "touch \"$DIR/started\"\n/bin/sleep 60\n",
        StdioMode::Terminal,
        &[],
    );
    let mut session = TerminalSession::start(&spec).expect("started");
    eventually("the harness's start", || started.exists()).await;

    session.forward(StopSignal::Term);

    let exit = tokio::time::timeout(LIMIT, session.wait())
        .await
        .expect("in time")
        .expect("waited");
    assert_eq!(
        exit,
        ExitInfo {
            status: ExitStatus::Signal(15),
            signalled_by_pandra: true
        }
    );
    println!("ok");
}

#[test]
fn a_failed_wait_restores_the_terminal() {
    run_helper("ssh", "restores_after_a_failure");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "runs only as a child of a_failed_wait_restores_the_terminal"]
async fn restores_after_a_failure() {
    if !is_helper("restores_after_a_failure") {
        return;
    }
    let _master = take_terminal();
    let before = tcgetattr(io::stdin()).expect("the terminal's modes");
    let guest = Guest::start_in(TempDir::new_in(&helper_dir()), "", HostKey::Other).await;
    let spec = guest.script(0, "exit 0\n", StdioMode::Terminal, &[]);
    let mut session = TerminalSession::start(&spec).expect("started");
    let mut raw = before.clone();
    raw.local_modes -= LocalModes::ICANON | LocalModes::ECHO;
    tcsetattr(io::stdin(), OptionalActions::Now, &raw).expect("raw");

    let waited = tokio::time::timeout(LIMIT, session.wait())
        .await
        .expect("in time");

    let Err(BackendError::Ssh { message }) = waited else {
        panic!("ssh's failure: {waited:?}")
    };
    assert!(
        message.contains("Host key verification failed"),
        "{message}"
    );
    let after = tcgetattr(io::stdin()).expect("the terminal's modes");
    assert_eq!(
        settable(after.local_modes),
        settable(before.local_modes),
        "the modes came back"
    );
    println!("ok");
}

#[tokio::test]
async fn ready_and_stop() {
    let guest = Guest::start().await;
    guest
        .channel
        .wait_ready(Instant::now() + LIMIT)
        .await
        .expect("ready");
    guest.channel.stop_guest(LIMIT).await.expect("stopped");
    assert!(guest.marker.exists(), "the stop key's forced command ran");

    let dir = TempDir::new();
    let side = GuestSide {
        user: "nobody",
        stop_user: "nobody",
        run_dir: dir.path(),
    };
    let (unserved, _) = GuestChannel::create(
        &dir.path().join("channel"),
        &dir.path().join("none.sock"),
        &side,
        Instant::now() + LIMIT,
    )
    .await
    .expect("a channel");
    let deadline = Instant::now() + Duration::from_millis(300);
    let error = unserved
        .wait_ready(deadline)
        .await
        .expect_err("nothing serves the bridge");
    assert!(matches!(error, BackendError::Ssh { .. }), "{error:?}");
    assert!(Instant::now() >= deadline, "it gave up at its deadline");
    let stopped = unserved.stop_guest(LIMIT).await;
    assert!(
        matches!(stopped, Err(BackendError::Ssh { .. })),
        "{stopped:?}"
    );
    // An attempt opens its FIFO first, so without it an attempt would fail with LaunchFile.
    fs::remove_file(dir.path().join("channel/ready.log")).expect("remove the FIFO");
    let expired = unserved.wait_ready(Instant::now()).await;
    assert!(
        matches!(expired, Err(BackendError::Ssh { .. })),
        "no attempt: {expired:?}"
    );
}

#[tokio::test]
async fn a_launch_the_script_cannot_carry_is_refused() {
    let guest = Guest::start().await;
    let refused = process_spec(
        Path::new("/opt/a=b/harness"),
        &LaunchDescription {
            args: Vec::new(),
            env: Vec::new(),
            files: Vec::new(),
            cwd: FileRole::Workspace,
            home_updates: Vec::new(),
            sign_in: None,
            credential_variable: None,
        },
        &FileLocations {
            generation: None,
            home: guest.scratch.join("home"),
            workspace: guest.scratch.clone(),
            pandra_bin: workspace_bin("pandra"),
            run: guest.run_dir.clone(),
            socket: None,
        },
        Vec::new(),
        StdioMode::Pipes,
    )
    .expect("a host spec");

    let error = guest.channel.spec(&refused, 0, &[]).expect_err("refused");

    let BackendError::Spawn { source, .. } = error else {
        panic!("a refused launch: {error:?}")
    };
    assert_eq!(source.kind(), io::ErrorKind::InvalidInput, "{source}");
    assert!(
        !guest.run_dir.join("guest/0.sh").exists(),
        "no script written"
    );
}

#[tokio::test]
async fn create_stops_at_its_deadline() {
    let dir = TempDir::new();
    let side = GuestSide {
        user: "nobody",
        stop_user: "nobody",
        run_dir: dir.path(),
    };
    let channel = dir.path().join("passed");
    let passed =
        GuestChannel::create(&channel, &dir.path().join("b.sock"), &side, Instant::now()).await;
    assert!(
        matches!(
            passed,
            Err(BackendError::Timeout {
                limit: Duration::ZERO
            })
        ),
        "{passed:?}"
    );
    assert!(!channel.join("host_key").exists(), "no key generator ran");

    let fifo = dir.path().join("never");
    let made = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(made.success(), "mkfifo");
    let pid_file = dir.path().join("keygen.pid");
    // A key generator that hangs on its first key, which it starts at once.
    let hung = stand_in(
        dir.path(),
        "hung.sh",
        &format!(
            "echo $$ > '{}'\nexec /bin/cat '{}'\n",
            pid_file.display(),
            fifo.display()
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(1);

    let made = make_channel_with(dir.path(), "hung", &side, deadline, &hung, &Instant::now).await;

    let Err(BackendError::Timeout { limit }) = made else {
        panic!("a timeout: {made:?}")
    };
    assert!(limit <= Duration::from_secs(1), "{limit:?}");
    assert!(Instant::now() >= deadline, "not before the deadline");
    let pid = fs::read_to_string(&pid_file).expect("the stand-in started");
    assert!(
        !Path::new(&format!("/proc/{}", pid.trim())).exists(),
        "the stand-in is gone"
    );

    // The clock says 0.3 s are left when the third key starts, whatever the machine's load; a
    // key given the whole time again would get 1 s.
    let split = stand_in(
        dir.path(),
        "split.sh",
        &format!(
            "for key; do :; done\ncase $key in */stop_key) exec /bin/cat '{}';; esac\nexit 0\n",
            fifo.display()
        ),
    );
    let start = Instant::now();
    let deadline = start + Duration::from_secs(1);
    let instants = [
        start,
        start + Duration::from_millis(400),
        start + Duration::from_millis(700),
    ];
    let reads = AtomicUsize::new(0);
    let clock = || instants[reads.fetch_add(1, Ordering::Relaxed).min(2)];

    let made = make_channel_with(dir.path(), "split", &side, deadline, &split, &clock).await;

    let Err(BackendError::Timeout { limit }) = made else {
        panic!("a timeout: {made:?}")
    };
    assert_eq!(
        limit,
        Duration::from_millis(300),
        "what the clock left the third key"
    );
}

/// Writes `body` as the executable `/bin/sh` script `name` in `dir`.
fn stand_in(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("the stand-in");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("mode");
    path
}

/// `create_with_keygen` in `dir/name` with `keygen` and `clock`, within the test's bound.
async fn make_channel_with(
    dir: &Path,
    name: &str,
    side: &GuestSide<'_>,
    deadline: Instant,
    keygen: &Path,
    clock: &(dyn Fn() -> Instant + Sync),
) -> Result<(GuestChannel, GuestSsh), BackendError> {
    tokio::time::timeout(
        LIMIT,
        GuestChannel::create_with_keygen(
            &dir.join(name),
            &dir.join("b.sock"),
            side,
            deadline,
            keygen,
            clock,
        ),
    )
    .await
    .expect("within the test's bound")
}

#[tokio::test]
async fn paths_in_the_configuration() {
    let scratch = TempDir::new();
    fs::create_dir(scratch.path().join("a %'b")).expect("the directory");
    let guest = Guest::start_in(scratch, "a %'b", HostKey::Channel).await;
    let mut process =
        launch(&guest.script(0, "echo through\n", StdioMode::Pipes, &[])).expect("launched");
    let stdout = rest(process.take_stdout().expect("stdout")).await;
    assert_eq!(
        (stdout, wait(&mut process).await.expect("waited").status),
        (b"through\n".to_vec(), ExitStatus::Code(0))
    );
    assert!(
        guest.base.ends_with("a %'b"),
        "the channel is in the directory"
    );

    let dir = TempDir::new();
    let side = GuestSide {
        user: "nobody",
        stop_user: "nobody",
        run_dir: dir.path(),
    };
    for name in ["q\"uote", "${HOME}"] {
        let channel = dir.path().join(name).join("channel");
        let made = GuestChannel::create(
            &channel,
            &dir.path().join("b.sock"),
            &side,
            Instant::now() + LIMIT,
        )
        .await;
        assert!(
            matches!(made, Err(BackendError::SshPath { .. })),
            "{name}: {made:?}"
        );
        assert!(!channel.exists(), "{name}: nothing made");
    }
}
