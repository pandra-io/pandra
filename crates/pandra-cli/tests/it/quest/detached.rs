//! `pandra quest run --detach`, then `quest wait`, `quest stop`, and `quest logs`: what each
//! prints of a quest and how it exits.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use pandra_test_support::{Reply, Scenario, one_command_step, write_quest};
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};

use super::lines::{new_dir, quest_and_lines, quest_dirs, quest_on_terminal};
use super::{fixture, link_program, quest, scenario, with_guild};
use crate::common::{assert_valid, schema, text};
use crate::detach::reading_the_prompt;
use crate::runs::RunFixture;

/// The ID of the one quest whose directory is not among `before`.
fn new_id(fixture: &RunFixture, before: &BTreeSet<PathBuf>) -> String {
    new_dir(fixture, before)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a UTF-8 ID")
        .to_owned()
}

/// Carries out the quest `args` name to its end: its output, its lines, and its ID.
pub(super) fn carried_out(
    fixture: &RunFixture,
    args: &[&str],
) -> (std::process::Output, String, String) {
    let before = quest_dirs(fixture);
    let (out, lines) = quest_and_lines(fixture, args);
    (out, lines, new_id(fixture, &before))
}

fn quest_dir(fixture: &RunFixture, id: &str) -> PathBuf {
    fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/quests")
        .join(id)
}

#[test]
fn quest_wait_prints_the_quest_s_output_and_error_and_exits_with_its_code() {
    let fixture = fixture();
    let (done, _, id) = carried_out(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag."],
    );
    assert_eq!(done.status.code(), Some(0), "{}", text(&done.stderr));

    let out = quest(&fixture, &["quest", "wait", &id[..8]]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), text(&done.stdout));
    let out = quest(&fixture, &["quest", "wait", "--json", &id]);
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_valid("quest-wait.schema.json", &document);
    assert_eq!(document["quest_id"], id.as_str());

    // A command step's failure, then a run's labeled error and the checks' findings, each
    // followed by where the work stays.
    for args in [
        &["quest", "run", "failing"][..],
        &["quest", "run", "broken", "--prompt", "x"],
        &["quest", "run", "strict", "--prompt", "x"],
    ] {
        let (failed, _, id) = carried_out(&fixture, args);
        assert_ne!(failed.status.code(), Some(0), "{}", text(&failed.stderr));
        let out = quest(&fixture, &["quest", "wait", &id]);
        assert_eq!(
            out.status.code(),
            failed.status.code(),
            "{}",
            text(&out.stderr)
        );
        let (quest_printed, wait_printed) = (text(&failed.stderr), text(&out.stderr));
        assert!(
            wait_printed.contains("error: ")
                && quest_printed.ends_with(&format!("\n{wait_printed}")),
            "the quest's error as the quest printed it:\n{wait_printed}\nof\n{quest_printed}"
        );
    }
}

