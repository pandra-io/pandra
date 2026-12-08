//! `pandra quest resume`: the line that says where the attempt continues, and how a refused
//! resume reports its error.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _};
use std::process::Stdio;

use pandra_test_support::write_quest;
use rustix::process::Signal;
use serde_json::Value;

use super::detached::{Opens, with_quest};
use super::{fixture, quest};
use crate::common::text;
use crate::runs::{RunFixture, signal, stream};

/// A quest `gated` whose step `wait` fails until a file `gate` is in the guild's directory, then
/// a member's step.
const GATED: &str = r#"[[steps]]
name = "first"
run = "echo first"

[[steps]]
name = "wait"
run = "test -e gate"

[[steps]]
name = "note"
member = "writer"
prompt = "Implement: ${{ steps.first.output }}"
"#;

/// The quest fixture with `quests`, each a name and its quest file's text, added to its guild.
pub(super) fn with_quests(quests: &[(&str, &str)]) -> RunFixture {
    let fixture = fixture();
    let root = fixture.sandbox.root.path();
    let guild = root.join("pandra-guild.toml");
    let mut text = fs::read_to_string(&guild).expect("the guild file");
    for (name, quest) in quests {
        text.push('\n');
        text.push_str(&write_quest(root, name, quest));
    }
    fs::write(&guild, text).expect("the guild file");
    fixture
}

/// The quest fixture with [`GATED`].
pub(super) fn gated() -> RunFixture {
    with_quests(&[("gated", GATED)])
}

/// The ID of the quest `args` carries out with `--json`, which ends with `exit`.
pub(super) fn carried_out(fixture: &RunFixture, args: &[&str], exit: i32) -> String {
    let mut args = args.to_vec();
    args.push("--json");
    let out = quest(fixture, &args);
    assert_eq!(out.status.code(), Some(exit), "{}", text(&out.stderr));
    let events = stream(&out.stdout);
    let result = events.last().expect("the result");
    result["quest_id"].as_str().expect("a quest ID").to_owned()
}

/// Opens the gate of [`GATED`].
pub(super) fn open_gate(fixture: &RunFixture) {
    fs::write(fixture.sandbox.root.path().join("gate"), "").expect("open the gate");
}

#[test]
fn a_resumed_quest_says_where_it_continues() {
    let fixture = gated();
    let shown = carried_out(&fixture, &["quest", "run", "gated", "--prompt", "x"], 1);
    let quiet = carried_out(&fixture, &["quest", "run", "gated", "--prompt", "x"], 1);
    open_gate(&fixture);

    let out = quest(&fixture, &["quest", "resume", &shown]);
    let quiet_out = quest(&fixture, &["-q", "quest", "resume", &quiet]);

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    let at = lines
        .iter()
        .position(|line| *line == "[wait] attempt 2 continues here")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert_eq!(
        (lines[at - 1], lines.get(at + 1).copied()),
        ("", Some("[wait] $ test -e gate")),
        "after the members' list and just before the first run's line: {stderr}"
    );
    let quiet_stderr = text(&quiet_out.stderr);
    assert_eq!(quiet_out.status.code(), Some(0), "{quiet_stderr}");
    assert!(!quiet_stderr.contains("continues here"), "{quiet_stderr}");
}

#[test]
fn a_refused_resume_reports_its_code() {
    let fixture = gated();
    open_gate(&fixture);
    let completed = carried_out(&fixture, &["quest", "run", "gated", "--prompt", "x"], 0);
    let rows: [(&str, &str, Value); 2] = [
        (
            &completed,
            "quest_completed",
            Value::String(completed.clone()),
        ),
        ("0000", "quest_id_not_found", Value::Null),
    ];
    for (quest_arg, code, quest_id) in rows {
        let out = quest(&fixture, &["quest", "resume", "--json", quest_arg]);

        assert_eq!(out.status.code(), Some(1), "{code}: {}", text(&out.stderr));
        let events = stream(&out.stdout);
        let codes: Vec<&str> = events
            .iter()
            .filter(|event| event["type"] == "error")
            .filter_map(|event| event["code"].as_str())
            .collect();
        assert_eq!(codes, [code], "{events:?}");
        let result = events.last().expect("the result");
        assert_eq!(result["type"], "result", "{events:?}");
        assert_eq!(result["quest_id"], quest_id, "{code}");
    }
}

