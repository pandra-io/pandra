//! The dry run: a plan with every value and its origin, the problems a run would stop on, and
//! nothing started or asked, and nothing written beyond what a run's fetch keeps.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::runs::request;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{Context, ContextOptions, InitRequest, init};
use pandra_protocol::InteractionMode;
use pandra_test_support::{HarnessFixture, Scenario, TempDir, hermetic_env, workspace_bin};

mod added;
mod fetch;
mod plan;
mod profile;
mod resume;
mod servers;
mod side_effects;
mod workspace;

pub(crate) use fetch::claude_code_request;

/// A project `reviewer` with the fake harness on `PATH` and a configuration file of its own.
struct Fixture {
    temp: TempDir,
    cx: Context,
    harness: HarnessFixture,
}

impl Fixture {
    async fn new(config: &str) -> Self {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness =
            HarnessFixture::install(&bin, &Scenario::answer("ok").with_effort(Some("high")));
        let project = temp.path().join("reviewer");
        fs::create_dir(&project).expect("create the project directory");
        let file = temp.path().join("config.toml");
        fs::write(&file, config).expect("write the configuration");
        let cx = ContextBuilder::new(project)
            .vars(hermetic_env(temp.path()))
            .var("PATH", bin)
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                config_file: Some(file),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set");
        init(&cx, InitRequest::default()).await.expect("init");
        Self { temp, cx, harness }
    }

    fn data_dir(&self) -> &Path {
        self.cx.dirs().data_dir()
    }

    /// A context like the fixture's own, with `extra` added to its environment.
    fn cx_with(&self, extra: Vec<(OsString, OsString)>) -> Context {
        self.cx_at(self.temp.path().join("reviewer"), extra)
    }

    /// A context like the fixture's own, in `current_dir`.
    fn cx_at(&self, current_dir: PathBuf, extra: Vec<(OsString, OsString)>) -> Context {
        ContextBuilder::new(current_dir)
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.temp.path().join("bin"))
            .vars(extra)
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                config_file: Some(self.temp.path().join("config.toml")),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
    }
}

/// A default target `w` with a credential read by `command`.
fn config(command: &str, base: &str) -> String {
    format!(
        r#"[defaults]
target = "w"

[targets.w]
harness = "claude-code"
model = "m"
effort = "high"
args = ["--add-dir", "/x"]
env.ANTHROPIC_API_KEY = {{ secret = "k" }}
env.GW = "g"
env.ANTHROPIC_BASE_URL = "{base}"

[secrets.k]
command = "{command}"
"#
    )
}

fn resume_request(session: &str) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_owned()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

/// The directories under `dir`, relative to it, sorted.
fn tree(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(next) = pending.pop() {
        let Ok(read) = fs::read_dir(&next) else {
            continue;
        };
        for entry in read {
            let path = entry.expect("an entry").path();
            if path.is_dir() && !path.is_symlink() {
                found.push(path.strip_prefix(dir).expect("below").display().to_string());
                pending.push(path);
            }
        }
    }
    found.sort();
    found
}
