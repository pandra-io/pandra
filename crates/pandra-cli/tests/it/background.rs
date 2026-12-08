//! Black-box tests of a headless run on Claude Code that waits for the agent's background work:
//! the progress line on a terminal as standard error while it waits, and SIGINT to `pandra`
//! during the wait.

use std::fs;
use std::io::Read as _;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use pandra_test_support::{Scenario, background_tasks, local_bash};
use rustix::process::Signal;

use crate::common::text;
use crate::detach::terminal::open_terminal;
use crate::runs::{PATIENCE, RunFixture, signal};

/// What the progress line says while the run waits.
const WAITING: &str = "waiting for background work";

#[test]
fn with_stderr_on_a_terminal_the_wait_shows_its_line_until_sigint() {
    // The background command never ends, so the run waits until the SIGINT this test sends.
    let scenario = Scenario::background(
        &[background_tasks(&[local_bash("b", None)])],
        "NONE",
        Vec::new(),
    );
    let fixture = RunFixture::new(&scenario);
    let (emulator, own_end, _) = open_terminal();
    let (sender, shown) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut emulator = fs::File::from(emulator);
        let mut buffer = [0; 4096];
        // The read fails once every program has closed the terminal.
        while let Ok(read @ 1..) = emulator.read(&mut buffer) {
            if sender.send(buffer[..read].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut command = fixture.command(["run", ".", "--headless", "--prompt", "hi"]);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(own_end)
        .spawn()
        .expect("start pandra");
    drop(command);

    let deadline = Instant::now() + PATIENCE;
    let mut terminal = Vec::new();
    while !String::from_utf8_lossy(&terminal).contains(WAITING) {
        let left = deadline.saturating_duration_since(Instant::now());
        match shown.recv_timeout(left) {
            Ok(chunk) => terminal.extend(chunk),
            Err(_) => break,
        }
    }
    signal(&child, Signal::INT);
    let out = child.wait_with_output().expect("wait for pandra");
    reader.join().expect("the terminal's reader");

    let terminal = String::from_utf8_lossy(&terminal);
    assert!(terminal.contains(WAITING), "{terminal}");
    assert_eq!(out.status.code(), Some(130), "{terminal}");
    assert_eq!(text(&out.stdout), "");
}
