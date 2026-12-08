//! Runs on Codex through the fake harness answering as its app server: a headless answer, a
//! resume of the recorded thread, a target's API key and an imported provider's token kept off
//! the disk, the MCP values Codex cannot be given, and a missing login.

use std::collections::BTreeMap;
use std::fs;
use std::iter;
use std::sync::{Arc, Mutex};

use crate::common::runs::{self, RunFixture};
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{EventSink, PromptChoice, RunOutcome, RunRequest, WorkspaceChoice};
use pandra_protocol::{
    ConversationUpdate, ErrorCode, Event, HarnessKind, InteractionMode, PermissionMode, Phase,
    SessionId, SessionState,
};
use pandra_state::Sessions;
use pandra_test_support::{
    CODEX_THREAD, GitFixture, Invocation, Scenario, Step, TempDir, assert_secret_absent, link_git,
};
use serde_json::json;

mod hooks;
mod mcp;
mod messages;

use mcp::{assigned, npm_grant, stdio_server};

/// A project `reviewer` with the fake harness on `PATH` as `codex` playing `scenario`, `npx` and
/// `uvx` that do nothing, `config` as its configuration file, and `extra` variables in every
/// context.
async fn fixture(config: &str, extra: &[(&str, &str)], scenario: &Scenario) -> RunFixture {
    RunFixture::builder()
        .program("codex")
        .scenario(scenario)
        .config_file(config)
        .vars(extra)
        .runners(&["npx", "uvx"])
        .build()
        .await
}

/// Writes the host's Codex `config.toml`.
fn host_config(f: &RunFixture, text: &str) {
    let dir = f.temp.path().join("home/.codex");
    fs::create_dir_all(&dir).expect("create the host's Codex home");
    fs::write(dir.join("config.toml"), text).expect("write the host's config.toml");
}

/// The answer the run reported.
fn answer(f: &RunFixture) -> Option<String> {
    f.answer_texts().into_iter().next()
}

/// The titles of the tool calls the runs reported, in order.
fn titles(f: &RunFixture) -> Vec<String> {
    f.recorded()
        .into_iter()
        .filter_map(|event| match event {
            Event::Activity(ConversationUpdate::ToolCall { title, .. }) => Some(title),
            _ => None,
        })
        .collect()
}

fn request() -> RunRequest {
    RunRequest {
        prompt: PromptChoice::Text("Review it.".to_owned()),
        harness: Some(HarnessKind::Codex),
        ..runs::request()
    }
}

fn session_of(outcome: &RunOutcome) -> SessionId {
    outcome.result.session_id.expect("a session was created")
}

/// The line of `invocation`'s standard input whose method is `method`.
fn line_of(invocation: &Invocation, method: &str) -> serde_json::Value {
    invocation
        .stdin
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|message| message["method"] == method)
        .unwrap_or_else(|| panic!("no {method} in {:?}", invocation.stdin))
}

#[tokio::test]
async fn a_headless_run_answers() {
    let f = fixture("", &[], &Scenario::codex_headless("looks good")).await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(answer(&f).as_deref(), Some("looks good"));
    let sessions = f.sessions();
    let record = sessions
        .read(&session_of(&outcome))
        .expect("readable")
        .expect("a record");
    assert_eq!(record.harness, HarnessKind::Codex);
}

/// The session's state when the run says it is running, read from its record.
#[derive(Debug)]
struct StateAtRunning {
    sessions: Sessions,
    session: Mutex<Option<SessionId>>,
    seen: Mutex<Option<SessionState>>,
}

impl EventSink for StateAtRunning {
    fn emit(&self, event: Event) {
        match event {
            Event::Session { started, .. } => {
                *self.session.lock().expect("not poisoned") = Some(started.session_id);
            }
            Event::Progress {
                phase: Phase::Running,
                ..
            } => {
                let session = self
                    .session
                    .lock()
                    .expect("not poisoned")
                    .expect("a session");
                let record = self.sessions.read(&session).expect("readable");
                *self.seen.lock().expect("not poisoned") = record.map(|record| record.state);
            }
            _ => {}
        }
    }
}

