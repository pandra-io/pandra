//! The `agy acp` codec, fed with the output of `agy` 1.5.24 as the transcripts in
//! `tests/transcripts/1.5.24/` record it.
//!
//! A replay drives the codec as the run's driver does: each line the transcript wrote to `agy` is
//! the codec's own next line, and each line `agy` wrote is fed to the codec, with the transcript's
//! request IDs replaced by the codec's.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pandra_harness::testing::{Dir, Transcript, parse_json_line as parse};
use pandra_harness::{
    AllowScope, Codec, CodecEvent, CodecIo, EffortReport, FailureKind, HarnessReport,
    HarnessRequest, LoginReport, ModeReport, RequestAnswer, RequestId, SkillDirOrigin, SkillDirs,
    SubmissionId, TurnEnd,
};
use pandra_harness_antigravity::{AcpStart, AntigravityCodec, SessionStart, WorkspaceServers};
use pandra_protocol::{
    ConversationUpdate, Effort, InteractionMode, Outcome, PermissionMode, ToolKind, ToolStatus,
    Usage,
};
use serde_json::{Value, json};

mod requests;

const MODEL: &str = "gemini-4-neon-medium";
const ANSWER_TOOL: &str = "mcp_pandra-answer-5ab43a2c_submit";

fn start(mode: PermissionMode) -> AcpStart {
    AcpStart {
        session: SessionStart::New,
        cwd: PathBuf::from("/w"),
        servers: json!([]),
        append: None,
        model: None,
        effort: None,
        mode,
        interaction: InteractionMode::Headless,
        answer_tool: None,
        workspace_servers: WorkspaceServers {
            names: Vec::new(),
            complete: true,
        },
        skill_dirs: SkillDirs::default(),
    }
}

fn submission() -> SubmissionId {
    SubmissionId::from_random_bytes([7; 16])
}

fn transcript(name: &str) -> Vec<(Dir, Value)> {
    Transcript::load(env!("CARGO_MANIFEST_DIR"), "1.5.24", name)
        .into_iter()
        .map(|line| (line.dir, line.expect_json()))
        .collect()
}

/// What a replay saw: the lines the codec wrote and its events.
struct Replay {
    sent: Vec<Value>,
    events: Vec<CodecEvent>,
}

/// Replays `lines` against a codec made from `start`, allowing each permission request the codec
/// relays; a prompt is submitted as [`submission`].
fn replay(lines: &[(Dir, Value)], start: AcpStart) -> Replay {
    let mut codec = AntigravityCodec::new(start);
    let mut io = CodecIo::default();
    codec.start(&mut io);
    let mut queued: Vec<Value> = Vec::new();
    let mut sent = Vec::new();
    let mut events = Vec::new();
    let mut ids: BTreeMap<String, Value> = BTreeMap::new();
    for (dir, recorded) in lines {
        queued.extend(io.take_lines().iter().map(|line| parse(line)));
        events.extend(io.take_events());
        if *dir == Dir::In {
            match recorded["method"].as_str() {
                Some("session/prompt") => codec
                    .submit(
                        &submission(),
                        recorded["params"]["prompt"][0]["text"]
                            .as_str()
                            .expect("text"),
                        &mut io,
                    )
                    .expect("the prompt is in order"),
                Some("session/cancel") => codec.interrupt(&mut io).expect("a turn runs"),
                None => {
                    let id = RequestId::new(recorded["id"].to_string());
                    let relayed = events.iter().any(|event| {
                        matches!(event, CodecEvent::Request { id: asked, .. } if *asked == id)
                    });
                    if relayed {
                        let allow = RequestAnswer::Allow {
                            scope: AllowScope::Once,
                        };
                        codec.answer(&id, allow, &mut io).expect("the answer fits");
                    }
                }
                Some(_) => {}
            }
            queued.extend(io.take_lines().iter().map(|line| parse(line)));
            events.extend(io.take_events());
            assert!(!queued.is_empty(), "the codec wrote nothing for {recorded}");
            let ours = queued.remove(0);
            match recorded["method"].as_str() {
                Some(method) => assert_eq!(ours["method"], method, "the codec's next line"),
                None => assert_eq!(ours, *recorded, "the codec's answer"),
            }
            if let (Some(theirs), true) = (recorded.get("id"), recorded.get("method").is_some()) {
                ids.insert(theirs.to_string(), ours["id"].clone());
            }
            sent.push(ours);
            continue;
        }
        let mut output = recorded.clone();
        if output.get("method").is_none()
            && let Some(ours) = output.get("id").and_then(|id| ids.get(&id.to_string()))
        {
            output["id"] = ours.clone();
        }
        let line = serde_json::to_vec(&output).expect("JSON");
        codec.receive(&line, &mut io).expect("agy's line is read");
    }
    queued.extend(io.take_lines().iter().map(|line| parse(line)));
    events.extend(io.take_events());
    assert_eq!(
        queued,
        Vec::<Value>::new(),
        "lines the transcript never sent"
    );
    Replay { sent, events }
}

