//! Running the tests that need file modes as another user when the process runs as root, such as
//! in a container.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

/// The user and group a test runs as again when the process runs as root: the first user of most
/// Linux systems, which is not root and has no capability.
const USER: &str = "1000";

/// Whether the calling test leaves out its body because the process runs as root, which ignores
/// file modes, so a test that makes a write fail by taking away write permission cannot make it
/// fail.
///
/// As root, the test runs again in a child process as user 1000 under `bwrap`, in a user namespace
/// over the same file system, and this returns `true` once that run passed. Where
/// `bwrap` cannot run, as on macOS or where user namespaces are refused, it says on standard error
/// that the test was skipped and returns `true`. The message goes straight to standard error rather
/// than through `eprintln!`, whose output the test harness shows only for failing tests, so that a
/// skipped test is never reported as a silent pass.
///
/// # Panics
///
/// When the run as user 1000 fails, or runs no test.
#[must_use]
pub fn skip_as_root() -> bool {
    if !rustix::process::geteuid().is_root() {
        return false;
    }
    // The test harness names each test's thread after the test.
    let test = thread::current().name().unwrap_or("a test").to_owned();
    if bwrap_runs() {
        run_as_user(&test);
    } else {
        // A message that cannot be written does not change the outcome.
        let _ = writeln!(
            io::stderr(),
            "skipped {test}: it needs file modes, which root ignores"
        );
    }
    true
}

/// The file of password hashes, which only root reads.
const SHADOW: &str = "/etc/shadow";

/// `bwrap` with the arguments that run a command as [`USER`] in a user namespace over the whole
/// file system.
fn bwrap() -> Command {
    let mut command = Command::new("bwrap");
    command.args(["--dev-bind", "/", "/"]);
    // The namespace's user owns every file root owns, so it could read the password hashes, which
    // CI's user cannot: a test guest's `sshd` would then refuse a user whose password is locked.
    // An empty file takes their place; a missing one stays missing, since a bind would create it.
    if Path::new(SHADOW).exists() {
        command.args(["--ro-bind", "/dev/null", SHADOW]);
    }
    command.args([
        "--unshare-user",
        "--uid",
        USER,
        "--gid",
        USER,
        "--die-with-parent",
        "--",
    ]);
    command
}

/// Whether `bwrap` is installed and the system lets it make a user namespace.
fn bwrap_runs() -> bool {
    bwrap()
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Runs `test` of the current test binary as [`USER`], passing its output on.
fn run_as_user(test: &str) {
    let binary = std::env::current_exe().expect("the test binary");
    let output = bwrap()
        .arg(binary)
        .args(["--exact", test, "--nocapture"])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .expect("start the test as user 1000");
    let _ = io::stdout().write_all(&output.stdout);
    // A filter that matches no test exits 0, so the harness's summary is the mark that it ran.
    let passed = String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed");
    assert!(
        output.status.success() && passed,
        "{test} failed when run again as user {USER}, since root ignores file modes: {}",
        output.status
    );
}
