//! Codex's rollout, read line by line from the rollouts in `tests/records/`.

use std::path::PathBuf;

use pandra_harness::testing::record::{
    agent, call, done, entry, failed, read_file, readable, user,
};
use pandra_harness::{Adapter, EntryBody, RecordEntry, SkillDirOrigin, SkillDirs, Unreadable};
use pandra_harness_codex::CODEX;
use pandra_protocol::{PlanEntry, PlanPriority, PlanStatus, ToolKind};
use serde_json::{Value, json};

/// The entries of every line of the rollout `name` (`<version>/<file>`), in order, with a line
/// that is unreadable as `Err`.
pub(crate) fn read(name: &str) -> Vec<Result<RecordEntry, Unreadable>> {
    let skill_dirs = SkillDirs::new([(PathBuf::from("/h/skills"), SkillDirOrigin::User)]);
    read_file(env!("CARGO_MANIFEST_DIR"), name, &CODEX, &skill_dirs)
}

/// A command call that reads the skills `skills`, titled by them.
fn skill_read(id: &str, title: &str, input: Value, skills: &[&str]) -> EntryBody {
    EntryBody::ToolCall {
        id: id.to_owned(),
        title: title.to_owned(),
        kind: ToolKind::Execute,
        input: Some(input),
        skills: skills.iter().map(|skill| (*skill).to_owned()).collect(),
    }
}

