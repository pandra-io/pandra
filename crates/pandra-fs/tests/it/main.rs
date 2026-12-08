//! The crate's integration tests, one module per area, built as one test binary.

mod blob;
mod lock;
mod planted;
mod private_dirs;
mod read;
mod remove;
mod walk;

use std::path::Path;
use std::process::Command;

/// Makes a FIFO at `path` with the command, since rustix offers no FIFO call on macOS.
fn mkfifo(path: &Path) {
    let status = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
}