fn ready(mode: ModeReport, model: &str) -> CodecEvent {
    CodecEvent::Ready(HarnessReport {
        permission_mode: mode,
        login: LoginReport::Present,
        model: Some(model.to_owned()),
        effort: EffortReport::NotRequested,
        commands: Vec::new(),
    })
}

fn conversation(id: &str) -> CodecEvent {
    CodecEvent::Conversation {
        id: id.to_owned(),
        path: None,
    }
}

fn message(text: &str) -> CodecEvent {
    CodecEvent::Activity(ConversationUpdate::AgentMessage {
        text: text.to_owned(),
    })
}

fn usage(input: u64, output: u64, cached: u64) -> Usage {
    Usage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cached_input_tokens: Some(cached),
        cost_usd: None,
    }
}

fn ended(outcome: Outcome, answer: Option<&str>, usage: Usage) -> CodecEvent {
    CodecEvent::TurnEnded(TurnEnd {
        submission: Some(submission()),
        outcome,
        answer: answer.map(str::to_owned),
        structured: None,
        usage,
        failure: None,
    })
}

#[test]
fn start_new_opens_a_session_with_the_instructions() {
    let replay = replay(
        &transcript("start-new"),
        AcpStart {
            append: Some("Answer briefly.".to_owned()),
            ..start(PermissionMode::Bypass)
        },
    );
    assert_eq!(
        replay.sent[1]["params"],
        json!({"cwd": "/w", "mcpServers": [], "_meta": {"antigravity": {"systemPrompt": {"append": "Answer briefly."}}}})
    );
    assert_eq!(
        replay.events,
        [
            conversation("a640434f-a79b-43cd-8ee6-13d41b98d735"),
            ready(
                ModeReport::Effective(PermissionMode::Bypass),
                "gemini-4-neon-high"
            ),
        ]
    );
}

#[test]
fn a_session_without_a_login_reports_none() {
    let replay = replay(&transcript("login-missing"), start(PermissionMode::Auto));
    assert_eq!(
        replay.events,
        [CodecEvent::Ready(HarnessReport {
            permission_mode: ModeReport::NotApplicable,
            login: LoginReport::Absent,
            model: None,
            effort: EffortReport::NotRequested,
            commands: Vec::new(),
        })]
    );
}

#[test]
fn a_turn_answers_with_its_last_message() {
    let replay = replay(
        &transcript("turn-answer"),
        AcpStart {
            model: Some(MODEL.to_owned()),
            append: Some("Answer briefly.".to_owned()),
            ..start(PermissionMode::Bypass)
        },
    );
    assert_eq!(
        replay.sent[2]["params"],
        json!({"sessionId": "886bbe0d-3e26-4766-8241-3d83b464d3f2", "modelId": MODEL})
    );
    assert_eq!(
        replay.events,
        [
            conversation("886bbe0d-3e26-4766-8241-3d83b464d3f2"),
            ready(ModeReport::Effective(PermissionMode::Bypass), MODEL),
            message("OK"),
            CodecEvent::Persisted,
            ended(Outcome::Completed, Some("OK"), usage(9221, 22, 0)),
        ]
    );
}

