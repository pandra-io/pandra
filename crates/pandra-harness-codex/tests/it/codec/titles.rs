//! The title of each kind of item that is a tool call, as the progress line and ACP clients show
//! it.

use std::collections::BTreeMap;

use pandra_harness::{Adapter, EntryBody, SkillDirOrigin, SkillDirs};
use pandra_harness_codex::CODEX;

use super::*;

/// The title of the tool call the codec reads from Codex's `item/started` for `item`, on the
/// thread a recorded start opened.
fn title(item: &Value) -> String {
    let mut replay = Replay::ready("turn-completed", codec(new_conversation(), None, None));
    let thread = thread_id(&replay.lines);
    let mut io = CodecIo::default();
    let line =
        json!({"method": "item/started", "params": {"item": item, "threadId": thread}}).to_string();
    replay
        .codec
        .receive(line.as_bytes(), &mut io)
        .expect("a line Codex could write");
    let titles: Vec<String> = io
        .take_events()
        .into_iter()
        .filter_map(|event| match event {
            CodecEvent::Activity(ConversationUpdate::ToolCall { title, .. }) => Some(title),
            _ => None,
        })
        .collect();
    assert_eq!(titles.len(), 1, "one tool call: {titles:?}");
    titles[0].clone()
}

fn command(command: &str) -> Value {
    json!({"type": "commandExecution", "id": "c", "command": command, "status": "inProgress"})
}

#[test]
fn a_command_is_titled_by_its_script() {
    let rows = [
        ("zsh -c", "/bin/zsh -c 'a && b'", "exec_command: a && b"),
        ("sh -lc", "sh -lc x", "exec_command: x"),
        (
            "not a shell",
            "/usr/bin/python3 -c 'print(1)'",
            "exec_command: /usr/bin/python3 -c 'print(1)'",
        ),
        (
            "a shell with another flag",
            "bash -x script.sh",
            "exec_command: bash -x script.sh",
        ),
        ("requoted", r#"ls "my dir""#, "exec_command: ls 'my dir'"),
        (
            "an unterminated quote",
            "echo 'oops",
            "exec_command: echo 'oops",
        ),
    ];
    for (name, given, expected) in rows {
        assert_eq!(title(&command(given)), expected, "{name}");
    }
}

#[test]
fn a_command_that_reads_a_skill_is_titled_by_the_skill() {
    let rows = [
        (
            "a skill's SKILL.md",
            "/bin/bash -lc 'cat /h/skills/review/SKILL.md'",
            "Skill: review",
        ),
        (
            "Codex's own skill",
            "sed -n 1,80p /h/skills/.system/skill-creator/SKILL.md",
            "Skill: skill-creator",
        ),
        (
            "a plugin's skill, then another command",
            "head -n 1 /h/skills/plugin_superpowers/skills/brainstorming/SKILL.md && cargo test",
            "Skill: superpowers:brainstorming",
        ),
        (
            "Codex's own place by a relative path",
            "cat .codex/skills/.system/skill-creator/SKILL.md",
            "exec_command: cat .codex/skills/.system/skill-creator/SKILL.md",
        ),
        (
            "a component that only ends in skills",
            "cat /h/myskills/.system/skill-creator/SKILL.md",
            "exec_command: cat /h/myskills/.system/skill-creator/SKILL.md",
        ),
        (
            "an account plugin's skill",
            "cat /h/plugins/cache/openai-curated/github/1.0.0/skills/review-pr/SKILL.md",
            "Skill: github:review-pr",
        ),
        (
            "an account plugin's skill whose plugin is no namespace",
            "cat /h/plugins/cache/openai-curated/github_/1.0.0/skills/review-pr/SKILL.md",
            "Skill: review-pr",
        ),
        (
            "an account plugin's skill with `//` after the cache",
            "cat /h/plugins/cache//m/github/1.0.0/skills/review-pr/SKILL.md",
            "Skill: github:review-pr",
        ),
        (
            "Codex's own skill with `.` after the home's skills",
            "cat /h/skills/./.system/skill-creator/SKILL.md",
            "Skill: skill-creator",
        ),
        (
            "a path one component past the cache's shape",
            "cat /h/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md/SKILL.md",
            "exec_command: cat /h/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md/SKILL.md",
        ),
        (
            "a path one component past Codex's own skill",
            "cat /h/skills/.system/skill-creator/SKILL.md/SKILL.md",
            "exec_command: cat /h/skills/.system/skill-creator/SKILL.md/SKILL.md",
        ),
        (
            "an account plugin's skill with a slash after SKILL.md",
            "cat /h/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md/",
            "exec_command: cat /h/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md/",
        ),
        (
            "Codex's own skill with `/.` after SKILL.md",
            "cat /h/skills/.system/skill-creator/SKILL.md/.",
            "exec_command: cat /h/skills/.system/skill-creator/SKILL.md/.",
        ),
        (
            "a user's directory that looks like the cache",
            "cat /dotfiles/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md",
            "Skill: review-pr",
        ),
        (
            "the cache's shape in the workspace",
            "cat /w/repo/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md",
            "exec_command: cat /w/repo/plugins/cache/m/github/1.0.0/skills/review-pr/SKILL.md",
        ),
        (
            "Codex's own place in the workspace",
            "cat /w/repo/.codex/skills/.system/skill-creator/SKILL.md",
            "exec_command: cat /w/repo/.codex/skills/.system/skill-creator/SKILL.md",
        ),
    ];
    for (name, given, expected) in rows {
        assert_eq!(title(&command(given)), expected, "{name}");
    }
}

#[test]
fn a_file_change_is_titled_by_its_file_names() {
    let item = json!({
        "type": "fileChange",
        "id": "p",
        "changes": [
            {"path": "/work/src/main.rs", "kind": {"type": "update"}, "diff": ""},
            {"path": "/work/docs/README.md", "kind": {"type": "add"}, "diff": ""},
            {"path": "/work/tests/main.rs", "kind": {"type": "update"}, "diff": ""},
        ],
        "status": "inProgress",
    });

    assert_eq!(title(&item), "apply_patch: README.md, main.rs");
}

#[test]
fn a_web_search_is_titled_by_its_query() {
    let item = json!({"type": "webSearch", "id": "w", "query": "rust shlex"});

    assert_eq!(title(&item), "web_search: rust shlex");
}

#[test]
fn an_mcp_call_is_titled_by_its_server_and_tool() {
    let item = json!({
        "type": "mcpToolCall",
        "id": "m",
        "server": "docs",
        "tool": "search",
        "arguments": {"query": "x"},
        "status": "inProgress",
    });

    assert_eq!(title(&item), "docs.search");
}

#[test]
fn a_call_has_the_same_title_live_and_in_the_rollout() {
    let mut replay = Replay::ready("rollout", codec(new_conversation(), None, None));
    replay
        .submit(&submission(4), "Look around and answer")
        .expect("ready");
    replay.feed_until(is_turn_end);
    replay.submit(&submission(5), "Look again").expect("ready");
    replay.feed_until(|_| false);
    let live: BTreeMap<String, String> = replay
        .activity()
        .into_iter()
        .filter_map(|update| match update {
            ConversationUpdate::ToolCall { id, title, .. } => Some((id, title)),
            _ => None,
        })
        .collect();
    let logged: BTreeMap<String, String> = crate::record::read("0.167.2/rollout")
        .into_iter()
        .filter_map(|entry| match entry.ok()?.body {
            EntryBody::ToolCall { id, title, .. } if live.contains_key(&id) => Some((id, title)),
            _ => None,
        })
        .collect();

    assert_eq!(
        live.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "call_blocked",
            "call_broken",
            "call_exec",
            "call_note",
            "call_picture",
            "ws_1"
        ],
        "every call with an item is reported live"
    );
    assert_eq!(logged, live);
}

