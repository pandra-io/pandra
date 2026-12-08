//! Which harness installation a run, a resume, a dry run, and `agent list` select, and what each
//! does when the selection finds none. Every context points harness downloads at a fake release
//! bucket, so "no request" is that bucket's empty log and a regression never reaches the real one.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{Context, ContextOptions, InitRequest, RunOutcome, RunRequest, init, run_in};
use pandra_protocol::{ErrorObject, Event, HarnessKind, InteractionMode, SessionId};
use pandra_test_support::{
    FakeRelease, FakeReleaseServer, HarnessFixture, Scenario, TempDir, hermetic_env, workspace_bin,
};

use crate::common::Recorder;
use crate::common::runs::request;

mod download;
mod next_command;
mod readiness;
mod selection;

/// A project `reviewer`, a home, an empty `bin` for `PATH`, a configuration file, and a fake
/// release bucket.
struct Fixture {
    temp: TempDir,
    server: FakeReleaseServer,
    events: Arc<Recorder>,
}

impl Fixture {
    async fn new() -> Self {
        let temp = TempDir::new();
        fs::create_dir(temp.path().join("bin")).expect("create bin");
        fs::create_dir(temp.path().join("reviewer")).expect("create the project");
        fs::write(temp.path().join("config.toml"), "").expect("write the configuration");
        let server = FakeReleaseServer::start(
            "2.1.311",
            vec![FakeRelease::everywhere(
                "2.1.311",
                FakeReleaseServer::script_binary("2.1.311"),
            )],
        );
        let fixture = Self {
            temp,
            server,
            events: Arc::default(),
        };
        init(
            &fixture.cx(ContextOptions::default()),
            InitRequest::default(),
        )
        .await
        .expect("init");
        fixture
    }

    fn cx(&self, options: ContextOptions) -> Context {
        self.cx_in(self.temp.path().join("reviewer"), options)
    }

    /// A context whose current directory is `current_dir`.
    fn cx_in(&self, current_dir: PathBuf, options: ContextOptions) -> Context {
        ContextBuilder::new(current_dir)
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.temp.path().join("bin"))
            .var("SSL_CERT_FILE", self.server.ca_file())
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                config_file: Some(self.temp.path().join("config.toml")),
                harness_releases_base: Some(self.server.base_url()),
                ..options
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&self.events))
    }

    fn home(&self) -> PathBuf {
        self.temp.path().join("home")
    }

    /// A copy of the project `reviewer` as it is now in `temp/to`, whose build is the same
    /// package, so a second local name can hold its digest.
    fn copy_project(&self, to: &str) -> PathBuf {
        let from = self.temp.path().join("reviewer");
        let dir = self.temp.path().join(to);
        fs::create_dir(&dir).expect("create the copy");
        for file in ["pandra.toml", "instructions.md"] {
            fs::copy(from.join(file), dir.join(file)).expect("copy the project");
        }
        dir
    }

    fn config(&self, text: &str) {
        fs::write(self.temp.path().join("config.toml"), text).expect("write the configuration");
    }

    fn pin(&self, version: &str) {
        self.config(&format!(
            "[harnesses.claude-code]\nversion = \"{version}\"\n"
        ));
    }

    /// The fake harness as a hand-made managed harness of `version`.
    fn managed(&self, version: &str, scenario: &Scenario) -> HarnessFixture {
        let dir = self
            .home()
            .join(".local/share/pandra/harnesses/claude-code")
            .join(version);
        fs::create_dir_all(&dir).expect("create the version directory");
        HarnessFixture::install_managed(&dir, scenario)
    }

    fn on_path(&self, scenario: &Scenario) -> HarnessFixture {
        HarnessFixture::install(&self.temp.path().join("bin"), scenario)
    }

    async fn run(&self, cx: &Context) -> RunOutcome {
        run_in(cx, request(), self.temp.path()).await
    }

    /// The last error a failed run reported.
    fn last_error(&self) -> ErrorObject {
        self.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::Error(error) => Some(error.clone()),
                _ => None,
            })
            .expect("an error event")
    }

    fn no_requests(&self) {
        assert_eq!(self.server.requests(), Vec::<String>::new(), "no request");
    }
}

/// A run that selects Claude Code with `--harness`, so a missing installation is offered.
fn on_claude_code() -> RunRequest {
    RunRequest {
        harness: Some(HarnessKind::ClaudeCode),
        ..request()
    }
}

fn resume_request(session: SessionId) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

fn scenario(version: &str) -> Scenario {
    Scenario {
        version: format!("{version} (Claude Code)"),
        ..Scenario::answer("ok")
    }
}
