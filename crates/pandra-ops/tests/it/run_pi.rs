//! Runs on Pi through the public operations, with the fake harness installed as `pi`: the launch
//! the run makes, a resume of its session file, the prompts Pi would read as its commands, a
//! target's credential, the providers Pi takes with its own login, and the MCP servers Pi cannot
//! take as written.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::common::runs::{self, RunFixture, RunFixtureBuilder};
use crate::scripted_prompter::ScriptedPrompter;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{
    Answer, Context, ContextOptions, Interaction, PromptChoice, RunOutcome, RunRequest, Scope,
    SetRequest, SetValue, TargetSetRequest, WorkspaceChoice, config_set, config_target_set,
    dry_run,
};
use pandra_protocol::{
    Effort, ErrorCode, Event, HarnessKind, InteractionMode, IssueCode, LoginMethod, Outcome,
    PermissionMode, SecretName, ValueOriginKind,
};
use pandra_test_support::{
    FakeReleaseServer, GitFixture, Invocation, Scenario, Step, TempDir, assert_secret_absent,
    link_git,
};
use serde_json::json;

mod added;
mod messages;
mod models;
mod modes;
mod skills;

/// The answer the fake gives.
const ANSWER: &str = "Looks good.";

/// A project `reviewer` made by `pandra init`, a home, and an empty configuration file, with the
/// fake harness installed as `pi` playing `scenario`.
async fn fixture(scenario: &Scenario) -> RunFixture {
    builder(scenario).build().await
}

/// The builder of [`fixture`], for a test that needs more.
fn builder(scenario: &Scenario) -> RunFixtureBuilder {
    RunFixture::builder()
        .program("pi")
        .scenario(scenario)
        .config_file("")
}

/// A terminal whose questions `prompter` answers, downloading harnesses from `server`.
fn terminal(
    f: &RunFixture,
    prompter: Arc<ScriptedPrompter>,
    server: Option<&FakeReleaseServer>,
) -> Context {
    let extra: Vec<(&str, String)> = server
        .map(|server| {
            let ca = server.ca_file();
            (
                "SSL_CERT_FILE",
                ca.to_str().expect("a UTF-8 path").to_owned(),
            )
        })
        .into_iter()
        .collect();
    f.context_with(
        ContextOptions {
            interaction: Interaction::Terminal,
            harness_releases_base: server.map(FakeReleaseServer::base_url),
            ..f.options()
        },
        &extra,
    )
    .with_prompter(prompter)
}

/// A run of the project on Pi with `--permission-mode bypass`.
fn request(prompt: &str) -> RunRequest {
    RunRequest {
        prompt: PromptChoice::Text(prompt.to_owned()),
        harness: Some(HarnessKind::Pi),
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::Bypass),
            ..pandra_ops::RunOptions::default()
        },
        ..runs::request()
    }
}

/// The argument after `flag` in `argv`.
fn after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.iter()
        .position(|arg| arg == flag)
        .and_then(|at| argv.get(at + 1))
        .map(String::as_str)
}

