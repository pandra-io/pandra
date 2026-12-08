//! The plan of a resume comes from the session's record and refuses what a resume refuses.

use std::fs;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, resume_in};
use pandra_ops::{dry_run_resume, run_in};
use pandra_protocol::{
    ErrorCode, InstructionsMode, InteractionMode, Outcome, Planned, PlannedPreload, PromptSource,
    ValueOrigin, ValueOriginKind,
};
use pandra_test_support::Scenario;

use super::{Fixture, config, request, resume_request};

#[tokio::test]
async fn resume_plan_uses_the_record() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    let file = f.temp.path().join("config.toml");
    fs::write(
        &file,
        format!(
            "{}\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
            config("printf v", "https://gw.example"),
            identity.display()
        ),
    )
    .expect("write the configuration");
    let outcome = run_in(&f.cx, request(), f.temp.path()).await;
    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        outcome.result
    );
    let session = outcome.result.session_id.expect("a session");
    fs::write(&file, config("printf v", "https://gw.example")).expect("remove the key");

    let document = dry_run_resume(
        &f.cx,
        ResumeRequest {
            session: SessionChoice::Named(session.to_string()),
            prompt: ResumePrompt::Text("again".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        },
    )
    .await
    .expect("a plan");

    let target = document.plan.target.expect("the recorded target");
    assert_eq!(target.value, "w");
    assert_eq!(target.origin.kind, ValueOriginKind::Session);
    assert_eq!(document.plan.harness.origin.kind, ValueOriginKind::Session);
    assert_eq!(
        document.plan.workspace.path.map(std::path::PathBuf::from),
        Some(f.data_dir().join("workspaces").join(session.short())),
        "the session's generated workspace"
    );
    assert_eq!(document.plan.prompt, PromptSource::Text);
    assert_eq!(
        document.plan.instructions_mode,
        Some(Planned {
            value: InstructionsMode::Replace,
            origin: ValueOrigin {
                kind: ValueOriginKind::Session,
                key: None,
                file: None,
                line: None,
            },
        }),
        "the recorded mode, though the configuration no longer has the key"
    );

    let empty = dry_run_resume(
        &f.cx,
        ResumeRequest {
            prompt: ResumePrompt::Text(String::new()),
            ..resume_request(&session.to_string())
        },
    )
    .await
    .expect("a plan");
    assert_eq!(
        empty.plan.prompt,
        PromptSource::None,
        "an empty resume prompt"
    );
}

#[tokio::test]
async fn resume_plan_refuses_what_resume_refuses() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    // On a fresh machine there is no session, and planning creates no session directory.
    let error = dry_run_resume(&f.cx, resume_request("x"))
        .await
        .expect_err("no session")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::SessionNotFound);
    assert!(!f.data_dir().join("sessions").exists());

    // A resume whose harness no longer has the conversation leaves the session with nothing to
    // resume, which the plan reports as the resume would.
    let outcome = run_in(&f.cx, request(), f.temp.path()).await;
    let session = outcome.result.session_id.expect("a session");
    // Only the scenario changes: installing again would write through the link to the binary.
    fs::write(
        f.temp.path().join("bin/claude.scenario.json"),
        serde_json::to_vec(&Scenario::no_conversation()).expect("JSON"),
    )
    .expect("write the scenario");
    resume_in(&f.cx, resume_request(&session.to_string()), f.temp.path()).await;
    let error = dry_run_resume(&f.cx, resume_request(&session.to_string()))
        .await
        .expect_err("nothing to resume")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::SessionUnavailable);
}

/// The plan of a resume shows the session's preloads, with the sizes of their first text and the
/// origin `session`, whatever the configuration and the skills say then.
#[tokio::test]
async fn dry_run_of_resume_shows_the_kept_preloads() {
    let base = config("printf v", "https://gw.example");
    let f = Fixture::new(&base).await;
    // A Pandra-level skill, beside the configuration file, which a resume would read anew.
    let review = f.temp.path().join("skills/review/SKILL.md");
    fs::create_dir_all(review.parent().expect("a parent")).expect("create the skill");
    fs::write(&review, "---\nname: review\ndescription: d\n---\nReview.\n").expect("write it");
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    let file = f.temp.path().join("config.toml");
    let agent = format!(
        "{base}\n[agents.\"{}\"]\nskill-sources = [\"pandra\"]\n",
        identity.display()
    );
    fs::write(&file, format!("{agent}preload-skills = [\"review\"]\n")).expect("configure");
    let outcome = run_in(&f.cx, request(), f.temp.path()).await;
    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        outcome.result
    );
    let session = outcome.result.session_id.expect("a session");
    fs::write(&file, format!("{agent}preload-skills = [\"typo\"]\n")).expect("configure");
    fs::write(
        &review,
        "---\nname: review\ndescription: d\n---\nReview more.\n",
    )
    .expect("change");

    let document = dry_run_resume(&f.cx, resume_request(&session.to_string()))
        .await
        .expect("a plan");

    let preload = &document.plan.added.preload_skills;
    assert_eq!(
        preload.value,
        [PlannedPreload {
            name: "review".to_owned(),
            bytes: Some(44),
        }]
    );
    assert_eq!(preload.origin.kind, ValueOriginKind::Session);
    assert_eq!(document.warnings, []);
}
