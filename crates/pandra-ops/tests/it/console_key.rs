//! Claude Code's Console key in a run on the host: read from the user's global configuration file,
//! handed to the harness only as the proxy's placeholder, and left unused with a warning when the
//! proxy cannot carry it.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{PromptChoice, RunRequest, run_tui_in};
use pandra_protocol::{Event, InteractionMode, IssueCode, Outcome, SessionId};
use pandra_state::home_dir;
use pandra_test_support::{
    HttpResponse, Invocation, Scenario, Step, TlsServer, assert_secret_absent,
};
use serde_json::Value;

use crate::common::runs::{RunFixture, request};

/// The key the user's global configuration file holds.
const KEY: &str = "sk-ant-api03-canary-5e81d0c2a7f4";

/// The global configuration file that holds [`KEY`].
fn global_file() -> String {
    format!(r#"{{"primaryApiKey":"{KEY}"}}"#)
}

/// A fixture whose fake Claude Code plays `scenario` with `vars`, and whose home holds
/// `.claude.json` with [`KEY`].
async fn fixture(scenario: &Scenario, vars: &[(&str, &str)]) -> RunFixture {
    let f = RunFixture::builder()
        .scenario(scenario)
        .vars(vars)
        .build()
        .await;
    fs::create_dir_all(home(&f)).expect("create the home");
    fs::write(home(&f).join(".claude.json"), global_file()).expect("write the global file");
    f
}

fn home(f: &RunFixture) -> PathBuf {
    f.temp.path().join("home")
}

/// A TUI that writes the conversation's transcript and exits, so its session stays.
fn tui() -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![Step::Exit(0)],
    }
    .with_transcript()
}

fn tui_request() -> RunRequest {
    RunRequest {
        prompt: PromptChoice::Text(String::new()),
        interaction: InteractionMode::Tui,
        ..request()
    }
}

/// The harness's starts, its `--version` probes left out.
fn starts(f: &RunFixture) -> Vec<Invocation> {
    f.harness()
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.argv.get(1..) != Some(&["--version".to_owned()][..]))
        .collect()
}

/// The `ANTHROPIC_API_KEY` of the harness's only start.
fn api_key(f: &RunFixture) -> Option<String> {
    let [start] = starts(f).try_into().expect("one start");
    start.env.get("ANTHROPIC_API_KEY").cloned()
}

fn session_of(f: &RunFixture) -> SessionId {
    f.recorded()
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Result(result) => result.session_id,
            _ => None,
        })
        .expect("a result names the session")
}

/// The commands of the `harness_login_unused` warnings the run emitted.
fn warned_commands(f: &RunFixture) -> Vec<Vec<String>> {
    f.warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::HarnessLoginUnused)
        .map(|issue| {
            issue.details.expect("details")["remediation"]
                .as_array()
                .expect("steps")
                .iter()
                .map(|step| step["command"].as_str().expect("a command").to_owned())
                .collect()
        })
        .collect()
}

/// The message of the one `harness_login_unused` warning.
fn warned_message(f: &RunFixture) -> String {
    let [issue] = f
        .warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::HarnessLoginUnused)
        .collect::<Vec<_>>()
        .try_into()
        .expect("one warning");
    issue.message
}

const TARGET_STEP: &str =
    "pandra config target set NAME --harness claude-code --login api-key --secret SECRET";
const PROXY_OFF_STEP: &str = "pandra config set harnesses.claude-code.secret-proxy false";
const RUN_ON_TARGET: &str =
    "pandra run . --workspace new --target NAME --headless --prompt 'Review the diff.'";
const CERT_MESSAGE: &str = "the Claude Code Console key is not used: CLAUDE_CODE_CLIENT_CERT is set, and Pandra's proxy cannot present a client certificate";

#[tokio::test]
async fn the_key_reaches_the_origin_through_the_proxy() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hi"));
    let ca = server.ca_file();
    let mut scenario = Scenario::answer("done");
    scenario.steps.insert(
        0,
        Step::Fetch {
            url: server.url("/v1/messages"),
            headers: BTreeMap::from([(
                "x-api-key".to_owned(),
                "${env:ANTHROPIC_API_KEY}".to_owned(),
            )]),
            record: "fetch.json".to_owned(),
        },
    );
    let base = server.url("");
    let f = fixture(
        &scenario,
        &[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
            ("ANTHROPIC_BASE_URL", &base),
        ],
    )
    .await;

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let fetched: Value =
        serde_json::from_slice(&fs::read(f.bin().join("fetch.json")).expect("the fetch's record"))
            .expect("JSON");
    assert_eq!(fetched["status"], 200, "{fetched}");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("x-api-key"), Some(KEY));
    let placeholder = api_key(&f).expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert_secret_absent(&f.data_dir(), KEY);
}

