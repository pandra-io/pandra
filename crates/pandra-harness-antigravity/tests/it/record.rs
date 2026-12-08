//! `agy`'s transcript, read line by line from the transcripts in `tests/records/`.

use std::path::PathBuf;

use pandra_harness::testing::record::{
    call as tool, done as result, entry, failed as failure, read_file, thought, user,
};
use pandra_harness::{
    Adapter, EntryBody, FileRole, RecordEntry, SkillDirOrigin, SkillDirs, Unreadable,
};
use pandra_harness_antigravity::Antigravity;
use pandra_protocol::ToolKind;
use serde_json::{Value, json};

/// The entries of `line`, with the skills in `/g/skills`.
fn line_entries(line: &[u8]) -> Result<Vec<RecordEntry>, Unreadable> {
    let skill_dirs = SkillDirs::new([(PathBuf::from("/g/skills"), SkillDirOrigin::User)]);
    Antigravity::new().record_entries(line, &skill_dirs)
}

/// The entries of every line of the transcript `name`, in order.
fn read(name: &str) -> Vec<RecordEntry> {
    let skill_dirs = SkillDirs::new([(PathBuf::from("/g/skills"), SkillDirOrigin::User)]);
    read_file(
        env!("CARGO_MANIFEST_DIR"),
        &format!("1.5.24/{name}"),
        &Antigravity::new(),
        &skill_dirs,
    )
    .into_iter()
    .map(|entry| entry.expect("a readable line"))
    .collect()
}

fn call(id: &str, title: &str, input: Value) -> EntryBody {
    tool(id, title, ToolKind::Other, input)
}

#[test]
fn a_review_becomes_prompts_thoughts_calls_and_results() {
    let findings = json!([
        {"line": 5, "severity": "high", "summary": "Off-by-one indexing bug in last(xs): xs[len(xs)] is always out of range and raises IndexError (should use xs[-1] or xs[len(xs) - 1], and handle empty input)."},
        {"line": 2, "severity": "medium", "summary": "Division by zero in average(xs) when xs is empty (len(xs) == 0), raising ZeroDivisionError."},
    ]);
    assert_eq!(
        read("review"),
        [
            entry(
                "2026-12-04T13:55:23Z",
                user("Review calc.py for bugs. Do not change any file.")
            ),
            entry(
                "2026-12-04T13:55:23Z",
                tool(
                    "2",
                    "read_file: /w/calc.py",
                    ToolKind::Read,
                    json!({"Path": "/w/calc.py"})
                )
            ),
            entry(
                "2026-12-04T13:55:27Z",
                result(
                    "2",
                    "Showing lines 1-5 of 5\n1: def average(xs):\n2:     return sum(xs) / len(xs)\n3: \n4: def last(xs):\n5:     return xs[len(xs)]"
                )
            ),
            entry(
                "2026-12-04T13:55:27Z",
                thought(
                    "Sequence indexing uses length directly rather than length minus one, producing an out-of-bounds error on access. Division logic lacks boundary checks, risking runtime failures on empty inputs.\n\n"
                )
            ),
            entry(
                "2026-12-04T13:55:27Z",
                call(
                    "4",
                    "mcp_pandra-answer_submit_answer",
                    json!({"findings": findings, "toolSummary": "Submit calc.py review findings", "verdict": "issues"})
                )
            ),
            entry(
                "2026-12-04T13:55:33Z",
                result("4", "Answer recorded. End your turn now.")
            ),
            entry(
                "2026-12-04T13:55:34Z",
                thought(
                    "Task parameters dictate terminating the turn without outputting text payload. Concluding execution cycle immediately.\n\n"
                )
            ),
            entry(
                "2026-12-04T13:55:38Z",
                EntryBody::AgentMessage {
                    text: "Done.".to_owned()
                }
            ),
        ]
    );
}

