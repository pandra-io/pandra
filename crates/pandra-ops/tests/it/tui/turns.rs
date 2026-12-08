//! The turn checks, the record of the harness's exit, `--rm`, another run's request, and the first prompt.

use std::fs;
use std::time::Duration;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{
    ControlError, PromptChoice, RemoveOnExit, RunRequest, allocate_run_id, resume_tui_in,
    run_tui_in,
};
use pandra_protocol::{InteractionMode, Outcome, SessionId, TuiSource, TuiTurn};
use pandra_state::LockAttempt;
use pandra_test_support::{Scenario, Step};

use super::{Fixture, Hooks, drive, tui_request, tui_scenario};

/// A TUI resume of `session`, sending `prompt` when it is not empty.
pub(super) fn tui_resume(session: &SessionId, prompt: &str) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text(prompt.to_owned()),
        output_schema: None,
        interaction: InteractionMode::Tui,
        options: pandra_ops::RunOptions::default(),
    }
}

/// A TUI run that created a session for each conversation of `natives` after its launch session,
/// all left to resume; returns the launch session and the others.
pub(super) async fn sessions_of_one_run(
    f: &Fixture,
    natives: &[&str],
) -> (SessionId, Vec<SessionId>) {
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(f, 0).await;
        let mut created = Vec::new();
        for native in natives {
            let session = hooks.start_saved(f, native, TuiSource::Clear).await;
            created.push(session.expect("a new session"));
        }
        hooks.stop().await;
        created
    };
    let (_, created) = drive(Box::pin(tui), script).await;
    (f.launch(), created)
}

#[tokio::test]
async fn turn_checks() {
    let f = Fixture::with(&tui_scenario()).await;
    let (launch, created) = Box::pin(sessions_of_one_run(&f, &["other", "third"])).await;
    let [other, third] = created.as_slice() else {
        panic!("two sessions: {created:?}");
    };
    let (other, third) = (*other, *third);
    // Another process holds the session of the conversation `other` at first.
    let LockAttempt::Acquired(held) = f.sessions().try_lock_session(&other).expect("tried") else {
        panic!("the session is free");
    };

    let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
    let script = async {
        let mut hooks = Hooks::connect(&f, 1).await;
        let native = f.record(&launch).conversation.expect("recorded").id;
        // A start reported for that conversation, as `agy` may report `/resume`, takes no session
        // for it while another process holds it.
        let started_held = hooks.start("other", TuiSource::Startup, None).await;
        let mut turns = vec![
            ("its own conversation", hooks.turn(&native).await),
            ("another process holds it", hooks.turn("other").await),
            ("never recorded", hooks.turn("elsewhere").await),
        ];
        drop(held);
        turns.push(("free now, so reserved", hooks.turn("other").await));
        let owner = f.record(&other).owner;
        let run = hooks.run;
        // A resume to a free session of the home, as `/resume` reports it, takes it too.
        let resumed = hooks.start("third", TuiSource::Resume, None).await;
        let active = f.run_record(&run).active_session;
        hooks.stop().await;
        (turns, owner, run, resumed, active, started_held)
    };
    let (outcome, (turns, owner, run, resumed, active, started_held)) =
        drive(Box::pin(tui), script).await;
    assert_eq!(
        started_held.map_err(|error| error.to_string()),
        Err(format!(
            "the run's owner refused the request: session {other} is in use by another Pandra process; `pandra ps` shows it"
        )),
        "a start of a held conversation"
    );
    assert_eq!(resumed.expect("activated"), third, "resume activates");
    assert_eq!(active, Some(third), "the run record's active session");

    assert_eq!(outcome.exit_code, 0);
    let blocked = |reason: String| TuiTurn::Blocked { reason };
    assert_eq!(
        turns,
        [
            ("its own conversation", TuiTurn::Allowed),
            (
                "another process holds it",
                blocked(format!(
                    "session {other} is in use by another Pandra process; `pandra ps` shows it"
                ))
            ),
            (
                "never recorded",
                blocked("this conversation is not a Pandra session".to_owned())
            ),
            ("free now, so reserved", TuiTurn::Allowed),
        ]
    );
    assert_eq!(owner, Some(run), "the run holds the session it reserved");
}

/// A TUI run exits as its harness did, and its record keeps that code, with the outcome it
/// means: an interface that exits non-zero after the conversation began failed the run,
/// except one closed with Ctrl-C, which exits 130 or dies of `SIGINT`.
#[tokio::test]
async fn the_record_keeps_how_the_harness_exited() {
    for (name, step, code, expected) in [
        ("exit 0", Step::Exit(0), 0, Outcome::Completed),
        ("exit 3", Step::Exit(3), 3, Outcome::Failed),
        ("Ctrl-C, exit 130", Step::Exit(130), 130, Outcome::Completed),
        ("Ctrl-C, SIGINT", Step::KillSelf(2), 130, Outcome::Completed),
        ("SIGTERM", Step::KillSelf(15), 143, Outcome::Failed),
    ] {
        // The transcript keeps the session, and with it the run's record.
        let f = Fixture::with(
            &Scenario {
                version: "2.1.285 (Claude Code)".to_owned(),
                steps: vec![step],
            }
            .with_transcript(),
        )
        .await;

        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            Box::pin(run_tui_in(
                &f.cx,
                tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
                f.temp.path(),
            )),
        )
        .await
        .expect("the run ends with its harness");

        assert_eq!(i32::from(outcome.exit_code), code, "{name}");
        let run = f.record(&f.launch()).runs[0].run_id;
        let record = f.run_record(&run);
        assert_eq!(
            (record.exit_code, record.outcome),
            (Some(code), Some(expected)),
            "{name}"
        );
        assert_eq!(
            f.sessions()
                .kept_events(&f.launch(), &run)
                .expect("readable kept events"),
            None,
            "{name}: a TUI run keeps no events"
        );
    }
}

