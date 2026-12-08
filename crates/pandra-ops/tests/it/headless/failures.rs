//! How a run fails before its session, in its turn, or at the harness's launch, and the steps it gives.

use std::fs;
use std::path::PathBuf;

use pandra_ops::session::list_sessions;
use pandra_ops::{
    BuildOutput, BuildRequest, LockfileMode, RunRequest, Scope, SetRequest, SetValue, build,
    config_set,
};
use pandra_protocol::{
    ErrorCode, IssueCode, LocalName, Origin, Outcome, PermissionMode, RunId, SessionName,
    SessionState,
};
use pandra_state::launch_dir;
use pandra_test_support::{Scenario, Step};
use serde_json::json;

use super::{ANSWER, assert_kept, entries, error_event, kinds, session_event, session_of};
use crate::common::runs::{RunFixture, request};
use crate::common::{load_trusted, write_package};

/// The scenario `Scenario::answer` up to the prompt's acceptance, without its answer.
fn until_accepted() -> Vec<Step> {
    let mut steps = Scenario::answer(ANSWER).steps;
    let answer = steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == "assistant"))
        .expect("the scenario answers");
    steps.truncate(answer);
    steps
}

#[tokio::test]
async fn mode_mismatch_names_the_run_to_repeat() {
    let f = RunFixture::with_scenario(&Scenario::mode("default")).await;
    let name = LocalName::try_new("reviewer").expect("a name");
    let request_build = BuildRequest {
        project: None,
        output: BuildOutput::Store { name: Some(name) },
        lockfile: LockfileMode::Frozen,
    };
    build(&f.context(&[]), request_build).await.expect("build");

    // The failed run took the name, so the step leaves it out.
    f.run(RunRequest {
        reference: "reviewer".to_owned(),
        name: Some(SessionName::try_new("n1").expect("a name")),
        ..request()
    })
    .await;

    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::PermissionModeUnavailable);
    let digest = session_event(&f).package_digest;
    let steps: Vec<(&str, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.as_deref().unwrap_or_default(), step.needs_user))
        .collect();
    assert_eq!(
        steps,
        [(
            format!("pandra run reviewer@{digest} --workspace new --permission-mode bypass --headless --prompt 'Review the diff.'")
                .as_str(),
            true
        )]
    );
}

#[tokio::test]
async fn an_unconfirmed_read_only_offers_no_step() {
    let f = RunFixture::with_scenario(&Scenario::mode("default")).await;

    f.configure("[defaults]\npermission-mode = \"read-only\"\n");
    f.run(request()).await;

    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::PermissionModeUnavailable);
    assert_eq!(
        error.message,
        "the harness runs in permission mode \"default\", not read-only"
    );
    assert_eq!(error.remediation, [], "no step that lets the agent write");
}

#[tokio::test]
async fn failures_before_the_session() {
    let f = RunFixture::builder().without_harness().build().await;

    let outcome = f.run(request()).await;

    // The checks after the build belong to preparing the run, which is where it fails.
    assert_eq!(
        kinds(&f),
        ["progress building", "progress preparing", "error", "result"]
    );
    assert_eq!(error_event(&f).code, ErrorCode::PreflightFailed);
    assert_eq!(outcome.result.session_id, None);
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(
        list_sessions(&f.context(&[]))
            .expect("list the sessions")
            .sessions,
        []
    );
    assert!(
        entries(&f, "environments/agents").is_empty(),
        "nothing was prepared"
    );
}

#[tokio::test]
async fn replace_without_instructions_fails_first() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    fs::write(
        f.temp.path().join("reviewer/pandra.toml"),
        "name = \"reviewer\"\n",
    )
    .expect("write a definition without instructions");
    config_set(
        &f.context(&[]),
        SetRequest {
            scope: Scope::Agent(request().reference),
            key: "instructions-mode".to_owned(),
            value: SetValue::Text("replace".to_owned()),
        },
    )
    .await
    .expect("the key is set");

    let outcome = f.run(request()).await;

    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(outcome.result.session_id, None);
    let issue = error
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::InstructionsMissing)
        .expect("the missing instructions");
    let details = issue.details.as_ref().expect("details");
    let file = fs::read_to_string(details["file"].as_str().expect("a file")).expect("read it");
    let line = usize::try_from(details["line"].as_u64().expect("a line")).expect("a line");
    assert_eq!(
        file.lines().nth(line - 1),
        Some("instructions-mode = \"replace\"")
    );
    let command = &error.remediation[0].command.as_deref().unwrap_or_default();
    assert!(
        command.starts_with("pandra config unset --agent ")
            && command.ends_with(" instructions-mode"),
        "{command}"
    );
    let started = f.harness().invocations();
    // The preflight asks the harness its version before it reads the workspace's instructions.
    assert!(
        started
            .iter()
            .all(|invocation| invocation.argv[1..] == ["--version"]),
        "the harness never started: {started:?}"
    );
    assert!(entries(&f, "sessions").is_empty(), "no session was created");
}

#[tokio::test]
async fn failed_turn_after_the_session() {
    let mut scenario = Scenario::failed_turn("error_during_execution", "the tests failed", 1);
    let result = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == "result"))
        .expect("the scenario ends the turn");
    scenario
        .steps
        .insert(result, Step::Stderr("fake harness trouble".to_owned()));
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(request()).await;

    let kinds = kinds(&f);
    assert_eq!(kinds[kinds.len() - 2..], ["error", "result"]);
    assert!(!kinds.contains(&"answer".to_owned()), "{kinds:?}");
    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::HarnessFailed);
    assert_eq!(error.origin, Origin::Harness);
    let tail = error.details.as_ref().expect("details")["stderr_tail"]
        .as_str()
        .expect("a tail")
        .to_owned();
    assert!(tail.contains("fake harness trouble"), "{tail}");
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(outcome.exit_code(), 1);
    let record = f.record(&session_of(&outcome));
    assert_eq!(record.state, SessionState::Idle, "a result arrived");
    assert_kept(&f, &outcome);
}

