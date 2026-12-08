//! A harness on the terminal: it reads the terminal from Pandra's process group, a stop reaches
//! it although it leads no group of its own, and the terminal's modes come back after it dies.
//!
//! A controlling terminal and the foreground process group are process-wide, so each test runs
//! its launch in a helper child of the test binary that makes a pseudo-terminal its controlling
//! terminal and standard input. The helper checks what it can see and prints `ok`; the harness's
//! standard output is the helper's, which the test reads.

use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::mem::ManuallyDrop;
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::Path;
use std::time::Duration;

use pandra_backend::{
    ExitInfo, ExitStatus, FileLocations, StopSignal, TerminalSession, launch_attached, process_spec,
};
use pandra_harness::{FileRole, LaunchArg, LaunchDescription, StdioMode};
use pandra_test_support::{CHILD_ENV, ChildTest, TempDir, workspace_bin};
use rustix::fs::{Mode, OFlags};
use rustix::process::{Pid, getpgid, getpgrp, setsid};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, tcgetattr, tcgetpgrp};

/// The longest a helper waits for its harness; it only bounds a failing test.
const LIMIT: Duration = Duration::from_secs(10);

/// Names the scratch directory a helper works in.
const DIR: &str = "PANDRA_TEST_DIR";

/// Runs the helper `name` of the test module `module` and checks that it reports `ok` and
/// succeeds.
pub(crate) fn run_helper(module: &str, name: &str) {
    let dir = TempDir::new();
    let mut child = ChildTest::spawn(
        &format!("{module}::{name}"),
        name,
        &[(DIR, dir.path().as_os_str())],
    );
    child.wait_line("ok");
    assert!(child.wait().success(), "the helper {name} failed");
}

/// Whether this process is the helper `role`.
pub(crate) fn is_helper(role: &str) -> bool {
    std::env::var(CHILD_ENV).as_deref() == Ok(role)
}

/// Makes a new pseudo-terminal the helper's controlling terminal and standard input, as a
/// terminal emulator does for a shell, and returns its other end, which stays open until the
/// helper exits: closing it would hang the terminal up and end the helper with SIGHUP.
pub(crate) fn take_terminal() -> ManuallyDrop<fs::File> {
    setsid().expect("a session of the helper's own");
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pseudo-terminal");
    grantpt(&master).expect("grant the terminal");
    unlockpt(&master).expect("unlock the terminal");
    let name = ptsname(&master, Vec::new()).expect("the terminal's name");
    let terminal = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY,
        Mode::empty(),
    )
    .expect("open the terminal");
    rustix::process::ioctl_tiocsctty(&terminal).expect("the controlling terminal");
    rustix::stdio::dup2_stdin(&terminal).expect("the terminal as standard input");
    ManuallyDrop::new(fs::File::from(master))
}

/// Starts `script` with `/bin/sh` on the terminal.
fn start(dir: &Path, script: &str) -> TerminalSession {
    let path = dir.join("harness.sh");
    fs::write(&path, script).expect("write the script");
    let description = LaunchDescription {
        args: vec![LaunchArg::Text(path.into())],
        env: Vec::new(),
        files: Vec::new(),
        cwd: FileRole::Workspace,
        home_updates: Vec::new(),
        sign_in: None,
        credential_variable: None,
    };
    let locations = FileLocations {
        generation: None,
        home: dir.join("home"),
        workspace: dir.to_path_buf(),
        pandra_bin: workspace_bin("pandra"),
        run: dir.join("harness.run"),
        socket: None,
    };
    let env: Vec<(OsString, OsString)> = vec![("PATH".into(), "/usr/bin:/bin".into())];
    let spec = process_spec(
        Path::new("/bin/sh"),
        &description,
        &locations,
        env,
        StdioMode::Terminal,
    )
    .expect("a process spec");
    TerminalSession::start(&spec).expect("started")
}

/// The helper's scratch directory.
pub(crate) fn helper_dir() -> std::path::PathBuf {
    std::env::var_os(DIR).expect("the scratch directory").into()
}

async fn wait(session: &mut TerminalSession) -> ExitInfo {
    tokio::time::timeout(LIMIT, session.wait())
        .await
        .expect("the harness ends in time")
        .expect("waited")
}

fn pid(raw: u32) -> Pid {
    Pid::from_raw(i32::try_from(raw).expect("a process ID")).expect("a process ID")
}

#[test]
fn tui_child_owns_the_terminal() {
    run_helper("terminal", "owns_the_terminal");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "runs only as a child of tui_child_owns_the_terminal"]