#[test]
fn quest_wait_exits_124_at_its_timeout_and_130_for_a_dead_owner() {
    let fixture = fixture();
    let (_, _, id) = carried_out(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag."],
    );
    let lock = File::open(
        fixture
            .sandbox
            .root
            .path()
            .join(format!("data/pandra/locks/quest-{id}.lock")),
    )
    .expect("the quest's lock");
    flock(&lock, FlockOperation::LockExclusive).expect("hold the lock as an owner does");

    let out = quest(&fixture, &["quest", "wait", "--timeout", "1s", &id]);

    assert_eq!(out.status.code(), Some(124), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("is still running"));
    assert_eq!(text(&out.stdout), "");

    drop(lock);
    let events = quest_dir(&fixture, &id).join("events.jsonl");
    let mut kept = String::new();
    for line in fs::read_to_string(&events).expect("the events").lines() {
        if !line.contains(r#""type":"result""#) {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    fs::write(&events, kept).expect("the events of an owner that died");
    let out = quest(&fixture, &["quest", "wait", &id]);
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    // Interrupted after its first session, so its work stays where the quest left it.
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with("interrupted\nThe work stays in "),
        "{stderr}"
    );
}

/// A sandbox with the guild of [`fixture`], `sleep` on its PATH, and the quest `name` of one
/// step `step` that runs the script `script` makes from the sandbox's root.
pub(super) fn with_quest(
    name: &str,
    step: &str,
    script: impl FnOnce(&Path) -> String,
) -> RunFixture {
    let fixture = with_guild(&scenario());
    let root = fixture.sandbox.root.path();
    link_program(root, "sleep");
    let mut guild = fs::read_to_string(root.join("pandra-guild.toml")).expect("the guild");
    guild.push('\n');
    guild.push_str(&write_quest(
        root,
        name,
        &one_command_step(step, &script(root)),
    ));
    fs::write(root.join("pandra-guild.toml"), guild).expect("the guild with the quest");
    fixture
}

/// Creates the file at its path when dropped, which lets a quest of [`with_gate`] end even when
/// the test fails.
pub(super) struct Opens(pub(super) PathBuf);

impl Drop for Opens {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, "");
    }
}

/// A sandbox with a quest `gate` whose step says `ready`, waits until the file the returned
/// [`Opens`] names exists, then says `finished`.
fn with_gate() -> (RunFixture, Opens) {
    let fixture = with_quest("gate", "s", |root| {
        format!(
            "echo ready\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho finished",
            root.join("go").display()
        )
    });
    let go = fixture.sandbox.root.path().join("go");
    (fixture, Opens(go))
}