#[test]
fn a_tool_call_is_reported_with_its_input_and_output() {
    let replay = replay(
        &transcript("turn-tool"),
        AcpStart {
            model: Some(MODEL.to_owned()),
            ..start(PermissionMode::Bypass)
        },
    );
    let text = "The `echo` tool returned:\n\n`echo: hi`";
    assert_eq!(
        replay.events[2..],
        [
            CodecEvent::Activity(ConversationUpdate::ToolCall {
                id: "call_8412810298779212328".to_owned(),
                title: "mcp_probe_echo".to_owned(),
                kind: ToolKind::Other,
                status: ToolStatus::InProgress,
                input: Some(json!({"text": "hi", "toolSummary": "Echo text via probe MCP"})),
            }),
            CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                id: "call_8412810298779212328".to_owned(),
                status: ToolStatus::Completed,
                output: Some(json!("echo: hi")),
            }),
            message(text),
            CodecEvent::Persisted,
            ended(Outcome::Completed, Some(text), usage(19322, 114, 7550)),
        ]
    );
}

/// A row's name, the call's `name`, `rawInput`, and `kind`, and the title and kind reported.
type TitleRow<'a> = (&'a str, Option<&'a str>, Value, &'a str, &'a str, ToolKind);

/// A live call is titled by its tool's name and main argument, a read of a skill's document by
/// the skill, as the record reader titles them; a call without a name keeps `agy`'s title.
#[test]
fn a_live_call_is_titled_as_the_record_titles_it() {
    let rows: [TitleRow<'_>; 3] = [
        (
            "a read of a skill's document",
            Some("read_file"),
            json!({"Path": "/g/skills/lint/SKILL.md"}),
            "other",
            "Skill: lint",
            ToolKind::Read,
        ),
        (
            "a command",
            Some("run_command"),
            json!({"CommandLine": "ls -la"}),
            "other",
            "run_command: ls -la",
            ToolKind::Execute,
        ),
        (
            "a call without a name",
            None,
            json!({}),
            "search",
            "Run mcp_probe_echo",
            ToolKind::Search,
        ),
    ];
    for (row, name, input, kind, title, expected_kind) in rows {
        let lines: Vec<(Dir, Value)> = transcript("turn-tool")
            .into_iter()
            .map(|(dir, mut line)| {
                let call = line
                    .pointer_mut("/params/update")
                    .filter(|update| update["sessionUpdate"] == "tool_call");
                if let Some(call) = call {
                    call["name"] = json!(name);
                    call["rawInput"] = input.clone();
                    call["kind"] = json!(kind);
                }
                (dir, line)
            })
            .collect();
        let replay = replay(
            &lines,
            AcpStart {
                model: Some(MODEL.to_owned()),
                skill_dirs: SkillDirs::new([(PathBuf::from("/g/skills"), SkillDirOrigin::User)]),
                ..start(PermissionMode::Bypass)
            },
        );
        let reported = replay.events.iter().find_map(|event| match event {
            CodecEvent::Activity(ConversationUpdate::ToolCall { title, kind, .. }) => {
                Some((title.as_str(), *kind))
            }
            _ => None,
        });
        assert_eq!(reported, Some((title, expected_kind)), "{row}");
    }
}

#[test]
fn the_answer_tool_is_allowed_and_its_end_reported() {
    let replay = replay(
        &transcript("turn-answer-tool"),
        AcpStart {
            model: Some(MODEL.to_owned()),
            servers: json!([{"name": "pandra-answer-5ab43a2c", "command": "/p/pandra", "args": [], "env": []}]),
            answer_tool: Some(ANSWER_TOOL.to_owned()),
            ..start(PermissionMode::Auto)
        },
    );
    let methods: Vec<&str> = (replay.sent.iter())
        .filter_map(|line| line["method"].as_str())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "session/new",
            "session/set_model",
            "session/set_mode",
            "session/prompt"
        ]
    );
    assert!(
        !replay
            .events
            .iter()
            .any(|event| matches!(event, CodecEvent::Request { .. })),
        "{:?}",
        replay.events
    );
    let tail: Vec<&CodecEvent> = replay.events.iter().rev().take(5).rev().collect();
    assert_eq!(
        tail,
        [
            &CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                id: "call_2995813487714227826".to_owned(),
                status: ToolStatus::Completed,
                output: Some(json!("Answer recorded. End your turn now.")),
            }),
            &CodecEvent::AnswerToolEnded,
            &message("Done."),
            &CodecEvent::Persisted,
            &ended(Outcome::Completed, Some("Done."), usage(21114, 253, 8396)),
        ]
    );
    assert_eq!(
        replay.events[1],
        ready(ModeReport::Effective(PermissionMode::Auto), MODEL)
    );
}