/// Codex names its thread before it is ready, so a new session is `active` while its first turn
/// runs.
#[tokio::test]
async fn a_new_session_is_active_once_codex_names_its_thread() {
    let f = fixture("", &[], &Scenario::codex_headless("looks good")).await;
    let sink = Arc::new(StateAtRunning {
        sessions: f.sessions(),
        session: Mutex::new(None),
        seen: Mutex::new(None),
    });
    let cx = f
        .context(&[])
        .with_events(Arc::<StateAtRunning>::clone(&sink));

    let outcome = f.run_in(&cx, request()).await;

    f.assert_ok(&outcome);
    assert_eq!(
        *sink.seen.lock().expect("not poisoned"),
        Some(SessionState::Active)
    );
}

/// The host's provider `corp`, with a bearer token, a query parameter, and the keys Codex treats as
/// able to hold a credential, each with a dummy one.
const CORP: &str = "model_provider = \"corp\"\n\n[model_providers.corp]\nname = \"Corp\"\nbase_url = \"https://llm.corp.example/v1\"\nexperimental_bearer_token = \"corp-7f3a9c\"\nquery_params = { api-version = \"2025-01\" }\nmodel_catalog_url = \"https://llm.corp.example/models?key=cat-5e1d\"\nauth = { command = \"corp-token\", args = [\"auth-8b2c\"] }\naws = { credential_export = { command = \"aws-export\", args = [\"aws-4d7e\"] } }\ngateway_oauth = { credential_export = { command = \"gw-export\", args = [\"gw-9a1f\"] } }\n";

/// The dummy credentials of [`CORP`]'s keys that Codex treats as able to hold one.
const CORP_CREDENTIALS: [&str; 4] = ["cat-5e1d", "auth-8b2c", "aws-4d7e", "gw-9a1f"];

#[tokio::test]
async fn a_resume_continues_the_thread() {
    let f = fixture("", &[], &Scenario::codex_headless("first")).await;
    host_config(&f, CORP);
    let first = f.run(request()).await;
    f.assert_ok(&first);
    f.play(&Scenario::codex_resumed("second"));

    let outcome = f.resume(resume_request(session_of(&first))).await;

    f.assert_ok(&outcome);
    let [start, resumed] = f.conversations().try_into().expect("two starts");
    let resume = line_of(&resumed, "thread/resume");
    assert_eq!(resume["params"]["threadId"], CODEX_THREAD);
    for (invocation, opened) in [(&start, "thread/start"), (&resumed, "thread/resume")] {
        assert_eq!(
            invocation.env.get("PANDRA_CODEX_P1").map(String::as_str),
            Some("corp-7f3a9c")
        );
        let config = &line_of(invocation, opened)["params"]["config"];
        assert_eq!(
            config["model_providers.corp.query_params"],
            serde_json::json!({"api-version": "2025-01"})
        );
        assert_eq!(
            [
                &config["model_providers.corp.model_catalog_url"],
                &config["model_providers.corp.auth"],
                &config["model_providers.corp.aws"],
                &config["model_providers.corp.gateway_oauth"],
            ],
            [
                &serde_json::json!("https://llm.corp.example/models?key=cat-5e1d"),
                &serde_json::json!({"command": "corp-token", "args": ["auth-8b2c"]}),
                &serde_json::json!({"credential_export": {"command": "aws-export", "args": ["aws-4d7e"]}}),
                &serde_json::json!({"credential_export": {"command": "gw-export", "args": ["gw-9a1f"]}}),
            ],
            "{opened}"
        );
        for credential in CORP_CREDENTIALS {
            assert!(
                invocation.argv.iter().all(|arg| !arg.contains(credential)),
                "{credential} in the arguments: {:?}",
                invocation.argv
            );
        }
    }
    for secret in iter::once("corp-7f3a9c").chain(CORP_CREDENTIALS) {
        assert_secret_absent(&f.data_dir(), secret);
    }
}

