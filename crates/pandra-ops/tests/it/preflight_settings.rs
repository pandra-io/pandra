//! A run with the configuration's settings: the target's model, effort, arguments, features, and
//! variables reaching the harness, the implicit harness's own table, the variables removed for a
//! target's credential, `PANDRA_SECRET_<NAME>`, the preflight's problems, and a resume that reads
//! the recorded target again. The fake harness records what it was started with.

use std::fs;
use std::sync::{Arc, Mutex};

use crate::common::runs::request;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, resume_in};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Context, ContextOptions, EventSink, InitRequest, RunOutcome, RunRequest, init, run_in,
};
use pandra_protocol::{
    ErrorCode, ErrorObject, Event, HarnessKind, InteractionMode, IssueCode, PermissionMode,
    SessionId,
};
use pandra_state::{Sessions, home_dir};
use pandra_test_support::{
    HarnessFixture, Invocation, Scenario, TempDir, assert_secret_absent, hermetic_env,
    workspace_bin,
};

/// Keeps every error event.
#[derive(Debug, Default)]
struct Errors(Mutex<Vec<ErrorObject>>);

impl EventSink for Errors {
    fn emit(&self, event: Event) {
        if let Event::Error(error) = event {
            self.0.lock().expect("not poisoned").push(error);
        }
    }
}

/// A project `reviewer` with the fake harness on `PATH` and a configuration file of its own.
struct Fixture {
    temp: TempDir,
    cx: Context,
    errors: Arc<Errors>,
    harness: HarnessFixture,
}

impl Fixture {
    async fn new(config: &str, extra: &[(&str, &str)]) -> Self {
        Self::with(config, extra, &Scenario::answer("ok")).await
    }

    async fn with(config: &str, extra: &[(&str, &str)], scenario: &Scenario) -> Self {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = HarnessFixture::install(&bin, scenario);
        let project = temp.path().join("reviewer");
        fs::create_dir(&project).expect("create the project directory");
        let file = temp.path().join("config.toml");
        fs::write(&file, config).expect("write the configuration");
        let errors = Arc::new(Errors::default());
        let cx = ContextBuilder::new(project)
            .vars(hermetic_env(temp.path()))
            .var("PATH", bin)
            .vars(extra.iter().copied())
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                config_file: Some(file),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Errors>::clone(&errors));
        init(&cx, InitRequest::default()).await.expect("init");
        Self {
            temp,
            cx,
            errors,
            harness,
        }
    }

    fn write_config(&self, config: &str) {
        fs::write(self.temp.path().join("config.toml"), config).expect("write the configuration");
    }

    async fn run(&self, request: RunRequest) -> RunOutcome {
        run_in(&self.cx, request, self.temp.path()).await
    }

    async fn resume(&self, session: SessionId) -> RunOutcome {
        let request = ResumeRequest {
            session: SessionChoice::Named(session.to_string()),
            prompt: ResumePrompt::Text("again".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        };
        resume_in(&self.cx, request, self.temp.path()).await
    }

    /// The last error, which a failed run reports.
    fn last_error(&self) -> ErrorObject {
        self.errors
            .0
            .lock()
            .expect("not poisoned")
            .last()
            .cloned()
            .expect("an error")
    }

    /// The starts that ran a conversation, oldest first.
    fn conversations(&self) -> Vec<Invocation> {
        self.harness
            .invocations()
            .into_iter()
            .filter(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
            .collect()
    }

    fn last_start(&self) -> Invocation {
        self.conversations().pop().expect("the harness ran")
    }
}

fn targeted(name: &str) -> RunRequest {
    RunRequest {
        target: Some(name.to_owned()),
        ..request()
    }
}

/// The value after `flag`, in either `--flag value` or `--flag=value` form.
fn value_after<'a>(invocation: &'a Invocation, flag: &str) -> Option<&'a str> {
    if let Some(value) = invocation
        .argv
        .iter()
        .find_map(|arg| arg.strip_prefix(&format!("{flag}=")))
    {
        return Some(value);
    }
    let at = invocation.argv.iter().position(|arg| arg == flag)?;
    invocation.argv.get(at + 1).map(String::as_str)
}