/// Whether the fake read a `prompt` command.
fn prompted(invocation: &Invocation) -> bool {
    invocation
        .stdin
        .iter()
        .any(|line| line.contains(r#""type":"prompt""#))
}

#[tokio::test]
async fn a_headless_run_answers() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(f.answer_texts(), [ANSWER]);
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(after(&start.argv, "--mode"), Some("rpc"));
    assert_eq!(
        start.env.get("PANDRA_HARNESS").map(String::as_str),
        Some("pi")
    );
    let session = after(&start.argv, "--session").expect("the session file");
    let id = outcome.result.session_id.expect("a session");
    assert!(
        session.ends_with(&format!("/sessions/{}.jsonl", id.as_uuid())),
        "{session}"
    );
    assert!(
        start.argv.iter().any(|arg| arg == "--offline"),
        "{:?}",
        start.argv
    );
}

#[tokio::test]
async fn a_pi_parent_takes_a_turn_for_its_child_s_outcome() {
    let f = fixture(&Scenario::pi_turn_for_a_message("Read.")).await;
    let child = async {
        let [mut child] = crate::nested_detach::waiting_parent(&f, 1)
            .await
            .try_into()
            .ok()
            .expect("one child");
        child.completed("done").await;
    };

    let (outcome, ()) = tokio::join!(f.run(request("Review it.")), child);

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(f.answer_texts(), ["Read."]);
    let [start] = f.conversations().try_into().expect("one conversation");
    assert!(
        start
            .stdin
            .iter()
            .any(|line| line.contains(r#""streamingBehavior":"steer""#)
                && line.contains("[Pandra] Detached runs")),
        "the outcome reached Pi as a prompt: {:?}",
        start.stdin
    );
}

/// Pi 1.5.2 prints its migrations' notices on standard output before its RPC stream, as a
/// run of the real harness showed for a workspace with `.pi/commands/`.
#[tokio::test]
async fn startup_notices_before_the_stream_do_not_stop_the_run() {
    let mut scenario = Scenario::pi_answer(ANSWER);
    scenario.steps.insert(
        0,
        Step::EmitRaw("Migrated Project commands/ → prompts/".to_owned()),
    );
    let f = fixture(&scenario).await;

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(f.answer_texts(), [ANSWER]);
}

#[tokio::test]
async fn a_resume_passes_the_session_file() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    // The fake's binary is a link to the shared build, so only its scenario is replaced.
    f.play(&Scenario::pi_resumed("Again."));

    let resumed = resume_again(&f, &created, Some(PermissionMode::Bypass)).await;

    assert_eq!(
        resumed.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [first, second] = f.conversations().try_into().expect("two conversations");
    assert_eq!(
        after(&second.argv, "--session"),
        after(&first.argv, "--session")
    );
}

#[tokio::test]
async fn a_listed_command_prompt_is_refused() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;

    let outcome = f.run(request("/mcp x")).await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::PromptIsCommand, "{error:?}");
    let [start] = f.conversations().try_into().expect("one conversation");
    assert!(!prompted(&start), "the fake saw no prompt");
}

#[tokio::test]
async fn a_rejected_credential_fails_the_run_as_an_authentication_failure() {
    let mut scenario = Scenario::pi_answer(ANSWER);
    let answer = scenario
        .steps
        .iter()
        .position(|step| {
            matches!(step, Step::Emit(line) if line.pointer("/message/role").is_some_and(|role| role == "assistant"))
        })
        .expect("the answer");
    scenario.steps[answer] = Step::Emit(json!({"type": "message_end", "message": {
        "role": "assistant", "content": [], "stopReason": "error",
        "errorMessage": "OpenAI API error (401): Incorrect API key provided"}}));
    let f = fixture(&scenario).await;

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed, "{:?}", f.errors());
    let error = f.errors().pop().expect("an error");
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::HarnessAuthenticationFailed,
            "the model's API rejected the harness's credential: OpenAI API error (401): Incorrect API key provided"
        )
    );
}

/// A target `p` whose `OPENAI_API_KEY` is the file `key`, with `model` lines, as the default.
fn credential_config(key: &Path, model: &str) -> String {
    format!(
        r#"[defaults]
target = "p"

[targets.p]
harness = "pi"
{model}env.OPENAI_API_KEY = {{ secret = "k" }}

[secrets.k]
file = "{}"
"#,
        key.display()
    )
}

const REAL_KEY: &str = "sk-proj-real-7f3a9c";

/// A Pi that has no login for the run's model names the sign-in to its provider: the run's
/// provider when it named one, else `PROVIDER`, since `pandra harness login pi` needs one.
#[tokio::test]
async fn pi_logged_out_names_the_provider() {
    let rows = [
        ("--provider anthropic", Some("anthropic"), "anthropic"),
        ("no provider", None, "PROVIDER"),
    ];
    for (row, provider, named) in rows {
        let f = fixture(&Scenario::pi_logged_out("anthropic")).await;

        let mut request = request("Review it.");
        if let Some(provider) = provider {
            // Pi takes a provider only with a model.
            request.provider = Some(provider.to_owned());
            request.options.model = Some("logged-out-model".to_owned());
        }

        let outcome = f.run(request).await;

        assert_eq!(outcome.exit_code(), 1, "{row}: {:?}", f.errors());
        let error = f.last_error();
        assert_eq!(
            error.code,
            ErrorCode::HarnessNotLoggedIn,
            "{row}: {error:?}"
        );
        let config = f.options().config_file.expect("a configuration file");
        assert_eq!(
            error.remediation[0].command.as_deref(),
            Some(
                format!(
                    "pandra --config-file {} harness login pi --provider {named}",
                    config.display()
                )
                .as_str()
            ),
            "{row}: {error:?}"
        );
    }
}

