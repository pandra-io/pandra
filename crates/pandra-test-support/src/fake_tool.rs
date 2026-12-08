//! The fake tool: one program that plays fnox, `security`, `op`, and `bw` in tests. It keeps no
//! state, records each call, and answers from its scenario.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

use serde::{Deserialize, Serialize};

use crate::bins::workspace_bin;
use crate::fake_harness::{RECORD_SUFFIX, SCENARIO_SUFFIX};
use crate::harness_fixture::{link_binary, run_once};

/// What the fake tool answers. The file is `<program path>.scenario.json`; records go to
/// `<program path>.record.jsonl`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolScenario {
    /// The answers, tried in order; the first that matches is given.
    pub answers: Vec<ToolAnswer>,
    /// A file the tool reads at each call, recorded as [`ToolCall::observed`], for a test of what
    /// another write had done when the tool ran.
    #[serde(default)]
    pub observe: Option<PathBuf>,
}

/// One answer of the fake tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolAnswer {
    /// Matched as a prefix of the arguments, after fnox's global flags `-c FILE`,
    /// `--non-interactive`, and `--no-daemon` when present.
    pub args: Vec<String>,
    /// What the tool prints on standard output.
    pub stdout: String,
    /// What the tool prints on standard error.
    pub stderr: String,
    /// The tool's exit code.
    pub exit: i32,
    /// When set, the answer matches only when the standard input contains this text.
    #[serde(default)]
    pub stdin_contains: Option<String>,
}

impl ToolAnswer {
    /// An answer to `args` that prints `stdout` and exits 0.
    pub fn ok(args: &[&str], stdout: &str) -> Self {
        Self {
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            stdout: stdout.to_owned(),
            stderr: String::new(),
            exit: 0,
            stdin_contains: None,
        }
    }

    /// An answer to `args` that prints `stderr` and exits with `exit`.
    pub fn fail(args: &[&str], stderr: &str, exit: i32) -> Self {
        Self {
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            stdout: String::new(),
            stderr: stderr.to_owned(),
            exit,
            stdin_contains: None,
        }
    }

    /// This answer, given only when the standard input contains `text`, such as the account
    /// `security -i` reads there.
    #[must_use]
    pub fn when_stdin_contains(self, text: &str) -> Self {
        Self {
            stdin_contains: Some(text.to_owned()),
            ..self
        }
    }
}

impl ToolScenario {
    /// A scenario of the given answers.
    pub fn new(answers: impl IntoIterator<Item = ToolAnswer>) -> Self {
        Self {
            answers: answers.into_iter().collect(),
            observe: None,
        }
    }
}

/// What one start of the fake tool received.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// The arguments, the program's path first.
    pub argv: Vec<String>,
    /// The working directory.
    pub cwd: PathBuf,
    /// The environment.
    pub env: BTreeMap<String, String>,
    /// Standard input, read to its end.
    pub stdin: String,
    /// The contents of the file after `-c`, recorded before the caller removes its directory.
    pub config: Option<String>,
    /// The contents of the scenario's [`ToolScenario::observe`] file, when it could be read.
    #[serde(default)]
    pub observed: Option<String>,
}

/// The fake tool installed under one name in a directory.
#[derive(Debug)]
pub struct FakeTool {
    /// The installed program.
    pub path: PathBuf,
}

impl FakeTool {
    /// Installs the fake tool into `dir` as `name`, linked as
    /// [`HarnessFixture::install`](crate::HarnessFixture::install) links the fake harness, and
    /// writes `scenario` beside it. Several names in one directory keep their own scenarios and
    /// records.
    ///
    /// # Panics
    ///
    /// When the files cannot be written or the fake tool binary is missing.
    pub fn install(dir: &Path, name: &str, scenario: &ToolScenario) -> FakeTool {
        static RAN: Once = Once::new();
        let path = dir.join(name);
        let binary = workspace_bin("pandra-fake-tool");
        run_once(&RAN, &binary);
        link_binary(&binary, &path);
        let tool = FakeTool { path };
        tool.set_scenario(scenario);
        tool
    }

    /// Replaces the scenario, for a test whose next call needs another answer.
    ///
    /// # Panics
    ///
    /// When the scenario cannot be written.
    pub fn set_scenario(&self, scenario: &ToolScenario) {
        let bytes = serde_json::to_vec(scenario).expect("a scenario is JSON");
        fs::write(suffixed(&self.path, SCENARIO_SUFFIX), bytes).expect("write the scenario");
    }

    /// What each start received, oldest first.
    ///
    /// # Panics
    ///
    /// When the record file exists but cannot be read or parsed.
    pub fn calls(&self) -> Vec<ToolCall> {
        let path = suffixed(&self.path, RECORD_SUFFIX);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("read {}: {error}", path.display()),
        };
        text.lines()
            .map(|line| serde_json::from_str(line).expect("the fake tool writes valid records"))
            .collect()
    }
}

/// `path` with `suffix` appended to its file name.
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}
