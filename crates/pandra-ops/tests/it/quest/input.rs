//! A quest's input for its scripts: the variables `PANDRA_QUEST_ID`, `PANDRA_QUEST_STEP`,
//! `PANDRA_QUEST_ATTEMPT`, and `PANDRA_QUEST_INPUT_FILE`, and the input file that holds the request
//! and the outputs.

use std::fs;
use std::path::PathBuf;

use pandra_fs::EnvVars;
use pandra_ops::session::ResumePrompt;
use pandra_ops::{ContextOptions, QuestRequest};
use pandra_protocol::{ErrorCode, Event, Outcome};
use pandra_test_support::{CHILD_ENV, ChildTest, Reply, Scenario, one_command_step};
use serde_json::{Value, json};

use super::commands::{commands_fixture, here, step_result, verdicts, with_quests};
use super::steps::{ROUTE, answer, of_step};
use crate::common::guild::GuildFixture;

use super::{quest, quest_fixture_playing};

/// The JSON of the file `name` that a script wrote in the guild's directory.
fn copied(fixture: &GuildFixture, name: &str) -> Value {
    let text = fs::read_to_string(fixture.app().join(name)).expect("the copy");
    serde_json::from_str(&text).expect("the copy is JSON")
}

/// The text of the file `name` that a script wrote in the guild's directory.
fn written(fixture: &GuildFixture, name: &str) -> String {
    fs::read_to_string(fixture.app().join(name)).expect("the file")
}

/// The quest `name`, run in the guild's directory with the request `prompt`, or none.
fn asking(name: &str, prompt: Option<&str>) -> QuestRequest {
    QuestRequest {
        prompt: prompt.map(|text| ResumePrompt::Text(text.to_owned())),
        ..here(name)
    }
}

#[tokio::test]
async fn a_script_gets_the_quest_s_id_and_its_step_s_name() {
    let fixture = commands_fixture(&[(
        "ids",
        r#"[[steps]]
name = "write"
member = "writer"

[[steps.checks]]
name = "tests"
run = '''
printf '%s' "$PANDRA_QUEST_STEP" > check-step
printf '%s' "$PANDRA_QUEST_ID" > check-id
'''

[[steps]]
name = "where"
run = '''
json=$(<"$PANDRA_QUEST_INPUT_FILE")
printf '%s' "$json" > where.json
printf '%s %s %s' "$PANDRA_QUEST_ID" "$PANDRA_QUEST_STEP" "$PANDRA_QUEST_ATTEMPT"
'''
"#,
    )])
    .await;
    let stale = [
        ("PANDRA_QUEST_ID", "stale"),
        ("PANDRA_QUEST_STEP", "stale"),
        ("PANDRA_QUEST_ATTEMPT", "stale"),
        ("PANDRA_QUEST_INPUT_FILE", "/stale"),
    ];

    let ran = quest(
        &fixture.context_with(ContextOptions::default(), &stale),
        here("ids"),
    )
    .await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let id = ran.outcome.result.quest_id.expect("an ID").to_string();
    let answer = answer(&ran).and_then(|a| a.text.clone());
    assert_eq!(answer, Some(format!("{id} where 1")));
    assert_eq!(written(&fixture, "check-step"), "tests");
    assert_eq!(written(&fixture, "check-id"), id);
    assert_eq!(
        copied(&fixture, "where.json")["steps"]["write"]["output"],
        "Done."
    );
}

#[tokio::test]
async fn the_input_file_holds_the_request_and_the_outputs_as_templates_name_them() {
    let fixture = quest_fixture_playing(&Scenario::choosing(&[(
        "Triage",
        Reply::Structured(json!({ "route": "skip" })),
    )]))
    .await;
    fixture.write_schema("fix", "route.json", ROUTE);
    let fixture = with_quests(
        fixture,
        &[(
            "fix",
            r#"[[steps]]
name = "first"
run = '''
json=$(<"$PANDRA_QUEST_INPUT_FILE")
printf '%s' "$json" > first.json
printf 'a "b"\\\nc\t'
'''

[[steps]]
name = "triage"
member = "writer"
output-schema = "schemas/route.json"
prompt = "Triage"
next = [{ when = { output.route = "skip" }, to = "copy" }]

[[steps]]
name = "plan"
member = "writer"

[[steps]]
name = "copy"
run = '''
json=$(<"$PANDRA_QUEST_INPUT_FILE")
printf '%s' "$json" > copy.json
printf '%s' "$PANDRA_QUEST_INPUT_FILE"
'''
"#,
        )],
    )
    .await;
    let request = "R\"q\\\nend";

    let ran = quest(&fixture.context(), asking("fix", Some(request))).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        copied(&fixture, "first.json"),
        json!({ "quest": { "prompt": request }, "steps": { "previous": { "output": request } } })
    );
    assert_eq!(
        copied(&fixture, "copy.json"),
        json!({
            "quest": { "prompt": request },
            "steps": {
                "previous": { "output": { "route": "skip" } },
                "first": { "output": "a \"b\"\\\nc\t" },
                "triage": { "output": { "route": "skip" } },
            },
        })
    );
    let path = PathBuf::from(answer(&ran).and_then(|a| a.text.clone()).expect("a path"));
    let id = ran.outcome.result.quest_id.expect("an ID").to_string();
    assert_eq!(
        path,
        fixture
            .data()
            .join("quests")
            .join(id)
            .join("input-1-copy.json")
    );
    assert!(!path.exists(), "removed once its script ended");
}