/// When the harness exits, the last instruction is how to resume the session the interface last
/// worked in through Pandra, since the harness's own resume commands miss its home.
#[tokio::test]
async fn the_exit_names_the_resume_of_the_last_session() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let home = f.home(&status.active_session.expect("the launch session"));
        let transcript = home.join("n2.jsonl");
        fs::write(&transcript, "{}\n").expect("a transcript in the home");
        let created = hooks
            .start("n2", TuiSource::Clear, transcript.to_str())
            .await;
        hooks.stop().await;
        created.expect("a new session")
    };
    let (outcome, created) = drive(Box::pin(tui), script).await;

    assert_eq!(
        outcome.resume,
        Some(vec![
            "To resume this session:".to_owned(),
            format!("  pandra resume {created} --tui"),
        ])
    );
}

#[tokio::test]
async fn rm_removes_only_created_sessions() {
    let f = Fixture::with(&tui_scenario()).await;
    let (kept, _) = Box::pin(sessions_of_one_run(&f, &["kept"])).await;

    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Remove),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 1).await;
        let created = hooks.start("n2", TuiSource::New, None).await;
        hooks.stop().await;
        created.expect("a new session")
    };
    let (outcome, created) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    let launch = f.launch();
    let sessions = f.sessions();
    for gone in [launch, created] {
        assert_eq!(
            sessions.read(&gone).expect("readable"),
            None,
            "{gone} removed"
        );
    }
    assert!(f.home(&launch).symlink_metadata().is_err(), "the home went");
    assert!(
        sessions.read(&kept).expect("readable").is_some(),
        "another run's session stays"
    );
    assert_eq!(outcome.resume, None, "nothing to resume");
}

/// A TUI closed before its first prompt left no conversation, so the run removes its session
/// without `--rm`, and names no resume.
#[tokio::test]
async fn a_tui_closed_before_a_prompt_leaves_no_session() {
    // The harness writes no transcript before it is stopped.
    let f = Fixture::with(&Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![Step::WaitSignal],
    })
    .await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        hooks.stop().await;
    };
    let (outcome, ()) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    let launch = f.launch();
    assert_eq!(f.sessions().read(&launch).expect("readable"), None);
    assert!(f.home(&launch).symlink_metadata().is_err(), "the home went");
    assert_eq!(outcome.resume, None, "nothing to resume");
}

/// A TUI resume removes a session it created that never got a conversation, as a `/new` closed
/// before its first prompt leaves.
#[tokio::test]
async fn a_resume_removes_created_sessions_without_a_conversation() {
    let f = Fixture::with(&tui_scenario()).await;
    let (launch, _) = Box::pin(sessions_of_one_run(&f, &[])).await;

    let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
    let script = async {
        let mut hooks = Hooks::connect(&f, 1).await;
        let created = hooks.start("n2", TuiSource::New, None).await;
        hooks.stop().await;
        created.expect("a new session")
    };
    let (outcome, created) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    assert_eq!(f.sessions().read(&created).expect("readable"), None);
}

#[tokio::test]
async fn another_runs_request_is_refused() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let other = allocate_run_id().expect("a run ID");
        // The TUI run is live and listening while the request names another run.
        let refused = hooks
            .client
            .tui_session_start(&other, "n1", TuiSource::Startup, None)
            .await;
        let turn = hooks.client.tui_turn_check(&other, "n1").await;
        let sessions = hooks
            .client
            .status(&hooks.run)
            .await
            .expect("status")
            .sessions;
        hooks.stop().await;
        (refused, turn, sessions)
    };
    let (_, (refused, turn, sessions)) = drive(Box::pin(tui), script).await;

    assert!(
        matches!(refused, Err(ControlError::RunNotFound)),
        "{refused:?}"
    );
    assert!(matches!(turn, Err(ControlError::RunNotFound)), "{turn:?}");
    assert_eq!(sessions.len(), 1, "nothing was created: {sessions:?}");
}

#[tokio::test]
async fn the_first_prompt_is_composed() {
    let f = Fixture::with(&tui_scenario()).await;
    let prompted = RunRequest {
        prompt_append: vec!["Then the tests.\n\n".to_owned()],
        ..tui_request(
            PromptChoice::Text("Review the diff.\n".to_owned()),
            RemoveOnExit::Keep,
        )
    };
    let rows = [
        (
            "--prompt, then each --prompt-append",
            prompted,
            Some("Review the diff.\n\nThen the tests."),
        ),
        (
            "nothing to send opens idle",
            tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
            None,
        ),
    ];
    let mut launch = None;
    for (started, (name, request, prompt)) in rows.into_iter().enumerate() {
        let tui = run_tui_in(&f.cx, request, f.temp.path());
        let script = async {
            let hooks = Hooks::connect(&f, started).await;
            let argv = hooks.harness.argv.clone();
            hooks.stop().await;
            argv
        };
        let (_, argv) = drive(Box::pin(tui), script).await;
        assert_eq!(first_prompt(&argv), prompt, "{name}");
        launch = Some(f.launch());
    }
    let launch = launch.expect("a session");

    let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 2).await;
        let argv = hooks.harness.argv.clone();
        hooks.stop().await;
        argv
    };
    let (_, argv) = drive(Box::pin(tui), script).await;
    assert_eq!(
        first_prompt(&argv),
        None,
        "a resume without --prompt sends none"
    );
}

/// The prompt a launch passes after `--`, if any.
fn first_prompt(argv: &[String]) -> Option<&str> {
    let at = argv.iter().position(|arg| arg == "--")?;
    argv.get(at + 1).map(String::as_str)
}