/// A model the harness rejects is `harness_model_not_found`, which says where the model came
/// from and repeats the run with another one.
#[tokio::test]
async fn a_rejected_model_has_its_own_code_and_step() {
    let text = "There's an issue with the selected model (claude-nonexistent-9). It may not exist or you may not have access to it. Run --model to pick a different model.";
    let mut scenario = Scenario::failed_turn("success", text, 1);
    let result = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == "result"))
        .expect("the scenario ends the turn");
    scenario.steps.insert(
        result,
        Step::Emit(json!({
            "type": "assistant",
            "error": "model_not_found",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
        })),
    );
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f
        .run({
            let mut request = request();
            request.options.model = Some("claude-nonexistent-9".to_owned());
            request.options.harness_args = vec!["--verbose-tools".into()];
            request.options.permission = Some(PermissionMode::Auto);
            request
        })
        .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::HarnessModelNotFound, "{error:?}");
    assert!(
        error.message.contains("the model came from --model"),
        "{}",
        error.message
    );
    let steps: Vec<_> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default().to_owned())
        .collect();
    // The option replaces the run's own and comes before the harness arguments, so Pandra
    // reads it.
    assert_eq!(
        steps,
        [
            "pandra run . --workspace new --permission-mode auto --headless --prompt 'Review the diff.' --model MODEL -- --verbose-tools"
        ]
    );

    f.configure(
        "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nmodel = \"claude-nonexistent-9\"\n",
    );
    f.forget_events();
    f.run(request()).await;
    let error = error_event(&f);
    assert!(
        error.message.contains("the model came from target w"),
        "{}",
        error.message
    );

    // The run's session holds its name by then, so the step leaves the name out.
    f.forget_events();
    f.run(RunRequest {
        name: Some("nightly".parse().expect("a name")),
        ..request()
    })
    .await;
    let error = error_event(&f);
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some("pandra run . --workspace new --headless --prompt 'Review the diff.' --model MODEL")
    );
}

#[tokio::test]
async fn persisted_without_a_result() {
    let mut steps = until_accepted();
    steps.push(Step::WriteFile {
        path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id}.jsonl".to_owned(),
        contents: "{}".to_owned(),
    });
    steps.push(Step::KillSelf(15));
    let f = RunFixture::with_scenario(&Scenario {
        steps,
        ..Scenario::answer(ANSWER)
    })
    .await;

    let outcome = f.run(request()).await;

    assert_eq!(error_event(&f).code, ErrorCode::HarnessExited);
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let record = f.record(&session_of(&outcome));
    assert_eq!(record.state, SessionState::Idle, "the transcript exists");
    assert!(record.resumable);
}

/// A harness that exits before it stored a conversation leaves nothing to resume, so the run
/// removes its session, with its run record, as `--rm` would: whether it exits at its launch, or
/// after it took the prompt and reported its session with `system/init`, which marked the session
/// active.
#[tokio::test]
async fn a_harness_that_exits_before_a_conversation_leaves_no_session() {
    let mut after_init = until_accepted();
    after_init.push(Step::Exit(5));
    // Each case: the harness's steps, and the exit code the run takes from it.
    for (case, steps, exit) in [
        ("at launch", vec![Step::Exit(1)], 1),
        ("after init", after_init, 5),
    ] {
        let f = RunFixture::with_scenario(&Scenario {
            steps,
            ..Scenario::answer(ANSWER)
        })
        .await;

        let outcome = f.run(request()).await;

        assert_eq!(error_event(&f).code, ErrorCode::HarnessExited, "{case}");
        assert_eq!(outcome.result.outcome, Outcome::Failed, "{case}");
        assert_eq!(outcome.exit_code(), exit, "{case}");
        let id = session_of(&outcome);
        let sessions = f.sessions();
        assert_eq!(
            sessions.read(&id).expect("readable"),
            None,
            "{case}: no session"
        );
        let [launch] = f.conversations().try_into().expect("one start");
        let run: RunId = launch.env["PANDRA_RUN_ID"].parse().expect("a run ID");
        assert_eq!(
            sessions.read_run(&run).expect("readable"),
            None,
            "{case}: no run"
        );
        assert!(
            !launch_dir(&f.data_dir(), &run).exists(),
            "{case}: the launch's private files go with a failed run too"
        );
    }
}

/// A package whose skill cannot be prepared for the harness fails the run before it begins:
/// nothing records the run, and no session is created.
#[tokio::test]
async fn a_package_that_cannot_be_prepared_begins_no_run() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("agent.tar");
    // Hooks in a flow mapping, which preparation refuses to edit.
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "skills": ["b"],
        }),
        &[(
            "skills/b/SKILL.md",
            "---\n{name: b, description: d, hooks: {}}\n---\n",
        )],
    );
    load_trusted(&cx, &file, "loaded").await;

    let outcome = f
        .run_in(
            &cx,
            RunRequest {
                reference: "loaded".to_owned(),
                ..request()
            },
        )
        .await;

    assert_eq!(f.last_error().code, ErrorCode::PackageInvalid);
    assert_eq!(outcome.result.session_id, None);
    let runs: Vec<PathBuf> = match fs::read_dir(f.data_dir().join("run")) {
        Ok(entries) => entries
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read the run records: {error}"),
    };
    assert_eq!(runs, Vec::<PathBuf>::new(), "no run record");
}