#[tokio::test]
async fn a_check_reads_its_step_s_latest_output() {
    let fixture = quest_fixture_playing(&Scenario::choosing(&[
        (
            "These checks asked for changes.",
            Reply::Text("second".to_owned()),
        ),
        ("Write", Reply::Text("first".to_owned())),
    ]))
    .await;
    let fixture = with_quests(
        fixture,
        &[(
            "checked",
            r#"[[steps]]
name = "write"
member = "writer"
prompt = "Write"
max-retries = 1

[[steps.checks]]
name = "tests"
run = '''
json=$(<"$PANDRA_QUEST_INPUT_FILE")
if [[ -e copy-1.json ]]; then
  printf '%s' "$json" > copy-2.json
else
  printf '%s' "$json" > copy-1.json
  exit 1
fi
'''
"#,
        )],
    )
    .await;

    let ran = quest(&fixture.context(), asking("checked", None)).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let input = |output: &str| {
        json!({
            "quest": { "prompt": "" },
            "steps": { "previous": { "output": output }, "write": { "output": output } },
        })
    };
    assert_eq!(copied(&fixture, "copy-1.json"), input("first"));
    assert_eq!(copied(&fixture, "copy-2.json"), input("second"));
}

#[tokio::test]
async fn checks_that_run_at_once_read_files_of_their_own() {
    // Only `bash` is on the fixture's `PATH`, and macOS may have bash 3.2: a loop of builtins
    // that waits at most 5 s.
    let fixture = commands_fixture(&[(
        "checked",
        r#"[[steps]]
name = "write"
member = "writer"
max-retries = 0

[[steps.checks]]
name = "a"
run = '''
printf '%s' "$PANDRA_QUEST_INPUT_FILE" > path-a
while (( SECONDS < 5 )); do [[ -e c-ran ]] && break; done
[[ -e c-ran && -e $PANDRA_QUEST_INPUT_FILE && ! -e $(<path-b) ]]
'''

[[steps.checks]]
name = "b"
run = '''
printf '%s' "$PANDRA_QUEST_INPUT_FILE" > path-b
'''

[[steps.checks]]
name = "c"
needs = ["b"]
run = ": > c-ran"
"#,
    )])
    .await;

    let ran = quest(&fixture.context(), here("checked")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let mut approved: Vec<(String, bool)> = verdicts(&ran)
        .into_iter()
        .map(|(check, verdict, _)| (check, verdict.approved))
        .collect();
    approved.sort();
    assert_eq!(
        approved,
        [
            ("a".to_owned(), true),
            ("b".to_owned(), true),
            ("c".to_owned(), true)
        ]
    );
    assert_ne!(written(&fixture, "path-a"), written(&fixture, "path-b"));
}

#[tokio::test]
async fn a_script_starts_while_another_directory_of_the_data_directory_is_broken() {
    let fixture = commands_fixture(&[(
        "break",
        r#"[[steps]]
name = "break"
run = 'mv "${TEST_DATA:?}/tmp" "${TEST_DATA:?}/tmp-moved"; : > "${TEST_DATA:?}/tmp"'

[[steps]]
name = "next"
run = "echo started"
"#,
    )])
    .await;
    let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let mv = pandra_fs::find_program("mv", &path).expect("mv on PATH");
    std::os::unix::fs::symlink(mv, fixture.root.path().join("bin/mv")).expect("link mv");
    // The fixture's own data directory, named apart from the variables under test, so the
    // script never touches another directory.
    let data = fixture.data();
    let cx = fixture.context_with(
        ContextOptions::default(),
        &[("TEST_DATA", data.to_str().expect("UTF-8"))],
    );

    let ran = quest(&cx, here("break")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert!(data.join("tmp").is_file());
    assert_eq!(
        answer(&ran).and_then(|a| a.text.clone()).as_deref(),
        Some("started")
    );
}

#[tokio::test]
async fn an_input_file_that_cannot_be_written_fails_inside_its_step() {
    let fixture = commands_fixture(&[(
        "block",
        r#"[[steps]]
name = "block"
run = ': > "${PANDRA_QUEST_INPUT_FILE%/*}/input-1-next.json"'

[[steps]]
name = "next"
run = ": > next-started"
"#,
    )])
    .await;

    let ran = quest(&fixture.context(), here("block")).await;

    assert!(ran.error().is_none(), "{:?}", ran.error());
    let error = of_step(&ran, "next")
        .find_map(|event| match event {
            Event::Error(error) => Some(error.clone()),
            _ => None,
        })
        .expect("the step's error");
    assert_eq!(error.code, ErrorCode::LaunchFailed);
    let id = ran.outcome.result.quest_id.expect("an ID").to_string();
    let path = fixture
        .data()
        .join("quests")
        .join(id)
        .join("input-1-next.json");
    assert!(
        error.message.contains(path.to_str().expect("UTF-8")),
        "{}",
        error.message
    );
    let result = step_result(&ran, "next");
    assert_eq!((result.outcome, result.exit_code), (Outcome::Failed, 1));
    assert!(!fixture.app().join("next-started").exists());
    assert_eq!(ran.outcome.exit_code(), 1);
}

/// The role of [`unflushable_input_role`].
const LIMIT_ROLE: &str = "unflushable-input";

#[test]
fn an_input_that_cannot_be_flushed_fails_inside_its_step() {
    let mut child = ChildTest::spawn("quest::input::unflushable_input_role", LIMIT_ROLE, &[]);

    child.wait_line("next: Some(LaunchFailed), quest: 1, next started: false");
    assert!(child.wait().success());
}

/// How many characters `first` prints: `next`'s input holds them twice, which stays below
/// `BufWriter`'s 8 KiB, so none of it reaches the file before the flush.
const FIRST_OUTPUT: usize = 3_500;

/// The largest file the child may write: more than any file the quest writes before `next`,
/// whose events hold `first`'s output once, and less than `next`'s input.
const FILE_SIZE_LIMIT: u64 = 5_500;

/// The child half of the input that cannot be flushed: runs a quest whose second step's
/// input is larger than the file-size limit it sets on its own process, and prints how that
/// step and the quest ended.
#[tokio::test]
#[ignore = "runs only as a child of the test of an input that cannot be flushed"]
async fn unflushable_input_role() {
    if std::env::var(CHILD_ENV).as_deref() != Ok(LIMIT_ROLE) {
        return;
    }
    let fixture = commands_fixture(&[(
        "big",
        &format!(
            r#"[[steps]]
name = "first"
run = "printf '%*s' {FIRST_OUTPUT} ''"

[[steps]]
name = "next"
run = ": > next-started"
"#
        ),
    )])
    .await;
    // A write past the limit then fails with EFBIG instead of the signal ending the process.
    let _handled = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::from_raw(
        rustix::process::Signal::XFSZ.as_raw(),
    ))
    .expect("handle SIGXFSZ");
    let limit = rustix::process::Rlimit {
        current: Some(FILE_SIZE_LIMIT),
        ..rustix::process::getrlimit(rustix::process::Resource::Fsize)
    };
    rustix::process::setrlimit(rustix::process::Resource::Fsize, limit).expect("limit");

    let ran = quest(&fixture.context(), here("big")).await;

    let code = of_step(&ran, "next").find_map(|event| match event {
        Event::Error(error) => Some(error.code),
        _ => None,
    });
    let started = fixture.app().join("next-started").exists();
    println!(
        "next: {code:?}, quest: {}, next started: {started}",
        ran.outcome.exit_code(),
    );
}

#[tokio::test]
async fn a_command_step_reads_its_earlier_output_in_a_repeated_attempt() {
    let script = r#"json=$(<"$PANDRA_QUEST_INPUT_FILE")
printf '%s' "$json" > "copy-$PANDRA_QUEST_ATTEMPT.json"
echo "out-$PANDRA_QUEST_ATTEMPT"
"#;
    let fixture = commands_fixture(&[("again", &one_command_step("copy", script))]).await;
    let first = quest(&fixture.context(), asking("again", Some("hi"))).await;
    assert_eq!(first.outcome.exit_code(), 0, "{:?}", first.events);
    let id = first.outcome.result.quest_id.expect("an ID");
    drop(first);

    let again = super::answers::answered(&fixture.context(), id, Some("AGAIN")).await;

    assert_eq!(again.outcome.exit_code(), 0, "{:?}", again.events);
    let input = copied(&fixture, "copy-2.json");
    assert_eq!(input["quest"]["prompt"], json!("hi\n\nAGAIN"));
    assert_eq!(input["steps"]["copy"]["output"], json!("out-1"));
}