#[test]
fn a_resume_sends_the_resumed_instructions() {
    let lines = transcript("resume-append");
    let second = (lines.iter().skip(1))
        .position(|(dir, line)| *dir == Dir::In && line["method"] == "initialize")
        .expect("a second process")
        + 1;
    let resumed = replay(
        &lines[second..],
        AcpStart {
            session: SessionStart::Resume("edf7673c-0983-4da8-9f3d-fc74ac143ce4".to_owned()),
            model: Some(MODEL.to_owned()),
            append: Some("End every answer with the word OTTER.".to_owned()),
            ..start(PermissionMode::Bypass)
        },
    );
    assert_eq!(resumed.sent[1]["method"], "session/resume");
    assert_eq!(
        resumed.sent[1]["params"],
        json!({
            "sessionId": "edf7673c-0983-4da8-9f3d-fc74ac143ce4",
            "cwd": "/w",
            "mcpServers": [],
            "_meta": {"antigravity": {"systemPrompt": {"append": "End every answer with the word OTTER."}}},
        })
    );
    assert_eq!(
        resumed.events.last(),
        Some(&ended(
            Outcome::Completed,
            Some("Okay OTTER"),
            usage(9481, 170, 0)
        ))
    );
}

#[test]
fn a_cancelled_turn_keeps_the_session_for_the_next_prompt() {
    let replay = replay(
        &transcript("cancel"),
        AcpStart {
            model: Some(MODEL.to_owned()),
            ..start(PermissionMode::Auto)
        },
    );
    assert_eq!(
        replay.sent[5],
        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "6e1ffd0d-cdca-41bb-b95f-9c432615dd3d"}})
    );
    let ends: Vec<&CodecEvent> = (replay.events.iter())
        .filter(|event| matches!(event, CodecEvent::TurnEnded(_)))
        .collect();
    assert_eq!(
        ends,
        [
            &ended(Outcome::Interrupted, None, usage(9935, 193, 0)),
            &ended(Outcome::Completed, Some("OK"), usage(10694, 30, 8215)),
        ]
    );
}

/// The answer to `session/new` that `modes-and-options` recorded, with `modes` replaced by
/// `modes` when given.
fn opened(modes: Option<Value>) -> Value {
    let lines = transcript("modes-and-options");
    let mut answer = (lines.into_iter())
        .map(|(_, line)| line)
        .find(|line| line["result"]["sessionId"].is_string())
        .expect("the session's answer");
    if let Some(modes) = modes {
        answer["result"]["modes"] = modes;
    }
    answer
}

/// The answer to `session/set_config_option` that `modes-and-options` recorded last, which lists
/// the thinking levels of `gemini-4-neon`.
fn options_set() -> Value {
    let lines = transcript("modes-and-options");
    (lines.into_iter().rev())
        .map(|(_, line)| line)
        .find(|line| line["result"]["configOptions"].is_array())
        .expect("an option's answer")
}