#[tokio::test]
async fn the_users_own_choice_wins_over_the_key() {
    // The shell's key reaches the harness as it is.
    let f = fixture(
        &Scenario::answer("done"),
        &[("ANTHROPIC_API_KEY", "sk-shell")],
    )
    .await;
    f.assert_ok(&f.run(request()).await);
    assert_eq!(api_key(&f).as_deref(), Some("sk-shell"), "the shell's key");

    // A target's key, here handed over as its value, takes the key's place.
    let f = fixture(&Scenario::answer("done"), &[]).await;
    let key = f.temp.path().join("target-key");
    fs::write(&key, "sk-target").expect("write the target's key");
    f.configure(&format!(
        "[defaults]\ntarget = \"w\"\n\n[harnesses.claude-code]\nsecret-proxy = false\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"k\" }}\n\n[secrets.k]\nfile = \"{}\"\n",
        key.display()
    ));
    f.assert_ok(&f.run(request()).await);
    assert_eq!(api_key(&f).as_deref(), Some("sk-target"), "a target");
}

#[tokio::test]
async fn a_tui_with_the_proxy_off_approves_a_placeholder() {
    let f = fixture(&tui(), &[]).await;
    f.configure("[harnesses.claude-code]\nsecret-proxy = false\n");

    let outcome = run_tui_in(&f.context(&[]), tui_request(), f.temp.path()).await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.errors());
    let placeholder = api_key(&f).expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    let session_file = home_dir(&f.data_dir(), &session_of(&f)).join(".claude.json");
    let approved: Value =
        serde_json::from_slice(&fs::read(session_file).expect("the session's file")).expect("JSON");
    let suffix = &placeholder[placeholder.len() - 20..];
    assert_eq!(
        approved["customApiKeyResponses"]["approved"],
        serde_json::json!([suffix])
    );
    assert_secret_absent(&f.data_dir(), KEY);
    assert_secret_absent(&f.data_dir(), &KEY[KEY.len() - 20..]);
}