/// The title and the skills of the rollout's `shell` call of `argv`, below `/h/skills`.
fn logged_shell(argv: &[&str]) -> (String, Vec<String>) {
    let arguments = json!({ "command": argv }).to_string();
    let line = json!({
        "timestamp": "2026-11-17T12:00:30.000Z",
        "type": "response_item",
        "payload": {"type": "function_call", "name": "shell", "arguments": arguments, "call_id": "c"},
    })
    .to_string();
    let skill_dirs = SkillDirs::new([(PathBuf::from("/h/skills"), SkillDirOrigin::User)]);
    let entries = CODEX
        .record_entries(line.as_bytes(), &skill_dirs)
        .expect("a line Codex could write");
    match entries.into_iter().next().map(|entry| entry.body) {
        Some(EntryBody::ToolCall { title, skills, .. }) => (title, skills),
        other => panic!("not a tool call: {other:?}"),
    }
}

/// A command as the rollout records it and as the live item shows it, and how both title it.
struct ArgvRow {
    name: &'static str,
    argv: &'static [&'static str],
    shown: &'static str,
    title: &'static str,
    skills: &'static [&'static str],
}

/// Codex shows a command it runs as the arguments quoted and joined, so a list the arguments hold
/// reaches the live item quoted, and is expanded only inside a shell script.
#[test]
fn a_codex_argv_without_a_shell_is_not_expanded() {
    let rows = [
        ArgvRow {
            name: "the arguments themselves",
            argv: &["cat", "/h/skills/{review,simplify}/SKILL.md"],
            shown: "cat '/h/skills/{review,simplify}/SKILL.md'",
            title: "exec_command: cat '/h/skills/{review,simplify}/SKILL.md'",
            skills: &[],
        },
        ArgvRow {
            name: "a shell script",
            argv: &["bash", "-lc", "cat /h/skills/{review,simplify}/SKILL.md"],
            shown: "bash -lc 'cat /h/skills/{review,simplify}/SKILL.md'",
            title: "Skill: review, simplify",
            skills: &["review", "simplify"],
        },
    ];
    for row in rows {
        assert_eq!(title(&command(row.shown)), row.title, "{}: live", row.name);
        assert_eq!(
            logged_shell(row.argv),
            (
                row.title.to_owned(),
                row.skills.iter().map(|skill| (*skill).to_owned()).collect()
            ),
            "{}: the rollout",
            row.name
        );
    }
}
