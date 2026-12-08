//! The agent's hooks in a headless run of Claude Code: the launch's settings hold them, and a
//! resume that turns them off gets an environment of its own without them.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use pandra_ops::RunOptions;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_protocol::{InteractionMode, Outcome};
use pandra_test_support::Scenario;
use serde_json::{Value, json};

use super::{ANSWER, session_of};
use crate::common::runs::{RunFixture, request};

/// The copy of the launch's `--settings` file in the fake harness's directory.
const SETTINGS_COPY: &str = "claude.settings.json";

/// The `hooks` of the settings that a launch of the fixture's hook passes.
fn delivered() -> Value {
    json!({
        "PreToolUse": [{"matcher": "Bash", "hooks": [{
            "type": "command",
            "command": "\"$CLAUDE_CONFIG_DIR/pandra-hooks/run/1\"",
            "timeout": 600,
        }]}],
    })
}

/// A fixture whose project has one `PreToolUse` hook on `Bash`, whose harness copies the settings
/// file it is given.
async fn fixture() -> RunFixture {
    let f = RunFixture::with_scenario(
        &Scenario::answer(ANSWER).recording_file("--settings", SETTINGS_COPY),
    )
    .await;
    f.define(
        "\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/guard.sh\"\n",
    );
    let hooks = f.project().join("hooks");
    fs::create_dir(&hooks).expect("create hooks/");
    let guard = hooks.join("guard.sh");
    fs::write(&guard, "#!/bin/sh\nexit 0\n").expect("write the hook");
    fs::set_permissions(&guard, fs::Permissions::from_mode(0o755)).expect("chmod");
    f
}

/// The `hooks` of the settings file the last launch was given, as the fake harness copied it.
fn copied_hooks(f: &RunFixture) -> Value {
    let copy = fs::read(f.bin().join(SETTINGS_COPY)).expect("the settings' copy");
    let settings: Value = serde_json::from_slice(&copy).expect("JSON");
    settings["hooks"].clone()
}

/// A resume of `session` with `options`.
fn resume(session: &str, options: RunOptions) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_owned()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options,
    }
}

/// The environment of each run of the session, in order.
fn environments(f: &RunFixture, outcome: &pandra_ops::RunOutcome) -> Vec<Option<String>> {
    let record = f.record(&session_of(outcome));
    record
        .runs
        .iter()
        .map(|run| {
            f.sessions()
                .read_run(&run.run_id)
                .expect("a readable run record")
                .expect("a run record")
                .effective
                .environment
        })
        .collect()
}

#[tokio::test]
async fn a_run_gives_claude_code_the_hooks() {
    let f = fixture().await;

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [launch] = f.conversations().try_into().expect("one conversation");
    assert!(
        launch.argv.iter().any(|arg| arg == "--settings"),
        "{:?}",
        launch.argv
    );
    assert_eq!(copied_hooks(&f), delivered());
    let home = launch
        .env
        .get("CLAUDE_CONFIG_DIR")
        .expect("the harness home");
    let wrapper = Path::new(home).join("pandra-hooks/run/1");
    let script = fs::read_to_string(&wrapper).expect("the hook's wrapper in the home");
    assert_eq!(
        script,
        "#!/bin/sh\nexec \"$CLAUDE_CONFIG_DIR/pandra-hooks/\"agents/reviewer/guard.sh\n"
    );
}

#[tokio::test]
async fn a_resume_with_hooks_off_gets_no_hooks() {
    let f = fixture().await;
    let created = f.run(request()).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let session = session_of(&created).to_string();
    assert_eq!(copied_hooks(&f), delivered(), "the first launch");

    // A launch without `--settings` has no file to copy.
    f.play(&Scenario::answer(ANSWER));
    let off = f
        .resume(resume(
            &session,
            RunOptions {
                no_hooks: true,
                ..RunOptions::default()
            },
        ))
        .await;
    assert_eq!(off.result.outcome, Outcome::Completed, "{:?}", f.errors());
    f.play(&Scenario::answer(ANSWER).recording_file("--settings", SETTINGS_COPY));
    fs::remove_file(f.bin().join(SETTINGS_COPY)).expect("remove the first copy");
    let on = f.resume(resume(&session, RunOptions::default())).await;
    assert_eq!(on.result.outcome, Outcome::Completed, "{:?}", f.errors());

    let [first, second, third] = f.conversations().try_into().expect("three conversations");
    let settings = |argv: &[String]| argv.iter().any(|arg| arg == "--settings");
    assert!(settings(&first.argv), "{:?}", first.argv);
    assert!(!settings(&second.argv), "{:?}", second.argv);
    assert!(settings(&third.argv), "{:?}", third.argv);
    assert_eq!(copied_hooks(&f), delivered(), "the third launch");
    let [first, second, third] = environments(&f, &on).try_into().expect("three runs");
    assert!(first.is_some(), "the first run has an environment");
    assert_ne!(second, first, "hooks off get an environment of their own");
    assert_eq!(
        third, first,
        "hooks on again get the first environment back"
    );
}