#[tokio::test]
async fn a_resume_gets_the_key_as_a_placeholder() {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    f.assert_ok(&f.run(request()).await);

    let resumed = f
        .resume(ResumeRequest {
            session: SessionChoice::Named(session_of(&f).to_string()),
            prompt: ResumePrompt::Text("Go on.".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        })
        .await;

    f.assert_ok(&resumed);
    let [_, again] = f.conversations().try_into().expect("two conversations");
    let placeholder = again.env.get("ANTHROPIC_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
}

#[tokio::test]
async fn a_client_certificate_leaves_the_key_unused_with_a_warning() {
    for (name, config) in [
        ("proxy on", ""),
        (
            "proxy off",
            "[harnesses.claude-code]\nsecret-proxy = false\n",
        ),
    ] {
        let f = fixture(
            &Scenario::answer("done"),
            &[("CLAUDE_CODE_CLIENT_CERT", "/c.pem")],
        )
        .await;
        f.configure(config);

        let outcome = f.run(request()).await;

        f.assert_ok(&outcome);
        let [start] = f.conversations().try_into().expect("one conversation");
        assert!(!start.env.contains_key("ANTHROPIC_API_KEY"), "{name}");
        assert!(!start.env.contains_key("HTTPS_PROXY"), "{name}");
        assert_eq!(warned_message(&f), CERT_MESSAGE, "{name}");
        assert_eq!(
            warned_commands(&f),
            [[TARGET_STEP, PROXY_OFF_STEP, RUN_ON_TARGET]],
            "{name}"
        );
        let events = f.recorded();
        let warned = events.iter().position(|event| {
            matches!(event, Event::Warning(issue) if issue.code == IssueCode::HarnessLoginUnused)
        });
        let session = events
            .iter()
            .position(|event| matches!(event, Event::Session { .. }));
        assert!(warned < session && warned.is_some(), "{name}: {events:?}");
    }
}

#[tokio::test]
async fn the_warning_on_a_resume_leaves_out_the_target_run() {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    f.assert_ok(&f.run(request()).await);
    let cx = f.context(&[("CLAUDE_CODE_CLIENT_CERT", "/c.pem".to_owned())]);

    let resumed = f
        .resume_in(
            &cx,
            ResumeRequest {
                session: SessionChoice::Named(session_of(&f).to_string()),
                prompt: ResumePrompt::Text("Go on.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: pandra_ops::RunOptions::default(),
            },
        )
        .await;

    f.assert_ok(&resumed);
    assert_eq!(warned_commands(&f), [[TARGET_STEP, PROXY_OFF_STEP]]);
}

#[tokio::test]
async fn the_warning_comes_before_a_tui_takes_the_terminal() {
    let f = fixture(&tui(), &[("CLAUDE_CODE_CLIENT_CERT", "/c.pem")]).await;

    let outcome = run_tui_in(&f.context(&[]), tui_request(), f.temp.path()).await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.errors());
    let events = f.recorded();
    let warned = events.iter().position(|event| {
        matches!(event, Event::Warning(issue) if issue.code == IssueCode::HarnessLoginUnused)
    });
    let taken = events
        .iter()
        .position(|event| matches!(event, Event::HarnessTakesTerminal));
    assert!(warned.is_some() && warned < taken, "{events:?}");
}

#[tokio::test]
async fn a_base_url_in_the_settings_asks_for_it_on_the_target() {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    let settings = home(&f).join(".claude");
    fs::create_dir_all(&settings).expect("create the configuration directory");
    fs::write(
        settings.join("settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://gateway.example.test"}}"#,
    )
    .expect("write the settings");

    f.assert_ok(&f.run(request()).await);

    assert_eq!(
        warned_commands(&f),
        [[
            TARGET_STEP,
            "pandra config set --target NAME env.ANTHROPIC_BASE_URL URL",
            RUN_ON_TARGET,
        ]]
    );
    assert_eq!(api_key(&f), None);
}

#[tokio::test]
async fn a_shell_key_beside_a_certificate_is_silent() {
    let f = fixture(
        &Scenario::answer("done"),
        &[
            ("CLAUDE_CODE_CLIENT_CERT", "/c.pem"),
            ("ANTHROPIC_API_KEY", "sk-shell"),
        ],
    )
    .await;

    f.assert_ok(&f.run(request()).await);

    assert_eq!(warned_commands(&f), Vec::<Vec<String>>::new());
    assert_eq!(api_key(&f).as_deref(), Some("sk-shell"));
}

#[tokio::test]
async fn an_imported_setting_survives_beside_the_key() {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    let settings = home(&f).join(".claude");
    fs::create_dir_all(&settings).expect("create the configuration directory");
    fs::write(
        settings.join("settings.json"),
        r#"{"env":{"ANTHROPIC_MODEL":"claude-verify-model"}}"#,
    )
    .expect("write the settings");

    f.assert_ok(&f.run(request()).await);

    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        start.env.get("ANTHROPIC_MODEL").map(String::as_str),
        Some("claude-verify-model")
    );
    let placeholder = start.env.get("ANTHROPIC_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
}

#[tokio::test]
async fn a_linked_global_file_is_read() {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    let elsewhere = f.temp.path().join("dotfiles-claude.json");
    fs::rename(home(&f).join(".claude.json"), &elsewhere).expect("move the file");
    std::os::unix::fs::symlink(&elsewhere, home(&f).join(".claude.json")).expect("link it");

    f.assert_ok(&f.run(request()).await);

    let placeholder = api_key(&f).expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
}

/// The most bytes of a global configuration file Pandra reads, as the spec states it.
const GLOBAL_BOUND: usize = 16 * 1024 * 1024;

/// A fixture whose `.claude.json` holds the key, padded with blanks to `length` bytes.
async fn padded(length: usize) -> RunFixture {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    let mut text = global_file().into_bytes();
    text.resize(length, b' ');
    fs::write(home(&f).join(".claude.json"), text).expect("write the global file");
    f
}

#[tokio::test]
async fn a_global_file_at_its_bound_gives_the_key() {
    let f = padded(GLOBAL_BOUND).await;

    f.assert_ok(&f.run(request()).await);

    let placeholder = api_key(&f).expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
}

#[tokio::test]
async fn a_global_file_past_its_bound_warns() {
    let f = padded(GLOBAL_BOUND + 1).await;

    f.assert_ok(&f.run(request()).await);

    assert_eq!(api_key(&f), None);
    assert_eq!(
        warned_message(&f),
        format!(
            "the Claude Code Console key is not used: {} is longer than the 16 MiB Pandra reads",
            home(&f).join(".claude.json").display()
        )
    );
}

#[tokio::test]
async fn a_directory_where_a_file_is_read_is_absent() {
    let f = fixture(&Scenario::answer("done"), &[]).await;
    fs::create_dir_all(home(&f).join(".claude/.config.json")).expect("make the directory");

    f.assert_ok(&f.run(request()).await);

    let placeholder = api_key(&f).expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
}

#[tokio::test]
async fn a_shell_key_leaves_the_stored_files_unread() {
    let f = fixture(
        &Scenario::answer("done"),
        &[("ANTHROPIC_API_KEY", "sk-shell")],
    )
    .await;
    // A link to itself, which no read can open.
    let config = home(&f).join(".claude/.config.json");
    fs::create_dir_all(config.parent().expect("a parent")).expect("create the directory");
    std::os::unix::fs::symlink(&config, &config).expect("link it");

    f.assert_ok(&f.run(request()).await);

    assert_eq!(api_key(&f).as_deref(), Some("sk-shell"));
}
