//! Claude Code's record of a conversation, read line by line from the records in `tests/records/`.

use pandra_harness::testing::record::{
    agent, call, done, entry, failed, read_file, readable, thought, user,
};
use pandra_harness::{Adapter, EntryBody, RecordEntry, SkillDirs, Unreadable};
use pandra_harness_claude::ClaudeCode;
use pandra_protocol::{PlanEntry, PlanPriority, PlanStatus, ToolKind};
use serde_json::{Value, json};

/// The entries of every line of the record `name`, in order, with a line that is unreadable as
/// `Err`.
fn read(name: &str) -> Vec<Result<RecordEntry, Unreadable>> {
    read_of("2.1.322", name)
}

/// The entries of the record `name` of Claude Code `version`, as [`read`] gives them.
fn read_of(version: &str, name: &str) -> Vec<Result<RecordEntry, Unreadable>> {
    read_file(
        env!("CARGO_MANIFEST_DIR"),
        &format!("{version}/{name}"),
        &ClaudeCode::new(),
        &SkillDirs::default(),
    )
}

const TASK_RESULT: &str = "Async agent launched successfully. (This tool result is internal metadata \u{2014} never quote or paste any part of it, including the agentId below, into a user-facing reply.)\nagentId: a687f043c3a20df6f (internal ID - do not mention to user. Use SendMessage with to: 'a687f043c3a20df6f', summary: '<5-10 word recap>' to continue this agent.)\nThe agent is working in the background. You will be notified automatically when it completes. You know nothing about its results until that notification arrives \u{2014} do not report, assume, or predict them; continue other work or respond to the user in the meantime.\nDo not duplicate this agent's work \u{2014} avoid working with the same files or topics it is using.\noutput_file: /tmp/claude-0/-w/11111111-2222-4333-8444-555555555555/tasks/a687f043c3a20df6f.output\nDo NOT Read or tail this file via the shell tool \u{2014} it is the full subagent JSONL transcript and reading it will overflow your context. If the user asks for progress, say the agent is still running; you'll get a completion notification.";

/// The entries of the conversation's first prompt, up to the answer after the subagent's end.
fn first_turn() -> Vec<RecordEntry> {
    let bash = json!({
        "command": "printf 'one\\ntwo\\nthree\\nfour\\nfive\\n'; exit 1",
        "description": "Run the check",
    });
    let plan = EntryBody::Plan {
        entries: vec![
            PlanEntry {
                content: "Read the notes".to_owned(),
                priority: PlanPriority::Medium,
                status: PlanStatus::Completed,
            },
            PlanEntry {
                content: "Fix the check".to_owned(),
                priority: PlanPriority::Medium,
                status: PlanStatus::InProgress,
            },
        ],
    };
    let task = json!({
        "description": "Look for the bug",
        "prompt": "SUBTASK: look for the bug",
        "subagent_type": "general-purpose",
    });
    vec![
        entry("2026-11-17T09:28:58.985Z", user("PROBE_LOG")),
        entry(
            "2026-11-17T09:28:59.052Z",
            thought("I should run the failing script first."),
        ),
        entry(
            "2026-11-17T09:28:59.054Z",
            call(
                "toolu_0002PandraRecord",
                "Bash: printf 'one\\ntwo\\nthree\\nfour\\nfive\\n'; exit 1",
                ToolKind::Execute,
                bash,
            ),
        ),
        entry(
            "2026-11-17T09:28:59.107Z",
            failed(
                "toolu_0002PandraRecord",
                "Exit code 1\none\ntwo\nthree\nfour\nfive",
            ),
        ),
        entry(
            "2026-11-17T09:28:59.129Z",
            agent("The check failed; reading the notes."),
        ),
        entry(
            "2026-11-17T09:28:59.131Z",
            call(
                "toolu_0004PandraRecord",
                "Read: /w/notes.txt",
                ToolKind::Read,
                json!({"file_path": "/w/notes.txt"}),
            ),
        ),
        entry(
            "2026-11-17T09:28:59.156Z",
            done("toolu_0004PandraRecord", "1\tremember the check\n2\t"),
        ),
        entry("2026-11-17T09:28:59.178Z", plan),
        entry(
            "2026-11-17T09:28:59.182Z",
            done(
                "toolu_0006PandraRecord",
                "Todos have been modified successfully. Ensure that you continue to use the todo list to track your progress. Please proceed with the current tasks if applicable",
            ),
        ),
        entry(
            "2026-11-17T09:28:59.198Z",
            call(
                "toolu_0008PandraRecord",
                "Task: Look for the bug",
                ToolKind::Other,
                task,
            ),
        ),
        entry(
            "2026-11-17T09:28:59.212Z",
            done("toolu_0008PandraRecord", TASK_RESULT),
        ),
        entry(
            "2026-11-17T09:28:59.295Z",
            thought("The subagent found nothing."),
        ),
        entry("2026-11-17T09:28:59.295Z", agent("All done.")),
        entry(
            "2026-11-17T09:28:59.328Z",
            thought("The subagent found nothing."),
        ),
        entry("2026-11-17T09:28:59.329Z", agent("All done.")),
    ]
}