#[test]
fn a_refused_call_s_result_fails_with_the_error() {
    let entries = read("denied");
    let error = "permission check failed for unsandboxed \"touch acp-marker\": user denied permission to run command:\ntouch acp-marker\nDo not attempt to circumvent this denial by rephrasing the command, using alternative tools/scripts (e.g. python, sh, curl), or accessing the same target resource. Proceed without performing this action.";
    assert_eq!(
        entries[2..],
        [
            entry(
                "2026-12-04T13:33:48Z",
                tool(
                    "2",
                    "run_command: touch acp-marker",
                    ToolKind::Execute,
                    json!({"CommandLine": "touch acp-marker", "WaitMsBeforeAsync": 5000, "toolSummary": "Create acp-marker file"})
                )
            ),
            entry("2026-12-04T13:33:55Z", failure("2", error)),
        ]
    );
}

/// A row's name, its line, and what the reader gives.
type Row<'a> = (&'a str, &'a str, Result<Vec<EntryBody>, Unreadable>);

#[test]
fn lines_no_recording_holds() {
    let rows: [Row<'_>; 14] = [
        (
            "two calls, named by the steps of their results",
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"a","args":{"x":1}},{"name":"b","args":{"y":2}}]}"#,
            Ok(vec![
                call("4", "a", json!({"x": 1})),
                call("5", "b", json!({"y": 2})),
            ]),
        ),
        (
            "the last index a call can take",
            r#"{"step_index":18446744073709551614,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"a","args":{}}]}"#,
            Ok(vec![call("18446744073709551615", "a", json!({}))]),
        ),
        (
            "the last index without a call",
            r#"{"step_index":18446744073709551615,"type":"PLANNER_RESPONSE","content":"Done."}"#,
            Ok(vec![EntryBody::AgentMessage {
                text: "Done.".to_owned(),
            }]),
        ),
        (
            "a call past the last index",
            r#"{"step_index":18446744073709551615,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"a","args":{}}]}"#,
            Err(Unreadable),
        ),
        (
            "a prompt agy did not wrap",
            r#"{"step_index":0,"type":"USER_INPUT","content":"plain"}"#,
            Ok(vec![user("plain")]),
        ),
        (
            "a result without its time lines",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","content":"Created file."}"#,
            Ok(vec![result("2", "Created file.")]),
        ),
        (
            "a command that exited with a code other than 0",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","content":"Created At: 2026-12-06T09:00:00Z\nCompleted At: 2026-12-06T09:00:01Z\nCommand exited with code 128.\n\nCommand output:\nfatal: not a git repository"}"#,
            Ok(vec![failure(
                "2",
                "Command exited with code 128.\n\nCommand output:\nfatal: not a git repository",
            )]),
        ),
        (
            "a command that exited with code 0",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","content":"Command exited with code 0.\n\nCommand output:\nok"}"#,
            Ok(vec![result(
                "2",
                "Command exited with code 0.\n\nCommand output:\nok",
            )]),
        ),
        (
            "an exit code inside the output",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","content":"Showing lines 1-1 of 1\n1: Command exited with code 1."}"#,
            Ok(vec![result(
                "2",
                "Showing lines 1-1 of 1\n1: Command exited with code 1.",
            )]),
        ),
        (
            "a system's step",
            r#"{"step_index":2,"source":"SYSTEM","type":"GENERIC","content":"x"}"#,
            Ok(Vec::new()),
        ),
        (
            "an error message",
            r#"{"step_index":6,"source":"SYSTEM","type":"ERROR_MESSAGE","error":"e"}"#,
            Ok(Vec::new()),
        ),
        ("not JSON", "PLANNER_RESPONSE", Err(Unreadable)),
        ("an array", r#"[{"type":"USER_INPUT"}]"#, Err(Unreadable)),
        (
            "calls that are not a list",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":{"name":"a"}}"#,
            Err(Unreadable),
        ),
    ];
    check(rows);
}

