//! A quest that asks the user, through the binary: what `quest run` and `quest wait` print of it,
//! and `quest resume --prompt`, run as the line that ends it prints it.

use std::fs;
use std::process::Output;

use pandra_test_support::{Reply, Scenario, TempDir, write_quest};
use serde_json::{Value, json};

use super::lines::{new_dir, quest_dirs};
use super::{quest, with_guild};
use crate::common::{text, with_stdin};
use crate::runs::RunFixture;

/// A quest `asks`: `made`, a command that leaves a file in the workspace, then `ask`, which asks
/// the user when its status is `questions`.
const ASKS: &str = r#"[[steps]]
name = "made"
run = "echo made > made.txt"

[[steps]]
name = "ask"
member = "writer"
output-schema = "status.json"
prompt = "Ask: ${{ quest.prompt }}"
ask-user = [{ when = { output.status = "questions" } }]
"#;

/// A sandbox whose guild has [`ASKS`], with the fake Claude Code asking on the request and done
/// on the answer `ANSWER`.
fn asks() -> RunFixture {
    let fixture = with_guild(&Scenario::choosing(&[
        ("ANSWER", Reply::Structured(json!({ "status": "done" }))),
        ("Ask: ", Reply::Structured(json!({ "status": "questions" }))),
    ]));
    let root = fixture.sandbox.root.path();
    let guild = root.join("pandra-guild.toml");
    let mut text = fs::read_to_string(&guild).expect("the guild file");
    text.push('\n');
    text.push_str(&write_quest(root, "asks", ASKS));
    fs::write(&guild, text).expect("the guild file");
    fs::write(
        root.join("quests/asks/status.json"),
        r#"{"type":"object","properties":{"status":{"type":"string"}}}"#,
    )
    .expect("the schema");
    fixture
}

/// Runs `pandra` with `args` in the guild's directory: its output, and the ID of the quest it
/// carried out.
fn carried_out(fixture: &RunFixture, args: &[&str]) -> (Output, String) {
    let before = quest_dirs(fixture);
    let out = quest(fixture, args);
    let dir = new_dir(fixture, &before);
    let id = dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a UTF-8 ID")
        .to_owned();
    (out, id)
}

/// The line that answers the quest `id` at step `ask`, without a directory.
fn waiting(id: &str) -> String {
    format!(
        "The quest waits for the user: `pandra quest resume {} --prompt TEXT` answers step ask.",
        &id[..12]
    )
}

/// The command a waiting line names, with `answer` for `TEXT`, as its arguments after `pandra`.
fn answering(line: &str, answer: &str) -> Vec<String> {
    let command = line
        .split('`')
        .nth(1)
        .unwrap_or_else(|| panic!("a command in {line:?}"));
    command
        .split(' ')
        .skip(1)
        .map(|arg| if arg == "TEXT" { answer } else { arg }.to_owned())
        .collect()
}

#[test]
fn a_quest_that_asks_the_user_prints_its_output_and_how_to_answer() {
    let fixture = asks();
    for (row, args, asks_line) in [
        (
            "plain",
            &["quest", "run", "asks", "--prompt", "hi"][..],
            true,
        ),
        (
            "quiet",
            &["-q", "quest", "run", "asks", "--prompt", "hi"],
            false,
        ),
    ] {
        let (out, id) = carried_out(&fixture, args);

        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{row}: {stderr}");
        assert_eq!(text(&out.stdout), "{\"status\":\"questions\"}\n", "{row}");
        assert_eq!(
            stderr.lines().any(|line| line == "[ask] asks the user"),
            asks_line,
            "{row}: {stderr}"
        );
        assert_eq!(
            stderr.lines().last(),
            Some(waiting(&id).as_str()),
            "{row}: {stderr}"
        );
    }
}

#[test]
fn the_waiting_line_follows_the_workspace_line() {
    let fixture = asks();

    let (out, id) = carried_out(
        &fixture,
        &[
            "quest",
            "run",
            "asks",
            "--prompt",
            "hi",
            "--workspace",
            "new",
        ],
    );

    let stderr = text(&out.stderr);
    let last: Vec<&str> = stderr.lines().rev().take(2).collect();
    assert_eq!(last[0], waiting(&id), "{stderr}");
    assert!(last[1].starts_with("Workspace:  "), "{stderr}");
}

