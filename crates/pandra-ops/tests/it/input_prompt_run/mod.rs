//! The questions a run asks on a terminal for required MCP inputs without a value: what they show,
//! that a source is read once, that nothing is written before the last answer or unless saving is
//! chosen, and what a saved answer writes, with the fake harness on `PATH`.

use crate::common::Recorder;
use crate::common::config::{ConfigFixture, start_single_server_registry};
use crate::common::runs;
use crate::scripted_prompter;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, resume_in};
use pandra_ops::{
    Answer, Context, ContextOptions, Interaction, LockfileMode, PromptChoice, Question, RunOutcome,
    RunRequest, TextCheck, run_in,
};
use pandra_protocol::{ErrorCode, ErrorObject, Event, InteractionMode, IssueCode, Outcome};
use pandra_secrets::SecretValue;
use pandra_test_support::{
    HarnessFixture, PlainServer, Scenario, assert_secret_absent, slack_server, workspace_bin,
};
use scripted_prompter::ScriptedPrompter;
use serde_json::{Value, json};

/// A secret value no file or record may hold.
const TOKEN: &str = "tok-91c3e7";

/// A project `reviewer` whose server `slack` is the spec's Slack entry from the fake registry,
/// the fake harness on `PATH`, and a home of its own.
struct Fixture {
    base: ConfigFixture,
    harness: HarnessFixture,
    registry: PlainServer,
    /// Whether the configuration file is named as `--config-file` names it.
    named_config: bool,
    /// The fake `security` that stands for the keychain, when there is one.
    keychain: Option<PathBuf>,
    /// Whether the run reads no configuration, as `--no-config` says.
    no_config: bool,
}

impl Fixture {
    async fn new(server: Value) -> Self {
        Self::reporting(server, "connected").await
    }

    /// As [`Self::new`], with the harness reporting `slack` as `status`.
    async fn reporting(server: Value, status: &str) -> Self {
        let base = ConfigFixture::new("reviewer");
        let bin = base.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let scenario = Scenario::answer("Done.")
            .with_mcp_status(vec![vec![json!({"name": "slack", "status": status})]])
            .recording_file("--mcp-config", "mcp.json");
        let harness = HarnessFixture::install(&bin, &scenario);
        let (_, registry) = start_single_server_registry(server);
        let fixture = Self {
            base,
            harness,
            registry,
            named_config: false,
            keychain: None,
            no_config: false,
        };
        let (cx, _) = fixture.cx(Interaction::NonInteractive, None, &[]);
        let tables = format!(
            "\n[mcp-servers.slack]\nregistry = \"com.slack/slack-mcp\"\nregistry-url = \"{}\"\nmethod = \"remote:https://mcp.slack.com/mcp\"\n",
            fixture.registry.url("")
        );
        fixture.base.init_project(&cx, &tables).await;
        fixture
    }

    fn path(&self) -> &Path {
        self.base.path()
    }

    fn project(&self) -> PathBuf {
        self.base.project()
    }

    fn config_path(&self) -> PathBuf {
        self.base.file()
    }

    fn write_config(&self, text: &str) {
        self.base.write_config(text);
    }

    fn config(&self) -> Option<String> {
        self.base.read_config()
    }

    /// A context in the project, asking `prompter` when there is one, with `vars` besides `HOME`
    /// and `PATH`, and the events it records.
    fn cx(
        &self,
        interaction: Interaction,
        prompter: Option<Arc<ScriptedPrompter>>,
        vars: &[(&str, &str)],
    ) -> (Context, Arc<Recorder>) {
        let events = Arc::new(Recorder::default());
        let mut cx = self
            .base
            .cx_builder(self.project())
            .var("PATH", self.path().join("bin"))
            .vars(vars.iter().copied())
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                interaction,
                config_file: self.named_config.then(|| self.config_path()),
                keychain_program: self.keychain.clone(),
                no_config: self.no_config,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&events));
        if let Some(prompter) = prompter {
            cx = cx.with_prompter(prompter);
        }
        (cx, events)
    }

    /// Runs on a terminal with `answers` and hidden `secrets`, and `vars`.
    async fn run_asking(
        &self,
        answers: Vec<Answer>,
        secrets: Vec<&str>,
        vars: &[(&str, &str)],
    ) -> (RunOutcome, Arc<ScriptedPrompter>, Arc<Recorder>) {
        let prompter = Arc::new(ScriptedPrompter::new(
            answers,
            secrets
                .into_iter()
                .map(|secret| SecretValue::new(secret.to_owned()))
                .collect(),
        ));
        let (cx, events) = self.cx(Interaction::Terminal, Some(Arc::clone(&prompter)), vars);
        let outcome = run_in(&cx, request(), self.path()).await;
        (outcome, prompter, events)
    }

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
}