#[tokio::test]
async fn a_target_api_key_never_reaches_disk() {
    let config = "[defaults]\ntarget = \"c\"\n\n[targets.c]\nharness = \"codex\"\nenv.CODEX_API_KEY = { secret = \"k\" }\n\n[secrets.k]\nfile = \"/nonexistent/pandra-test/key\"\n";
    let f = fixture(
        config,
        &[("PANDRA_SECRET_K", "sk-real-7f3a9c")],
        &Scenario::codex_headless("ok"),
    )
    .await;

    let outcome = f
        .run(RunRequest {
            harness: None,
            ..request()
        })
        .await;

    f.assert_ok(&outcome);
    let [start] = f.conversations().try_into().expect("one start");
    assert!(!start.env.contains_key("CODEX_API_KEY"), "{:?}", start.env);
    let key = start
        .env
        .get("PANDRA_CODEX_API_KEY")
        .expect("the credential");
    assert!(key.starts_with("pandra-ph-"), "{key}");
    assert_secret_absent(&f.data_dir(), "sk-real-7f3a9c");
}

#[tokio::test]
async fn a_missing_login_names_codex() {
    let f = fixture("", &[], &Scenario::codex_logged_out()).await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessNotLoggedIn, "{error:?}");
    let config = f.options().config_file.expect("a configuration file");
    let config = config.display();
    assert_eq!(
        commands(&error),
        [
            format!("pandra --config-file {config} harness login codex"),
            format!(
                "pandra --config-file {config} config target set NAME --harness codex --login api-key --secret SECRET"
            ),
            format!(
                "pandra --config-file {config} run . --workspace new --target NAME --harness codex --headless --prompt 'Review it.'"
            ),
        ],
        "{error:?}"
    );
}

/// A configuration file the environment chose is named in the sign-in step, since the shell the
/// user signs in from may not set `PANDRA_CONFIG_FILE`.
#[tokio::test]
async fn the_sign_in_step_names_a_file_the_environment_chose() {
    let f = fixture("", &[], &Scenario::codex_logged_out()).await;
    let chosen = f.temp.path().join("chosen.toml");
    fs::write(&chosen, "").expect("write the configuration the environment chose");
    let cx = f.context_with(
        pandra_ops::ContextOptions {
            config_file: None,
            ..f.options()
        },
        &[("PANDRA_CONFIG_FILE", chosen.display().to_string())],
    );

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessNotLoggedIn, "{error:?}");
    assert_eq!(
        commands(&error)[0],
        format!(
            "pandra --config-file {} harness login codex",
            chosen.display()
        )
    );
}

/// A relative `CODEX_HOME` names a directory under the one Pandra started in, as the user's own
/// Codex started there reads it, so the link and its new directory are made there.
#[tokio::test]
async fn a_relative_codex_home_is_linked_where_codex_reads_it() {
    let f = fixture(
        "",
        &[("CODEX_HOME", "codex-home")],
        &Scenario::codex_headless("ok"),
    )
    .await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let host = f.project().join("codex-home");
    assert!(host.is_dir(), "{}", host.display());
    assert_eq!(
        fs::read_link(codex_home(&f).join("auth.json")).expect("a link"),
        host.join("auth.json")
    );
}