#[test]
fn a_detached_quest_that_waits_is_waited_for() {
    let fixture = asks();
    let (detached, id) = carried_out(
        &fixture,
        &["quest", "run", "--detach", "asks", "--prompt", "hi"],
    );
    assert_eq!(
        detached.status.code(),
        Some(0),
        "{}",
        text(&detached.stderr)
    );
    let root = fixture.sandbox.root.path();
    // Outside the guild's directory, where no guild file is found.
    let elsewhere = TempDir::new();

    let waited = quest(&fixture, &["quest", "wait", &id]);
    let json = quest(&fixture, &["quest", "wait", "--json", &id]);
    let outside = fixture
        .sandbox
        .pandra(elsewhere.path(), ["quest", "wait", id.as_str()], &[]);

    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    assert_eq!(text(&waited.stdout), "{\"status\":\"questions\"}\n");
    // The line that answers it, and no other: a quest that waits was not interrupted.
    assert_eq!(text(&waited.stderr), format!("{}\n", waiting(&id)));
    let document: Value = serde_json::from_slice(&json.stdout).expect("a document");
    assert_eq!(
        (&document["outcome"], &document["exit_code"]),
        (&json!("input_required"), &json!(0)),
        "{document}"
    );
    let stderr = text(&outside.stderr);
    let line = stderr.lines().last().expect("a line");
    let suffix = format!(" in {} answers step ask.", root.display());
    assert!(line.ends_with(&suffix), "{stderr}");
    let answer = answering(line, "ANSWER");
    let answered = fixture
        .sandbox
        .pandra(root, &answer, &[("PATH", &bin(&fixture))]);
    assert_eq!(
        answered.status.code(),
        Some(0),
        "{answer:?}: {}",
        text(&answered.stderr)
    );
}

/// The sandbox's `bin`, the `PATH` that finds the fake harness.
fn bin(fixture: &RunFixture) -> String {
    let path = fixture.sandbox.root.path().join("bin");
    path.to_str().expect("UTF-8").to_owned()
}

#[test]
fn the_waiting_line_answers_the_quest_as_printed() {
    let fixture = asks();
    let (out, _) = carried_out(&fixture, &["quest", "run", "asks", "--prompt", "hi"]);
    let stderr = text(&out.stderr);
    let answer = answering(stderr.lines().last().expect("a line"), "ANSWER");
    let args: Vec<&str> = answer.iter().map(String::as_str).collect();

    let answered = quest(&fixture, &args);

    assert_eq!(
        answered.status.code(),
        Some(0),
        "{args:?}: {}",
        text(&answered.stderr)
    );
    assert_eq!(text(&answered.stdout), "{\"status\":\"done\"}\n");
}

#[test]
fn an_answer_on_standard_input_answers_the_quest() {
    let fixture = asks();
    let (_, id) = carried_out(&fixture, &["quest", "run", "asks", "--prompt", "hi"]);
    let path = bin(&fixture);

    let answered = with_stdin(
        &fixture.sandbox,
        &["quest", "resume", &id, "--prompt", "-"],
        &[("PATH", &path)],
        b"ANSWER",
    );

    assert_eq!(
        answered.status.code(),
        Some(0),
        "{}",
        text(&answered.stderr)
    );
    assert_eq!(text(&answered.stdout), "{\"status\":\"done\"}\n");
}

#[test]
fn a_detached_answer_reads_standard_input() {
    let fixture = asks();
    let (_, id) = carried_out(&fixture, &["quest", "run", "asks", "--prompt", "hi"]);
    let path = bin(&fixture);

    let detached = with_stdin(
        &fixture.sandbox,
        &["quest", "resume", "--detach", "--prompt", "-", &id],
        &[("PATH", &path)],
        b"ANSWER",
    );
    let waited = quest(&fixture, &["quest", "wait", &id]);

    assert_eq!(
        detached.status.code(),
        Some(0),
        "{}",
        text(&detached.stderr)
    );
    assert_eq!(text(&detached.stdout), format!("{id}\n"));
    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    assert_eq!(text(&waited.stdout), "{\"status\":\"done\"}\n");
}