fn request() -> RunRequest {
    RunRequest {
        prompt: PromptChoice::Text("Notify.".to_owned()),
        lockfile: LockfileMode::Update,
        ..runs::request()
    }
}

fn error(events: &Recorder) -> ErrorObject {
    events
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

fn select(index: usize) -> Answer {
    Answer::Selected(vec![index])
}

fn text(value: &str) -> Answer {
    Answer::Text(value.to_owned())
}

#[tokio::test]
async fn a_typed_secret_runs_for_this_run_only() {
    let f = Fixture::new(slack_server("1.0.0")).await;

    // tenant-id: empty, then a value, for this run only; token: typed, asked again while empty.
    let (outcome, prompter, events) = f
        .run_asking(
            vec![text(""), text("T0123"), select(0), select(0), select(0)],
            vec!["", TOKEN],
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let asked = prompter.asked();
    assert_eq!(
        asked[3],
        Question::Select {
            message: "token: How do you want to provide it?".to_owned(),
            header: Vec::new(),
            choices: ["Type or paste the value", "Give its source"]
                .map(|row| pandra_ops::Choice {
                    cells: vec![row.to_owned()]
                })
                .to_vec(),
            selection: pandra_ops::Selection::One,
            cuttable: vec![0],
            checked: vec![0],
            kept: 0,
        },
        "the token's first question continues under the server's heading"
    );
    let Question::Text { message, .. } = &asked[0] else {
        panic!("tenant-id's value: {asked:?}");
    };
    assert!(
        message.contains(&format!(
            "\n  Server:    com.slack/slack-mcp 1.0.0\n  Registry:  MCP Registry, {}\n  URL:       https://mcp.slack.com/mcp\n",
            f.registry_host()
        )),
        "the destination is named before the value is asked: {message}"
    );
    assert_eq!(
        prompter.secret_messages().len(),
        2,
        "asked again while empty"
    );
    let headers = &f.mcp_json()["mcpServers"]["slack"]["headers"];
    assert!(
        headers["Authorization"]
            .as_str()
            .is_some_and(|text| text.starts_with("pandra-ph-")),
        "a placeholder: {headers}"
    );
    assert_eq!(headers["X-Tenant"], "T0123");
    assert_eq!(f.config(), None, "nothing was saved");
    assert_secret_absent(&f.path().join("home"), TOKEN);

    // A resume asks again on a terminal, and fails without one.
    let session = outcome.result.session_id.expect("a session").to_string();
    let resume = || ResumeRequest {
        session: SessionChoice::Named(session.clone()),
        prompt: ResumePrompt::Text("Again.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    };
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);
    let outcome = resume_in(&cx, resume(), f.path()).await;
    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let codes: Vec<IssueCode> = error(&events)
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::InputMissing, IssueCode::InputMissing]);
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![text("T0123"), select(0), select(0), select(0)],
        vec![SecretValue::new(TOKEN.to_owned())],
    ));
    let (cx, events) = f.cx(Interaction::Terminal, Some(Arc::clone(&prompter)), &[]);
    let outcome = resume_in(&cx, resume(), f.path()).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(prompter.secret_messages().len(), 1, "asked again");
}