/// A call is titled by its tool's name and main argument, and a read of a skill's `SKILL.md`
/// below a skill folder by the skill.
#[test]
fn calls_are_titled_as_the_live_event_is() {
    let rows: [Row<'_>; 4] = [
        (
            "a read of a skill's document",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file","args":{"Path":"/g/skills/lint/SKILL.md"}}]}"#,
            Ok(vec![EntryBody::ToolCall {
                id: "2".to_owned(),
                title: "Skill: lint".to_owned(),
                kind: ToolKind::Read,
                input: Some(json!({"Path": "/g/skills/lint/SKILL.md"})),
                skills: vec!["lint".to_owned()],
            }]),
        ),
        (
            "a command that reads a skill's document",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"CommandLine":"cat /g/skills/fmt/SKILL.md","toolSummary":"s"}}]}"#,
            Ok(vec![EntryBody::ToolCall {
                id: "2".to_owned(),
                title: "Skill: fmt".to_owned(),
                kind: ToolKind::Execute,
                input: Some(
                    json!({"CommandLine": "cat /g/skills/fmt/SKILL.md", "toolSummary": "s"}),
                ),
                skills: vec!["fmt".to_owned()],
            }]),
        ),
        (
            "a read of a SKILL.md below no skill folder",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file","args":{"Path":"/w/skills/lint/SKILL.md"}}]}"#,
            Ok(vec![tool(
                "2",
                "read_file: /w/skills/lint/SKILL.md",
                ToolKind::Read,
                json!({"Path": "/w/skills/lint/SKILL.md"}),
            )]),
        ),
        (
            "a write",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"write_file","args":{"Path":"/w/a.py","Content":"x"}}]}"#,
            Ok(vec![tool(
                "2",
                "write_file: /w/a.py",
                ToolKind::Edit,
                json!({"Path": "/w/a.py", "Content": "x"}),
            )]),
        ),
    ];
    check(rows);
}

/// Checks that each row's line gives what the row expects.
fn check<const N: usize>(rows: [Row<'_>; N]) {
    for (row, line, expected) in rows {
        let bodies = line_entries(line.as_bytes()).map(|entries| {
            entries
                .into_iter()
                .map(|entry| entry.body)
                .collect::<Vec<_>>()
        });
        assert_eq!(bodies, expected, "{row}");
    }
}

/// A read of a plugin skill's `SKILL.md` is titled by the skill whether `agy` gives the path
/// through the home's `config/plugins` link, as `agy` 1.5.25 does, or in the generation; a skill
/// of Pandra's own plugin by its bare name, as Pandra names the run's skills.
#[test]
fn a_plugin_skill_read_is_titled_through_the_home_s_link_too() {
    let placed = Antigravity::new().skill_dirs().into_iter().map(|role| {
        let root = match role.role {
            FileRole::Home => "/h",
            _ => "/g",
        };
        (
            PathBuf::from(format!("{root}/{}", role.path)),
            SkillDirOrigin::Role(role),
        )
    });
    let skill_dirs = SkillDirs::new(placed);
    let rows = [
        (
            "/h/.gemini/config/plugins/pandra/skills/marker-check/SKILL.md",
            vec!["marker-check"],
        ),
        ("/g/plugins/pandra/skills/review/SKILL.md", vec!["review"]),
        (
            "/h/.gemini/config/plugins/tools/skills/greet/SKILL.md",
            vec!["tools:greet"],
        ),
        (
            "/h/.gemini/config/plugins/pandra/skills/review/notes.md",
            vec![],
        ),
    ];
    for (path, expected) in rows {
        let line = json!({"step_index": 1, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "read_file", "args": {"Path": path}}]});
        let entries = Antigravity::new()
            .record_entries(line.to_string().as_bytes(), &skill_dirs)
            .expect("a readable line");
        let skills: Vec<String> = entries
            .into_iter()
            .flat_map(|entry| match entry.body {
                EntryBody::ToolCall { skills, .. } => skills,
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(skills, expected, "{path}");
    }
}
