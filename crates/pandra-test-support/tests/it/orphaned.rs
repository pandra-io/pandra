//! A fake harness whose standard output nobody reads any more ends its wait by itself, as when
//! the test that started it was killed: a run's harness lies outside the test's process group,
//! which a test runner signals, so nothing else would end a wait that never comes.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use pandra_test_support::{HarnessFixture, Scenario, Step, TempDir};

/// Longer than any wait for a fake that ends by itself, so a fake that does not end fails.
const BOUND: Duration = Duration::from_secs(10);

#[test]
fn a_wait_ends_once_nobody_reads_the_output() {
    let rows = [
        ("WaitFile", Step::WaitFile("never".to_owned())),
        (
            "WaitUnread",
            Step::WaitUnread {
                bytes: 1,
                ack: "unread.ack".to_owned(),
            },
        ),
        ("WaitSignal", Step::WaitSignal),
    ];
    for (name, step) in rows {
        let dir = TempDir::new();
        HarnessFixture::install(
            dir.path(),
            &Scenario {
                version: "2.1.285 (Claude Code)".to_owned(),
                steps: vec![step],
            },
        );
        let mut child = Command::new(dir.path().join("claude"))
            .arg("-p")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the fake harness");
        // The input stays open, so only the output's reader is gone.
        let _stdin = child.stdin.take();
        drop(child.stdout.take());

        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("look at the fake harness") {
                break status;
            }
            if start.elapsed() > BOUND {
                child.kill().expect("kill the fake harness");
                child.wait().expect("reap the fake harness");
                panic!("{name}: the fake harness still waits after {BOUND:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let out = child.wait_with_output().expect("the fake harness's errors");
        assert_eq!(
            (status.code(), String::from_utf8_lossy(&out.stderr).as_ref()),
            (
                Some(97),
                "pandra-fake-harness: nobody reads standard output any more\n"
            ),
            "{name}"
        );
    }
}
