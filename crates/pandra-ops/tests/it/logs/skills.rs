//! Which reads of a `SKILL.md` the log titles as skill loads: those below a directory that a run
//! of the session gave its harness to load skills from.

use std::ops::ControlFlow;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, session_logs};
use pandra_ops::{Context, RunOptions, RunRequest};
use pandra_protocol::{
    ActivityKind, AddedSource, InteractionMode, LogEvent, Outcome, PermissionMode, SessionId,
};
use pandra_state::Sessions;
use pandra_test_support::{Scenario, Step};
use serde_json::json;

use super::request;
use crate::common::runs::{self, RunFixture};
use crate::common::write;

/// The titles of the tool calls in the log of `session`, in order.
async fn titles(cx: &Context, session: &SessionId) -> Vec<String> {
    let mut titles = Vec::new();
    session_logs(cx, &request(session), &mut |event| {
        if let LogEvent::Activity(entry) = event
            && entry.activity.update == ActivityKind::ToolCall
        {
            titles.extend(entry.activity.title);
        }
        ControlFlow::Continue(())
    })
    .await
    .expect("the log");
    titles
}

/// `scenario` with `steps` played once the harness took the prompt, which the step at `taken`
/// answers.
fn with_steps(mut scenario: Scenario, taken: impl Fn(&Step) -> bool, steps: Vec<Step>) -> Scenario {
    let at = scenario
        .steps
        .iter()
        .position(taken)
        .expect("the prompt is answered")
        + 1;
    scenario.steps.splice(at..at, steps);
    scenario
}

/// A Pi scenario `scenario` that appends to its session file a `read` of each of `paths`.
fn pi_reading(scenario: Scenario, paths: &[&str]) -> Scenario {
    let reads = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let line = json!({
                "type": "message",
                "id": format!("m{index}"),
                "message": {
                    "role": "assistant",
                    "content": [{"type": "toolCall", "id": format!("t{index}"), "name": "read", "arguments": {"path": path}}],
                    "stopReason": "toolUse",
                },
            });
            Step::AppendFile {
                path: "${arg:--session}".to_owned(),
                text: line.to_string(),
            }
        })
        .collect();
    with_steps(
        scenario,
        |step| matches!(step, Step::Emit(line) if line["command"] == "prompt"),
        reads,
    )
}

/// The log titles a read below a directory of any run of the session, also one that the run that
/// read it did not have: the first run's read of the user's skills, which only the resume got,
/// and each run's read of its own generation.
#[tokio::test]
async fn a_log_titles_skill_reads_by_the_dirs_of_every_run() {
    let home_skill = "/.agents/skills/kiwi-check/SKILL.md";
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&Scenario::pi_answer("Done."))
        .build()
        .await;
    let user_skill = format!("{}{home_skill}", f.temp.path().join("home").display());
    f.play(&pi_reading(
        Scenario::pi_answer("Done."),
        &["${arg:--skill}/review/SKILL.md", &user_skill],
    ));
    let cx = f.context(&[]);
    let bypass = RunOptions {
        permission: Some(PermissionMode::Bypass),
        ..RunOptions::default()
    };
    let first = f
        .run_in(
            &cx,
            RunRequest {
                options: bypass.clone(),
                ..runs::request()
            },
        )
        .await;
    assert_eq!(first.result.outcome, Outcome::Completed, "{}", f.events());
    let session = first.result.session_id.expect("a session");
    // A Pandra-level skill makes the resume's generation another one.
    write(
        &f.temp.path().join("home/.config/pandra"),
        &[(
            "skills/extra/SKILL.md",
            b"---\nname: extra\ndescription: d\n---\n",
        )],
    );
    f.play(&pi_reading(
        Scenario::pi_resumed("Again."),
        &["${arg:--skill}/extra/SKILL.md"],
    ));
    let resumed = f
        .resume_in(
            &cx,
            ResumeRequest {
                session: SessionChoice::Named(session.to_string()),
                prompt: ResumePrompt::Text("Again.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: RunOptions {
                    skill_sources: Some(vec![AddedSource::Pandra, AddedSource::Home]),
                    ..bypass
                },
            },
        )
        .await;
    assert_eq!(resumed.result.outcome, Outcome::Completed, "{}", f.events());
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let generations: Vec<Option<String>> = sessions
        .read(&session)
        .expect("readable")
        .expect("the session")
        .runs
        .iter()
        .map(|run| {
            let record = sessions.read_run(&run.run_id).expect("readable");
            record.expect("the run").effective.generation
        })
        .collect();
    assert_eq!(generations.len(), 2);
    assert_ne!(generations[0], generations[1], "the resume's generation");

    assert_eq!(
        titles(&cx, &session).await,
        ["Skill: review", "Skill: kiwi-check", "Skill: extra"]
    );
}

/// The log of a Codex run titles a read below the session's harness home, and leaves a read of
/// the user's skills, which the run did not get, the command's title.
#[tokio::test]
async fn a_codex_log_titles_reads_of_the_home_s_skills() {
    let f = RunFixture::builder()
        .program("codex")
        .scenario(&Scenario::codex_headless("Done."))
        .build()
        .await;
    let user_skill = format!(
        "cat {}/.agents/skills/kiwi-check/SKILL.md",
        f.temp.path().join("home").display()
    );
    let calls = ["cat ${env:CODEX_HOME}/skills/review/SKILL.md", &user_skill]
        .iter()
        .enumerate()
        .map(|(index, command)| {
            let arguments = json!({ "cmd": command }).to_string();
            let line = json!({
                "type": "response_item",
                "payload": {"type": "function_call", "name": "exec_command", "arguments": arguments, "call_id": format!("c{index}")},
            });
            Step::AppendFile {
                path: "${env:CODEX_HOME}/sessions/rollout-c0de.jsonl".to_owned(),
                text: line.to_string(),
            }
        })
        .collect();
    f.play(&with_steps(
        Scenario::codex_headless("Done."),
        |step| matches!(step, Step::Emit(line) if line["method"] == "turn/started"),
        calls,
    ));
    let cx = f.context(&[]);

    let outcome = f.run_in(&cx, runs::request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let session = outcome.result.session_id.expect("a session");
    let titles = titles(&cx, &session).await;
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert_eq!(titles[0], "Skill: review");
    // Only the start: the title holds the temporary path and is cut at 100 characters.
    assert!(
        titles[1].starts_with("exec_command: cat /"),
        "the read of the user's skill: {titles:?}"
    );
}