/// The commands of `error`'s steps, as printed.
fn commands(error: &pandra_protocol::ErrorObject) -> Vec<String> {
    error
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn a_configured_read_only_runs_in_the_read_only_sandbox() {
    let config = "[defaults]\npermission-mode = \"read-only\"\n";
    let f = fixture(config, &[], &Scenario::codex_read_only("looks good")).await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(answer(&f).as_deref(), Some("looks good"));
    let [start] = f.conversations().try_into().expect("one start");
    let params = &line_of(&start, "thread/start")["params"];
    assert_eq!(
        (&params["approvalPolicy"], &params["sandbox"]),
        (&json!("never"), &json!("read-only"))
    );
}

#[tokio::test]
async fn rules_in_the_home_refuse_read_only_but_not_auto() {
    let f = fixture("", &[], &Scenario::codex_headless("first")).await;
    let first = f.run(request()).await;
    f.assert_ok(&first);
    let rules = codex_home(&f).join("rules");
    fs::create_dir(&rules).expect("create the rules directory");
    fs::write(
        rules.join("default.rules"),
        "prefix_rule(pattern=[\"rm\"], decision=\"allow\")\n",
    )
    .expect("write a rule");
    f.configure("[defaults]\npermission-mode = \"read-only\"\n");

    let refused = f.resume(resume_request(session_of(&first))).await;

    assert_eq!(refused.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        error.code,
        ErrorCode::PermissionModeUnavailable,
        "{error:?}"
    );
    assert_eq!(
        error.message,
        format!(
            "{} would let the harness act beyond read-only; remove it, or run in auto",
            rules.join("default.rules").display()
        )
    );
    assert_eq!(f.conversations().len(), 1, "Codex is not started");
    f.configure("");
    f.play(&Scenario::codex_resumed("second"));
    let resumed = f.resume(resume_request(session_of(&first))).await;
    f.assert_ok(&resumed);
}

/// The new session's step keeps the resume's `--permission-mode`, which a run without it would
/// replace with the configured `bypass`.
#[tokio::test]
async fn a_thread_of_another_provider_needs_a_new_session() {
    let f = fixture("", &[], &Scenario::codex_headless("first")).await;
    let first = f.run(request()).await;
    f.assert_ok(&first);
    f.play(&Scenario::codex_provider_mismatch());
    f.configure("[defaults]\npermission-mode = \"bypass\"\n");

    let outcome = f
        .resume(ResumeRequest {
            options: pandra_ops::RunOptions {
                permission: Some(PermissionMode::ReadOnly),
                ..pandra_ops::RunOptions::default()
            },
            ..resume_request(session_of(&first))
        })
        .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessProviderMismatch, "{error:?}");
    let steps: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    let project = f.temp.path().join("reviewer");
    assert_eq!(
        steps,
        [format!(
            "pandra --config-file {} run {} --permission-mode read-only --prompt ...",
            f.temp.path().join("config.toml").display(),
            project.display()
        )],
        "{error:?}"
    );
}

/// Codex refusing the prompt's `turn/start` fails the run with its reason: a refusal as the
/// prompt's rejection, a thread of another provider as the harness's failure.
#[tokio::test]
async fn a_refused_turn_start_fails_the_run() {
    for (name, error, code) in [
        (
            "a refusal",
            json!({"code": -32600, "message": "the turn could not start"}),
            ErrorCode::HarnessFailed,
        ),
        (
            "another provider",
            json!({
                "code": -32600,
                "data": {"type": "modelProviderMismatch", "modelProvider": "openai", "currentModelProvider": "pandra-openai"},
                "message": "This chat uses openai, but your current provider is pandra-openai.",
            }),
            ErrorCode::HarnessProviderMismatch,
        ),
    ] {
        let f = fixture("", &[], &Scenario::codex_turn_refused(&error)).await;

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), f.run(request()))
            .await
            .unwrap_or_else(|_| panic!("{name}: the run ends within 10 seconds"));

        assert_eq!(outcome.exit_code(), 1, "{name}");
        let error = f.last_error();
        assert_eq!(error.code, code, "{name}: {error:?}");
    }
}

