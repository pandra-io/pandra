//! What a run on Antigravity CLI refuses before anything starts or before the prompt: a
//! permission mode `agy` lacks, the arguments Pandra owns, the settings it sets, and a prompt
//! `agy` may read as a command.

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{PromptChoice, RunOutcome, RunRequest};
use pandra_protocol::{InteractionMode, IssueCode, PermissionMode};
use pandra_test_support::{Scenario, workspace_bin};
use serde_json::Value;

use super::{ANSWER, request};
use crate::common::runs::RunFixture;

/// A fixture of `agy` answering, with `config` as its configuration file.
async fn configured(config: &str) -> RunFixture {
    RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .config_file(config)
        .build()
        .await
}

/// `read-only`, which `agy` lacks, is refused before anything starts, with a step for an agent in
/// `auto`, then the user's in `bypass`.
#[tokio::test]
async fn read_only_is_refused_before_anything_starts() {
    let f = configured("").await;
    let read_only = RunRequest {
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::ReadOnly),
            ..request().options
        },
        ..request()
    };

    let outcome = f.run(read_only).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PermissionModeUnavailable]);
    let steps: Vec<(String, bool, &str)> = (error.remediation.iter())
        .map(|step| {
            let command = step.command.clone().unwrap_or_default();
            let mode = command
                .split_once("--permission-mode ")
                .map_or_else(String::new, |(_, rest)| {
                    rest.split(' ').next().unwrap_or_default().to_owned()
                });
            (mode, step.needs_user, step.description.as_str())
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("auto".to_owned(), false, "run on antigravity in auto"),
            (
                "bypass".to_owned(),
                true,
                "run on antigravity with its permission checks skipped"
            ),
        ]
    );
    assert!(f.conversations().is_empty(), "agy never started");
    // The first step, run as printed, runs the agent.
    let printed = error.remediation[0].command.clone().expect("a command");
    let mut words = shlex::split(&printed).expect("a shell command line");
    words[0] = workspace_bin("pandra").to_string_lossy().into_owned();
    let cx = f.context(&[]);
    let out = crate::common::command_with_env(&words[0], cx.env_vars())
        .args(&words[1..])
        .current_dir(cx.current_dir())
        .output()
        .expect("the step ran");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{printed}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), ANSWER);
}

/// Each argument Pandra owns is refused before anything starts, in each of its forms.
#[tokio::test]
async fn owned_arguments_are_refused_before_anything_starts() {
    let rows: [(&str, &[&str], &str); 4] = [
        ("the home, joined", &["--gemini_dir=/tmp/x"], "--gemini_dir"),
        (
            "the home, dashed",
            &["--gemini-dir", "/tmp/x"],
            "--gemini-dir",
        ),
        ("the conversation, short", &["-r", "ID"], "-r"),
        (
            "print mode's schema",
            &["--json-schema", "S"],
            "--json-schema",
        ),
    ];
    for (row, args, flag) in rows {
        let f = configured("").await;
        let refused = RunRequest {
            options: pandra_ops::RunOptions {
                harness_args: args.iter().map(Into::into).collect(),
                ..request().options
            },
            ..request()
        };

        let outcome = f.run(refused).await;

        assert_eq!(outcome.exit_code(), 1, "{row}");
        let overlaps: Vec<(IssueCode, Option<Value>)> = (f.last_error().issues.iter())
            .map(|issue| (issue.code, issue.details.clone()))
            .collect();
        assert_eq!(
            overlaps,
            [(
                IssueCode::HarnessArgsOverlap,
                Some(serde_json::json!({ "overlaps": [flag] }))
            )],
            "{row}"
        );
        assert!(f.conversations().is_empty(), "{row}: agy never started");
    }
}

