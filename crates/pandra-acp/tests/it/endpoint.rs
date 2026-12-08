//! The endpoint over in-memory pipes, driven by a scripted client against the fake harness.
//! Every line the endpoint writes is checked against the ACP schema as it is read.

mod sessions;
mod shutdown;
mod turns;
#[cfg(target_os = "linux")]
mod vm;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pandra_fs::Clock;
use pandra_ops::session::remove_session_in;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Context, EndpointRequest, Force, InitRequest, LockfileMode, init, resolve_endpoint_in,
};
use pandra_protocol::{HarnessKind, PermissionMode, SessionId, SessionState};
use pandra_state::Sessions;
use pandra_test_support::{
    AcpClient, HarnessFixture, Invocation, PROMPT_ACK, Scenario, Step, TempDir, hermetic_env,
    workspace_bin,
};
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use tokio::io::duplex;

/// How long a test waits for a file the fake harness writes; it only bounds a failing test.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_hours(498_408)
    }
}

/// A project `reviewer` made by `pandra init`, a home, and the fake harness on `PATH`.
struct Fixture {
    temp: TempDir,
    harness: HarnessFixture,
}

impl Fixture {
    async fn new(scenario: &Scenario) -> Self {
        Self::installed_as("claude", scenario).await
    }

    /// The fixture with the fake harness installed as `program`.
    async fn installed_as(program: &str, scenario: &Scenario) -> Self {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = HarnessFixture::install_as(&bin, program, scenario);
        fs::create_dir(temp.path().join("reviewer")).expect("create the project");
        fs::create_dir(temp.path().join("work")).expect("create the client's directory");
        let fixture = Self { temp, harness };
        init(&fixture.context(), InitRequest::default())
            .await
            .expect("init");
        fixture
    }

    fn context(&self) -> Context {
        self.context_in("reviewer")
    }

    /// The context of a command run in the project `dir`.
    fn context_in(&self, dir: &str) -> Context {
        self.context_with(dir, pandra_ops::ContextOptions::default())
    }

    /// [`Self::context_in`] with `options`.
    fn context_with(&self, dir: &str, options: pandra_ops::ContextOptions) -> Context {
        let root = self.temp.path();
        ContextBuilder::new(root.join(dir))
            .vars(hermetic_env(root))
            .var("PATH", root.join("bin"))
            .pandra_bin(workspace_bin("pandra"))
            .clock(Arc::new(FixedClock))
            .options(options)
            .build()
            .expect("HOME is set")
    }

    /// The directory the client works in.
    fn work(&self) -> PathBuf {
        self.temp.path().join("work")
    }

    fn work_text(&self) -> String {
        self.work().to_str().expect("UTF-8").to_owned()
    }

    /// Appends `tables` to the project's definition.
    fn define(&self, tables: &str) {
        let definition = self.temp.path().join("reviewer/pandra.toml");
        let mut text = fs::read_to_string(&definition).expect("read the definition");
        text.push_str(tables);
        fs::write(&definition, text).expect("write the definition");
    }

    /// Writes the configuration file.
    fn configure(&self, text: &str) {
        let dir = self.temp.path().join("home/.config/pandra");
        fs::create_dir_all(&dir).expect("create the configuration directory");
        fs::write(dir.join("config.toml"), text).expect("write the configuration");
    }

    /// The starts of the fake harness for a conversation, not for its version.
    fn conversations(&self) -> Vec<Invocation> {
        self.harness
            .invocations()
            .into_iter()
            .filter(|invocation| invocation.argv.len() > 2)
            .collect()
    }

