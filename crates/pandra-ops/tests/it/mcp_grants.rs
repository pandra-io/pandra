//! MCP configurations in runs: the comparison with the allowed-server record before any secret is
//! read, what a run asks or fails with, the method switches and replacements it applies, and how
//! secret values reach servers, with the fake harness on `PATH`.

use crate::common::Recorder;
use crate::common::config::ConfigFixture;
use crate::common::runs;
use crate::scripted_prompter;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pandra_ops::{
    Context, ContextOptions, Interaction, LockfileMode, PromptChoice, RunOutcome, RunRequest,
    run_in,
};
use pandra_protocol::{ErrorObject, Event, IssueCode, SessionId};
use pandra_state::{McpUse, Sessions};
use pandra_test_support::{
    FakeRegistry, HarnessFixture, PlainServer, RegistryScenario, Scenario, ScenarioEntry,
    slack_server, workspace_bin,
};
use scripted_prompter::ScriptedPrompter;
use serde_json::{Value, json};

mod bundled;
mod changed;
mod methods;
mod recorded;

const ANSWER: &str = "Done.";

/// The value of the logical secret `slack-token`, which its command prints from two pieces so
/// the configuration file never holds it.
const TOKEN: &str = "tok-5e1d9a";

/// The first piece of [`TOKEN`].
const TOKEN_PREFIX: &str = "tok";

/// A project `reviewer` whose servers the test appends, the fake harness on `PATH`, the fake MCP
/// Registry serving the slack entry, and a home of its own.
struct Fixture {
    base: ConfigFixture,
    cx: Context,
    events: Arc<Recorder>,
    harness: HarnessFixture,
    registry: PlainServer,
    scenario: Arc<Mutex<RegistryScenario>>,
}

/// How a fixture's context asks.
enum Asking {
    No,
    Answers(Arc<ScriptedPrompter>),
}