fn has_arg(invocation: &Invocation, arg: &str) -> bool {
    invocation.argv.iter().any(|a| a == arg)
}

fn session_of(outcome: &RunOutcome) -> SessionId {
    outcome.result.session_id.expect("a session was created")
}

fn ok(f: &Fixture, outcome: &RunOutcome) {
    assert_eq!(
        outcome.exit_code(),
        0,
        "{:?}",
        f.errors.0.lock().expect("not poisoned")
    );
}

#[tokio::test]
async fn target_selects_model_effort_and_args() {
    let config = r#"[defaults]
target = "w"

[targets.w]
harness = "claude-code"
model = "m"
effort = "high"
args = ["--add-dir", "/x"]
harness-features = ["other-sessions"]
env.GW = "g"
"#;
    let scenario = Scenario::answer("ok").with_effort(Some("high"));
    let f = Fixture::with(config, &[("SHELL_ONLY", "s")], &scenario).await;

    let outcome = f.run(request()).await;

    ok(&f, &outcome);
    let start = f.last_start();
    assert_eq!(value_after(&start, "--model"), Some("m"));
    assert_eq!(value_after(&start, "--effort"), Some("high"));
    assert_eq!(value_after(&start, "--add-dir"), Some("/x"));
    assert!(!has_arg(&start, "--disallowedTools"), "{:?}", start.argv);
    assert_eq!(start.env.get("GW").map(String::as_str), Some("g"));
    assert_eq!(start.env.get("SHELL_ONLY").map(String::as_str), Some("s"));
    let sessions = Sessions::open(f.cx.dirs()).expect("open the sessions");
    let record = sessions
        .read(&session_of(&outcome))
        .expect("readable")
        .expect("a record");
    assert_eq!(record.target.as_deref(), Some("w"));
    let run = sessions
        .read_run(&record.runs[0].run_id)
        .expect("readable")
        .expect("a run record");
    assert_eq!(run.effective.model.as_deref(), Some("m"));
}

#[tokio::test]
async fn implicit_harness_gets_its_own_settings() {
    let config = r#"[harnesses.claude-code]
secret-proxy = false

[harnesses.claude-code.settings]
theme = "dark"

[harnesses.claude-code.env]
DISABLE_TELEMETRY = "1"
"#;
    let f = Fixture::new(config, &[]).await;

    let outcome = f.run(request()).await;

    ok(&f, &outcome);
    let start = f.last_start();
    assert_eq!(
        start.env.get("DISABLE_TELEMETRY").map(String::as_str),
        Some("1")
    );
    let session = session_of(&outcome);
    let settings: serde_json::Value = serde_json::from_slice(
        &fs::read(home_dir(f.cx.dirs().data_dir(), &session).join("settings.json"))
            .expect("the home's settings"),
    )
    .expect("JSON");
    assert_eq!(settings["theme"], "dark");
    let sessions = Sessions::open(f.cx.dirs()).expect("open the sessions");
    let record = sessions
        .read(&session)
        .expect("readable")
        .expect("a record");
    let run = sessions
        .read_run(&record.runs[0].run_id)
        .expect("readable")
        .expect("a run record");
    assert_eq!(run.effective.harness, Some(HarnessKind::ClaudeCode));
}