/// Starts a codec from `start` up to its `Ready`, answering each request with `answers` by its
/// method, and returns the requests it sent, the report, and the codec.
fn started(
    start: AcpStart,
    session: &Value,
    answers: &BTreeMap<&str, Value>,
) -> (Vec<Value>, CodecEvent, AntigravityCodec) {
    let mut codec = AntigravityCodec::new(start);
    let mut io = CodecIo::default();
    codec.start(&mut io);
    let mut sent = Vec::new();
    loop {
        let lines = io.take_lines();
        if let Some(event) = io
            .take_events()
            .into_iter()
            .find(|event| matches!(event, CodecEvent::Ready(_) | CodecEvent::HarnessFailed(_)))
        {
            return (sent, event, codec);
        }
        let line = parse(lines.last().expect("the codec waits for an answer"));
        let method = line["method"].as_str().expect("a request").to_owned();
        let mut answer = match method.as_str() {
            "initialize" => json!({"jsonrpc": "2.0", "result": {"protocolVersion": 1}}),
            "session/new" => session.clone(),
            other => answers
                .get(other)
                .cloned()
                .unwrap_or_else(|| json!({"jsonrpc": "2.0", "result": {}})),
        };
        answer["id"] = line["id"].clone();
        sent.push(line);
        codec
            .receive(&serde_json::to_vec(&answer).expect("JSON"), &mut io)
            .expect("the answer is read");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table with a row per way the session takes the model"
)]
fn the_model_effort_and_mode_are_set_as_the_session_offers_them() {
    let levels = || {
        ["low", "medium", "high", "xhigh"]
            .map(str::to_owned)
            .to_vec()
    };
    let refused = json!({"jsonrpc": "2.0", "error": {"code": -32602, "message": "refused"}});
    let no_auto = json!({"currentModeId": "default", "availableModes": [{"id": "default"}]});
    let rows = [
        (
            "a model named with the level asked for",
            Some(MODEL),
            Some(Effort::Medium),
            None,
            BTreeMap::new(),
            vec![("session/set_model", json!(MODEL))],
            EffortReport::Applied(Effort::Medium),
            ModeReport::Effective(PermissionMode::Auto),
        ),
        (
            "a model named with another level",
            Some(MODEL),
            Some(Effort::High),
            None,
            BTreeMap::new(),
            vec![("session/set_model", json!(MODEL))],
            EffortReport::Adjusted {
                requested: Effort::High,
                applied: Some("medium".to_owned()),
                levels: levels(),
            },
            ModeReport::Effective(PermissionMode::Auto),
        ),
        (
            "a model of a family with fewer levels, named with another level",
            Some("claude-opus-5-5-low"),
            Some(Effort::High),
            None,
            BTreeMap::new(),
            vec![("session/set_model", json!("claude-opus-5-5-low"))],
            EffortReport::Adjusted {
                requested: Effort::High,
                applied: Some("low".to_owned()),
                levels: ["low", "medium", "high"].map(str::to_owned).to_vec(),
            },
            ModeReport::Effective(PermissionMode::Auto),
        ),
        (
            "an offered model whose name holds no level",
            Some("gemini-pro-orchestrator"),
            Some(Effort::High),
            None,
            BTreeMap::new(),
            vec![
                ("session/set_model", json!("gemini-pro-orchestrator")),
                ("session/set_config_option", json!("high")),
            ],
            EffortReport::Applied(Effort::High),
            ModeReport::Effective(PermissionMode::Auto),
        ),
        (
            "a model without its level and a level it lacks",
            Some("gemini-4-neon"),
            Some(Effort::Max),
            None,
            BTreeMap::from([("session/set_config_option", options_set())]),
            vec![
                ("session/set_config_option", json!("gemini-4-neon")),
                ("session/set_config_option", json!("xhigh")),
            ],
            EffortReport::Adjusted {
                requested: Effort::Max,
                applied: Some("xhigh".to_owned()),
                levels: levels(),
            },
            ModeReport::Effective(PermissionMode::Auto),
        ),
        (
            "a session without auto mode",
            None,
            Some(Effort::Low),
            Some(no_auto),
            BTreeMap::new(),
            vec![("session/set_config_option", json!("low"))],
            EffortReport::Applied(Effort::Low),
            ModeReport::Other("default".to_owned()),
        ),
        (
            "auto mode refused",
            None,
            None,
            None,
            BTreeMap::from([("session/set_mode", refused)]),
            vec![("session/set_mode", json!("auto"))],
            EffortReport::NotRequested,
            ModeReport::Other("default".to_owned()),
        ),
    ];
    for (label, model, effort, modes, answers, steps, want_effort, want_mode) in rows {
        let start = AcpStart {
            model: model.map(str::to_owned),
            effort,
            ..start(PermissionMode::Auto)
        };
        let (sent, event, _) = started(start, &opened(modes), &answers);
        let configured: Vec<(&str, Value)> = (sent.iter().skip(2))
            .filter(|line| {
                line["method"] != "session/set_mode" || model.is_none() && effort.is_none()
            })
            .map(|line| {
                let params = &line["params"];
                let value = params
                    .get("modelId")
                    .or(params.get("value"))
                    .or(params.get("modeId"))
                    .cloned()
                    .unwrap_or_default();
                (line["method"].as_str().expect("a method"), value)
            })
            .collect();
        assert_eq!(configured, steps, "{label}");
        let CodecEvent::Ready(report) = event else {
            panic!("{label}: {event:?}");
        };
        assert_eq!(report.effort, want_effort, "{label}");
        assert_eq!(report.permission_mode, want_mode, "{label}");
    }
}

