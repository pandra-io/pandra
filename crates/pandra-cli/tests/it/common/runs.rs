//! What the black-box tests of runs and sessions share: a project with the fake harness on
//! `PATH`, the session records `ps` shows, the event stream, and golden files.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use pandra_test_support::{HarnessFixture, Scenario, Step};
use rustix::process::{Pid, Signal};
use serde_json::Value;

use crate::common::{Sandbox, json, text};

/// The variable that makes [`assert_snapshot`] write the golden files instead of comparing.
const UPDATE_SNAPSHOTS: &str = "UPDATE_SNAPSHOTS";

/// What normalized text shows in place of a session's short ID; as long as the ID, so that tables
/// keep their columns.
pub(crate) const SESSION_ID: &str = "<session-id>";

/// How long a test waits for a process to get somewhere before it fails.
pub(crate) const PATIENCE: Duration = Duration::from_secs(20);

/// A sandbox with a project `reviewer`, made by `pandra init`, and the fake harness as `claude`
/// on the `PATH` of every command.
pub(crate) struct RunFixture {
    pub(crate) sandbox: Sandbox,
    pub(crate) project: PathBuf,
    pub(crate) harness: HarnessFixture,
    path: String,
}

impl RunFixture {
    pub(crate) fn new(scenario: &Scenario) -> Self {
        let sandbox = Sandbox::new();
        let project = sandbox.project("reviewer");
        let bin = sandbox.root.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = HarnessFixture::install(&bin, scenario);
        let path = bin
            .to_str()
            .expect("a UTF-8 temporary directory")
            .to_owned();
        let fixture = Self {
            sandbox,
            project,
            harness,
            path,
        };
        let out = fixture.pandra(["init"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        fixture
    }

    /// Makes the fake harness play `scenario` from its next start on.
    pub(crate) fn play(&self, scenario: &Scenario) {
        let path = self
            .harness
            .path_dir()
            .join(format!("claude{}", pandra_test_support::SCENARIO_SUFFIX));
        fs::write(path, serde_json::to_vec(scenario).expect("JSON")).expect("write the scenario");
    }

    /// Runs `pandra` in the project.
    pub(crate) fn pandra<I, S>(&self, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.pandra_with(args, &[])
    }

    /// Runs `pandra` in the project with `extra` in its environment.
    pub(crate) fn pandra_with<I, S>(&self, args: I, extra: &[(&str, &str)]) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut env = vec![("PATH", self.path.as_str())];
        env.extend_from_slice(extra);
        self.sandbox.pandra(&self.project, args, &env)
    }

    /// The command of `pandra` in the project, for a test that starts it itself.
    pub(crate) fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.sandbox
            .command(&self.project, args, &[("PATH", self.path.as_str())])
    }

    /// Starts `pandra` in the project in the background, with its output streams piped.
    pub(crate) fn spawn<I, S>(&self, args: I) -> Child
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start pandra")
    }

    /// Every session `pandra ps -a --json` lists, newest first.
    pub(crate) fn sessions(&self) -> Vec<Value> {
        let out = self.pandra(["ps", "-a", "--json"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        json(&out)["sessions"]
            .as_array()
            .expect("a list of sessions")
            .clone()
    }

    /// The full ID of the only session.
    pub(crate) fn session_id(&self) -> String {
        let sessions = self.sessions();
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        sessions[0]["session_id"]
            .as_str()
            .expect("an ID")
            .to_owned()
    }

    /// `text` with what differs between test runs replaced: the sessions' short IDs by
    /// [`SESSION_ID`] and the sandbox's directory by `<root>`.
    pub(crate) fn normalize(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for session in self.sessions() {
            let id = session["session_id"].as_str().expect("an ID");
            text = text.replace(&id[..SESSION_ID.len()], SESSION_ID);
        }
        let root = self.sandbox.root.path();
        // The binary sees the directory as the operating system resolves it, which on macOS
        // goes through a link.
        let resolved = fs::canonicalize(root).expect("resolve the sandbox");
        for spelling in [&resolved, root] {
            text = text.replace(spelling.to_str().expect("UTF-8"), "<root>");
        }
        text
    }
}

/// The lines of an event stream, each a JSON value.
pub(crate) fn stream(stdout: &[u8]) -> Vec<Value> {
    text(stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("each line is JSON"))
        .collect()
}

/// Puts `steps` before the first step of `scenario` that emits a line of type `kind`.
pub(crate) fn insert_before(
    scenario: &mut Scenario,
    kind: &str,
    steps: impl IntoIterator<Item = Step>,
) {
    let at = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == kind))
        .expect("the scenario emits that type");
    scenario.steps.splice(at..at, steps);
}

/// `scenario` recording first, in its record of the conversation as Claude Code keeps it, a Skill
/// call that loads `skill` at the RFC 3339 time `at`.
pub(crate) fn loading(mut scenario: Scenario, skill: &str, at: &str) -> Scenario {
    let call = serde_json::json!({
        "type": "assistant",
        "isSidechain": false,
        "timestamp": at,
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": format!("toolu_{skill}"), "name": "Skill", "input": {"skill": skill}}
        ]},
    });
    scenario.steps.insert(
        0,
        Step::AppendFile {
            path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl"
                .to_owned(),
            text: call.to_string(),
        },
    );
    scenario
}

/// Sends `signal` to the process `child`.
pub(crate) fn signal(child: &Child, signal: Signal) {
    let pid = Pid::from_raw(i32::try_from(child.id()).expect("a pid fits")).expect("a pid");
    rustix::process::kill_process(pid, signal).expect("send the signal");
}

/// Compares `actual` with the golden file `tests/snapshots/<name>`, or writes the file when
/// `UPDATE_SNAPSHOTS=1`.
pub(crate) fn assert_snapshot(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if env::var_os(UPDATE_SNAPSHOTS).is_some_and(|value| value == "1") {
        fs::write(&path, actual).expect("write the golden file");
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "read {}: {error}; {UPDATE_SNAPSHOTS}=1 writes it",
            path.display()
        )
    });
    assert_eq!(actual, expected, "{name} ({UPDATE_SNAPSHOTS}=1 updates it)");
}