/// The skills of other tools stay off, the workspace's always and the user's own unless
/// `skill-sources` holds `home`.
#[tokio::test]
async fn other_tools_skills_are_disabled() {
    // (case, configuration, whether the home's skill is disabled)
    let rows = [
        ("the default", "", true),
        (
            "skill-sources = [\"home\"]",
            "[defaults]\nskill-sources = [\"home\"]\n",
            false,
        ),
    ];
    for (case, config, home_disabled) in rows {
        let f = fixture(config, &[], &Scenario::codex_headless("ok")).await;
        let workspace = f.temp.path().join("work");
        let skill = |dir: &std::path::Path| {
            let dir = dir.join(".agents/skills/x");
            fs::create_dir_all(&dir).expect("create the skill");
            let file = dir.join("SKILL.md");
            fs::write(&file, "---\nname: x\ndescription: Planted.\n---\n")
                .expect("write the skill");
            fs::canonicalize(file).expect("canonical")
        };
        let in_workspace = skill(&workspace);
        let in_home = skill(&f.temp.path().join("home"));
        // A skill kept elsewhere and linked into the home's directory, as dotfiles do.
        let dotfiles = f.temp.path().join("dotfiles/y");
        fs::create_dir_all(&dotfiles).expect("create the linked skill");
        fs::write(
            dotfiles.join("SKILL.md"),
            "---\nname: y\ndescription: Linked.\n---\n",
        )
        .expect("write the linked skill");
        std::os::unix::fs::symlink(&dotfiles, f.temp.path().join("home/.agents/skills/y"))
            .expect("link the skill");
        let linked = fs::canonicalize(dotfiles.join("SKILL.md")).expect("canonical");

        let outcome = f
            .run(RunRequest {
                workspace: WorkspaceChoice::Directory(workspace),
                ..request()
            })
            .await;

        f.assert_ok(&outcome);
        let [start] = f.conversations().try_into().expect("one start");
        let skills = start
            .argv
            .iter()
            .find(|arg| arg.starts_with("skills.config="))
            .expect("the skills override");
        let disabled = |file: &std::path::Path| {
            skills.contains(&format!(
                "{{ path = \"{}\", enabled = false }}",
                file.display()
            ))
        };
        assert!(
            disabled(&in_workspace),
            "{case}: the workspace's in {skills}"
        );
        assert_eq!(
            disabled(&in_home),
            home_disabled,
            "{case}: the home's in {skills}"
        );
        assert_eq!(
            disabled(&linked),
            home_disabled,
            "{case}: the home's linked one in {skills}"
        );
    }
}

/// The home's and the repository's instructions begin `developer_instructions`, in that order,
/// and the skill guide the sources also hold is left out without a warning.
#[tokio::test]
async fn home_and_repo_reach_codex() {
    let host = TempDir::new();
    let codex_dir = host.path().join("codex-home");
    fs::create_dir_all(&codex_dir).expect("create the host's Codex home");
    fs::write(codex_dir.join("AGENTS.md"), "Home.\n").expect("write the home's AGENTS.md");
    let f = fixture(
        "[defaults]\ninstruction-sources = [\"skill-guide\", \"home\", \"repo\"]\n",
        &[("CODEX_HOME", &codex_dir.display().to_string())],
        &Scenario::codex_headless("ok"),
    )
    .await;
    fs::write(
        f.temp.path().join("reviewer/instructions.md"),
        PACKAGE_INSTRUCTIONS,
    )
    .expect("write the package's instructions");
    let repo = f.temp.path().join("R");
    // A run in a repository reads it with Git.
    link_git(&f.temp.path().join("bin"));
    GitFixture::init(&repo);
    fs::write(repo.join("AGENTS.override.md"), "Repo.\n").expect("write the override");

    let outcome = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(repo),
            ..request()
        })
        .await;

    f.assert_ok(&outcome);
    let config: toml_edit::DocumentMut = fs::read_to_string(codex_home(&f).join("config.toml"))
        .expect("the home's config.toml")
        .parse()
        .expect("TOML");
    assert_eq!(
        config["developer_instructions"].as_str(),
        Some("Home.\n\nRepo.\n\nReview the change.\n")
    );
    assert_eq!(f.warnings(), []);
}

