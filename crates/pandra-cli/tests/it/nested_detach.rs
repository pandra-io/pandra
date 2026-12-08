//! A nested `pandra run --detach` with the real binaries: the child's owner and the parent run's
//! owner see each other's end at once, even killed with SIGKILL, since neither's link descriptor
//! reaches a harness.

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pandra_fs::{Dirs, EnvVars};
use pandra_test_support::{PROMPT_ACK, SCENARIO_SUFFIX, Scenario, Step};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

use crate::common::text;
use crate::runs::{PATIENCE, RunFixture};

/// How long a process may take to see its link end and stop what it must.
const SEEN: Duration = Duration::from_secs(10);

/// A parent run whose turn does not end, and its run's ID.
struct Tree {
    fixture: RunFixture,
    parent: Child,
    parent_run: String,
    data: PathBuf,
}

impl Tree {
    /// A parent whose harness, and its child's, plays `scenario`.
    fn new(scenario: &Scenario) -> Self {
        let fixture = RunFixture::new(scenario);
        let root = fixture.sandbox.root.path();
        let data = Dirs::from_env(&EnvVars::from_vars([
            ("HOME".into(), root.join("home").into()),
            ("XDG_DATA_HOME".into(), root.join("data").into()),
        ]))
        .expect("HOME is set")
        .data_dir()
        .to_path_buf();
        let parent = fixture
            .command(["run", ".", "--prompt", "PARENT"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the parent");
        let mut tree = Self {
            fixture,
            parent,
            parent_run: String::new(),
            data,
        };
        let session = tree.until("the parent's session", |tree| {
            let sessions = tree.fixture.sessions();
            sessions
                .first()
                .and_then(|session| session["session_id"].as_str().map(str::to_owned))
        });
        tree.parent_run = tree.until("the parent's run", |tree| tree.last_run(&session));
        tree.took_prompt("the parent's harness");
        tree
    }

    /// Waits until a harness took its prompt, after which these scenarios read no more input, and
    /// removes the acknowledgement for the next start.
    fn took_prompt(&self, what: &str) {
        let ack = self.fixture.harness.path_dir().join(PROMPT_ACK);
        self.until(what, |_| ack.exists().then_some(()));
        fs::remove_file(ack).expect("remove the acknowledgement");
    }

    /// Starts the child under the parent with its harness playing `scenario`, and gives its
    /// session and run record once its harness took the prompt.
    fn child(&self, scenario: &Scenario) -> (String, Value) {
        let file = self
            .fixture
            .harness
            .path_dir()
            .join(format!("claude{SCENARIO_SUFFIX}"));
        fs::write(file, serde_json::to_vec(scenario).expect("JSON")).expect("the scenario");
        let out = self.fixture.pandra_with(
            ["run", ".", "--detach", "--prompt", "CHILD"],
            &[("PANDRA_RUN_ID", self.parent_run.as_str())],
        );
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let session = text(&out.stdout).trim().to_owned();
        self.took_prompt("the child's harness");
        let record = self.until("the child's launch", |tree| {
            let record = tree.run(&tree.last_run(&session)?)?;
            record["launch"].is_object().then_some(record)
        });
        (session, record)
    }

    /// The last run of `session`, once it has one.
    fn last_run(&self, session: &str) -> Option<String> {
        let record = read(
            self.data
                .join("sessions")
                .join(session)
                .join("session.json"),
        )?;
        let runs = record["runs"].as_array()?;
        runs.last()?["run_id"].as_str().map(str::to_owned)
    }

    /// The record of the run `run`, once it is written.
    fn run(&self, run: &str) -> Option<Value> {
        read(self.data.join("run").join(format!("{run}.json")))
    }

    /// Waits for `found` to give something, and fails after [`PATIENCE`].
    fn until<T>(&self, what: &str, found: impl Fn(&Self) -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(value) = found(self) {
                return value;
            }
            assert!(Instant::now() < deadline, "{what} did not come in time");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // Every harness the test started, whatever owner it outlived.
        for invocation in self.fixture.harness.invocations() {
            if let Some(pid) = Pid::from_raw(invocation.pid) {
                let _ = kill_process(pid, Signal::KILL);
            }
        }
        let _ = self.parent.kill();
        let _ = self.parent.wait();
    }
}

/// A record, once it can be read whole.
fn read(path: PathBuf) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The process ID in `field` of a run record.
fn pid(record: &Value, field: &str) -> Pid {
    let raw = record
        .pointer(field)
        .and_then(Value::as_i64)
        .and_then(|pid| i32::try_from(pid).ok())
        .unwrap_or_else(|| panic!("{field} in {record}"));
    Pid::from_raw(raw).expect("a process ID")
}

/// Whether the process `pid` runs, which a process that ended unreaped does not: `ps` reads it
/// on Linux and macOS alike.
fn running(pid: Pid) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.as_raw_nonzero().to_string()])
        .output()
        .expect("run ps");
    let state = String::from_utf8_lossy(&out.stdout);
    let state = state.trim();
    !state.is_empty() && !state.starts_with('Z')
}

/// Waits up to [`SEEN`] for the process `pid` to end, and says whether it did.
fn ends(pid: Pid) -> bool {
    let deadline = Instant::now() + SEEN;
    while running(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

/// A harness that reads no more input once it took the prompt and pauses past the test's own
/// end, so the end of its owner's pipes does not end it: only a signal does, and a link
/// descriptor it inherited stays open. A `WaitFile` would end once nobody reads its output.
fn waiting() -> Scenario {
    Scenario::claude_taking([Step::Pause { millis: 60_000 }])
}

#[test]
fn a_child_owner_killed_leaves_no_harness() {
    let tree = Tree::new(&waiting());
    let (_, record) = tree.child(&waiting());
    let harness = pid(&record, "/launch/pid");
    assert!(running(harness), "the child's harness runs");

    kill_process(pid(&record, "/owner_pid"), Signal::KILL).expect("kill the child's owner");

    assert!(
        ends(harness),
        "the parent's owner stops the child's harness"
    );
}

#[test]
fn a_parent_owner_killed_interrupts_its_child() {
    // The parent's harness outlives its killed owner, as a harness can.
    let mut tree = Tree::new(&waiting());
    let (session, record) = tree.child(&Scenario::slow_until_interrupt());
    let harness = pid(&record, "/launch/pid");
    assert!(running(harness), "the child's harness runs");

    tree.parent.kill().expect("kill the parent's owner");

    let child_run = record["id"].as_str().expect("the child's run").to_owned();
    let outcome = tree.until("the child's end", |tree| {
        let outcome = tree.run(&child_run)?["outcome"].as_str()?.to_owned();
        Some(outcome)
    });
    assert_eq!(outcome, "interrupted", "the child of session {session}");
    assert!(ends(harness), "the child's harness ends with its run");
}
