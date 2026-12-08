//! Pi's session file, read line by line from the session files in `tests/records/`.

use std::path::PathBuf;

use pandra_harness::testing::record::{
    agent, call, done, entry, failed, read_file, readable, user,
};
use pandra_harness::{EntryBody, RecordEntry, SkillDirOrigin, SkillDirs, Unreadable};
use pandra_harness_pi::Pi;
use pandra_protocol::ToolKind;
use serde_json::{Value, json};

/// The entries of every line of the session file `name`, in order, with a line that is unreadable
/// as `Err`.
fn read(name: &str) -> Vec<Result<RecordEntry, Unreadable>> {
    let skill_dirs = SkillDirs::new([(
        PathBuf::from("/d/agents/a/generations/g/skills"),
        SkillDirOrigin::User,
    )]);
    read_file(
        env!("CARGO_MANIFEST_DIR"),
        &format!("1.5.2/{name}"),
        &Pi::new(),
        &skill_dirs,
    )
}

/// A call of the tool of `kind` that reads the skill `review`, titled by it.
fn review_read(id: &str, kind: ToolKind, input: Value) -> EntryBody {
    EntryBody::ToolCall {
        id: id.to_owned(),
        title: "Skill: review".to_owned(),
        kind,
        input: Some(input),
        skills: vec!["review".to_owned()],
    }
}

const MISSING: &str = "ls: cannot access 'missing-dir': No such file or directory\n";

#[test]
fn a_session_file_reads_as_its_entries_in_order() {
    // The times are the entries', a few milliseconds after their messages'. "Look again" is on a
    // branch from before the first prompt, and the entries of both branches are read in file
    // order. The system prompt Pi records as a message gives nothing.
    let at = |millis: &str| format!("2026-11-17T11:00:16.{millis}Z");
    assert_eq!(
        read("session"),
        readable(vec![
            entry(&at("510"), user("Look around and answer")),
            entry(
                &at("585"),
                EntryBody::Thought {
                    text: "I should look first.".to_owned()
                }
            ),
            entry(
                &at("585"),
                call(
                    "call_bash",
                    "bash: ls missing-dir",
                    ToolKind::Execute,
                    json!({"command": "ls missing-dir"})
                )
            ),
            entry(
                &at("606"),
                failed(
                    "call_bash",
                    &format!("{MISSING}\n\nCommand exited with code 2")
                )
            ),
            entry(
                &at("617"),
                call(
                    "call_read",
                    "read: pic.png",
                    ToolKind::Read,
                    json!({"path": "pic.png"})
                )
            ),
            entry(
                &at("839"),
                done("call_read", "Read image file [image/png]\n[image]")
            ),
            entry(&at("849"), agent("Nothing is there.")),
            // Commands run over RPC: each is a call and its end, under the entry's ID.
            entry(
                &at("859"),
                call(
                    "ad4b2c08",
                    "bash: echo from rpc",
                    ToolKind::Execute,
                    json!({"command": "echo from rpc"})
                )
            ),
            entry(&at("859"), done("ad4b2c08", "from rpc\n")),
            entry(
                &at("866"),
                call(
                    "5406433a",
                    "bash: ls missing-dir",
                    ToolKind::Execute,
                    json!({"command": "ls missing-dir"})
                )
            ),
            entry(&at("866"), failed("5406433a", MISSING)),
            entry(&at("875"), user("Look again")),
            entry(&at("886"), agent("Still nothing.")),
        ])
    );
}

#[test]
fn hand_written_lines_read_as_pi_would_write_them() {
    let at = |second: u8| format!("2026-11-17T12:00:{second:02}.000Z");
    let mut expected = readable(vec![
        entry(&at(1), user("A prompt as a string")),
        entry(&at(2), user("Look at this\n[image]")),
        // Blank thinking and text give nothing; an unknown tool is titled by its name alone.
        entry(&at(3), agent("Calling two tools")),
        entry(
            &at(3),
            call("call_note", "note", ToolKind::Other, json!({"text": "hi"})),
        ),
        entry(
            &at(3),
            call(
                "call_grep",
                "grep: TODO",
                ToolKind::Search,
                json!({"pattern": "TODO", "path": "src"}),
            ),
        ),
        entry(
            &at(4),
            done("call_grep", "src/a.rs:1: TODO\nsrc/b.rs:2: TODO"),
        ),
        entry(
            &at(5),
            call(
                "e05",
                "bash: sleep 100",
                ToolKind::Execute,
                json!({"command": "sleep 100"}),
            ),
        ),
        entry(&at(5), failed("e05", "")),
    ]);
    // An extension's message, the summaries, a role no version writes, and entries other
    // than messages: nothing. Then a line that is not JSON, an array, a prompt that is a
    // number, and a result whose isError is not a boolean.
    expected.extend([
        Err(Unreadable),
        Err(Unreadable),
        Err(Unreadable),
        Err(Unreadable),
    ]);
    expected.push(Ok(RecordEntry {
        recorded_at: None,
        body: user("A prompt whose time does not read"),
    }));
    let at = |second: u8| format!("2026-11-17T12:00:{second:02}.000Z");
    expected.extend(readable(vec![
        // An aborted or errored message's tool calls never ran: only its text shows.
        entry(&at(17), agent("Reading the file")),
        // A cancelled command failed, whatever its exit code.
        entry(
            &at(18),
            call(
                "e18",
                "bash: yes",
                ToolKind::Execute,
                json!({"command": "yes"}),
            ),
        ),
        entry(&at(18), failed("e18", "y\ny")),
        // An empty text block adds no line.
        entry(&at(19), user("[image]")),
        entry(&at(20), agent("Writing the file")),
        // A read of a skill's SKILL.md by the agent, and by the user's `!` command.
        entry(
            &at(21),
            review_read(
                "call_skill",
                ToolKind::Read,
                json!({"path": "/d/agents/a/generations/g/skills/review/SKILL.md"}),
            ),
        ),
        entry(
            &at(22),
            review_read(
                "e22",
                ToolKind::Execute,
                json!({"command": "head -n 1 /d/agents/a/generations/g/skills/review/SKILL.md"}),
            ),
        ),
        entry(&at(22), done("e22", "---")),
    ]));
    assert_eq!(read("edits"), expected);
}