/// A user whose Pi never signed in gets the directory of the link Pandra makes, so a sign-in
/// inside the run writes the user's `auth.json`; a directory the user made keeps its mode.
#[tokio::test]
async fn the_agent_directory_is_made_for_the_link() {
    use std::os::unix::fs::PermissionsExt as _;
    let rows = [
        ("no ~/.pi", None, 0o700),
        ("~/.pi/agent of mode 0755", Some(0o755), 0o755),
    ];
    for (row, existing, mode) in rows {
        let f = fixture(&Scenario::pi_answer(ANSWER)).await;
        let agent = f.temp.path().join("home/.pi/agent");
        if let Some(existing) = existing {
            fs::create_dir_all(&agent).expect("create the agent directory");
            fs::set_permissions(&agent, fs::Permissions::from_mode(existing))
                .expect("set its mode");
        }

        let outcome = f.run(request("Review it.")).await;

        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{row}: {:?}",
            f.errors()
        );
        let found = fs::symlink_metadata(&agent).expect("the agent directory");
        assert!(found.is_dir(), "{row}");
        assert_eq!(found.permissions().mode() & 0o7777, mode, "{row}");
        let [start] = f.conversations().try_into().expect("one conversation");
        let home = PathBuf::from(start.env.get("PI_CODING_AGENT_DIR").expect("the home"));
        assert_eq!(
            fs::read_link(home.join("auth.json")).expect("a link"),
            agent.join("auth.json"),
            "{row}"
        );
    }
}