async fn owns_the_terminal() {
    if !is_helper("owns_the_terminal") {
        return;
    }
    let mut master = take_terminal();
    let dir = helper_dir();
    // It exits 0 only when it read the line typed on the terminal.
    let mut session = start(&dir, "read line && [ \"$line\" = typed ]\n");
    let harness = pid(session.pid());
    assert_eq!(
        getpgid(Some(harness)).expect("its group"),
        getpgrp(),
        "the harness stays in Pandra's process group"
    );
    assert_eq!(
        tcgetpgrp(std::io::stdin()).expect("the foreground group"),
        getpgrp(),
        "Pandra's group keeps the terminal's foreground"
    );
    master.write_all(b"typed\n").expect("type a line");
    let exit = wait(&mut session).await;
    assert_eq!(exit.status, ExitStatus::Code(0));
    println!("ok");
}

#[test]
fn sigterm_is_forwarded() {
    run_helper("terminal", "forwards_sigterm");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "runs only as a child of sigterm_is_forwarded"]
async fn forwards_sigterm() {
    if !is_helper("forwards_sigterm") {
        return;
    }
    let _master = take_terminal();
    let before = tcgetattr(std::io::stdin()).expect("the terminal's modes");
    let dir = helper_dir();
    let ready = dir.join("ready");
    // The trap runs at once only while the shell waits with the `wait` builtin. It exits with a
    // code and leaves the terminal raw, as a TUI that does not clean up on SIGTERM would.
    let script = format!(
        "stty raw -echo\ntrap 'kill $!; exit 7' TERM\nsleep 1000 &\n: > '{}'\nwait\n",
        ready.display()
    );
    let mut session = start(&dir, &script);
    let deadline = tokio::time::Instant::now() + LIMIT;
    while !ready.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the harness is ready in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    session.forward(StopSignal::Term);
    let exit = wait(&mut session).await;
    assert_eq!(
        exit,
        ExitInfo {
            status: ExitStatus::Code(7),
            signalled_by_pandra: true,
        }
    );
    let after = tcgetattr(std::io::stdin()).expect("the terminal's modes");
    assert_eq!(
        settable(after.local_modes),
        settable(before.local_modes),
        "the modes come back after a stop Pandra sent"
    );
    println!("ok");
}

/// The local modes a program sets: without `PENDIN`, which a BSD kernel such as macOS's sets on
/// its own when a terminal goes back to line mode, to retype the input still pending.
pub(crate) fn settable(modes: LocalModes) -> LocalModes {
    modes - LocalModes::PENDIN
}

#[test]
fn modes_are_restored_after_a_signal() {
    run_helper("terminal", "restores_modes");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "runs only as a child of modes_are_restored_after_a_signal"]
async fn restores_modes() {
    if !is_helper("restores_modes") {
        return;
    }
    let _master = take_terminal();
    let before = tcgetattr(std::io::stdin()).expect("the terminal's modes");
    assert!(
        before
            .local_modes
            .contains(LocalModes::ICANON | LocalModes::ECHO),
        "a new terminal is in line mode with echo"
    );
    let dir = helper_dir();
    // As a TUI killed by a signal does, it leaves the terminal raw.
    let mut session = start(&dir, "stty raw -echo\nkill -KILL $$\n");
    let exit = wait(&mut session).await;
    assert_eq!(exit.status, ExitStatus::Signal(9));
    let after = tcgetattr(std::io::stdin()).expect("the terminal's modes");
    assert_eq!(
        settable(after.local_modes),
        settable(before.local_modes),
        "the modes came back"
    );
    println!("ok");
}

#[tokio::test]
async fn the_attached_socket_is_private() {
    let dir = TempDir::new();
    let socket = dir.path().join("owner.tui");
    let locations = FileLocations {
        generation: None,
        home: dir.path().join("home"),
        workspace: dir.path().to_path_buf(),
        pandra_bin: workspace_bin("pandra"),
        run: dir.path().join("harness.run"),
        socket: Some(socket.clone()),
    };
    let spec = |script: &str, stdio| {
        let description = LaunchDescription {
            args: vec![LaunchArg::Text("-c".into()), LaunchArg::Text(script.into())],
            env: Vec::new(),
            files: Vec::new(),
            cwd: FileRole::Workspace,
            home_updates: Vec::new(),
            sign_in: None,
            credential_variable: None,
        };
        let env: Vec<(OsString, OsString)> = vec![("PATH".into(), "/usr/bin:/bin".into())];
        process_spec(Path::new("/bin/sh"), &description, &locations, env, stdio)
            .expect("a process spec")
    };
    let server = spec("exec cat", StdioMode::Pipes);
    let client = spec("exit 0", StdioMode::Terminal);

    let (mut server, mut client, _listener) =
        launch_attached(&server, &client, &socket).expect("launched");

    let metadata = fs::symlink_metadata(&socket).expect("the socket");
    assert!(metadata.file_type().is_socket(), "a socket is bound there");
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    wait(&mut client).await;
    server.signal(StopSignal::Kill);
    tokio::time::timeout(LIMIT, server.wait())
        .await
        .expect("the server ends in time")
        .expect("waited");
}