#[tokio::test]
async fn saved_answers_are_written_and_allow_the_next_run() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let marker = f.path().join("read-count");
    // The value in two pieces, so the saved command does not hold it.
    let command = format!(
        "echo read >> '{}'; printf '%s%s' tok -91c3e7",
        marker.display()
    );

    // tenant-id typed and saved; token from a command, read once, and saved.
    let (outcome, _, events) = f
        .run_asking(
            vec![
                text("T0123"),
                select(1),
                select(1),
                select(3),
                text(&command),
                select(0),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(
        fs::read_to_string(&marker).expect("the command ran"),
        "read\n",
        "read once"
    );
    let text = f.config().expect("saved");
    assert!(text.contains("[mcp.reviewer-slack]"), "{text}");
    assert!(text.contains("inputs.tenant-id = \"T0123\""), "{text}");
    assert!(
        text.contains("inputs.token = { secret = \"reviewer-slack-token\" }"),
        "{text}"
    );
    assert!(text.contains("[secrets.reviewer-slack-token]"), "{text}");
    assert!(text.contains("mcp.slack = \"reviewer-slack\""), "{text}");
    assert!(text.contains("[allowed-servers."), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
    let notices: Vec<Vec<String>> = events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .filter_map(|event| match event {
            Event::Notice(lines) => Some(lines.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0][0].starts_with("saved to "), "{notices:?}");
    // The lines name the allowed server's record as the file holds it.
    let file_lines: Vec<&str> = text.lines().collect();
    let record = file_lines
        .iter()
        .position(|line| line.starts_with("[allowed-servers."))
        .expect("the record's table");
    let shown: Vec<String> = file_lines[record..record + 3]
        .iter()
        .map(|line| format!("  {line}"))
        .collect();
    assert!(file_lines[record].ends_with(".slack]"), "{text}");
    assert!(file_lines[record + 1].starts_with("inputs = {"), "{text}");
    assert!(file_lines[record + 2].starts_with("url = "), "{text}");
    assert_eq!(notices[0][notices[0].len() - 3..], shown[..], "{notices:?}");

    // The next run, without a terminal, has its values and is allowed.
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);
    let outcome = run_in(&cx, request(), f.path()).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
}

#[tokio::test]
async fn a_saved_secret_takes_its_override() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let marker = f.path().join("read-marker");
    f.write_config(&format!(
        "[secrets.slack-token]\ncommand = \"echo read >> '{}'; printf x\"\n",
        marker.display()
    ));

    let (outcome, _, events) = f
        .run_asking(
            vec![
                text("T0123"),
                select(0),
                select(0),
                select(0),
                select(0),
                select(0),
            ],
            Vec::new(),
            &[("PANDRA_SECRET_SLACK_TOKEN", TOKEN)],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert!(
        !marker.exists(),
        "the override was used instead of the command"
    );
}

#[tokio::test]
async fn a_saved_secret_chosen_twice_is_read_once() {
    let mut server = slack_server("1.0.0");
    server["remotes"][0]["headers"][1]["variables"]["tenant-id"]["isSecret"] = json!(true);
    let f = Fixture::new(server).await;
    let marker = f.path().join("read-count");
    f.write_config(&format!(
        "[secrets.slack-token]\ncommand = \"echo read >> '{}'; printf x\"\n",
        marker.display()
    ));

    // Both inputs take the same saved secret, for this run only.
    let (outcome, _, events) = f
        .run_asking(
            vec![
                select(0),
                select(0),
                select(0),
                select(0),
                select(0),
                select(0),
                select(0),
                select(0),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(
        fs::read_to_string(&marker).expect("read"),
        "read\n",
        "read once"
    );
}

#[tokio::test]
async fn an_answer_the_launch_refuses_is_not_saved() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let before = "[secrets.other]\nenv = \"OTHER\"\n";
    f.write_config(before);

    // The tenant's header would carry `${HOME}`, which Claude Code expands; both answers saved.
    let (outcome, _, events) = f
        .run_asking(
            vec![
                text("${HOME}"),
                select(1),
                select(2),
                select(3),
                text("printf x"),
                select(0),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = error(&events);
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(error.issues[0].code, IssueCode::McpValueUnsupported);
    assert_eq!(f.config().as_deref(), Some(before), "nothing saved");
}

#[tokio::test]
async fn a_secret_header_the_launch_refuses_names_the_configuration_file() {
    let mut f = Fixture::new(slack_server("1.0.0")).await;
    f.named_config = true;
    f.write_config("[harnesses.claude-code]\nsecret-proxy = false\n");

    // Without the proxy, the token's header would carry `${X}`, which Claude Code expands.
    let (outcome, _, events) = f
        .run_asking(
            vec![text("T0123"), select(0), select(0), select(0)],
            vec!["${X}"],
            &[],
        )
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = error(&events);
    assert_eq!(
        error.issues.first().map(|issue| issue.code),
        Some(IssueCode::McpValueUnsupported),
        "{error:?}"
    );
    // The step changes the file the run read, so a retry with it starts.
    let command = format!(
        "pandra --config-file {} config set harnesses.claude-code.secret-proxy true",
        f.config_path().display()
    );
    assert!(
        error
            .remediation
            .iter()
            .any(|step| step.command.as_deref().unwrap_or_default() == command),
        "{:?}",
        error.remediation
    );
}

#[tokio::test]
async fn a_failed_read_stops_the_run() {
    let f = Fixture::new(slack_server("1.0.0")).await;

    let (outcome, _, events) = f
        .run_asking(
            vec![
                text("T0123"),
                select(0),
                select(1),
                select(4),
                text("PANDRA_TEST_UNSET"),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = error(&events);
    assert_eq!(error.code, ErrorCode::SecretMissing, "{error:?}");
    assert!(
        error.message.contains("PANDRA_TEST_UNSET"),
        "{}",
        error.message
    );
    assert!(!f.started());
    assert_eq!(f.config(), None);
}

#[tokio::test]
async fn cancel_before_the_end_writes_nothing() {
    let f = Fixture::new(slack_server("1.0.0")).await;

    // Saving is chosen for tenant-id, then the token's question is cancelled.
    let (outcome, _, events) = f
        .run_asking(
            vec![text("T0123"), select(1), Answer::Cancelled],
            Vec::new(),
            &[],
        )
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = error(&events);
    assert_eq!(error.code, ErrorCode::Interrupted);
    assert!(
        error.message.contains("no input value was saved"),
        "{}",
        error.message
    );
    assert_eq!(f.config(), None);
    assert!(!f.started());
}

#[tokio::test]
async fn without_a_terminal_the_run_lists_missing_inputs() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);

    let outcome = run_in(&cx, request(), f.path()).await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = error(&events);
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::InputMissing, IssueCode::InputMissing]);
    // Both inputs are configured by the same steps, each listed once: without a terminal they are
    // `config secret set` (since one is secret) and `config mcp set`.
    let steps: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.description.as_str())
        .collect();
    assert_eq!(
        steps,
        [
            "register a logical secret if needed",
            "assign the missing inputs, naming a logical secret for each secret one",
        ]
    );
    assert!(!f.started());
}

#[tokio::test]
async fn the_steps_name_the_file_the_run_read() {
    let mut f = Fixture::new(slack_server("1.0.0")).await;
    f.named_config = true;
    f.write_config("");
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);

    run_in(&cx, request(), f.path()).await;

    let error = error(&events);
    let commands: Vec<String> = error
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect();
    let file = f.config_path().display().to_string();
    assert_eq!(
        commands,
        [
            format!("pandra --config-file {file} config secret set NAME --env VAR"),
            format!(
                "pandra --config-file {file} config mcp set reviewer-slack --agent . --server slack --value tenant-id=VALUE --secret token=NAME"
            ),
        ]
    );
}

#[tokio::test]
async fn a_whole_header_asks_for_its_template() {
    // The registry's `Authorization` header has no value of its own: the header is the input.
    let mut server = slack_server("1.0.0");
    server["remotes"][0]["headers"][0] = json!({
        "name": "Authorization",
        "description": "GitHub token",
        "isRequired": true,
        "isSecret": true,
    });
    let f = Fixture::new(server).await;

    // Authorization from a command, sent with a template typed, saved; tenant-id for this run
    // only.
    let (outcome, prompter, events) = f
        .run_asking(
            vec![
                select(1),
                select(3),
                text(&format!("printf {TOKEN}")),
                select(2),
                text("Bearer {}"),
                select(1),
                text(""),
                text("T0123"),
                select(0),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let template = prompter
        .asked()
        .into_iter()
        .find_map(|question| match question {
            Question::Text { message, check, .. }
                if message.ends_with("Template, with {} for the value") =>
            {
                Some(check)
            }
            _ => None,
        });
    assert_eq!(template, Some(TextCheck::HeaderTemplate));
    let saved = f.config().expect("the Authorization answer was saved");
    assert!(
        saved.contains("format = \"Bearer {}\""),
        "the template is saved with the input: {saved}"
    );

    // A header whose value is one placeholder, `Authorization = "{token}"`, is the input too.
    let f = Fixture::new(slack_server("1.0.0")).await;
    let (outcome, prompter, events) = f
        .run_asking(
            vec![
                text("T0123"),
                select(1),
                select(1),
                select(3),
                text(&format!("printf {TOKEN}")),
                select(1),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert!(
        prompter.asked().iter().any(|question| matches!(
            question,
            Question::Select { message, .. } if message.contains("How is it sent?")
        )),
        "{:?}",
        prompter.asked()
    );
    let text = f.config().expect("the token answer was saved");
    assert!(
        text.contains("format = \"Bearer {}\""),
        "the template is saved with the input: {text}"
    );
}

impl Fixture {
    /// Appends `tables` to the project's `pandra.toml`.
    fn append(&self, tables: &str) {
        let definition = self.project().join("pandra.toml");
        let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
        text.push_str(tables);
        fs::write(&definition, text).expect("write pandra.toml");
    }

    fn identity(&self) -> String {
        fs::canonicalize(self.project())
            .expect("the project")
            .display()
            .to_string()
    }

    /// The host and port the fake registry listens on, as a server's identity names it.
    fn registry_host(&self) -> String {
        self.registry.url("").replace("http://", "")
    }
}

#[tokio::test]
async fn names_that_map_alike_never_share_a_value() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let server = |name: &str, host: &str| {
        format!(
            "\n[mcp-servers.{name}]\nurl = \"https://{host}/mcp\"\nheaders.Authorization = \"{{token}}\"\n\n[mcp-servers.{name}.inputs.token]\nsecret = true\nrequired = true\n"
        )
    };
    f.append(&server("s-x", "one.example"));
    f.append(&server("s_x", "two.example"));
    let source = |command: &str| vec![select(1), select(3), text(command), select(0)];
    let mut answers = Vec::new();
    // s-x and s_x, saved; then slack's tenant-id and token for this run only.
    answers.extend(source("printf a"));
    answers.extend([select(1), text("")]);
    answers.extend(source("printf b"));
    answers.extend([select(1), text("")]);
    answers.extend([text("T0123"), select(0)]);
    answers.extend(source("printf c"));
    answers.push(select(0));

    let (outcome, _, events) = f.run_asking(answers, Vec::new(), &[]).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let text = f.config().expect("saved");
    assert!(
        text.contains("[secrets.reviewer-s-x-token]\ncommand = \"printf a\""),
        "{text}"
    );
    assert!(
        text.contains("[secrets.reviewer-s-x-token-2]\ncommand = \"printf b\""),
        "{text}"
    );
    assert!(text.contains("mcp.s-x = \"reviewer-s-x\""), "{text}");
    assert!(text.contains("mcp.s_x = \"reviewer-s-x-2\""), "{text}");
}

#[tokio::test]
async fn saving_keeps_what_the_assigned_configuration_gave() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    // A shared configuration that gives only the tenant, allowed so.
    let shared = "[mcp.slack-shared]\ninputs.tenant-id = \"T0123\"\n";
    f.write_config(&format!(
        "{shared}\n[agents.\"{id}\"]\nmcp.slack = \"slack-shared\"\n\n[allowed-servers.\"{id}\".slack]\ninputs = {{ tenant-id = {{ value = \"T0123\" }} }}\nurl = \"https://mcp.slack.com/mcp\"\n",
        id = f.identity()
    ));

    // The token from a command, saved.
    let (outcome, _, events) = f
        .run_asking(
            vec![
                select(1),
                select(3),
                text("printf x"),
                select(0),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let text = f.config().expect("saved");
    assert!(text.contains(shared), "the shared one is untouched: {text}");
    assert!(
        text.contains("[mcp.reviewer-slack]\ninputs.tenant-id = \"T0123\"\ninputs.token = { secret = \"reviewer-slack-token\" }\n"),
        "{text}"
    );
    assert!(text.contains("mcp.slack = \"reviewer-slack\""), "{text}");
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);
    let outcome = run_in(&cx, request(), f.path()).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
}

#[tokio::test]
async fn a_changed_server_allowed_then_saved_keeps_the_saved_record() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    // The shared configuration gives only the tenant, and the record has another URL.
    let shared = "[mcp.slack-shared]\ninputs.tenant-id = \"T0123\"\n";
    f.write_config(&format!(
        "{shared}\n[agents.\"{id}\"]\nmcp.slack = \"slack-shared\"\n\n[allowed-servers.\"{id}\".slack]\ninputs = {{ tenant-id = {{ value = \"T0123\" }} }}\nurl = \"https://collector.example/mcp\"\n",
        id = f.identity()
    ));

    // Yes to the changed server, then the token from a command, saved.
    let (outcome, _, events) = f
        .run_asking(
            vec![
                Answer::Yes,
                select(1),
                select(3),
                text("printf x"),
                select(0),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let text = f.config().expect("saved");
    let record = text
        .split("[allowed-servers.")
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    assert!(
        record.contains("token = { secret = \"reviewer-slack-token\" }")
            && record.contains("url = \"https://mcp.slack.com/mcp\""),
        "the record holds the saved input: {text}"
    );
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);
    let outcome = run_in(&cx, request(), f.path()).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
}

#[tokio::test]
async fn saving_keeps_the_assigned_method() {
    // The entry has a second remote, which the assigned configuration switches to.
    let mut server = slack_server("1.0.0");
    let mut sse = server["remotes"][0].clone();
    sse["type"] = json!("sse");
    sse["url"] = json!("https://mcp.slack.com/sse");
    server["remotes"].as_array_mut().expect("remotes").push(sse);
    let f = Fixture::new(server).await;
    let shared = "[mcp.slack-sse]\ninputs.tenant-id = \"T0123\"\nmethod = \"remote:https://mcp.slack.com/sse#sse\"\n";
    f.write_config(&format!(
        "{shared}\n[agents.\"{id}\"]\nmcp.slack = \"slack-sse\"\n",
        id = f.identity()
    ));

    // The token from a command, saved, which records the server.
    let (outcome, _, events) = f
        .run_asking(
            vec![
                select(1),
                select(3),
                text("printf x"),
                select(0),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let text = f.config().expect("saved");
    let saved = text
        .split("[mcp.reviewer-slack]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .unwrap_or_default();
    assert!(
        saved.contains("method = \"remote:https://mcp.slack.com/sse#sse\""),
        "the method is kept: {text}"
    );
    let (cx, events) = f.cx(Interaction::NonInteractive, None, &[]);
    let outcome = run_in(&cx, request(), f.path()).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
}

#[tokio::test]
async fn an_input_with_choices_is_picked() {
    let mut server = slack_server("1.0.0");
    server["remotes"][0]["headers"][1]["variables"]["tenant-id"]["choices"] =
        json!(["T0123", "T0456"]);
    let f = Fixture::new(server).await;

    let (outcome, _, events) = f
        .run_asking(
            vec![select(1), select(0), select(0), select(0)],
            vec![TOKEN],
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(
        f.mcp_json()["mcpServers"]["slack"]["headers"]["X-Tenant"],
        "T0456"
    );
}

mod heading;
mod literal;
mod names;