/// A codec whose turn on the prompt `go` has started, and the prompt's request.
fn in_turn() -> (AntigravityCodec, Value) {
    let (_, _, mut codec) = started(start(PermissionMode::Auto), &opened(None), &BTreeMap::new());
    let mut io = CodecIo::default();
    codec.submit(&submission(), "go", &mut io).expect("ready");
    let prompt = parse(io.take_lines().last().expect("the prompt"));
    (codec, prompt)
}

/// What `codec` writes and emits on `message`.
fn on(codec: &mut AntigravityCodec, message: &Value) -> (Vec<Value>, Vec<CodecEvent>) {
    let mut io = CodecIo::default();
    codec
        .receive(&serde_json::to_vec(message).expect("JSON"), &mut io)
        .expect("the message is read");
    let lines = io.take_lines().iter().map(|line| parse(line)).collect();
    (lines, io.take_events())
}

#[test]
fn a_turn_that_ends_short_or_in_an_error_fails() {
    let rows = [
        (
            "max_tokens",
            json!({"result": {"stopReason": "max_tokens"}}),
            FailureKind::Other,
        ),
        (
            "refusal",
            json!({"result": {"stopReason": "refusal"}}),
            FailureKind::Other,
        ),
        (
            "an error",
            json!({"error": {"code": -32603, "message": "quota exceeded"}}),
            FailureKind::Api,
        ),
    ];
    for (row, answer, kind) in rows {
        let (mut codec, prompt) = in_turn();
        let mut answer = answer;
        answer["jsonrpc"] = json!("2.0");
        answer["id"] = prompt["id"].clone();
        let (_, events) = on(&mut codec, &answer);
        let ended = events.into_iter().find_map(|event| match event {
            CodecEvent::TurnEnded(end) => Some(end),
            _ => None,
        });
        let ended = ended.expect(row);
        assert_eq!(ended.outcome, Outcome::Failed, "{row}");
        assert_eq!(
            ended.failure.map(|failure| failure.kind),
            Some(kind),
            "{row}"
        );
    }
}

#[test]
fn a_message_past_64_mib_fails_the_turn() {
    let (mut codec, _) = in_turn();
    let chunk = |text: &str| {
        let update = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}});
        let line = json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": update}});
        serde_json::to_vec(&line).expect("JSON")
    };
    let mebibyte = "x".repeat(1024 * 1024);
    let mut io = CodecIo::default();
    for _ in 0..64 {
        codec
            .receive(&chunk(&mebibyte), &mut io)
            .expect("64 MiB is kept");
    }

    let past = codec.receive(&chunk("x"), &mut io);

    assert_eq!(
        past.expect_err("one byte past 64 MiB is refused").reason,
        "agy sent a message longer than 64 MiB"
    );
}

/// A `session/update` that starts the answer call `id`.
fn answer_call(id: &str) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": {
        "sessionUpdate": "tool_call", "toolCallId": id, "name": ANSWER_TOOL, "status": "pending",
    }}})
}

/// A codec of a run with the answer tool, ready for its first prompt.
fn with_answer_tool() -> AntigravityCodec {
    let asked = AcpStart {
        answer_tool: Some(ANSWER_TOOL.to_owned()),
        ..start(PermissionMode::Auto)
    };
    started(asked, &opened(None), &BTreeMap::new()).2
}