impl Fixture {
    async fn new(scenario: &Scenario, asking: Asking, extra: &[(&str, &str)]) -> Self {
        let base = ConfigFixture::new("reviewer");
        let bin = base.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = HarnessFixture::install(&bin, scenario);
        let events = Arc::new(Recorder::default());
        let interaction = match asking {
            Asking::No => Interaction::NonInteractive,
            Asking::Answers(_) => Interaction::Terminal,
        };
        let mut cx = base
            .cx_builder(base.project())
            .var("PATH", bin)
            .vars(extra.iter().copied())
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                interaction,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&events));
        if let Asking::Answers(prompter) = asking {
            cx = cx.with_prompter(prompter);
        }
        base.init_project(&cx, "").await;
        let scenario: Arc<Mutex<RegistryScenario>> = Arc::default();
        let served = Arc::clone(&scenario);
        let registry = PlainServer::start(move |request| {
            let scenario = served.lock().expect("not poisoned").clone();
            FakeRegistry::new(scenario).handler()(request)
        });
        let fixture = Self {
            base,
            cx,
            events,
            harness,
            registry,
            scenario,
        };
        fixture.serve(slack_server("1.0.0"));
        fixture
    }

    fn path(&self) -> &Path {
        self.base.path()
    }

    /// Makes the registry serve `server` as the newest `com.slack/slack-mcp`.
    fn serve(&self, server: Value) {
        self.scenario.lock().expect("not poisoned").entries = vec![ScenarioEntry {
            name: "com.slack/slack-mcp".to_owned(),
            version: server["version"].as_str().expect("a version").to_owned(),
            status: "active",
            is_latest: true,
            server,
        }];
    }

    /// The slack entry as the project's server `slack`, with `extra` lines in its table.
    fn with_slack(&self, extra: &str) {
        self.append(&format!(
            "\n[mcp-servers.slack]\nregistry = \"com.slack/slack-mcp\"\nregistry-url = \"{}\"\n{extra}\n",
            self.registry.url("")
        ));
    }

    /// Appends `tables` to the project's `pandra.toml`.
    fn append(&self, tables: &str) {
        self.base.append_definition(tables);
    }

    fn project(&self) -> PathBuf {
        self.base.project()
    }

    /// The host and port the fake registry listens on, as a server's identity names it.
    fn registry_host(&self) -> String {
        self.registry.url("").replace("http://", "")
    }

    /// The project's configuration identity: its canonical path.
    fn identity(&self) -> String {
        self.base.project_identity()
    }

    fn write_config(&self, text: &str) {
        self.base.write_config(text);
    }

    fn config(&self) -> String {
        self.base.text()
    }

    /// A file the `slack-token` command appends to each time it runs.
    fn marker(&self) -> PathBuf {
        self.path().join("read-marker")
    }

    fn secret_was_read(&self) -> bool {
        self.marker().exists()
    }

    /// `[secrets.slack-token]` as a command that leaves a marker, `[mcp.<name>]` with `mcp`'s
    /// lines, and the agent's assignment of `slack` to it.
    fn slack_config(&self, name: &str, mcp: &str) -> String {
        format!(
            "[secrets.slack-token]\ncommand = \"echo read >> '{}'; printf '%s%s' {TOKEN_PREFIX} -5e1d9a\"\n\n[mcp.{name}]\n{mcp}\n\n[agents.\"{}\"]\nmcp.slack = \"{name}\"\n",
            self.marker().display(),
            self.identity()
        )
    }

    /// The record of `slack` with `body`.
    fn record(&self, body: &str) -> String {
        format!("\n[allowed-servers.\"{}\".slack]\n{body}", self.identity())
    }

    async fn run(&self) -> RunOutcome {
        run_in(&self.cx, request(), self.path()).await
    }

    fn error(&self) -> ErrorObject {
        self.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .find_map(|event| match event {
                Event::Error(error) => Some(error.clone()),
                _ => None,
            })
            .expect("an error event")
    }

    fn notices(&self) -> Vec<Vec<String>> {
        self.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .filter_map(|event| match event {
                Event::Notice(lines) => Some(lines.clone()),
                _ => None,
            })
            .collect()
    }

    fn errors(&self) -> Vec<ErrorObject> {
        self.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .filter_map(|event| match event {
                Event::Error(error) => Some(error.clone()),
                _ => None,
            })
            .collect()
    }

    /// The `mcp.json` the fake harness recorded.
    fn mcp_json(&self) -> Value {
        serde_json::from_slice(
            &fs::read(self.path().join("bin/mcp.json")).expect("the recorded mcp.json"),
        )
        .expect("JSON")
    }

    fn started(&self) -> bool {
        self.harness
            .invocations()
            .iter()
            .any(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
    }

    fn mcp_use(&self, outcome: &RunOutcome) -> std::collections::BTreeMap<String, McpUse> {
        let sessions = Sessions::open(self.cx.dirs()).expect("open the sessions");
        let session: SessionId = outcome.result.session_id.expect("a session");
        let record = sessions
            .read(&session)
            .expect("readable")
            .expect("the record");
        sessions
            .read_run(&record.runs[0].run_id)
            .expect("readable")
            .expect("the run record")
            .effective
            .mcp_configurations
    }

    /// A fake runner or program called `name` on `PATH`.
    fn program(&self, name: &str) -> PathBuf {
        let path = self.path().join("bin").join(name);
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write the program");
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("make it executable");
        path
    }
}

fn request() -> RunRequest {
    RunRequest {
        prompt: PromptChoice::Text("Notify.".to_owned()),
        lockfile: LockfileMode::Update,
        ..runs::request()
    }
}

/// An answering run that reports `servers` connected and records its `mcp.json`.
fn connected(servers: &[&str]) -> Scenario {
    Scenario::answer(ANSWER)
        .with_mcp_status(vec![
            servers
                .iter()
                .map(|name| json!({"name": name, "status": "connected"}))
                .collect(),
        ])
        .recording_file("--mcp-config", "mcp.json")
}

/// The slack configuration of the spec's example.
const SLACK_WORK: &str =
    "inputs.token = { secret = \"slack-token\" }\ninputs.tenant-id = \"T0123\"";

/// The record of the slack configuration of the spec's example.
const SLACK_RECORD: &str = "inputs = { tenant-id = { value = \"T0123\" }, token = { secret = \"slack-token\" } }\nurl = \"https://mcp.slack.com/mcp\"\n";

fn codes(error: &ErrorObject) -> Vec<IssueCode> {
    error.issues.iter().map(|issue| issue.code).collect()
}

/// The slack entry with an npm package beside its remote, whose `SLACK_TOKEN` takes the token.
fn slack_with_package() -> Value {
    let mut server = slack_server("1.1.0");
    server["packages"] = json!([{
        "registryType": "npm",
        "identifier": "@acme/slack-mcp",
        "version": "2.1.0",
        "transport": {"type": "stdio"},
        "environmentVariables": [{
            "name": "SLACK_TOKEN",
            "value": "{token}",
            "variables": {"token": {"isRequired": true, "isSecret": true}}
        }]
    }]);
    server
}