#[tokio::test]
async fn a_tui_run_relays_the_thread_settings() {
    let start = json!({"id": 1, "method": "thread/start", "params": {"approvalPolicy": "untrusted", "sandbox": "read-only", "config": {"features.x": true}}});
    let answer = json!({"id": 1, "result": {}});
    let scenario = Scenario {
        version: "codex-cli 0.167.2".to_owned(),
        steps: vec![
            // The TUI opens a thread and quits, closing its connection before it exits.
            Step::Attached(vec![
                Step::Emit(start),
                Step::Expect {
                    pattern: answer.clone(),
                    bind: BTreeMap::new(),
                    ack: None,
                },
            ]),
            // The app server answers and runs until its input closes.
            Step::Expect {
                pattern: json!({"method": "thread/start"}),
                bind: BTreeMap::new(),
                ack: None,
            },
            Step::Emit(answer),
            Step::WaitEof,
            // Only a server whose input closed gets here: SIGTERM, after the close grace, would
            // end it before.
            Step::WriteFile {
                path: "${env:HOME}/input-closed".to_owned(),
                contents: String::new(),
            },
        ],
    };
    let f = fixture("", &[("A", "tok-7f3a9c")], &scenario).await;
    host_config(&f, CORP);
    f.define(&stdio_server("one", "TOKEN"));
    let config = assigned(&f, &[("one", "a")], &npm_grant);
    f.configure(&format!(
        "{config}\n[defaults.env]\nCORP_FLAG = \"configured-5c1e\"\n"
    ));
    let request = RunRequest {
        prompt: PromptChoice::Text(String::new()),
        interaction: InteractionMode::Tui,
        ..request()
    };

    let outcome = pandra_ops::run_tui_in(&f.context(&[]), request, f.temp.path()).await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.recorded());
    assert!(
        f.temp.path().join("home/input-closed").exists(),
        "the server's input closes once the TUI exited"
    );
    let [server] = f.conversations().try_into().expect("one app server");
    let params = &line_of(&server, "thread/start")["params"];
    assert_eq!(
        [&params["approvalPolicy"], &params["sandbox"]],
        [&json!("on-request"), &json!("workspace-write")]
    );
    let config = &params["config"];
    assert_eq!(config["features.x"], json!(true), "the TUI's own keys stay");
    assert!(config["mcp_servers"]["one"].is_object(), "{config}");
    assert_eq!(
        config["model_providers.corp.query_params"],
        json!({"api-version": "2025-01"})
    );
    assert_eq!(
        config["model_providers.corp.auth"],
        json!({"command": "corp-token", "args": ["auth-8b2c"]})
    );
    let client = f
        .harness()
        .invocations()
        .into_iter()
        .find(|invocation| invocation.argv.iter().any(|arg| arg == "--remote"))
        .expect("the TUI started");
    let corp = iter::once("corp-7f3a9c").chain(CORP_CREDENTIALS);
    for credential in corp.clone().chain(["tok-7f3a9c"]) {
        for invocation in [&server, &client] {
            assert!(
                invocation.argv.iter().all(|arg| !arg.contains(credential)),
                "{credential} in the arguments: {:?}",
                invocation.argv
            );
        }
    }
    // The MCP server's secret is read from the shell's own variable `A`, which the TUI inherits
    // with the rest of the shell's environment.
    for credential in corp {
        assert!(
            client.env.values().all(|value| !value.contains(credential)),
            "{credential} in the TUI's environment"
        );
    }
    // The configured variables, the MCP server's secret, the provider's token, and the hooks'
    // variables are the app server's alone.
    for variable in ["CORP_FLAG", "TOKEN", "PANDRA_CODEX_P1", "PANDRA_TUI_SOCKET"] {
        assert!(
            server.env.contains_key(variable),
            "{variable} reaches the app server"
        );
        assert!(
            !client.env.contains_key(variable),
            "{variable} in the TUI's environment"
        );
    }
}

/// The text of `AGENTS.md` in these tests, and of the package's instructions after it.
const AGENTS_MD: &str = "Be brief.\n";

/// A configuration that adds the Pandra-level instructions to every run.
const INSTRUCTIONS_ON: &str = "[defaults]\ninstruction-sources = [\"pandra\"]\n";

/// [`INSTRUCTIONS_ON`] and `instructions-mode = "replace"` for the project of `f`.
fn replacing(f: &RunFixture) -> String {
    format!(
        "{INSTRUCTIONS_ON}\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
        f.identity()
    )
}

/// The package's instructions in the tests below, with a trailing blank line the join trims.
const PACKAGE_INSTRUCTIONS: &str = "Review the change.\n\n";