/// Every prompt, message, thought, call, result, and plan of the conversation, in order and with
/// the times Claude Code recorded; its bookkeeping lines, the task notification, and the image's
/// `isMeta` companion give nothing.
#[test]
fn a_conversation_gives_its_entries_in_order() {
    let mut want = first_turn();
    want.extend([
        entry("2026-11-17T09:28:59.743Z", user("PROBE_AGAIN")),
        entry("2026-11-17T09:28:59.818Z", agent("Answer to PROBE_AGAIN.")),
        entry(
            "2026-11-17T09:29:00.216Z",
            user("PROBE_IMAGE: what is in this picture and in pixel.png?\n[image]"),
        ),
        entry(
            "2026-11-17T09:29:00.297Z",
            call(
                "toolu_0014PandraRecord",
                "Read: /w/pixel.png",
                ToolKind::Read,
                json!({"file_path": "/w/pixel.png"}),
            ),
        ),
        entry(
            "2026-11-17T09:29:00.336Z",
            done("toolu_0014PandraRecord", "[image]"),
        ),
        entry("2026-11-17T09:29:00.365Z", agent("Both are one pixel.")),
    ]);
    assert_eq!(read("conversation"), readable(want));
}

/// A message sent during a tool call, which Claude Code recorded as a `queued_command`
/// attachment, shows as the user's at its place after the tool's result.
#[test]
fn a_message_read_mid_turn_shows_as_the_users() {
    let want = vec![
        entry("2026-11-18T09:40:22.562Z", user("PROBE_TOOL")),
        entry(
            "2026-11-18T09:40:22.640Z",
            call(
                "toolu_probe1",
                "Bash: sleep 4 && echo slept",
                ToolKind::Execute,
                json!({"command": "sleep 4 && echo slept", "description": "wait"}),
            ),
        ),
        entry("2026-11-18T09:40:26.704Z", done("toolu_probe1", "slept")),
        entry("2026-11-18T09:40:25.034Z", user("Also say OK.")),
        entry("2026-11-18T09:40:26.731Z", agent("OK")),
    ];
    assert_eq!(read_of("2.1.327", "message"), readable(want));
}