const BROKEN: &str = "tool call error: tool call failed for `content/broken`\n\nCaused by:\n    Mcp error: -32000: the broken tool is broken";

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one entry per line the rollout shows"
)]
fn a_rollout_reads_as_its_entries_in_order() {
    let plan = EntryBody::Plan {
        entries: vec![
            PlanEntry {
                content: "Look around".to_owned(),
                priority: PlanPriority::Medium,
                status: PlanStatus::InProgress,
            },
            PlanEntry {
                content: "Answer".to_owned(),
                priority: PlanPriority::Medium,
                status: PlanStatus::Pending,
            },
        ],
    };
    let blocked = "*** Begin Patch\n*** Add File: blocker/new.txt\n+new\n*** Add File: notes/blocker.txt\n+more\n*** End Patch\n";
    let missing = "*** Begin Patch\n*** Update File: missing.txt\n@@\n-old\n+new\n*** End Patch\n";

    assert_eq!(
        read("0.167.2/rollout"),
        readable(vec![
            entry("2026-11-17T10:38:32.368Z", user("Look around and answer")),
            entry(
                "2026-11-17T10:38:32.392Z",
                EntryBody::Thought {
                    text: "**Planning**\n\nI should look around first.".to_owned()
                }
            ),
            entry("2026-11-17T10:38:32.395Z", plan),
            // The plan's result, which the log drops with the plan's call.
            entry(
                "2026-11-17T10:38:32.400Z",
                done("call_plan", "Plan updated")
            ),
            entry(
                "2026-11-17T10:38:32.422Z",
                call(
                    "call_exec",
                    "exec_command: ls missing-dir",
                    ToolKind::Execute,
                    json!({"cmd": "ls missing-dir"})
                )
            ),
            // The item ends the call; the output line after it is the model's copy, which the
            // log ignores as a second end.
            entry(
                "2026-11-17T10:38:32.478Z",
                failed(
                    "call_exec",
                    "ls: cannot access 'missing-dir': No such file or directory\n"
                )
            ),
            entry(
                "2026-11-17T10:38:32.483Z",
                done(
                    "call_exec",
                    "Chunk ID: fd8364\nWall time: 0.0000 seconds\nProcess exited with code 2\nOriginal token count: 15\nOutput:\nls: cannot access 'missing-dir': No such file or directory\n"
                )
            ),
            entry(
                "2026-11-17T10:38:32.502Z",
                call(
                    "call_patch",
                    "apply_patch: missing.txt",
                    ToolKind::Edit,
                    json!(missing)
                )
            ),
            // A patch that fails its verification has no item: its end is the output line, failed
            // by Codex's own text for a call that never ran.
            entry(
                "2026-11-17T10:38:32.508Z",
                failed(
                    "call_patch",
                    "apply_patch verification failed: Failed to read file to update <workspace>/missing.txt: No such file or directory (os error 2)"
                )
            ),
            entry(
                "2026-11-17T10:38:32.527Z",
                call(
                    "call_blocked",
                    "apply_patch: blocker.txt, new.txt",
                    ToolKind::Edit,
                    json!(blocked)
                )
            ),
            entry(
                "2026-11-17T10:38:32.532Z",
                failed(
                    "call_blocked",
                    "Failed to write file <workspace>/blocker/new.txt\n"
                )
            ),
            entry(
                "2026-11-17T10:38:32.534Z",
                done(
                    "call_blocked",
                    "Exit code: 1\nWall time: 0 seconds\nOutput:\nFailed to write file <workspace>/blocker/new.txt\n"
                )
            ),
            entry(
                "2026-11-17T10:38:32.561Z",
                call(
                    "ws_1",
                    "web_search: rust shlex",
                    ToolKind::Fetch,
                    json!({"type": "search", "query": "rust shlex"})
                )
            ),
            entry("2026-11-17T10:38:32.561Z", done("ws_1", "")),
            entry("2026-11-17T10:38:32.562Z", agent("Nothing is there")),
            entry("2026-11-17T10:38:32.601Z", user("Look again")),
            entry(
                "2026-11-17T10:38:32.619Z",
                call(
                    "call_shell",
                    "exec_command: echo shell",
                    ToolKind::Execute,
                    json!({"command": ["bash", "-lc", "echo shell"]})
                )
            ),
            entry(
                "2026-11-17T10:38:32.622Z",
                done("call_shell", "unsupported call: shell")
            ),
            entry(
                "2026-11-17T10:38:32.645Z",
                call(
                    "call_shell_command",
                    "exec_command: echo 'shell command'",
                    ToolKind::Execute,
                    json!({"command": "echo 'shell command'"})
                )
            ),
            entry(
                "2026-11-17T10:38:32.648Z",
                done("call_shell_command", "unsupported call: shell_command")
            ),
            entry(
                "2026-11-17T10:38:32.667Z",
                call("call_note", "content.note", ToolKind::Other, json!({}))
            ),
            entry(
                "2026-11-17T10:38:32.673Z",
                done("call_note", "the note says hi")
            ),
            entry(
                "2026-11-17T10:38:32.677Z",
                done(
                    "call_note",
                    "Wall time: 0.0027 seconds\nOutput:\nthe note says hi"
                )
            ),
            entry(
                "2026-11-17T10:38:32.700Z",
                call(
                    "call_picture",
                    "content.picture",
                    ToolKind::Other,
                    json!({})
                )
            ),
            entry(
                "2026-11-17T10:38:32.706Z",
                done("call_picture", "a picture:\n[image]")
            ),
            entry(
                "2026-11-17T10:38:32.710Z",
                done(
                    "call_picture",
                    "Wall time: 0.0025 seconds\nOutput:\na picture:\n[image]"
                )
            ),
            entry(
                "2026-11-17T10:38:32.733Z",
                call("call_broken", "content.broken", ToolKind::Other, json!({}))
            ),
            entry("2026-11-17T10:38:32.739Z", failed("call_broken", BROKEN)),
            entry(
                "2026-11-17T10:38:32.741Z",
                done(
                    "call_broken",
                    &format!("Wall time: 0.0028 seconds\nOutput:\n{BROKEN}")
                )
            ),
            entry("2026-11-17T10:38:32.767Z", agent("Still nothing")),
        ])
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one entry per line the edits show")]
fn hand_written_lines_read_as_codex_would_write_them() {
    // A command the user ran with `!`, which Codex gives a bare UUID.
    const USER_SHELL: &str = "5b0e8f6a-3c1d-4e2f-9a7b-1c2d3e4f5a6b";
    // A command a code-mode script ran, which reads a skill.
    const CODE_MODE_SKILL: &str = "exec-8b3e4c2a-0a0b-4c6d-9e1f-2a3b4c5d6e7f";
    const SKILL_TEXT: &str = "---\nname: review\n";
    let time = |second: u8| format!("2026-11-17T12:00:{second:02}.000Z");
    assert_eq!(
        read("0.167.2/edits"),
        vec![
            Ok(entry(&time(1), user("Look at these\n[image]\n[image]"))),
            Ok(entry(
                &time(2),
                call(
                    "call_local",
                    "exec_command: echo local",
                    ToolKind::Execute,
                    json!({"command": ["zsh", "-c", "echo local"]})
                )
            )),
            Ok(entry(&time(3), done("call_local", "local\n"))),
            Ok(entry(
                &time(4),
                call(
                    "call_argv",
                    "exec_command: python3 -c 'print(1)'",
                    ToolKind::Execute,
                    json!({"command": ["python3", "-c", "print(1)"]})
                )
            )),
            Ok(entry(&time(5), failed("call_argv", ""))),
            Ok(entry(
                &time(6),
                call(
                    "ws_2",
                    "web_search: https://docs.rs/shlex",
                    ToolKind::Fetch,
                    json!({"type": "open_page", "url": "https://docs.rs/shlex"})
                )
            )),
            Ok(entry(&time(6), done("ws_2", ""))),
            // A compaction item, raw reasoning, a compacted summary, a type no version writes:
            // nothing. Then a line that is not JSON, an array, a call whose
            // arguments are not a string, and a legacy answer event, which repeats the item.
            Err(Unreadable),
            Err(Unreadable),
            Err(Unreadable),
            Ok(RecordEntry {
                recorded_at: None,
                body: agent("An answer whose time does not read"),
            }),
            // An MCP tool named like the plan tool is a call, a search without an ID gets "", and a
            // plan step can be done.
            Ok(entry(
                &time(13),
                call(
                    "call_pm",
                    "pm.update_plan",
                    ToolKind::Other,
                    json!({"plan": [{"step": "x", "status": "pending"}]})
                )
            )),
            Ok(entry(
                &time(14),
                call(
                    "",
                    "web_search: no id",
                    ToolKind::Fetch,
                    json!({"type": "search", "query": "no id"})
                )
            )),
            Ok(entry(&time(14), done("", ""))),
            Ok(entry(
                &time(15),
                EntryBody::Plan {
                    entries: vec![PlanEntry {
                        content: "Look around".to_owned(),
                        priority: PlanPriority::Medium,
                        status: PlanStatus::Completed,
                    }],
                },
            )),
            Ok(entry(
                &time(16),
                call(
                    "exec-6f1c2a0e-8f8e-4a57-9a2b-0c1d2e3f4a5b",
                    "apply_patch: a.txt, b.txt",
                    ToolKind::Edit,
                    json!({
                        "<workspace>/notes/b.txt": {"type": "add", "content": "b\n"},
                        "<workspace>/a.txt": {"type": "update", "unified_diff": "@@ -1 +1 @@\n-a\n+A\n", "move_path": null},
                    }),
                ),
            )),
            Ok(entry(
                &time(16),
                done(
                    "exec-6f1c2a0e-8f8e-4a57-9a2b-0c1d2e3f4a5b",
                    "Success. Updated the following files:\nA notes/b.txt\nM a.txt\n",
                ),
            )),
            Ok(entry(
                &time(17),
                call(
                    "exec-7a2d3b1f-9f9f-4b68-8b3c-1d2e3f4a5b6c",
                    "content.note",
                    ToolKind::Other,
                    json!({"topic": "hi"}),
                ),
            )),
            Ok(entry(
                &time(17),
                done(
                    "exec-7a2d3b1f-9f9f-4b68-8b3c-1d2e3f4a5b6c",
                    "the note says hi"
                ),
            )),
            // A command still running at its first output ends at its item; its poll is not shown.
            Ok(entry(
                &time(18),
                call(
                    "call_long",
                    "exec_command: cargo test",
                    ToolKind::Execute,
                    json!({"cmd": "cargo test", "yield_time_ms": 10000}),
                ),
            )),
            Ok(entry(
                &time(21),
                done(
                    "call_poll",
                    "Chunk ID: 4d5e6f\nWall time: 2.0004 seconds\nProcess exited with code 101\nOriginal token count: 4\nOutput:\ntest result: FAILED\n",
                ),
            )),
            Ok(entry(
                &time(22),
                failed("call_long", "running 3 tests\ntest result: FAILED\n"),
            )),
            Ok(entry(
                &time(23),
                call(
                    "ws_3",
                    "web_search: rust shlex ...",
                    ToolKind::Fetch,
                    json!({"type": "search", "queries": ["rust shlex", "shlex crate"]}),
                ),
            )),
            Ok(entry(&time(23), done("ws_3", ""))),
            Ok(entry(
                &time(24),
                call(
                    "ws_4",
                    "web_search: 'quote' in https://docs.rs/shlex",
                    ToolKind::Fetch,
                    json!({"type": "find_in_page", "url": "https://docs.rs/shlex", "pattern": "quote"}),
                ),
            )),
            Ok(entry(&time(24), failed("ws_4", ""))),
            Ok(entry(
                &time(25),
                call(
                    "call_unparsed",
                    "apply_patch",
                    ToolKind::Edit,
                    json!("*** Begin Patch\n*** Frobnicate File: a.txt\n*** End Patch\n"),
                ),
            )),
            Ok(entry(
                &time(26),
                failed(
                    "call_unparsed",
                    "apply_patch verification failed: invalid hunk at line 2, '*** Frobnicate File: a.txt' is not a valid hunk header. Valid hunk headers: '*** Add File: {path}', '*** Delete File: {path}', '*** Update File: {path}'"
                ),
            )),
            Ok(entry(
                &time(27),
                call(
                    "call_blocked",
                    "exec_command: rm -rf build",
                    ToolKind::Execute,
                    json!({"cmd": "rm -rf build"}),
                ),
            )),
            Ok(entry(
                &time(28),
                failed(
                    "call_blocked",
                    "Command blocked by PreToolUse hook: no deletes. Command: rm -rf build"
                ),
            )),
            Ok(entry(
                &time(29),
                call(
                    USER_SHELL,
                    "exec_command: git push --force",
                    ToolKind::Execute,
                    json!({"command": ["/bin/bash", "-lc", "git push --force"]}),
                ),
            )),
            Ok(entry(
                &time(29),
                failed(USER_SHELL, "fatal: No configured push destination.\n"),
            )),
            // A read of a skill's SKILL.md in each shape of a command call.
            Ok(entry(
                &time(30),
                skill_read(
                    "call_skill_exec",
                    "Skill: review",
                    json!({"cmd": "cat /h/skills/review/SKILL.md"}),
                    &["review"],
                ),
            )),
            Ok(entry(&time(30), done("call_skill_exec", SKILL_TEXT))),
            Ok(entry(
                &time(31),
                skill_read(
                    "call_skill_shell_command",
                    "Skill: review",
                    json!({"command": "sed -n 1,40p /h/skills/review/SKILL.md"}),
                    &["review"],
                ),
            )),
            Ok(entry(
                &time(31),
                done("call_skill_shell_command", SKILL_TEXT)
            )),
            Ok(entry(
                &time(32),
                skill_read(
                    "call_skill_shell",
                    "Skill: review",
                    json!({"command": ["bash", "-lc", "head -n 5 /h/skills/review/SKILL.md"]}),
                    &["review"],
                ),
            )),
            Ok(entry(&time(32), done("call_skill_shell", SKILL_TEXT))),
            Ok(entry(
                &time(33),
                skill_read(
                    "call_skill_local",
                    "Skill: review",
                    json!({"command": ["cat", "/h/skills/review/SKILL.md"]}),
                    &["review"],
                ),
            )),
            Ok(entry(&time(33), done("call_skill_local", SKILL_TEXT))),
            Ok(entry(
                &time(34),
                skill_read(
                    CODE_MODE_SKILL,
                    "Skill: review",
                    json!({"command": ["/bin/bash", "-c", "cat /h/skills/review/SKILL.md"]}),
                    &["review"],
                ),
            )),
            Ok(entry(&time(34), done(CODE_MODE_SKILL, SKILL_TEXT))),
            // A code-mode script that ended with an error.
            Ok(entry(
                &time(35),
                call(
                    "call_script_failed",
                    "exec",
                    ToolKind::Other,
                    json!("text(await tools.exec_command({cmd:\"rm -rf build\"}));\n"),
                ),
            )),
            Ok(entry(
                &time(36),
                failed(
                    "call_script_failed",
                    "Script failed\nWall time 0.2 seconds\nOutput:\n\nScript error:\nError: Command blocked by PreToolUse hook: no deletes. Command: rm -rf build"
                ),
            )),
        ]
    );
}

#[test]
fn a_code_mode_script_shows_the_calls_it_makes() {
    const SCRIPT: &str = "text(await tools.exec_command({cmd:\"ls no-such-file\",max_output_tokens:1000}));\ntext(await tools.exec_command({cmd:\"cat pandra.toml\",max_output_tokens:4000}));\n";
    const MANIFEST: &str = "#:schema https://pandra.io/schemas/agent-definition/v0.schema.json\nname = \"reviewer\"\nversion = \"0.1.0\"\ndescription = \"Add your description here\"\n\n[[instructions]]\npath = \"instructions.md\"\n";
    let script_output = [
        "Script completed\nWall time 1.3 seconds\nOutput:\n",
        r#"{"chunk_id":"4e262e","wall_time_seconds":0.060030626,"exit_code":2,"original_token_count":15,"output":"ls: cannot access 'no-such-file': No such file or directory\n"}"#,
        &format!(
            r#"{{"chunk_id":"cb8e3d","wall_time_seconds":0.000020576,"exit_code":0,"original_token_count":47,"output":{}}}"#,
            Value::from(MANIFEST)
        ),
    ]
    .join("\n");
    let missing = "exec-c44d51ef-5ab0-44ef-9bff-43f41b0fa50c";
    let manifest = "exec-f74d1b88-8eb5-41d2-8c1b-552d2ac3cb31";
    let script = "call_a193dde105eb4299ab719275c85ddb51";
    assert_eq!(
        read("0.169.0/code-mode"),
        readable(vec![
            entry(
                "2026-11-17T13:24:53.861Z",
                user(
                    "Run the shell command \"ls no-such-file\", then read pandra.toml, then reply with the word done."
                )
            ),
            entry(
                "2026-11-17T13:24:57.107Z",
                agent("I\u{2019}ll run the command, then read `pandra.toml`.\n")
            ),
            entry(
                "2026-11-17T13:24:57.914Z",
                call(script, "exec", ToolKind::Other, json!(SCRIPT))
            ),
            entry(
                "2026-11-17T13:25:00.862Z",
                call(
                    missing,
                    "exec_command: ls no-such-file",
                    ToolKind::Execute,
                    json!({"command": ["/bin/bash", "-c", "ls no-such-file"]})
                )
            ),
            entry(
                "2026-11-17T13:25:00.862Z",
                failed(
                    missing,
                    "ls: cannot access 'no-such-file': No such file or directory\n"
                )
            ),
            entry(
                "2026-11-17T13:25:00.973Z",
                call(
                    manifest,
                    "exec_command: cat pandra.toml",
                    ToolKind::Execute,
                    json!({"command": ["/bin/bash", "-c", "cat pandra.toml"]})
                )
            ),
            entry("2026-11-17T13:25:00.973Z", done(manifest, MANIFEST)),
            entry("2026-11-17T13:25:01.035Z", done(script, &script_output)),
            entry("2026-11-17T13:25:03.005Z", agent("done")),
        ])
    );
}

#[test]
fn a_codex_brace_read_lists_its_skills() {
    let line = json!({
        "timestamp": "2026-11-17T12:00:30.000Z",
        "type": "response_item",
        "payload": {
            "type": "function_call",
            "name": "exec_command",
            "arguments": r#"{"cmd": "cat /h/skills/{review,simplify}/SKILL.md"}"#,
            "call_id": "call_braces",
        },
    })
    .to_string();
    let skill_dirs = SkillDirs::new([(PathBuf::from("/h/skills"), SkillDirOrigin::User)]);

    assert_eq!(
        CODEX.record_entries(line.as_bytes(), &skill_dirs),
        Ok(vec![entry(
            "2026-11-17T12:00:30.000Z",
            skill_read(
                "call_braces",
                "Skill: review, simplify",
                json!({"cmd": "cat /h/skills/{review,simplify}/SKILL.md"}),
                &["review", "simplify"],
            )
        )])
    );
}
