//! Runs on Antigravity CLI through the public operations, with the fake harness installed as
//! `agy`: what a run learns of its MCP servers from the folders `agy` writes.

use std::ops::ControlFlow;
use std::time::Duration;

use crate::common::runs::{self, RunFixture};
use pandra_ops::session::{
    LogSelection, LogsRequest, ResumePrompt, ResumeRequest, SessionChoice, session_logs,
};
use pandra_ops::{ContextOptions, OperationLimits, RunOutcome, RunRequest};
use pandra_protocol::{HarnessKind, InteractionMode, IssueCode, LogEvent, PermissionMode};
use pandra_test_support::{AGY_SESSION, Invocation, Scenario, Step};

mod added;
mod credential;
mod mcp;
mod modes;
mod workspace_items;
mod workspace_scan;

/// The answer the fake gives.
const ANSWER: &str = "Looks good.";

/// The position in an `agy` scenario of the step after the session's mode is set, the last
/// answer before the codec reports the harness ready.
const AFTER_READY: usize = 6;

/// A project `reviewer`, a home, and an empty configuration file, with the fake harness installed
/// as `agy` playing `scenario`, whose servers' folders the run waits for for `server_wait`.
async fn fixture(scenario: &Scenario, server_wait: Duration) -> RunFixture {
    RunFixture::builder()
        .program("agy")
        .scenario(scenario)
        .config_file("")
        .options(ContextOptions {
            limits: OperationLimits {
                server_wait: Some(server_wait),
                ..OperationLimits::default()
            },
            ..ContextOptions::default()
        })
        .build()
        .await
}

/// `scenario` with `steps` once the harness is ready.
fn when_ready(mut scenario: Scenario, steps: impl IntoIterator<Item = Step>) -> Scenario {
    scenario.steps.splice(AFTER_READY..AFTER_READY, steps);
    scenario
}

/// A run of the project on Antigravity CLI in `auto`.
fn request() -> RunRequest {
    RunRequest {
        harness: Some(HarnessKind::Antigravity),
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::Auto),
            ..pandra_ops::RunOptions::default()
        },
        ..runs::request()
    }
}

/// A resume in `auto` of the session `created` started.
async fn resume(f: &RunFixture, created: &RunOutcome) -> RunOutcome {
    let resume = ResumeRequest {
        session: SessionChoice::Named(created.result.session_id.expect("a session").to_string()),
        prompt: ResumePrompt::Text("Again?".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::Auto),
            ..pandra_ops::RunOptions::default()
        },
    };
    f.resume(resume).await
}

/// Whether the fake read a `session/prompt`.
fn prompted(invocation: &Invocation) -> bool {
    (invocation.stdin.iter()).any(|line| line.contains(r#""method":"session/prompt""#))
}

/// The configuration cannot set the variable that stops `agy`'s self-updater, which the adapter
/// sets in every run.
#[tokio::test]
async fn the_configuration_cannot_set_the_self_updater_variable() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .config_file("[defaults.env]\nAGY_CLI_DISABLE_AUTO_UPDATE = \"false\"\n")
        .build()
        .await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1, "the run failed");
    let error = f.last_error();
    let problems: Vec<(IssueCode, Option<&str>)> = (error.issues.iter())
        .map(|issue| {
            let key = issue
                .details
                .as_ref()
                .and_then(|details| details.pointer("/problems/0/key"));
            (issue.code, key.and_then(serde_json::Value::as_str))
        })
        .collect();
    assert_eq!(
        problems,
        [(
            IssueCode::ConfigurationInvalid,
            Some("defaults.env.AGY_CLI_DISABLE_AUTO_UPDATE")
        )]
    );
    assert!(f.conversations().is_empty(), "agy never started");
}

/// A headless run records the transcript `agy` keeps for the conversation it named, and the
/// session's log reads it.
#[tokio::test]
async fn a_headless_log_reads_agy_s_transcript() {
    let transcript = format!(
        "${{arg:--gemini_dir}}/antigravity-cli/brain/{AGY_SESSION}/.system_generated/logs/transcript_full.jsonl"
    );
    let line = r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-04T13:55:23Z","content":"<USER_REQUEST>\nReview it.\n</USER_REQUEST>"}"#;
    let scenario = when_ready(
        Scenario::agy_answer(ANSWER),
        [Step::WriteFile {
            path: transcript,
            contents: format!("{line}\n"),
        }],
    );
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&scenario)
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let session = outcome.result.session_id.expect("a session");
    let mut shown = Vec::new();
    let request = LogsRequest {
        session: session.to_string(),
        selection: LogSelection::Default,
        tail: None,
        since: None,
        follow: false,
    };
    session_logs(&f.context(&[]), &request, &mut |event| {
        shown.push(event);
        ControlFlow::Continue(())
    })
    .await
    .expect("the log");
    let texts: Vec<String> = (shown.iter())
        .filter_map(|event| match event {
            LogEvent::Activity(entry) => entry.activity.text.clone(),
            LogEvent::Warning(issue) => Some(format!("{:?}", issue.code)),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["Review it."]);
}