#[tokio::test]
async fn a_target_api_key_never_reaches_disk() {
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let f = fixture(&Scenario::pi_answer_on("openai", "gpt-5", ANSWER)).await;
    f.configure(&credential_config(&key, "model = \"gpt-5\"\n"));

    let outcome = f
        .run(RunRequest {
            harness: None,
            ..request("Review it.")
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(after(&start.argv, "--provider"), Some("openai"));
    assert_eq!(after(&start.argv, "--model"), Some("gpt-5"));
    let placeholder = start.env.get("OPENAI_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert_secret_absent(&f.data_dir(), "real-7f3a9c");
    assert_secret_absent(f.temp.path(), "real-7f3a9c");
}

#[tokio::test]
async fn a_subscription_token_s_placeholder_has_its_shape() {
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let f = fixture(&Scenario::pi_answer_on("anthropic", "claude-x", ANSWER)).await;
    f.configure(
        &credential_config(&key, "model = \"claude-x\"\n")
            .replace("OPENAI_API_KEY", "ANTHROPIC_OAUTH_TOKEN"),
    );

    let outcome = f
        .run(RunRequest {
            harness: None,
            ..request("Review it.")
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    // Pi sends a key as a bearer token only when it holds `sk-ant-oat`.
    let placeholder = start
        .env
        .get("ANTHROPIC_OAUTH_TOKEN")
        .expect("the variable");
    assert!(
        placeholder.starts_with("sk-ant-oat01-pandra-ph-"),
        "{placeholder}"
    );
}

#[tokio::test]
async fn other_providers_need_no_credential() {
    let f = fixture(&Scenario::pi_answer_on(
        "openai-codex",
        "gpt-6.1-sol",
        ANSWER,
    ))
    .await;

    let outcome = f
        .run({
            let mut request = request("Review it.");
            request.provider = Some("openai-codex".to_owned());
            request.options.model = Some("gpt-6.1-sol".to_owned());
            request
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(after(&start.argv, "--provider"), Some("openai-codex"));
    assert_eq!(after(&start.argv, "--model"), Some("gpt-6.1-sol"));

    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    f.configure(&credential_config(
        &key,
        "provider = \"openai-codex\"\nmodel = \"gpt-6.1-sol\"\n",
    ));
    let refused = f
        .run(RunRequest {
            harness: None,
            ..request("Review it.")
        })
        .await;

    assert_ne!(refused.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::ProviderUnsupported]);
    assert!(
        error.issues[0].message.contains("its own login"),
        "{}",
        error.issues[0].message
    );
    assert_eq!(f.conversations().len(), 1, "nothing more was launched");
}

#[tokio::test]
async fn a_leading_tilde_or_sse_is_refused() {
    let rows: [(&str, &str, &[&str]); 4] = [
        (
            "an argument the workspace path makes start with ~/, refused at the launch",
            r#"
[mcp-servers.files]
package = "npm"
name = "@acme/files"
version = "1.0.0"
args = ["~${WORKSPACE}x"]
"#,
            &["args[2]"],
        ),
        (
            "an argument ~/x",
            r#"
[mcp-servers.files]
package = "npm"
name = "@acme/files"
version = "1.0.0"
args = ["--root", "~/x"]
"#,
            &["args[3]"],
        ),
        (
            "an argument ~ and a remote over SSE",
            r#"
[mcp-servers.files]
package = "npm"
name = "@acme/files"
version = "1.0.0"
args = ["~"]

[mcp-servers.search]
url = "https://search.example.com/mcp"
transport = "sse"
"#,
            &["args[2]", "transport"],
        ),
        (
            "SSE with a value still missing",
            r#"
[mcp-servers.search]
url = "https://search.example.com/mcp"
transport = "sse"
headers.Authorization = "Bearer {token}"

[mcp-servers.search.inputs.token]
secret = true
required = true
"#,
            &["transport"],
        ),
    ];
    for (name, servers, places) in rows {
        let f = builder(&Scenario::pi_answer(ANSWER))
            .runners(&["npx"])
            .build()
            .await;
        f.define(servers);

        let outcome = f.run(request("Review it.")).await;

        let found: Vec<String> = f
            .errors()
            .iter()
            .flat_map(|error| &error.issues)
            .filter(|issue| issue.code == IssueCode::McpValueUndeliverable)
            .filter_map(|issue| issue.details.as_ref()?["place"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(found, places, "{name}");
        assert_ne!(outcome.result.outcome, Outcome::Completed, "{name}");
        assert!(f.conversations().is_empty(), "{name}: nothing started");
    }
}

#[tokio::test]
async fn a_tilde_elsewhere_reaches_pi_as_written() {
    let f = builder(
        &Scenario::pi_answer_with_servers(&["files"], ANSWER)
            .recording_file("${env:PI_CODING_AGENT_DIR}/mcp.json", "mcp.json"),
    )
    .runners(&["npx"])
    .build()
    .await;
    f.define(
        r#"
[mcp-servers.files]
package = "npm"
name = "@acme/files"
version = "1.0.0"
args = ["a~b", "./~"]
"#,
    );

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let written =
        fs::read(f.temp.path().join("bin/mcp.json")).expect("Pi's mcp.json, recorded by the fake");
    let config: serde_json::Value = serde_json::from_slice(&written).expect("JSON");
    let args = config["mcpServers"]["files"]["args"]
        .as_array()
        .expect("the arguments");
    assert_eq!(
        args[args.len() - 2..],
        [json!("a~b"), json!("./~")],
        "{args:?}"
    );
}

/// Pi gives each local server all of its variables, so a server that did not connect gets no
/// clause about a baseline.
#[tokio::test]
async fn a_local_server_that_did_not_connect_on_pi_has_no_baseline_clause() {
    let f = builder(&Scenario::pi_answer_with_server_lines(
        &["files: failed"],
        ANSWER,
    ))
    .runners(&["npx"])
    .build()
    .await;
    f.define(
        "\n[mcp-servers.files]\npackage = \"npm\"\nname = \"@acme/files\"\nversion = \"1.0.0\"\n",
    );

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let warnings: Vec<String> = f
        .warnings()
        .into_iter()
        .map(|issue| issue.message)
        .collect();
    assert_eq!(
        warnings,
        [format!(
            "MCP server \"files\" of {} did not connect (Pi reported: failed); continuing without it.",
            f.identity()
        )]
    );
}

#[tokio::test]
async fn an_answer_pi_would_rewrite_is_refused_and_not_saved() {
    let f = builder(&Scenario::pi_answer(ANSWER))
        .runners(&["npx"])
        .build()
        .await;
    f.define(
        r#"
[mcp-servers.files]
package = "npm"
name = "@acme/files"
version = "1.0.0"
args = ["--root", "{root}"]

[mcp-servers.files.inputs.root]
required = true
"#,
    );
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            Answer::Text("~/x".to_owned()),
            Answer::Selected(vec![1]),
            Answer::Selected(vec![0]),
        ],
        Vec::new(),
    ));

    let outcome = f
        .run_in(&terminal(&f, prompter, None), request("Review it."))
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let issues: Vec<(IssueCode, Option<&str>)> = error
        .issues
        .iter()
        .map(|issue| {
            let place = issue.details.as_ref().and_then(|d| d["place"].as_str());
            (issue.code, place)
        })
        .collect();
    assert_eq!(
        issues,
        [(IssueCode::McpValueUndeliverable, Some("args[3]"))],
        "{error:?}"
    );
    assert_eq!(
        fs::read_to_string(f.temp.path().join("config.toml")).expect("read"),
        "",
        "nothing saved"
    );
    assert!(f.conversations().is_empty(), "nothing started");
}

/// Pi's default provider and model in its settings, as the configuration gives them.
fn defaults(provider: &str) -> String {
    format!(
        "\n[harnesses.pi.settings]\ndefaultProvider = \"{provider}\"\ndefaultModel = \"gpt-5\"\n"
    )
}

#[tokio::test]
async fn a_default_model_of_the_provider_is_passed() {
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let f = fixture(&Scenario::pi_answer_on("openai", "gpt-5", ANSWER)).await;
    let config = credential_config(&key, "");
    f.configure(&format!("{config}{}", defaults("openai")));

    let outcome = f
        .run(RunRequest {
            harness: None,
            ..request("Review it.")
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(after(&start.argv, "--provider"), Some("openai"));
    assert_eq!(after(&start.argv, "--model"), Some("gpt-5"));
    let placeholder = start.env.get("OPENAI_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");

    f.configure(&format!("{config}{}", defaults("anthropic")));
    let refused = f
        .run(RunRequest {
            harness: None,
            ..request("Review it.")
        })
        .await;

    assert_ne!(refused.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(f.conversations().len(), 1, "nothing more was launched");
}

#[tokio::test]
async fn a_dry_run_names_the_default_models_origin() {
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let config = credential_config(&key, "");
    let plan = async || {
        dry_run(
            &f.context(&[]),
            RunRequest {
                harness: None,
                ..request("Review it.")
            },
        )
        .await
        .expect("a plan")
        .plan
        .model
        .expect("a model")
    };

    f.configure(&format!("{config}{}", defaults("openai")));
    let configured = plan().await;
    assert_eq!(configured.value, "gpt-5");
    assert_eq!(configured.origin.kind, ValueOriginKind::HarnessDefault);
    assert_eq!(
        configured.origin.key.as_deref(),
        Some("harnesses.pi.settings.defaultModel")
    );

    let settings = f.temp.path().join("home/.pi/agent/settings.json");
    fs::create_dir_all(settings.parent().expect("a parent")).expect("create Pi's directory");
    fs::write(
        &settings,
        r#"{"defaultProvider": "openai", "defaultModel": "gpt-5"}"#,
    )
    .expect("write Pi's settings");
    f.configure(&config);
    let hosted = plan().await;
    assert_eq!(hosted.value, "gpt-5");
    assert_eq!(hosted.origin.kind, ValueOriginKind::HarnessDefault);
    assert_eq!(
        hosted.origin.file.as_deref(),
        Some(settings.to_str().expect("UTF-8"))
    );
}

#[tokio::test]
async fn target_set_needs_a_model_on_pi() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let secret = "\n[secrets.openai]\nenv = \"OPENAI_KEY\"\n";
    f.configure(secret);
    let set = || TargetSetRequest {
        name: "p".to_owned(),
        harness: Some(HarnessKind::Pi),
        provider: Some("openai".to_owned()),
        login: Some(LoginMethod::ApiKey),
        secret: Some(SecretName::try_new("openai").expect("a name")),
        ..TargetSetRequest::default()
    };

    let error = config_target_set(&f.context(&[]), set())
        .await
        .expect_err("no model")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{error:?}");
    assert!(
        error.message.contains("pi needs a model"),
        "{}",
        error.message
    );
    let steps: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    // The steps change the file the fixture selected with `--config-file`.
    let file = f.temp.path().join("config.toml");
    let file = file.display();
    assert_eq!(
        steps,
        [format!(
            "pandra --config-file {file} config target set p --harness pi --provider openai --login api-key --secret openai --model MODEL"
        ),]
    );
    let read = || fs::read_to_string(f.temp.path().join("config.toml")).expect("read");
    assert_eq!(read(), secret, "nothing written");

    f.configure(&format!("{secret}{}", defaults("openai")));
    config_target_set(&f.context(&[]), set())
        .await
        .expect("the default model applies");
    assert!(read().contains("[targets.p]"), "{}", read());

    // A target that broke the rule before an edit, as when Pi's own settings change: the steps,
    // one at a time, are edits the file takes.
    let target = read().replace(&defaults("openai"), "");
    f.configure(&target);
    let edited = config_target_set(
        &f.context(&[]),
        TargetSetRequest {
            name: "p".to_owned(),
            effort: Some(Effort::High),
            ..TargetSetRequest::default()
        },
    )
    .await
    .expect_err("an edit of the target that needs a model")
    .to_error_object();
    assert_eq!(edited.code, ErrorCode::ConfigurationInvalid, "{edited:?}");
    assert_eq!(read(), target, "nothing written");
    for (key, value) in [("defaultProvider", "openai"), ("defaultModel", "gpt-5")] {
        config_set(
            &f.context(&[]),
            SetRequest {
                scope: Scope::Root,
                key: format!("harnesses.pi.settings.{key}"),
                value: SetValue::Text(value.to_owned()),
            },
        )
        .await
        .expect("a step of the remediation");
    }
}

#[tokio::test]
async fn pandras_skill_reaches_pi() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    let skills = after(&start.argv, "--skill").expect("the skills directory");
    for (path, contents) in pandra_ops::SKILL_FILES {
        let file = Path::new(skills).join("pandra").join(path);
        let found = fs::read_to_string(file).expect("the skill's file");
        assert_eq!(found, contents, "{path}");
    }
}

/// Resumes the session `created` made, asking "Again?".
async fn resume_again(
    f: &RunFixture,
    created: &RunOutcome,
    permission: Option<PermissionMode>,
) -> RunOutcome {
    let resume = ResumeRequest {
        session: SessionChoice::Named(created.result.session_id.expect("a session").to_string()),
        prompt: ResumePrompt::Text("Again?".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions {
            permission,
            ..pandra_ops::RunOptions::default()
        },
    };
    f.resume(resume).await
}

/// A run of an agent with a hook loads Pandra's hooks extension, names its file to it, and gives
/// the home the hook's wrapper, which runs the package's file through the home.
#[tokio::test]
async fn a_run_with_hooks_loads_the_hooks_extension() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    f.define("\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/stop.sh\"\n");
    let hooks = f.project().join("hooks");
    fs::create_dir(&hooks).expect("create hooks/");
    let stop = hooks.join("stop.sh");
    fs::write(&stop, "#!/bin/sh\nexit 0\n").expect("write the hook");
    fs::set_permissions(&stop, fs::Permissions::from_mode(0o755)).expect("chmod");

    let outcome = f.run(request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    let extension = after(&start.argv, "-e").expect("an extension");
    assert!(extension.ends_with("/pandra-hooks.js"), "{:?}", start.argv);
    let file = start.env.get("PANDRA_PI_HOOKS").expect("the hooks' file");
    assert_eq!(
        Path::new(file).parent(),
        Path::new(extension).parent(),
        "both in the run's private directory"
    );
    let home = start.env.get("PI_CODING_AGENT_DIR").expect("the home");
    let wrapper = fs::read_to_string(format!("{home}/pandra-hooks/run/1")).expect("the wrapper");
    assert_eq!(
        wrapper,
        "#!/bin/sh\nexec \"$PI_CODING_AGENT_DIR/pandra-hooks/\"agents/reviewer/stop.sh\n"
    );
}