/// A quest `counted` whose check refuses on every run, with `max-retries = 0`, and writes four
/// lines that name its run.
const COUNTED: &str = r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"
checks = [{ name = "tests", run = 'n=$(cat runs 2>/dev/null || echo 0); n=$((n + 1)); echo $n > runs; printf "run-$n-1\nrun-$n-2\nrun-$n-3\nrun-$n-4\n"; exit 1' }]
"#;

#[test]
fn quest_logs_shows_each_attempt_s_rounds_and_full_its_command_lines() {
    let fixture = with_quests(&[("counted", COUNTED)]);
    let id = carried_out(&fixture, &["quest", "run", "counted", "--prompt", "x"], 1);
    let resumed = quest(&fixture, &["quest", "resume", &id]);
    assert_eq!(resumed.status.code(), Some(1), "{}", text(&resumed.stderr));

    let rounds = text(&quest(&fixture, &["quest", "logs", &id]).stdout);
    let full = text(&quest(&fixture, &["quest", "logs", "--full", &id]).stdout);

    let verdict = "[implement / tests] changes requested (exit status 1)";
    let tails: Vec<Vec<&str>> = rounds
        .split(&format!("{verdict}\n"))
        .skip(1)
        .map(|after| after.lines().take(3).collect())
        .collect();
    assert_eq!(
        tails,
        [
            ["  run-1-2", "  run-1-3", "  run-1-4"],
            ["  run-2-2", "  run-2-3", "  run-2-4"],
        ],
        "{rounds}"
    );
    assert!(!rounds.contains("[implement / tests] run-"), "{rounds}");
    let commands: Vec<&str> = full
        .lines()
        .filter(|line| line.starts_with("[implement / tests] run-"))
        .collect();
    assert_eq!(
        commands,
        [
            "[implement / tests] run-1-1",
            "[implement / tests] run-1-2",
            "[implement / tests] run-1-3",
            "[implement / tests] run-1-4",
            "[implement / tests] run-2-1",
            "[implement / tests] run-2-2",
            "[implement / tests] run-2-3",
            "[implement / tests] run-2-4",
        ],
        "{full}"
    );
    assert!(!full.contains("  run-"), "{full}");
}

#[test]
fn a_send_back_that_does_not_count_says_so() {
    let fixture = fixture();
    // `never` refuses on every run, with `max-retries = 0`.
    let id = carried_out(&fixture, &["quest", "run", "never", "--prompt", "x"], 1);

    let out = quest(&fixture, &["quest", "resume", &id]);

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|line| line == "[implement] sent back (from before the resume, not counted)"),
        "{stderr}"
    );
}

#[test]
fn a_resume_is_interrupted_as_a_quest_is() {
    // The step fails until `gate` exists, then says `ready` and waits for `go`. The wait's errors
    // go nowhere, since macOS's `/bin/sh`, bash, reports a `sleep` that the interruption killed
    // before the shell itself.
    let fixture = with_quest("held", "s", |root| {
        format!(
            "test -e '{}' || exit 1\necho ready\nwhile [ ! -e '{}' ]; do sleep 0.05; done 2>/dev/null",
            root.join("gate").display(),
            root.join("go").display()
        )
    });
    let root = fixture.sandbox.root.path();
    let _go = Opens(root.join("go"));
    let id = carried_out(&fixture, &["quest", "run", "held"], 1);
    fs::write(root.join("gate"), "").expect("open the gate");
    let path = root.join("bin");
    let mut child = fixture
        .sandbox
        .command(
            root,
            ["quest", "resume", &id],
            &[("PATH", path.to_str().expect("UTF-8"))],
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let mut stderr = BufReader::new(child.stderr.take().expect("the command's errors"));
    let mut shown = String::new();
    while !shown.ends_with("[s] ready\n") {
        let read = stderr.read_line(&mut shown).expect("read the lines");
        assert_ne!(read, 0, "the step never said it was ready: {shown}");
    }

    signal(&child, Signal::INT);
    stderr
        .read_to_string(&mut shown)
        .expect("read the rest of the lines");
    let status = child.wait().expect("wait for pandra");

    assert_eq!(status.code(), Some(130), "{shown}");
    assert!(
        shown.ends_with("\n[s] ready\n[s] interrupted\n"),
        "the quest reports its step interrupted: {shown}"
    );
}