/// A message sent with `isSynthetic` between turns, which Claude Code 2.1.330 recorded as an
/// `isMeta` line from the `system` source with the turn origin `host_synthetic`, shows as the
/// user's, with the line Claude Code put before it.
#[test]
fn a_message_in_the_agents_voice_shows_as_the_users() {
    let command = "\"${PANDRA_BIN:-pandra}\" run . --detach --target sonnet --prompt 'Wait 20 seconds with sleep, then reply with only the word ORCHID'";
    let want = vec![
        entry(
            "2026-11-21T17:21:21.889Z",
            user(&format!(
                "Run this exact command with the Bash tool in the foreground: {command}. Then end your turn without waiting. When you are told that the child ended, reply with only the word the child answered."
            )),
        ),
        entry(
            "2026-11-21T17:21:22.824Z",
            call(
                "toolu_01AgentVoiceDetach00001",
                "Bash: \"${PANDRA_BIN:-pandra}\" run . --detach --target sonnet --prompt 'Wait 20 seconds with sleep, \u{2026}",
                ToolKind::Execute,
                json!({"command": command}),
            ),
        ),
        entry(
            "2026-11-21T17:21:23.730Z",
            done(
                "toolu_01AgentVoiceDetach00001",
                "session 0a1b2c3d4e5f (/w, claude-code)\n0a1b2c3d4e5f40718293a4b5c6d7e8f9",
            ),
        ),
        entry(
            "2026-11-21T17:21:24.357Z",
            agent(
                "The child session has started. I'm ending my turn now and will reply when it finishes.",
            ),
        ),
        entry(
            "2026-11-21T17:21:46.324Z",
            user(
                "[MESSAGE FROM NON-USER SOURCE - NOT USER INPUT]\n[Pandra] Detached runs that you started have ended. `pandra session wait SESSION` prints a run's whole answer.\n\n- 0a1b2c3d4e5f40718293a4b5c6d7e8f9: completed, exit code 0\n  > ORCHID",
            ),
        ),
        entry("2026-11-21T17:21:46.905Z", agent("ORCHID")),
    ];
    assert_eq!(read_of("2.1.330", "agent-voice"), readable(want));
}

/// A queued command that is not a prompt, or a subagent's, gives nothing.
#[test]
fn only_a_queued_prompt_of_the_conversation_shows() {
    let adapter = ClaudeCode::new();
    let lines = [
        r#"{"type":"attachment","isSidechain":false,"attachment":{"type":"queued_command","prompt":"ls","commandMode":"bash"},"timestamp":"2026-11-18T09:40:25.034Z"}"#,
        r#"{"type":"attachment","isSidechain":true,"attachment":{"type":"queued_command","prompt":"PROBE","commandMode":"prompt"},"timestamp":"2026-11-18T09:40:25.034Z"}"#,
        r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"","commandMode":"prompt"}}"#,
        r#"{"type":"attachment","attachment":{"type":"skill_listing","prompt":7}}"#,
    ];
    for line in lines {
        assert_eq!(
            adapter.record_entries(line.as_bytes(), &SkillDirs::default()),
            Ok(Vec::new()),
            "{line}"
        );
    }
}

/// A rewound turn leaves its branch in the record, and both branches are read in file order.
#[test]
fn a_rewound_session_keeps_both_branches() {
    let want = vec![
        entry("2026-11-17T09:20:02.469Z", user("BRANCH_A")),
        entry("2026-11-17T09:20:02.564Z", agent("Answer to BRANCH_A.")),
        entry("2026-11-17T09:20:03.025Z", user("BRANCH_B")),
        entry("2026-11-17T09:20:03.127Z", agent("Answer to BRANCH_B.")),
        entry("2026-11-17T09:20:03.658Z", user("BRANCH_C")),
        entry("2026-11-17T09:20:03.725Z", agent("Answer to BRANCH_C.")),
    ];
    assert_eq!(read("rewind"), readable(want));
}

/// The lines added by hand: a compaction, local commands, reminders, an empty prompt, empty
/// thinking and text, a subagent's lines, a prompt Claude Code made itself, a task notification,
/// and a type no version writes give nothing; a line that is not JSON is unreadable; text after a
/// reminder shows.
#[test]
fn hidden_and_unknown_lines_give_nothing() {
    let want = vec![
        Err(Unreadable),
        Ok(entry("2026-11-17T10:00:04.000Z", user("PROBE_AFTER_EDITS"))),
        Ok(entry(
            "2026-11-17T10:00:05.000Z",
            user(
                "<system-reminder>\nThe user opened notes.txt.\n</system-reminder>\nPROBE_AFTER_REMINDER",
            ),
        )),
    ];
    assert_eq!(read("edits"), want);
}

