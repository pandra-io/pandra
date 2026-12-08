//! The order of a run's events, what it records, and the package and build cache its session uses.

use std::path::Path;

use pandra_ops::{
    BuildOutput, BuildRequest, LockfileMode, RunRequest, agent_ls, build, package_users,
};
use pandra_protocol::{
    Event, Identity, IssueCode, LocalName, Outcome, PermissionMode, Phase, SessionState,
};
use pandra_state::{PackageUser, Store, WorkspaceOwner, generated_workspace_dir, launch_dir};
use pandra_test_support::{Scenario, Step};
use serde_json::json;

use super::{ANSWER, assert_kept, kinds, session_event, session_of, subject};
use crate::common::runs::{RunFixture, request};
use crate::common::{link_license_files, warnings_before_session};

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one run checked end to end")]
async fn run_project_end_to_end() {
    let mut scenario = Scenario::answer(ANSWER);
    let result = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == "result"))
        .expect("the scenario ends the turn");
    for (at, tool) in ["Bash", "Write", "Bash"].into_iter().enumerate() {
        scenario.steps.insert(
            result + at,
            Step::Emit(json!({
                "type": "system",
                "subtype": "permission_denied",
                "tool_name": tool,
                "tool_use_id": format!("toolu_{at}"),
            })),
        );
    }
    let f = RunFixture::with_scenario(&scenario).await;
    // A target's arguments, which the record does not count, before two after `--`.
    f.configure(
        "[defaults]\ntarget = \"t\"\n\n[targets.t]\nharness = \"claude-code\"\nargs = [\"--add-dir\", \"/opt/t\"]\n",
    );

    let outcome = f
        .run({
            let mut request = request();
            request.options.harness_args = vec!["--add-dir".into(), "/tmp".into()];
            request
        })
        .await;

    assert_eq!(
        kinds(&f),
        [
            "progress building",
            "progress preparing",
            "session",
            "progress starting",
            "progress running",
            "activity",
            "answer",
            "warning permission_denied",
            "result",
        ]
    );
    let denied = f
        .recorded()
        .iter()
        .find_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::PermissionDenied => {
                Some(issue.clone())
            }
            _ => None,
        })
        .expect("the denials");
    assert_eq!(
        denied.message,
        "the harness's permission checks refused 3 tool calls that nobody can approve in a headless run: Bash, Write"
    );
    assert_eq!(
        denied.details,
        Some(json!({ "tools": ["Bash", "Write", "Bash"] })),
        "one entry per denied call"
    );
    assert_eq!(
        subject(&f, Phase::Starting).as_deref(),
        Some("claude-code 2.1.285"),
        "the harness and its version"
    );
    assert_eq!(
        subject(&f, Phase::Running).as_deref(),
        Some("reviewer"),
        "the agent `pandra init` named after its directory"
    );
    assert_eq!(outcome.exit_code(), 0);
    let result = &outcome.result;
    assert_eq!(result.outcome, Outcome::Completed);
    assert_kept(&f, &outcome);
    assert_eq!(result.usage.input_tokens, Some(10));
    let id = session_of(&outcome);
    let started = session_event(&f);
    assert_eq!(started.session_id, id);
    assert_eq!(
        Path::new(&started.workspace),
        generated_workspace_dir(&f.data_dir(), &WorkspaceOwner::Session(id))
    );

    let record = f.record(&id);
    assert_eq!(record.state, SessionState::Idle);
    assert!(record.resumable, "the harness stored the conversation");
    let [conversation] = f.conversations().try_into().expect("one conversation");
    let at = conversation
        .argv
        .iter()
        .position(|arg| arg == "--session-id")
        .expect("a conversation ID was passed");
    let native = record.conversation.as_ref().expect("the conversation");
    assert_eq!(native.id, conversation.argv[at + 1]);

    let run = f
        .sessions()
        .read_run(&record.runs[0].run_id)
        .expect("a readable run record")
        .expect("a run record");
    assert_eq!(run.outcome, Some(Outcome::Completed));
    assert_eq!(run.exit_code, Some(0));
    assert_eq!(
        started.run_id,
        Some(run.id),
        "the session event names its run"
    );
    assert!(
        !launch_dir(&f.data_dir(), &run.id).exists(),
        "the launch's private files go with the run"
    );
    assert_eq!(run.usage, result.usage);
    let effective = &run.effective;
    let harness = f.temp.path().join("bin").join("claude");
    assert_eq!(
        effective.harness_path.as_deref(),
        harness.to_str(),
        "the harness as PATH names it"
    );
    assert_eq!(effective.harness_version.as_deref(), Some("2.1.285"));
    assert_eq!(effective.permission_mode, Some(PermissionMode::Auto));
    assert_eq!(effective.harness_args, 2, "only the arguments after --");
    assert!(effective.environment.is_some(), "{effective:?}");
    assert_eq!(effective.environment, record.environment);
    assert!(effective.generation.is_some(), "{effective:?}");
    assert_eq!(effective.generation, record.generation);
}