#[tokio::test]
async fn removals_and_pandra_secret() {
    let temp_key = "/nonexistent/pandra-test/key";
    let config = format!(
        r#"[targets.w]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "k" }}

[secrets.k]
file = "{temp_key}"

[secrets.op]
1password = "op://Work/Slack/token"
"#
    );
    let f = Fixture::new(
        &config,
        &[
            ("OP_SERVICE_ACCOUNT_TOKEN", "ops"),
            ("ANTHROPIC_API_KEY", "shell"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("PANDRA_SECRET_K", "real-7f3a9c"),
        ],
    )
    .await;

    let outcome = f.run(targeted("w")).await;

    ok(&f, &outcome);
    let start = f.last_start();
    assert!(!start.env.contains_key("OP_SERVICE_ACCOUNT_TOKEN"));
    assert!(!start.env.contains_key("CLAUDE_CODE_USE_BEDROCK"));
    let key = start.env.get("ANTHROPIC_API_KEY").expect("the credential");
    assert!(key.starts_with("pandra-ph-"), "{key}");
    assert_secret_absent(f.cx.dirs().data_dir(), "real-7f3a9c");
}

/// The preflight's error for `request`.
async fn preflight_error(f: &Fixture, request: RunRequest) -> ErrorObject {
    let outcome = f.run(request).await;
    assert_ne!(outcome.exit_code(), 0, "the run starts");
    f.last_error()
}

#[tokio::test]
async fn a_rule_issue_step_names_the_selected_file() {
    // A gateway's token without its URL: the step changes the file `--config-file` selected.
    let f = Fixture::new(
        "[targets.g]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"k\" }\n\n[secrets.k]\ncommand = \"printf v\"\n",
        &[],
    )
    .await;

    let error = preflight_error(&f, targeted("g")).await;

    let command = format!(
        "pandra --config-file {} config set targets.g.env.ANTHROPIC_BASE_URL URL",
        f.temp.path().join("config.toml").display()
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
async fn preflight_problems() {
    let base = r#"[targets.w]
harness = "claude-code"
env.ANTHROPIC_API_KEY = { secret = "k" }

[secrets.k]
command = "printf v"
"#;
    let f = Fixture::new(base, &[]).await;

    let error = preflight_error(&f, targeted("nope")).await;
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(error.issues[0].code, IssueCode::TargetNotFound);
    assert_eq!(
        error.remediation[0].command.as_deref().unwrap_or_default(),
        format!(
            "pandra --config-file {} config target list",
            f.temp.path().join("config.toml").display()
        )
    );

    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("canonical");
    f.write_config(&format!(
        "{base}\n[agents.\"{}\"]\nenv.PANDRA_X = \"1\"\n",
        identity.display()
    ));
    let error = preflight_error(&f, request()).await;
    let invalid = error
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::ConfigurationInvalid)
        .expect("a configuration_invalid issue");
    let details = invalid.details.as_ref().expect("details");
    assert_eq!(
        details["problems"][0]["message"],
        format!(
            "\"agents.\"{}\".env.PANDRA_X\" is a reserved name: PANDRA_* is set by Pandra",
            identity.display()
        )
    );

    let cert = Fixture::new(base, &[("CLAUDE_CODE_CLIENT_CERT", "/c")]).await;
    let error = preflight_error(&cert, targeted("w")).await;
    let issue = error
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::ClientCertWithProxy)
        .expect("client_cert_with_proxy");
    assert!(issue.message.contains("CLAUDE_CODE_CLIENT_CERT"));
    // The step names the file the run read, as `--config-file` gave it.
    let command = format!(
        "pandra --config-file {} config set harnesses.claude-code.secret-proxy false",
        cert.temp.path().join("config.toml").display()
    );
    assert!(
        error
            .remediation
            .iter()
            .any(|step| step.command.as_deref().unwrap_or_default() == command),
        "{:?}",
        error.remediation
    );
    cert.write_config(&format!(
        "{base}\n[harnesses.claude-code]\nsecret-proxy = false\n"
    ));
    ok(&cert, &cert.run(targeted("w")).await);

    let error = preflight_error(
        &f,
        RunRequest {
            harness: Some(HarnessKind::Codex),
            ..targeted("w")
        },
    )
    .await;
    assert_eq!(error.code, ErrorCode::UsageError);

    // A run whose target is not found still takes the agent's instructions mode.
    let no_instructions = Fixture::new(base, &[]).await;
    fs::write(
        no_instructions.temp.path().join("reviewer/pandra.toml"),
        "name = \"reviewer\"\n",
    )
    .expect("write a definition without instructions");
    let identity =
        fs::canonicalize(no_instructions.temp.path().join("reviewer")).expect("canonical");
    no_instructions.write_config(&format!(
        "{base}\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
        identity.display()
    ));
    let error = preflight_error(&no_instructions, targeted("nope")).await;
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert!(
        codes.contains(&IssueCode::TargetNotFound)
            && codes.contains(&IssueCode::InstructionsMissing),
        "{codes:?}"
    );
}

/// A target that names another harness now steps to a new session, which keeps the resume's
/// permission mode, and plans it in a dry run.
#[tokio::test]
async fn a_target_on_another_harness_steps_to_a_new_session() {
    let f = Fixture::new(&target_w("m", "claude-code"), &[]).await;
    let first = f.run(targeted("w")).await;
    ok(&f, &first);
    let session = session_of(&first);

    f.write_config(&target_w("m2", "codex"));
    let read_only = || ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::ReadOnly),
            ..pandra_ops::RunOptions::default()
        },
    };
    let outcome = resume_in(&f.cx, read_only(), f.temp.path()).await;
    assert_ne!(outcome.exit_code(), 0);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::TargetHarnessMismatch);
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("canonical");
    assert_eq!(
        error
            .remediation
            .iter()
            .map(|step| step.command.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        [format!(
            "pandra --config-file {} run {} --target w --permission-mode read-only --prompt ...",
            f.temp.path().join("config.toml").display(),
            identity.display()
        )]
    );
    // A dry run's step plans the new session.
    let planned = pandra_ops::dry_run_resume(&f.cx, read_only())
        .await
        .expect_err("refused")
        .to_error_object();
    assert_eq!(planned.code, ErrorCode::TargetHarnessMismatch);
    assert_eq!(
        planned
            .remediation
            .iter()
            .map(|step| step.command.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        [format!(
            "pandra --config-file {} run {} --target w --dry-run --permission-mode read-only --prompt ...",
            f.temp.path().join("config.toml").display(),
            identity.display()
        )]
    );
    assert_eq!(planned.remediation[0].description, "dry-run a new session");
}

/// A configuration whose target `w` runs `model` on `harness`.
fn target_w(model: &str, harness: &str) -> String {
    format!(
        r#"[targets.w]
harness = "{harness}"
model = "{model}"
env.ANTHROPIC_API_KEY = {{ secret = "k" }}

[secrets.k]
command = "printf v"
"#
    )
}

#[tokio::test]
async fn resume_reads_the_target_again() {
    let f = Fixture::new(&target_w("m", "claude-code"), &[]).await;
    let first = f.run(targeted("w")).await;
    ok(&f, &first);
    let session = session_of(&first);

    f.write_config(&target_w("m2", "claude-code"));
    ok(&f, &f.resume(session).await);
    let start = f.last_start();
    assert_eq!(value_after(&start, "--model"), Some("m2"));
    let key = start
        .env
        .get("ANTHROPIC_API_KEY")
        .expect("the credential again");
    assert!(key.starts_with("pandra-ph-"), "{key}");

    // A setting the adapter reserves stops a resume as it stops a run.
    f.write_config(&format!(
        "{}\n[harnesses.claude-code.settings]\nautoMemoryEnabled = true\n",
        target_w("m2", "claude-code")
    ));
    let outcome = f.resume(session).await;
    assert_ne!(outcome.exit_code(), 0);
    let codes: Vec<IssueCode> = f.last_error().issues.iter().map(|i| i.code).collect();
    assert_eq!(codes, [IssueCode::ConfigurationInvalid]);

    f.write_config("[secrets.k]\ncommand = \"printf v\"\n");
    let outcome = f.resume(session).await;
    assert_ne!(outcome.exit_code(), 0);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::TargetNotFound);
    let steps: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        steps,
        [
            format!(
                "pandra --config-file {} config target list",
                f.temp.path().join("config.toml").display()
            ),
            format!(
                "pandra --config-file {} config target set w --harness claude-code",
                f.temp.path().join("config.toml").display()
            )
        ]
    );

    // A session created without a target never adopts one configured later.
    f.write_config("");
    let untargeted = f.run(request()).await;
    ok(&f, &untargeted);
    f.write_config(&format!(
        "[defaults]\ntarget = \"w\"\n\n{}",
        target_w("m3", "claude-code")
    ));
    ok(&f, &f.resume(session_of(&untargeted)).await);
    let start = f.last_start();
    assert_eq!(value_after(&start, "--model"), None);
    assert!(!start.env.contains_key("ANTHROPIC_API_KEY"));
}
