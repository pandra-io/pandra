//! The warning at a TUI run's end that a sign-in made inside it holds only for its session.

use std::fs;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{PromptChoice, RemoveOnExit, RunRequest, resume_tui_in, run_tui_in};
use pandra_protocol::{Event, InteractionMode, IssueCode, SessionId};
use pandra_test_support::{Scenario, Step};

use crate::common::runs::{RunFixture, request};

/// A TUI in which the user signs in with a Console account: Claude Code keeps the key in the
/// session's `.claude.json`.
fn signs_in() -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![
            Step::WriteFile {
                path: "${env:CLAUDE_CONFIG_DIR}/.claude.json".to_owned(),
                contents: r#"{"primaryApiKey":"sk-ant-api03-session"}"#.to_owned(),
            },
            Step::Exit(0),
        ],
    }
    .with_transcript()
}

fn tui_request(remove: RemoveOnExit) -> RunRequest {
    RunRequest {
        prompt: PromptChoice::Text(String::new()),
        interaction: InteractionMode::Tui,
        remove,
        ..request()
    }
}

/// The commands of each `harness_login_in_session` warning, with its message checked.
fn warned(f: &RunFixture) -> Vec<Vec<String>> {
    f.warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::HarnessLoginInSession)
        .map(|issue| {
            assert_eq!(
                issue.message,
                "the Claude Code sign-in made in this session holds only for this session",
                "the warning's message"
            );
            issue.details.expect("details")["remediation"]
                .as_array()
                .expect("steps")
                .iter()
                .map(|step| step["command"].as_str().expect("a command").to_owned())
                .collect()
        })
        .collect()
}

const SIGN_IN: &str = "pandra harness login claude-code";
const TARGET: &str =
    "pandra config target set NAME --harness claude-code --login api-key --secret SECRET";
const RUN_ON_TARGET: &str = "pandra run . --workspace new --target NAME --tui --prompt ''";

#[tokio::test]
async fn a_sign_in_in_a_new_run_warns() {
    for (name, remove, run_on_target) in [
        ("kept", RemoveOnExit::Keep, RUN_ON_TARGET),
        (
            "with --rm",
            RemoveOnExit::Remove,
            "pandra run . --workspace new --rm --target NAME --tui --prompt ''",
        ),
    ] {
        let f = RunFixture::with_scenario(&signs_in()).await;

        let outcome = run_tui_in(&f.context(&[]), tui_request(remove), f.temp.path()).await;

        assert_eq!(outcome.exit_code, 0, "{name}: {:?}", f.errors());
        assert_eq!(warned(&f), [[SIGN_IN, TARGET, run_on_target]], "{name}");
    }
}

#[tokio::test]
async fn a_key_the_user_holds_gives_no_warning() {
    let f = RunFixture::with_scenario(&signs_in()).await;
    let home = f.temp.path().join("home");
    fs::create_dir_all(&home).expect("create the home");
    fs::write(
        home.join(".claude.json"),
        r#"{"primaryApiKey":"sk-ant-api03-user"}"#,
    )
    .expect("write the user's file");

    let outcome = run_tui_in(
        &f.context(&[]),
        tui_request(RemoveOnExit::Keep),
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.errors());
    assert_eq!(warned(&f), Vec::<Vec<String>>::new());
}

#[tokio::test]
async fn a_sign_in_in_a_resume_warns_without_the_target_run() {
    let f = RunFixture::with_scenario(&signs_in()).await;
    let cx = f.context(&[]);
    let outcome = run_tui_in(&cx, tui_request(RemoveOnExit::Keep), f.temp.path()).await;
    assert_eq!(outcome.exit_code, 0, "{:?}", f.errors());
    let session = launch_session(&f);
    f.forget_events();

    let resumed = resume_tui_in(
        &cx,
        ResumeRequest {
            session: SessionChoice::Named(session.to_string()),
            prompt: ResumePrompt::Text(String::new()),
            output_schema: None,
            interaction: InteractionMode::Tui,
            options: pandra_ops::RunOptions::default(),
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(resumed.exit_code, 0, "{:?}", f.errors());
    assert_eq!(warned(&f), [[SIGN_IN, TARGET]]);
}

#[tokio::test]
async fn a_session_file_that_is_a_fifo_gives_no_warning() {
    let f = RunFixture::with_scenario(&Scenario::answer("unused")).await;
    let done = f.bin().join("fifo.done");
    f.play(
        &Scenario {
            version: "2.1.285 (Claude Code)".to_owned(),
            steps: vec![
                // A FIFO nobody writes to, which a read would wait on forever.
                Step::SpawnInGroup {
                    command: vec![
                        "/bin/sh".to_owned(),
                        "-c".to_owned(),
                        format!(
                            "/bin/rm -f \"$CLAUDE_CONFIG_DIR/.claude.json\" && /usr/bin/mkfifo \"$CLAUDE_CONFIG_DIR/.claude.json\" && /usr/bin/touch '{}'",
                            done.display()
                        ),
                    ],
                },
                Step::WaitFile("fifo.done".to_owned()),
                Step::Exit(0),
            ],
        }
        .with_transcript(),
    );

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_tui_in(
            &f.context(&[]),
            tui_request(RemoveOnExit::Keep),
            f.temp.path(),
        ),
    )
    .await
    .expect("the run ends");

    assert_eq!(outcome.exit_code, 0, "{:?}", f.errors());
    assert!(done.exists());
    assert_eq!(warned(&f), Vec::<Vec<String>>::new());
}

/// The session of the last run's result.
fn launch_session(f: &RunFixture) -> SessionId {
    f.recorded()
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Result(result) => result.session_id,
            _ => None,
        })
        .expect("a result names the session")
}