/// Lines that are not objects or whose fields have other types than the record gives them are
/// unreadable; a line without a time gives its entry without one.
#[test]
fn malformed_lines_are_unreadable() {
    let adapter = ClaudeCode::new();
    let unreadable = [
        r#"["user"]"#,
        r#"{"type":7,"message":{"content":"PROBE"}}"#,
        r#"{"type":"user","message":{"role":"user","content":7}}"#,
        r#"{"type":"user","message":"PROBE"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":7,"name":"Bash","input":{}}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":7}]}}"#,
        r#"{"type":"user","isMeta":"yes","message":{"content":"PROBE"}}"#,
    ];
    for line in unreadable {
        assert_eq!(
            adapter.record_entries(line.as_bytes(), &SkillDirs::default()),
            Err(Unreadable),
            "{line}"
        );
    }
    let untimed = adapter.record_entries(
        br#"{"type":"user","message":{"content":"PROBE"}}"#,
        &SkillDirs::default(),
    );
    assert_eq!(
        untimed,
        Ok(vec![RecordEntry {
            recorded_at: None,
            body: user("PROBE"),
        }])
    );
}

#[test]
fn a_skill_call_carries_its_name() {
    let line = r#"{"type":"assistant","isSidechain":false,"message":{"content":[{"type":"tool_use","id":"toolu_skill","name":"Skill","input":{"skill":"superpowers:brainstorming"}}]},"timestamp":"2026-11-21T09:00:00.000Z"}"#;

    assert_eq!(
        ClaudeCode::new().record_entries(line.as_bytes(), &SkillDirs::default()),
        Ok(vec![entry(
            "2026-11-21T09:00:00.000Z",
            EntryBody::ToolCall {
                id: "toolu_skill".to_owned(),
                title: "Skill: superpowers:brainstorming".to_owned(),
                kind: ToolKind::Other,
                input: Some(json!({"skill": "superpowers:brainstorming"})),
                skills: vec!["superpowers:brainstorming".to_owned()],
            }
        )])
    );
}

/// The conversation of the `cost-state` lines below.
const COST_SESSION: &str = "bbf9f44b-f761-4785-89a8-2891a1956479";

/// The `cost-state` line Claude Code 2.1.330 wrote after the first process of a conversation.
fn cost_state() -> Value {
    json!({
        "type": "cost-state",
        "sessionId": COST_SESSION,
        "totalCostUSD": 0.003_540_64,
        "totalAPIDuration": 843,
        "totalAPIDurationWithoutRetries": 829,
        "totalToolDuration": 0,
        "totalLinesAdded": 0,
        "totalLinesRemoved": 0,
        "totalDuration": 3226,
        "startTime": 1_795_285_482_353_u64,
        "modelUsage": {"claude-haiku": model_usage()},
        "hasUnknownModelCost": false
    })
}

/// One model's usage in [`cost_state`].
fn model_usage() -> Value {
    json!({
        "inputTokens": 2,
        "outputTokens": 3,
        "thinkingTokens": 0,
        "cacheReadInputTokens": 26_774,
        "cacheCreationInputTokens": 16_356,
        "cacheCreationEphemeral5mInputTokens": 0,
        "cacheCreationEphemeral1hInputTokens": 16_356,
        "webSearchRequests": 0,
        "costUSD": 0.003_540_64
    })
}

/// [`cost_state`] with `edit` applied, as a line.
fn edited(edit: impl Fn(&mut Value)) -> Vec<u8> {
    let mut line = cost_state();
    edit(&mut line);
    line.to_string().into_bytes()
}