    /// Waits until the fake harness wrote `file`, an acknowledgement its scenario names.
    async fn acknowledged(&self, file: &str) {
        let path = self.harness.path_dir().join(file);
        tokio::time::timeout(PATIENCE, async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("acknowledged in time");
    }

    /// The record of `session`.
    fn record(&self, session: &str) -> pandra_state::SessionRecord {
        let id: SessionId = session.parse().expect("a session ID");
        Sessions::open(self.context().dirs())
            .expect("open the sessions")
            .read(&id)
            .expect("a readable record")
            .expect("a record")
    }
}

/// The endpoint's options: none but the agent, on the harness `harness` when given, in `bypass`
/// for Pi, which has no `auto`.
fn request(harness: Option<HarnessKind>) -> EndpointRequest {
    let permission = if harness == Some(HarnessKind::Pi) {
        Some(PermissionMode::Bypass)
    } else {
        None
    };
    EndpointRequest {
        reference: ".".to_owned(),
        target: None,
        harness,
        provider: None,
        lockfile: LockfileMode::Frozen,
        options: pandra_ops::RunOptions {
            permission,
            ..pandra_ops::RunOptions::default()
        },
    }
}

/// Serves the fixture's agent to a scripted client while `script` runs with it; the client's
/// input closes when the script returns, and the endpoint must then end.
async fn serving<F, T>(f: &Fixture, harness: Option<HarnessKind>, script: F) -> T
where
    F: AsyncFnOnce(&mut AcpClient) -> T,
{
    serving_in(f, f.context(), harness, script).await
}

/// [`serving`] with the context `cx`.
async fn serving_in<F, T>(f: &Fixture, cx: Context, harness: Option<HarnessKind>, script: F) -> T
where
    F: AsyncFnOnce(&mut AcpClient) -> T,
{
    serving_request(f, cx, request(harness), script).await
}

/// [`serving_in`] with the endpoint's options `endpoint`.
async fn serving_request<F, T>(f: &Fixture, cx: Context, endpoint: EndpointRequest, script: F) -> T
where
    F: AsyncFnOnce(&mut AcpClient) -> T,
{
    let endpoint = resolve_endpoint_in(&cx, endpoint, f.temp.path())
        .await
        .expect("the endpoint resolves its agent");
    let (client_write, endpoint_read) = duplex(1 << 20);
    let (endpoint_write, client_read) = duplex(1 << 20);
    let mut client = AcpClient::over(client_read, client_write);
    let served = pandra_acp::serve(&cx, endpoint, endpoint_read, endpoint_write);
    let scripted = async {
        let result = script(&mut client).await;
        client.close_input().await;
        // Everything the endpoint writes until its output ends is still checked.
        while client.next().await.is_some() {}
        result
    };
    let ((), result) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(served, scripted)
    })
    .await
    .expect("the endpoint ends once its input does");
    result
}

/// What a client offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offers {
    /// Nothing but the basics.
    Nothing,
    /// Forms (`elicitation.form`).
    Forms,
}

/// Initializes the connection with what the client `offers`.
async fn initialize(client: &mut AcpClient, offers: Offers) {
    let capabilities = match offers {
        Offers::Forms => json!({"elicitation": {"form": {}}}),
        Offers::Nothing => json!({}),
    };
    let id = client
        .request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": capabilities}),
        )
        .await;
    let (_, answer) = client.until_response(&id).await;
    assert_eq!(answer["result"]["protocolVersion"], 1, "{answer}");
}

/// Opens a session in `cwd` and returns its ID.
async fn new_session(client: &mut AcpClient, cwd: &str) -> String {
    let id = client
        .request("session/new", json!({"cwd": cwd, "mcpServers": []}))
        .await;
    let (_, answer) = client.until_response(&id).await;
    answer["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("a session: {answer}"))
        .to_owned()
}

/// Sends the prompt `text` to `session` and returns the request's ID.
async fn send_prompt(client: &mut AcpClient, session: &str, text: &str) -> Value {
    client
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        )
        .await
}

fn stop_reason(answer: &Value) -> &str {
    answer["result"]["stopReason"]
        .as_str()
        .unwrap_or_else(|| panic!("a stop reason: {answer}"))
}

/// The prompts a harness invocation read, by their text.
fn prompts(invocation: &Invocation) -> Vec<String> {
    invocation
        .stdin
        .iter()
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).ok()?;
            (line["type"] == "user").then(|| line["message"]["content"].to_string())
        })
        .collect()
}

/// The steps of [`Scenario::answer`] up to the report that the turn started, then `tail`.
fn after_prompt(tail: impl IntoIterator<Item = Step>) -> Scenario {
    let mut scenario = Scenario::answer("unused");
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["subtype"] == "init"))
        .expect("the turn starts");
    scenario.steps.truncate(started + 1);
    scenario.steps.extend(tail);
    scenario
}

/// The steps of [`Scenario::answer`] after the turn started.
fn answered(text: &str) -> Vec<Step> {
    let scenario = Scenario::answer(text);
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["subtype"] == "init"))
        .expect("the turn starts");
    scenario.steps[started + 1..].to_vec()
}