#[tokio::test]
async fn build_cache_lives_with_the_session() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;

    let outcome = f.run(request()).await;

    let id = session_of(&outcome);
    let digest = session_event(&f).package_digest;
    let store = Store::open(f.context(&[]).dirs()).expect("open the store");
    assert!(
        store.package(&digest).expect("readable").is_some(),
        "the built package is stored"
    );
    let listed = agent_ls(&f.context(&[]), pandra_ops::ListScope::Held)
        .await
        .expect("agent list");
    assert!(listed.agents.is_empty(), "{:?}", listed.agents);
    let locks = store.lock_dir().expect("the lock directory");
    let lock = locks
        .store(|| panic!("nothing else holds the lock"))
        .await
        .expect("the store lock");
    let users = package_users(&f.context(&[]))
        .users_of(&lock, &digest)
        .expect("the users");
    assert_eq!(
        users,
        [PackageUser {
            session_id: id.to_string()
        }]
    );
}

#[tokio::test]
async fn run_stored_build() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    let name = LocalName::try_new("reviewer").expect("a name");
    let request_build = BuildRequest {
        project: None,
        output: BuildOutput::Store {
            name: Some(name.clone()),
        },
        lockfile: LockfileMode::Frozen,
    };
    build(&f.context(&[]), request_build).await.expect("build");
    f.forget_events();

    let outcome = f
        .run(RunRequest {
            reference: "reviewer".to_owned(),
            ..request()
        })
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let record = f.record(&session_of(&outcome));
    assert_eq!(record.agent.identity, Identity::LocalName(name));
    assert!(
        !kinds(&f).iter().any(|kind| kind == "progress building"),
        "{:?}",
        kinds(&f)
    );
}

#[tokio::test]
async fn the_denial_warning_counts_every_call() {
    let mut scenario = Scenario::answer(ANSWER);
    let denials: Vec<_> = (0..1001)
        .map(|call| json!({ "tool_name": "Bash", "tool_use_id": format!("toolu_{call}") }))
        .collect();
    for step in &mut scenario.steps {
        if let Step::Emit(line) = step
            && line["type"] == "result"
        {
            line["permission_denials"] = json!(denials);
        }
    }
    let f = RunFixture::with_scenario(&scenario).await;

    f.run(request()).await;

    let denied = f
        .recorded()
        .iter()
        .find_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::PermissionDenied => {
                Some(issue.clone())
            }
            _ => None,
        })
        .expect("the denials");
    assert_eq!(
        denied.message,
        "the harness's permission checks refused 1001 tool calls that nobody can approve in a headless run: Bash"
    );
    let kept = denied.details.expect("details")["tools"]
        .as_array()
        .map(Vec::len);
    assert_eq!(kept, Some(1000), "the first 1,000 calls");
}

/// The warnings the build of the project gave are reported, each of them, before the run's
/// session.
#[tokio::test]
async fn a_build_warning_is_reported_before_the_session() {
    let f = RunFixture::new().await;
    link_license_files(&f.project(), f.temp.path());

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(
        warnings_before_session(&f.recorded()),
        [
            (
                IssueCode::LicenseFileSkipped,
                "left out the license file LICENSE".to_owned()
            ),
            (
                IssueCode::LicenseFileSkipped,
                "left out the license file NOTICE".to_owned()
            ),
        ]
    );
}