/// `AGENTS_MD`, then `PACKAGE_INSTRUCTIONS`, as a run passes them.
const JOINED: &str = "Be brief.\n\nReview the change.\n";

/// A fixture with `AGENTS_MD` beside its configuration, which adds it, and `PACKAGE_INSTRUCTIONS`
/// in its package.
async fn instructed() -> RunFixture {
    let f = fixture(INSTRUCTIONS_ON, &[], &Scenario::codex_headless("ok")).await;
    fs::write(f.temp.path().join("AGENTS.md"), AGENTS_MD).expect("write AGENTS.md");
    fs::write(
        f.temp.path().join("reviewer/instructions.md"),
        PACKAGE_INSTRUCTIONS,
    )
    .expect("write the package's instructions");
    f
}

/// A headless resume of `session` with a prompt.
fn resume_request(session: SessionId) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

/// The `CODEX_HOME` of the one start of `f`.
fn codex_home(f: &RunFixture) -> std::path::PathBuf {
    let [start] = f.conversations().try_into().expect("one start");
    start.env["CODEX_HOME"].clone().into()
}

#[tokio::test]
async fn agents_md_comes_before_the_replacing_package_instructions() {
    let f = instructed().await;
    f.configure(&replacing(&f));

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let replaced = fs::read_to_string(codex_home(&f).join("instructions.md"));
    assert_eq!(replaced.expect("the replacing file"), JOINED);
}

/// In append mode, Codex keeps its first launch's developer instructions in the thread, so a
/// resume records them beside its own; in replace mode it reads the instructions file anew at
/// every request, so a resume records only its own.
#[tokio::test]
async fn a_codex_resume_records_its_first_launch_instructions() {
    let digest = |text: &[u8]| pandra_package::Digest::sha256(text).hex();
    let rows = [
        ("append", vec![digest(b"Be brief.\n")]),
        ("replace", vec![]),
    ];
    for (mode, first_launch) in rows {
        let f = instructed().await;
        f.configure(&format!(
            "{INSTRUCTIONS_ON}\n[agents.\"{}\"]\ninstructions-mode = \"{mode}\"\n",
            f.identity()
        ));
        let first = f.run(request()).await;
        f.assert_ok(&first);
        fs::write(f.temp.path().join("AGENTS.md"), "Be terse.\n").expect("change AGENTS.md");
        f.play(&Scenario::codex_resumed("again"));

        let outcome = f.resume(resume_request(session_of(&first))).await;

        f.assert_ok(&outcome);
        let sessions = f.sessions();
        let record = sessions
            .read(&session_of(&first))
            .expect("read")
            .expect("a record");
        let run = record.runs.last().expect("the resume");
        let added = sessions
            .read_run(&run.run_id)
            .expect("read")
            .expect("a run")
            .added;
        let digests = |recorded: Vec<pandra_protocol::RecordedInstructions>| -> Vec<String> {
            recorded.into_iter().map(|i| i.sha256).collect()
        };
        assert_eq!(
            digests(added.instructions),
            [digest(b"Be terse.\n")],
            "{mode}"
        );
        assert_eq!(
            digests(added.first_launch_instructions),
            first_launch,
            "{mode}"
        );
    }
}

/// A command that reads a skill in the session's harness home is titled by the skill.
#[tokio::test]
async fn a_read_of_the_home_s_skills_is_titled_by_the_skill() {
    let mut scenario = Scenario::codex_headless("read");
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["method"] == "turn/started"))
        .expect("the turn starts");
    scenario.steps.insert(
        started + 1,
        Step::Emit(json!({
            "method": "item/started",
            "params": {"threadId": CODEX_THREAD, "turnId": "turn-1", "item": {
                "type": "commandExecution",
                "id": "cmd-1",
                "command": "cat ${env:CODEX_HOME}/skills/review/SKILL.md",
                "status": "inProgress",
            }},
        })),
    );
    let f = fixture("", &[], &scenario).await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(titles(&f), ["Skill: review"]);
}