/// The configuration cannot set the workspaces a TUI run trusts, which Pandra sets, while it sets
/// `agy`'s other settings.
#[tokio::test]
async fn the_configuration_sets_every_setting_but_the_trusted_workspaces() {
    let refused = configured("[harnesses.antigravity.settings]\ntrustedWorkspaces = []\n").await;
    let kept = configured("[harnesses.antigravity.settings]\nmodelProvider = \"vertex\"\n").await;

    let outcome = refused.run(request()).await;
    let ran = kept.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let keys: Vec<Option<Value>> = (refused.last_error().issues.iter())
        .map(|issue| {
            (issue.details.as_ref()).and_then(|details| details.pointer("/problems/0/key").cloned())
        })
        .collect();
    assert_eq!(
        keys,
        [Some(Value::from(
            "harnesses.antigravity.settings.trustedWorkspaces"
        ))]
    );
    assert!(refused.conversations().is_empty(), "agy never started");
    kept.assert_ok(&ran);
}

/// `auto` that the session does not offer fails before the prompt, naming what auto mode needs,
/// with the one step `bypass`.
#[tokio::test]
async fn auto_the_session_lacks_fails_before_the_prompt_naming_its_needs() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_modes(&["default"]))
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            pandra_protocol::ErrorCode::PermissionModeUnavailable,
            "the harness runs in permission mode \"default\", not auto; auto mode needs a personal Google account, Linux or macOS, agy's terminal sandbox, and a location where Google offers it"
        )
    );
    let steps: Vec<String> = (error.remediation.iter())
        .filter_map(|step| step.command.clone())
        .collect();
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(steps[0].contains("--permission-mode bypass"), "{steps:?}");
    let [start] = f.conversations().try_into().expect("one conversation");
    assert!(!super::prompted(&start), "no prompt");
}

/// A missing login fails before the prompt as a missing login.
#[tokio::test]
async fn a_missing_login_fails_before_the_prompt() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_login_missing())
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(
        f.last_error().code,
        pandra_protocol::ErrorCode::HarnessNotLoggedIn
    );
}

/// `replace`, which `agy` cannot do, runs as `append`, with a warning, and the session records
/// `append`.
#[tokio::test]
async fn replace_runs_as_append_with_a_warning() {
    let f = configured("").await;
    std::fs::write(f.project().join("instructions.md"), "Review.\n").expect("write them");
    f.configure(&format!(
        "[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
        f.identity()
    ));

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let adjusted: Vec<Option<Value>> = (f.warnings().into_iter())
        .filter(|warning| warning.code == IssueCode::InstructionsModeAdjusted)
        .map(|warning| warning.details)
        .collect();
    assert_eq!(
        adjusted,
        [Some(
            serde_json::json!({"requested": "replace", "applied": "append"})
        )]
    );
    let record = f.record(&outcome.result.session_id.expect("a session"));
    assert_eq!(record.instructions_mode, None);
}

/// A prompt that starts with `/`, which `agy` may run as one of its commands, fails before `agy`
/// starts, naming the command, in a run and in a resume.
#[tokio::test]
async fn a_prompt_starting_with_a_slash_is_refused_before_agy_starts() {
    let f = configured("").await;
    let refused = |row: &str, outcome: &RunOutcome, command: &str| {
        assert_eq!(outcome.exit_code(), 1, "{row}");
        let error = f.last_error();
        assert_eq!(
            (error.code, error.details),
            (
                pandra_protocol::ErrorCode::PromptIsCommand,
                Some(serde_json::json!({ "command": command }))
            ),
            "{row}"
        );
    };

    let run = f
        .run(RunRequest {
            prompt: PromptChoice::Text("/lint the change".to_owned()),
            ..request()
        })
        .await;
    refused("run", &run, "lint");
    assert!(f.conversations().is_empty(), "the run never started agy");

    let created = f.run(request()).await;
    f.assert_ok(&created);
    let started = f.conversations().len();
    let resume = f
        .resume(ResumeRequest {
            session: SessionChoice::Named(
                created.result.session_id.expect("a session").to_string(),
            ),
            prompt: ResumePrompt::Text("/review".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: request().options,
        })
        .await;
    refused("resume", &resume, "review");
    assert_eq!(
        f.conversations().len(),
        started,
        "the resume never started agy"
    );
}