#[test]
fn an_answer_call_outside_the_turn_that_ends_it_ends_nothing() {
    let ended_call = json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": {
        "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed",
    }}});
    for (label, before_the_first_turn) in [
        ("left open by its turn", false),
        ("started between turns", true),
    ] {
        let mut codec = with_answer_tool();
        let mut io = CodecIo::default();
        if before_the_first_turn {
            on(&mut codec, &answer_call("c1"));
        } else {
            codec.submit(&submission(), "go", &mut io).expect("ready");
            let prompt = parse(io.take_lines().last().expect("the prompt"));
            on(&mut codec, &answer_call("c1"));
            on(
                &mut codec,
                &json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
            );
        }
        codec
            .submit(&submission(), "again", &mut io)
            .expect("ready");

        let (_, events) = on(&mut codec, &ended_call);

        assert!(
            !events.contains(&CodecEvent::AnswerToolEnded),
            "{label}: {events:?}"
        );
    }
}

#[test]
fn answer_calls_past_what_a_turn_keeps_fail_it() {
    let long = "c".repeat(1025);
    // Each row: the calls the turn keeps open, and the one past them.
    let rows: [(&str, Vec<String>, &str); 2] = [
        (
            "a 17th open call",
            (0..16).map(|n| format!("c{n}")).collect(),
            "c16",
        ),
        ("an ID over 1 KiB", Vec::new(), &long),
    ];
    for (label, open, last) in rows {
        let mut codec = with_answer_tool();
        let mut io = CodecIo::default();
        codec.submit(&submission(), "go", &mut io).expect("ready");
        for id in &open {
            let line = serde_json::to_vec(&answer_call(id)).expect("JSON");
            codec.receive(&line, &mut io).expect(label);
        }

        let line = serde_json::to_vec(&answer_call(last)).expect("JSON");
        let refused = codec.receive(&line, &mut io);

        assert_eq!(
            refused.expect_err(label).reason,
            "agy left more than 16 answer calls open, or gave one an ID over 1 KiB",
            "{label}"
        );
    }
}

#[test]
fn a_model_agy_refuses_fails_the_start() {
    let refused = json!({"jsonrpc": "2.0", "error": {"code": -32602, "message": "Unknown model ID: gemini-4-neon-medium"}});
    let answers = BTreeMap::from([("session/set_model", refused)]);

    let asked = AcpStart {
        model: Some(MODEL.to_owned()),
        ..start(PermissionMode::Auto)
    };

    let (_, event, _) = started(asked, &opened(None), &answers);

    let CodecEvent::HarnessFailed(failure) = event else {
        panic!("not a failure: {event:?}");
    };
    assert_eq!(failure.kind, FailureKind::ModelNotFound);
}

#[test]
fn a_denied_request_is_rejected_and_another_request_unknown() {
    let (mut codec, _) = in_turn();
    let asked = json!({"jsonrpc": "2.0", "id": "1", "method": "session/request_permission", "params": {
        "sessionId": "s", "toolCall": {"toolCallId": "c1", "name": "run_command", "title": "rm -rf build"},
        "options": [{"optionId": "allow", "kind": "allow_once"}, {"optionId": "deny", "kind": "reject_once"}],
    }});
    on(&mut codec, &asked);
    let mut io = CodecIo::default();
    let denial = RequestAnswer::Deny {
        message: "no".to_owned(),
    };
    codec
        .answer(&RequestId::new("\"1\"".to_owned()), denial, &mut io)
        .expect("the request waits");
    let written = parse(io.take_lines().last().expect("the answer"));
    assert_eq!(
        written,
        json!({"jsonrpc": "2.0", "id": "1", "result": {"outcome": {"outcome": "selected", "optionId": "deny"}}})
    );

    let read = json!({"jsonrpc": "2.0", "id": 9, "method": "fs/read_text_file", "params": {"path": "/etc/passwd"}});
    let (lines, events) = on(&mut codec, &read);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        (lines[0]["id"].clone(), lines[0]["error"]["code"].clone()),
        (json!(9), json!(-32601))
    );
    assert_eq!(events, []);
}
