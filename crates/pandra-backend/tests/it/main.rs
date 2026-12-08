//! The crate's integration tests, one module per area, built as one test binary.

mod bridge;
mod env;
mod json_keys;
mod launch;
mod script;
#[cfg(target_os = "linux")]
mod ssh;
mod terminal;

use std::time::{Duration, Instant};

/// The longest a test waits for something it expects; it only bounds a failing test.
const LIMIT: Duration = Duration::from_secs(10);

/// How often a test looks again for a process.
const POLL: Duration = Duration::from_millis(5);

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !check() {
        assert!(Instant::now() < deadline, "{what} within {LIMIT:?}");
        tokio::time::sleep(POLL).await;
    }
}

/// Whether a process with exactly the command line `command` runs; exited processes that are not
/// reaped yet have no command line.
fn runs(command: &str) -> bool {
    let listing = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "args="])
        .output()
        .expect("list the processes");
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .any(|line| line.trim() == command)
}