/// [`cost_state`] with `usage` for each model of `names`, as a line.
fn with_models(names: &[&str], usage: &Value) -> Vec<u8> {
    let map: serde_json::Map<String, Value> = names
        .iter()
        .map(|name| ((*name).to_owned(), usage.clone()))
        .collect();
    edited(|line| line["modelUsage"] = Value::Object(map.clone()))
}

/// [`cost_state`] with `value` as its one model's count of web searches, as a line.
fn count(value: f64) -> Vec<u8> {
    edited(|line| line["modelUsage"]["claude-haiku"]["webSearchRequests"] = json!(value))
}

/// [`cost_state`] with two models whose token counts of the kind `key` are each within the bound
/// and together past it, as a line.
fn summed(key: &str) -> Vec<u8> {
    let mut usage = model_usage();
    usage[key] = json!(6e14);
    with_models(&["claude-haiku", "claude-opus"], &usage)
}

/// Lines of the record, each with the cost it sets for the conversation [`COST_SESSION`].
fn cost_state_rows() -> Vec<(&'static str, Vec<u8>, Option<f64>)> {
    vec![
        ("as written", edited(|_| ()), Some(0.003_540_64)),
        (
            "after NUL bytes",
            [b"\0\0".as_slice(), &edited(|_| ())].concat(),
            Some(0.003_540_64),
        ),
        (
            "with fields Claude Code ignores",
            edited(|line| {
                line["note"] = json!("x");
                line["modelCallCostUSD"] = json!("not a number");
                let usage = line["modelUsage"]["claude-haiku"].as_object_mut();
                usage.expect("an object").remove("thinkingTokens");
            }),
            Some(0.003_540_64),
        ),
        (
            "at the largest cost",
            edited(|line| line["totalCostUSD"] = json!(1e9)),
            Some(1e9),
        ),
        (
            "of another conversation",
            edited(|line| line["sessionId"] = json!("00000000-0000-4000-8000-000000000000")),
            None,
        ),
        (
            "of another type",
            edited(|line| line["type"] = json!("summary")),
            None,
        ),
        (
            "past the largest cost",
            edited(|line| line["totalCostUSD"] = json!(1_000_000_001)),
            None,
        ),
        (
            "with a negative cost",
            edited(|line| line["totalCostUSD"] = json!(-0.5)),
            None,
        ),
        (
            "without a duration",
            edited(|line| {
                line.as_object_mut()
                    .expect("an object")
                    .remove("totalDuration");
            }),
            None,
        ),
        ("at the largest count", count(1e15), Some(0.003_540_64)),
        ("with a count past the largest", count(1.000_001e15), None),
        (
            "with input tokens past the largest",
            summed("inputTokens"),
            None,
        ),
        (
            "with output tokens past the largest",
            summed("outputTokens"),
            None,
        ),
        (
            "with cache reads past the largest",
            summed("cacheReadInputTokens"),
            None,
        ),
        (
            "with cache writes past the largest",
            summed("cacheCreationInputTokens"),
            None,
        ),
        (
            "with an empty model name",
            with_models(&[""], &model_usage()),
            None,
        ),
        (
            "with a control character in a model name",
            with_models(&["claude\u{1b}"], &model_usage()),
            None,
        ),
        (
            "with a format character in a model name",
            with_models(&["claude\u{200b}"], &model_usage()),
            None,
        ),
        (
            "with an unknown model cost that is not a flag",
            edited(|line| line["hasUnknownModelCost"] = json!("no")),
            None,
        ),
        ("not JSON", b"{\"type\":\"cost-state\"".to_vec(), None),
    ]
}

/// A `cost-state` line of the conversation sets the cost Claude Code restores when it passes the
/// checks Claude Code applies, and any other line sets none.
#[test]
fn a_cost_state_line_sets_the_restored_cost() {
    let cost_of = ClaudeCode::new()
        .restored_cost()
        .expect("Claude Code restores a cost");
    for (name, line, want) in cost_state_rows() {
        assert_eq!(cost_of(&line, COST_SESSION), want, "{name}");
    }
}