#[test]
fn detach_prints_the_quest_s_id_and_exits_while_its_first_step_runs() {
    let (fixture, gate) = with_gate();
    let before = quest_dirs(&fixture);

    // Both streams are read to their end, as a caller's `$(...)` reads them.
    let out = quest(&fixture, &["quest", "run", "gate", "--detach"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = new_id(&fixture, &before);
    assert_eq!(text(&out.stdout), format!("{id}\n"));
    let out = quest(&fixture, &["quest", "wait", "--timeout", "1s", &id]);
    assert_eq!(out.status.code(), Some(124), "{}", text(&out.stderr));
    drop(gate);
    let detached = quest(&fixture, &["quest", "wait", &id]);
    assert_eq!(
        detached.status.code(),
        Some(0),
        "{}",
        text(&detached.stderr)
    );
    let (foreground, lines, _) = carried_out(&fixture, &["quest", "run", "gate"]);
    assert_eq!(text(&detached.stdout), text(&foreground.stdout));
    let detached_lines =
        fs::read_to_string(quest_dir(&fixture, &id).join("lines.log")).expect("the lines");
    assert!(lines.contains("[s] finished\n"), "{lines}");
    assert_eq!(detached_lines, lines);
}

#[test]
fn with_json_detach_prints_one_document_of_the_quest_event_s_fields() {
    let fixture = fixture();
    let before = quest_dirs(&fixture);

    let out = quest(
        &fixture,
        &[
            "quest",
            "run",
            "change",
            "--prompt",
            "Add a flag.",
            "--detach",
            "--json",
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_valid("quest-run-detach.schema.json", &document);
    let id = new_id(&fixture, &before);
    let waited = quest(&fixture, &["quest", "wait", &id]);
    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    let events =
        fs::read_to_string(quest_dir(&fixture, &id).join("events.jsonl")).expect("the events");
    let mut event: Value = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("an event"))
        .find(|event| event["type"] == "quest")
        .expect("the quest event");
    let fields = event.as_object_mut().expect("an object");
    fields.remove("type");
    assert!(
        fields
            .remove("recorded_at")
            .is_some_and(|time| time.is_string()),
        "the kept event has its time"
    );
    assert_eq!(document["quest"], event, "{document}");
}

#[test]
fn detach_refuses_the_options_a_detached_run_refuses() {
    let fixture = fixture();

    for more in [&["--rm"][..], &["--json", "--events", "activity"]] {
        let args = [&["quest", "run", "say", "--detach"][..], more].concat();
        let out = quest(&fixture, &args);

        assert_eq!(
            out.status.code(),
            Some(2),
            "{more:?}: {}",
            text(&out.stderr)
        );
        // With `--json`, the usage error is a document on stdout.
        let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(shown.contains("--detach"), "{shown}");
    }
    assert_eq!(quest_dirs(&fixture), BTreeSet::default());
}

#[test]
fn with_json_a_quest_that_fails_before_its_id_prints_one_error_document() {
    let fixture = fixture();

    let out = quest(&fixture, &["quest", "run", "missing", "--detach", "--json"]);

    assert_ne!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let documents: Vec<Value> = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .expect("JSON documents");
    let [document] = documents.as_slice() else {
        panic!("one document: {documents:?}");
    };
    assert_valid("error.schema.json", document);
    assert_eq!(quest_dirs(&fixture), BTreeSet::default());
}

#[test]
fn sigterm_while_the_owner_reads_the_prompt_exits_143_and_leaves_no_quest() {
    let fixture = fixture();
    let root = fixture.sandbox.root.path();
    let path = root.join("bin");
    let command = fixture.sandbox.command(
        root,
        ["quest", "run", "say", "--detach", "--prompt", "-"],
        &[("PATH", path.to_str().expect("UTF-8"))],
    );
    let (terminal, _own_end, mut command) = reading_the_prompt(command);

    kill_process(Pid::from_child(&command), Signal::TERM).expect("signal the command");

    let status = command.wait().expect("wait for the command");
    assert_eq!(status.code(), Some(143));
    // An owner that missed the signal would carry out the quest with this prompt. Its standard
    // error, the command's, ends once it has exited or handed the quest over.
    let emulator = File::from(terminal);
    (&emulator).write_all(b"hi\n\x04").expect("type the prompt");
    let mut stderr = String::new();
    command
        .stderr
        .take()
        .expect("the command's errors")
        .read_to_string(&mut stderr)
        .expect("read the owner's errors");
    assert_eq!(quest_dirs(&fixture), BTreeSet::default(), "{stderr}");
}

#[test]
fn once_waited_for_a_detached_quest_s_logs_end_with_its_work_line() {
    let fixture = fixture();
    let before = quest_dirs(&fixture);
    let out = quest(
        &fixture,
        &["quest", "run", "strict", "--prompt", "x", "--detach"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = new_id(&fixture, &before);

    let waited = quest(&fixture, &["quest", "wait", &id]);
    let logs = quest(&fixture, &["quest", "logs", &id]);

    assert_eq!(waited.status.code(), Some(1), "{}", text(&waited.stderr));
    let logs = text(&logs.stdout);
    let last = logs.lines().next_back().unwrap_or_default();
    assert!(last.starts_with("The work stays in "), "{logs}");
    assert_eq!(logs.matches("The work stays in ").count(), 1, "{logs}");
}

#[test]
fn quest_stop_says_which_quests_it_stopped() {
    let fixture = with_quest("hang", "s", |_| "echo ready\nsleep 30".to_owned());
    let root = fixture.sandbox.root.path();
    let (_, _, ended) = carried_out(&fixture, &["quest", "run", "say"]);
    let before = quest_dirs(&fixture);
    let path = root.join("bin");
    let mut running = fixture
        .sandbox
        .command(
            root,
            ["quest", "run", "hang"],
            &[("PATH", path.to_str().expect("UTF-8"))],
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the quest");
    let deadline = Instant::now() + Duration::from_secs(30);
    let id = loop {
        if quest_dirs(&fixture).len() > before.len() {
            let id = new_id(&fixture, &before);
            let lines = fs::read_to_string(quest_dir(&fixture, &id).join("lines.log"));
            if lines.is_ok_and(|lines| lines.contains("ready")) {
                break id;
            }
        }
        assert!(Instant::now() < deadline, "the quest did not start");
        thread::sleep(Duration::from_millis(20));
    };

    let out = quest(&fixture, &["quest", "stop", &id, &ended[..8]]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Stopped quest {id} (hang)\nQuest {ended} (say) is not running\n")
    );
    assert_eq!(running.wait().expect("the quest").code(), Some(130));
    let out = quest(&fixture, &["quest", "stop", "--json", &ended]);
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_valid("quest-stop.schema.json", &document);
}

#[test]
fn quest_logs_prints_the_lines_then_the_output_and_with_json_the_events() {
    let fixture = fixture();
    let (done, lines, id) = carried_out(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag."],
    );

    let out = quest(&fixture, &["quest", "logs", &id]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("{lines}{}", text(&done.stdout)));
    // The lines file is in the data directory, where an agent can write.
    let file = quest_dir(&fixture, &id).join("lines.log");
    fs::write(&file, "\u{1b}[2J clear\n").expect("a line that would clear the screen");
    let out = quest(&fixture, &["quest", "logs", &id]);
    assert_eq!(
        text(&out.stdout),
        format!("\\u{{1b}}[2J clear\n{}", text(&done.stdout))
    );
    let out = quest(&fixture, &["quest", "logs", "-f", "--json", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let events =
        fs::read_to_string(quest_dir(&fixture, &id).join("events.jsonl")).expect("the events");
    let shown = text(&out.stdout);
    let validator = schema("quest-logs-event.schema.json");
    for line in shown.lines() {
        let event: Value = serde_json::from_str(line).expect("one event per line");
        assert!(validator.is_valid(&event), "{event}");
    }
    let parsed = |text: &str| -> Vec<Value> {
        text.lines()
            .map(|line| serde_json::from_str(line).expect("JSON"))
            .collect()
    };
    let shown = parsed(&shown);
    let version = json!({ "type": "version", "schema_version": "1.0" });
    assert_eq!(shown.first(), Some(&version));
    assert_eq!(shown[1..], parsed(&events));
    assert!(
        shown[1..]
            .iter()
            .all(|event| event["recorded_at"].is_string()),
        "each kept event has its time: {shown:?}"
    );
    // A quest with no event yet still gets its version line.
    fs::remove_file(quest_dir(&fixture, &id).join("events.jsonl")).expect("no events");
    let out = quest(&fixture, &["quest", "logs", "--json", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(parsed(&text(&out.stdout)), [version]);
}

#[test]
fn quest_wait_and_logs_print_an_answer_s_tab_as_the_quest_did() {
    // A text answer and a structured one, each holding a tab.
    let fixture = with_guild(&Scenario::choosing(&[
        ("Break: ", Reply::Text("a\tb".to_owned())),
        (
            "Triage: ",
            Reply::Structured(json!({ "route": "end", "note": "a\tb" })),
        ),
    ]));
    for (name, answer) in [("broken", "a\tb"), ("triage", r#""a\tb""#)] {
        let (done, _, id) = carried_out(&fixture, &["quest", "run", name, "--prompt", "x"]);
        assert_eq!(done.status.code(), Some(0), "{}", text(&done.stderr));
        let printed = text(&done.stdout);
        assert!(printed.contains(answer), "{printed}");

        let waited = quest(&fixture, &["quest", "wait", &id]);
        let logs = quest(&fixture, &["quest", "logs", &id]);

        assert_eq!(text(&waited.stdout), printed);
        assert!(
            text(&logs.stdout).ends_with(&printed),
            "{}",
            text(&logs.stdout)
        );
    }
}

#[test]
fn a_quest_detached_from_a_terminal_keeps_plain_lines() {
    let fixture = fixture();
    let before = quest_dirs(&fixture);

    let (code, shown, _) = quest_on_terminal(
        &fixture,
        &[
            "quest",
            "run",
            "change",
            "--detach",
            "--prompt",
            "Add a flag.",
        ],
    );
    assert_eq!(code, Some(0), "{shown}");
    let id = new_id(&fixture, &before);
    let out = quest(&fixture, &["quest", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let lines = fs::read_to_string(quest_dir(&fixture, &id).join("lines.log")).expect("the lines");
    assert!(lines.contains("[note] Session:  "), "{lines}");
    assert!(!lines.contains('\u{1b}'), "{lines:?}");
}

#[test]
fn a_resume_detaches_and_is_waited_for() {
    let fixture = super::resume::gated();
    let id = super::resume::carried_out(&fixture, &["quest", "run", "gated", "--prompt", "x"], 1);
    super::resume::open_gate(&fixture);

    let detached = quest(&fixture, &["quest", "resume", "--detach", &id]);
    let waited = quest(&fixture, &["quest", "wait", &id]);

    assert_eq!(
        detached.status.code(),
        Some(0),
        "{}",
        text(&detached.stderr)
    );
    assert_eq!(text(&detached.stdout), format!("{id}\n"));
    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    assert_eq!(text(&waited.stdout), "Draft.\n");
}

#[test]
fn a_nested_resume_cannot_detach_the_quest() {
    let fixture = super::resume::gated();
    let id = super::resume::carried_out(&fixture, &["quest", "run", "gated", "--prompt", "x"], 1);
    super::resume::open_gate(&fixture);
    let root = fixture.sandbox.root.path();
    let events = fs::read(quest_dir(&fixture, &id).join("events.jsonl")).expect("the events");
    let path = root.join("bin");

    let out = fixture.sandbox.pandra(
        root,
        ["quest", "resume", "--detach", &id],
        &[
            ("PATH", path.to_str().expect("UTF-8")),
            ("PANDRA_RUN_ID", "run-x"),
        ],
    );

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("a nested run cannot detach a quest;"),
        "{stderr}"
    );
    assert_eq!(
        fs::read(quest_dir(&fixture, &id).join("events.jsonl")).expect("the events"),
        events,
        "no attempt started"
    );
}

#[test]
fn quest_wait_history_gives_every_turn() {
    let fixture = fixture();
    let (done, _, id) = carried_out(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag."],
    );
    assert_eq!(done.status.code(), Some(0), "{}", text(&done.stderr));

    let out = quest(&fixture, &["quest", "wait", "--json", "--history", &id]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_valid("quest-wait.schema.json", &document);
    let turns: Vec<Value> = document["history"]
        .as_array()
        .expect("a history")
        .iter()
        .map(|turn| json!([turn["step"], turn["check_of"], turn["turn"]]))
        .collect();
    assert_eq!(
        turns,
        [
            json!(["implement", null, 1]),
            json!(["code", "implement", 1]),
            json!(["implement", null, 2]),
            json!(["code", "implement", 2]),
            json!(["note", null, 1]),
        ]
    );
    let out = quest(&fixture, &["quest", "wait", "--json", &id]);
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_eq!(document["history"], Value::Null);
}

#[test]
fn history_without_json_is_a_usage_error() {
    let fixture = fixture();
    let (done, _, id) = carried_out(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag."],
    );
    assert_eq!(done.status.code(), Some(0), "{}", text(&done.stderr));
    // Each row: the arguments, the exit code, and whether stdout stays empty.
    let rows: [(&[&str], i32, bool); 4] = [
        (&["quest", "wait", "--history", &id], 2, true),
        (&["--json", "quest", "wait", "--history", &id], 0, false),
        (&["quest", "inspect", "--history", &id], 2, true),
        (&["--json", "quest", "inspect", "--history", &id], 0, false),
    ];
    for (args, code, empty) in rows {
        let out = quest(&fixture, args);

        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(out.stdout.is_empty(), empty, "{args:?}");
    }
}
