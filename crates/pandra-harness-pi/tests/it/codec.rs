//! The Pi codec, fed with the output of Pi 1.5.2 as the transcripts in `tests/transcripts/1.5.2/`
//! record it.
//!
//! A replay drives the codec as the run's driver does: each line the transcript wrote to Pi is
//! the codec's own next line (its startup commands, a prompt, an abort, or an answer), and each
//! line Pi wrote is fed to the codec, with the transcript's command IDs replaced by the codec's.

mod failures;
mod messages;

use std::collections::BTreeMap;
use std::path::PathBuf;

use pandra_harness::testing::{Dir, Transcript, parse_json_line as parse};
use pandra_harness::{
    Codec, CodecEvent, CodecIo, ConversationStart, EffortReport, FailureKind, HarnessFailure,
    HarnessReport, HarnessRequest, InputKind, InputQuestion, LoginReport, McpServerStatus,
    McpStatus, ModeReport, ProtocolError, RequestId, SkillDirOrigin, SkillDirs, SubmissionId,
    TurnEnd, Voice, headless_answer,
};
use pandra_harness_pi::{CodecStart, PiCodec};
use pandra_protocol::{
    ConversationUpdate, Effort, Outcome, SessionId, ToolKind, ToolStatus, Usage,
};
use serde_json::{Value, json};

/// The session most transcripts were launched for, and the one `resume-missing` resumed.
const SESSION: &str = "0f8e7c3a111142228333444455556666";
const MISSING: &str = "9b2d4c6e-aaaa-4bbb-8ccc-ddddeeeeffff";

/// The session file `start-new` and the turn transcripts report.
const SESSION_FILE: &str = "/s/home/sessions/0f8e7c3a-1111-4222-8333-444455556666.jsonl";

/// The ID `mcp-status` gave its `/mcp` query.
const QUERY_ID: &str = "q";

fn new_session() -> ConversationStart {
    ConversationStart::New {
        session: SESSION.parse().expect("a session ID"),
    }
}

fn start(model: Option<&str>, effort: Option<Effort>) -> CodecStart {
    CodecStart {
        effort,
        model: model.map(str::to_owned),
        skill_dirs: SkillDirs::new([(
            PathBuf::from("/d/agents/a/generations/g/skills"),
            SkillDirOrigin::User,
        )]),
        ..CodecStart::new(new_session())
    }
}

/// The submission of a prompt, the same for every replay.
fn submission() -> SubmissionId {
    SubmissionId::from_random_bytes([7; 16])
}

/// What a replay saw: the codec's events, the protocol error that stopped it, and the codec.
struct Replay {
    events: Vec<CodecEvent>,
    error: Option<ProtocolError>,
    codec: PiCodec,
}

/// Replays the transcript `name` against a codec made from `start`; a prompt the transcript sent
/// is submitted as [`submission`], except the `/mcp` query, which is the codec's
/// `query_servers`, and every extension dialog is answered as a headless run does.
fn replay(name: &str, start: CodecStart) -> Replay {
    replay_after(&[], name, start)
}

/// [`replay`], with `notices` fed to the codec before the transcript's first line, as Pi prints
/// its migrations' notices on standard output before its RPC stream starts.
fn replay_after(notices: &[&str], name: &str, start: CodecStart) -> Replay {
    let lines = Transcript::load(env!("CARGO_MANIFEST_DIR"), "1.5.2", name);
    let mut codec = PiCodec::new(start);
    let mut io = CodecIo::default();
    codec.start(&mut io);
    for notice in notices {
        if let Err(error) = codec.receive(notice.as_bytes(), &mut io) {
            return Replay {
                events: io.take_events(),
                error: Some(error),
                codec,
            };
        }
    }
    let mut sent: Vec<Value> = Vec::new();
    let mut events = Vec::new();
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    let mut requests: BTreeMap<String, HarnessRequest> = BTreeMap::new();
    for line in lines {
        sent.extend(io.take_lines().iter().map(|line| parse(line)));
        let recorded = line.expect_json();
        if line.dir == Dir::In {
            match recorded["type"].as_str() {
                Some("prompt") if recorded["id"] == QUERY_ID => {
                    codec.query_servers(&mut io).expect("the query is in order");
                }
                Some("prompt") => codec
                    .submit(
                        &submission(),
                        recorded["message"].as_str().expect("text"),
                        &mut io,
                    )
                    .expect("the prompt is in order"),
                Some("abort") => codec.interrupt(&mut io).expect("a turn runs"),
                Some("extension_ui_response") => {
                    let id = recorded["id"].as_str().expect("an id").to_owned();
                    let request = requests.remove(&id).expect("the codec reported the dialog");
                    codec
                        .answer(&RequestId::new(id), headless_answer(&request), &mut io)
                        .expect("the answer fits");
                }
                _ => {}
            }
            sent.extend(io.take_lines().iter().map(|line| parse(line)));
            let ours = sent.remove(0);
            assert_eq!(
                ours["type"], recorded["type"],
                "the codec's next line in {name}"
            );
            if recorded["type"] == "extension_ui_response" {
                assert_eq!(ours, recorded, "the answer in {name}");
            }
            if let (Some(theirs), Some(ours)) = (recorded["id"].as_str(), ours["id"].as_str()) {
                ids.insert(theirs.to_owned(), ours.to_owned());
            }
            continue;
        }
        let mut output = recorded;
        if let Some(ours) = output["id"].as_str().and_then(|id| ids.get(id)) {
            output["id"] = json!(ours);
        }
        let bytes = serde_json::to_vec(&output).expect("JSON");
        if let Err(error) = codec.receive(&bytes, &mut io) {
            return Replay {
                events,
                error: Some(error),
                codec,
            };
        }
        for event in io.take_events() {
            if let CodecEvent::Request { id, request } = &event {
                requests.insert(id.as_str().to_owned(), request.clone());
            }
            events.push(event);
        }
    }
    Replay {
        events,
        error: None,
        codec,
    }
}

fn conversation(file: &str) -> CodecEvent {
    CodecEvent::Conversation {
        id: SESSION_FILE
            .rsplit('/')
            .next()
            .and_then(|name| name.strip_suffix(".jsonl"))
            .expect("a session file")
            .to_owned(),
        path: Some(file.to_owned()),
    }
}

fn report(login: LoginReport, model: Option<&str>, effort: EffortReport) -> HarnessReport {
    HarnessReport {
        permission_mode: ModeReport::NotApplicable,
        login,
        model: model.map(str::to_owned),
        effort,
        commands: vec!["llama".to_owned(), "mcp".to_owned()],
    }
}

/// The events of a startup that went as `report` says, then `rest`.
fn ready_then(report: HarnessReport, rest: Vec<CodecEvent>) -> Vec<CodecEvent> {
    let mut events = vec![conversation(SESSION_FILE), CodecEvent::Ready(report)];
    events.extend(rest);
    events
}

#[test]
fn the_handshake_reports_login_commands_and_effort() {
    let levels: Vec<String> = ["off", "minimal", "low", "medium", "high"]
        .map(str::to_owned)
        .to_vec();
    let rows: [(&str, CodecStart, HarnessReport); 7] = [
        (
            "start-new",
            start(Some("dummy/small"), None),
            report(
                LoginReport::Present,
                Some("dummy/small"),
                EffortReport::NotRequested,
            ),
        ),
        (
            "start-new",
            start(Some("small"), None),
            report(
                LoginReport::Present,
                Some("dummy/small"),
                EffortReport::NotRequested,
            ),
        ),
        (
            "no-login-placeholder",
            start(None, None),
            report(LoginReport::Absent, None, EffortReport::NotRequested),
        ),
        (
            "no-login-model",
            start(Some("anthropic/claude-sonnet-4-5"), None),
            report(
                LoginReport::Absent,
                Some("anthropic/claude-sonnet-4-5"),
                EffortReport::NotRequested,
            ),
        ),
        (
            "effort-applied",
            start(Some("dummy/thinker"), Some(Effort::High)),
            report(
                LoginReport::Present,
                Some("dummy/thinker"),
                EffortReport::Applied(Effort::High),
            ),
        ),
        (
            "effort-clamped",
            start(Some("dummy/thinker"), Some(Effort::Max)),
            report(
                LoginReport::Present,
                Some("dummy/thinker"),
                EffortReport::Adjusted {
                    requested: Effort::Max,
                    applied: Some("high".to_owned()),
                    levels,
                },
            ),
        ),
        (
            "effort-custom",
            start(Some("dummy/custom-x"), Some(Effort::High)),
            report(
                LoginReport::Present,
                Some("dummy/custom-x"),
                EffortReport::Unconfirmed {
                    requested: Effort::High,
                },
            ),
        ),
    ];
    for (name, start, want) in rows {
        let replay = replay(name, start);
        assert_eq!(replay.error, None, "{name}");
        assert_eq!(replay.events, ready_then(want, Vec::new()), "{name}");
    }
}

#[test]
fn a_model_pi_does_not_run_fails_the_start() {
    let replay = replay("start-new", start(Some("dummy/thinker"), None));
    assert_eq!(
        replay.events,
        [CodecEvent::HarnessFailed(HarnessFailure {
            kind: FailureKind::ModelNotFound,
            message: "Pi runs the model dummy/small, not dummy/thinker".to_owned(),
        })]
    );
}

#[test]
fn ready_checks_the_session_file() {
    let other = CodecStart::new(ConversationStart::New {
        session: SessionId::from_random_bytes([1; 16]),
    });
    let replay = replay("start-new", other);
    assert_eq!(replay.events, []);
    let reason = replay
        .error
        .expect("another session file stops the run")
        .reason;
    assert!(
        reason.contains("0f8e7c3a-1111-4222-8333-444455556666.jsonl"),
        "{reason}"
    );
}

/// The notice Pi 1.5.2 prints on standard output when the workspace has `.pi/commands/`.
const MIGRATION_NOTICE: &str = "Migrated Project commands/ → prompts/";

#[test]
fn notices_before_the_first_record_are_skipped() {
    let plain = replay("start-new", start(Some("dummy/small"), None));
    let noticed = replay_after(
        &[MIGRATION_NOTICE, "Migrated Global commands/ → prompts/"],
        "start-new",
        start(Some("dummy/small"), None),
    );
    assert_eq!(noticed.error, None);
    assert_eq!(noticed.events, plain.events);
}

#[test]
fn a_line_that_is_not_a_record_fails_after_the_first_record() {
    let mut codec = started();
    let mut io = CodecIo::default();
    let reason = codec
        .receive(MIGRATION_NOTICE.as_bytes(), &mut io)
        .expect_err("the stream has started")
        .reason;
    assert!(
        reason.starts_with("a line is not an RPC record"),
        "{reason}"
    );
}

#[test]
fn a_json_line_that_is_not_a_record_fails_before_the_first_record() {
    let replay = replay_after(
        &[r#"{"type":"response","id":7}"#],
        "start-new",
        start(Some("dummy/small"), None),
    );
    let reason = replay
        .error
        .expect("a malformed record is not a notice")
        .reason;
    assert!(
        reason.starts_with("a line is not an RPC record"),
        "{reason}"
    );
}

#[test]
fn notices_are_bounded() {
    let notices = [MIGRATION_NOTICE; 9];
    let replay = replay_after(&notices, "start-new", start(Some("dummy/small"), None));
    let reason = replay.error.expect("the ninth line is not a notice").reason;
    assert!(
        reason.starts_with("a line is not an RPC record"),
        "{reason}"
    );
    assert_eq!(replay.events, []);
}

#[test]
fn a_resume_without_messages_is_not_found() {
    let resume = CodecStart::new(ConversationStart::Resume {
        session: SESSION.parse().expect("a session ID"),
        native: MISSING.to_owned(),
    });
    let replay = replay("resume-missing", resume);
    assert_eq!(
        replay.events,
        [CodecEvent::HarnessFailed(HarnessFailure {
            kind: FailureKind::ConversationNotFound,
            message: format!("Pi's session file {MISSING}.jsonl holds no conversation"),
        })]
    );
}

fn turn_usage() -> Usage {
    Usage {
        input_tokens: Some(10),
        output_tokens: Some(2),
        cached_input_tokens: Some(0),
        cost_usd: Some(0.0),
    }
}

fn hello() -> CodecEvent {
    CodecEvent::Activity(ConversationUpdate::AgentMessage {
        text: "Hello.".to_owned(),
    })
}

fn turn_report(provider: &str) -> HarnessReport {
    let model = format!("{provider}/small");
    report(
        LoginReport::Present,
        Some(&model),
        EffortReport::NotRequested,
    )
}

#[test]
fn a_completed_turn_ends_at_agent_settled() {
    let replay = replay("turn-completed", start(Some("standin/small"), None));
    let want = ready_then(
        turn_report("standin"),
        vec![
            CodecEvent::Accepted {
                submission: submission(),
            },
            CodecEvent::Persisted,
            hello(),
            CodecEvent::TurnEnded(TurnEnd {
                submission: Some(submission()),
                outcome: Outcome::Completed,
                answer: Some("Hello.".to_owned()),
                structured: None,
                usage: turn_usage(),
                failure: None,
            }),
        ],
    );
    assert_eq!(replay.events, want);
}

#[test]
fn tool_calls_are_activity() {
    let replay = replay("turn-tool", start(Some("tool/small"), None));
    let tools: Vec<&CodecEvent> = replay
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                CodecEvent::Activity(
                    ConversationUpdate::ToolCall { .. } | ConversationUpdate::ToolCallUpdate { .. }
                )
            )
        })
        .collect();
    assert_eq!(
        tools,
        [
            &CodecEvent::Activity(ConversationUpdate::ToolCall {
                id: "call_1".to_owned(),
                title: "bash: echo hi".to_owned(),
                kind: ToolKind::Execute,
                status: ToolStatus::InProgress,
                input: Some(json!({"command": "echo hi"})),
            }),
            &CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                id: "call_1".to_owned(),
                status: ToolStatus::Completed,
                output: Some(json!({
                    "content": [{"type": "text", "text": "hi\n"}],
                    "structuredContent": {
                        "output": "hi\n",
                        "truncated": false,
                        "exit_code": 0,
                        "wall_time_seconds": 0,
                    },
                })),
            }),
        ]
    );
    let Some(CodecEvent::TurnEnded(end)) = replay.events.last() else {
        panic!("the turn ends: {:?}", replay.events);
    };
    assert_eq!(
        (end.outcome, end.answer.as_deref()),
        (Outcome::Completed, Some("Hello."))
    );
}

#[test]
fn a_tool_call_is_titled_by_its_main_argument() {
    let rows = [
        (
            "read",
            json!({"path": "src/main.rs", "limit": 10}),
            "read: src/main.rs",
            ToolKind::Read,
        ),
        (
            "write",
            json!({"path": "notes.txt", "content": "hi"}),
            "write: notes.txt",
            ToolKind::Edit,
        ),
        (
            "edit",
            json!({"path": "notes.txt", "edits": []}),
            "edit: notes.txt",
            ToolKind::Edit,
        ),
        ("ls", json!({"path": "src"}), "ls: src", ToolKind::Search),
        (
            "grep",
            json!({"pattern": "fn main", "path": "src"}),
            "grep: fn main",
            ToolKind::Search,
        ),
        (
            "find",
            json!({"pattern": "*.rs"}),
            "find: *.rs",
            ToolKind::Search,
        ),
        // A read of a skill's SKILL.md, by the file tool and by a command, is a skill load.
        (
            "read",
            json!({"path": "/d/agents/a/generations/g/skills/review/SKILL.md", "offset": 1, "limit": 2000}),
            "Skill: review",
            ToolKind::Read,
        ),
        (
            "bash",
            json!({"command": "cat /d/agents/a/generations/g/skills/review/SKILL.md"}),
            "Skill: review",
            ToolKind::Execute,
        ),
        // A tool whose main argument is not known, and one called without it, have the name.
        ("note", json!({"path": "x"}), "note", ToolKind::Other),
        ("ls", json!({}), "ls", ToolKind::Search),
    ];
    for (name, args, title, kind) in rows {
        let mut codec = started();
        let line = json!({
            "type": "tool_execution_start",
            "toolCallId": "call_9",
            "toolName": name,
            "args": args,
        });

        let events = feed(&mut codec, &line).expect("a line Pi writes");

        assert_eq!(
            events,
            [CodecEvent::Activity(ConversationUpdate::ToolCall {
                id: "call_9".to_owned(),
                title: title.to_owned(),
                kind,
                status: ToolStatus::InProgress,
                input: Some(args.clone()),
            })],
            "{name} {args}"
        );
    }
}

#[test]
fn an_abort_interrupts() {
    let replay = replay("turn-aborted", start(Some("slow/small"), None));
    let Some(CodecEvent::TurnEnded(end)) = replay.events.last() else {
        panic!("the turn ends: {:?}", replay.events);
    };
    assert_eq!(
        (end.submission, end.outcome, end.answer.as_deref()),
        (Some(submission()), Outcome::Interrupted, None)
    );
}

#[test]
fn a_handled_prompt_is_rejected() {
    let replay = replay("prompt-handled", start(Some("standin/small"), None));
    assert_eq!(
        replay.events,
        ready_then(
            turn_report("standin"),
            vec![CodecEvent::Rejected {
                submission: submission(),
                reason: "Pi handled the prompt without starting a turn".to_owned(),
            }],
        )
    );
}

/// Pandra's hooks extension shows why a hook dropped a prompt as a `warning` notice before Pi
/// answers `handled`; a notice from before the prompt was sent is not its reason, and Pi's own
/// warning for a command it handled, such as `/llama` in RPC mode, is no hook's.
#[test]
fn a_prompt_a_hook_drops_is_rejected_with_its_reason() {
    let warning = |message: &str| {
        json!({"type": "extension_ui_request", "id": "n1", "method": "notify",
            "notifyType": "warning", "message": message})
    };
    let handled = json!({"id": submission().as_uuid(), "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "handled"}});
    let hook = "The UserPromptSubmit hook blocked the prompt: no force pushes";
    let rows = [
        (
            "a hook's notice after the prompt",
            None,
            Some(hook),
            "Pi dropped the prompt: no force pushes",
        ),
        (
            "a hook's notice before the prompt",
            Some(hook),
            None,
            "Pi handled the prompt without starting a turn",
        ),
        (
            "Pi's own warning",
            None,
            Some("/llama is available in interactive mode"),
            "Pi handled the prompt without starting a turn: /llama is available in interactive mode",
        ),
    ];
    for (name, before, after, reason) in rows {
        let mut codec = started();
        let mut io = CodecIo::default();
        if let Some(message) = before {
            feed(&mut codec, &warning(message)).expect("a notice reads");
        }
        codec
            .submit(&submission(), "push it", &mut io)
            .expect("in order");
        if let Some(message) = after {
            feed(&mut codec, &warning(message)).expect("a notice reads");
        }

        let events = feed(&mut codec, &handled).expect("the answer reads");

        assert_eq!(
            events,
            [CodecEvent::Rejected {
                submission: submission(),
                reason: reason.to_owned(),
            }],
            "{name}"
        );
    }
}

#[test]
fn a_refused_prompt_ends_no_turn() {
    let replay = replay("prompt-handled", start(Some("standin/small"), None));
    // Pi refuses a prompt while it works: the work's own settle ends no turn of ours.
    let mut codec = replay.codec;
    let settled = json!({"type": "agent_settled", "aborted": false});
    let events = feed(&mut codec, &settled).expect("the settle reads");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CodecEvent::TurnEnded(_))),
        "{events:?}"
    );
}

#[test]
fn extension_requests_are_answered_headless() {
    let replay = replay("extension-ui", start(Some("standin/small"), None));
    let questions: Vec<(String, InputKind)> = replay
        .events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::Request {
                request: HarnessRequest::Input { questions },
                ..
            } => match questions.as_slice() {
                [InputQuestion { id, text, kind }] if id == "answer" => {
                    Some((text.clone(), kind.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        questions,
        [
            (
                "Proceed?\nThe extension asks before the turn.".to_owned(),
                InputKind::Confirm
            ),
            (
                "Pick one".to_owned(),
                InputKind::Choice {
                    options: vec!["a".to_owned(), "b".to_owned()],
                    multiple: false,
                }
            ),
            ("Name".to_owned(), InputKind::Text),
            ("Edit".to_owned(), InputKind::Editor),
        ]
    );
    let Some(CodecEvent::TurnEnded(end)) = replay.events.last() else {
        panic!("the turn ends: {:?}", replay.events);
    };
    assert_eq!(end.outcome, Outcome::Completed);
}

#[test]
fn mcp_status_lines_become_statuses() {
    let replay = replay("mcp-status", start(Some("standin/small"), None));
    assert_eq!(
        replay.events,
        ready_then(
            turn_report("standin"),
            vec![CodecEvent::McpServers(vec![
                McpServerStatus {
                    name: "echo".to_owned(),
                    status: McpStatus::Connected,
                    error: None,
                },
                McpServerStatus {
                    name: "broken".to_owned(),
                    status: McpStatus::Failed,
                    error: Some("spawn /nonexistent/server ENOENT".to_owned()),
                },
            ])],
        )
    );
}

/// A codec past `Ready`, from `start-new`'s startup answers.
fn started() -> PiCodec {
    let replayed = replay("start-new", start(Some("dummy/small"), None));
    assert!(
        matches!(replayed.events.last(), Some(CodecEvent::Ready(_))),
        "the codec is ready"
    );
    replayed.codec
}

fn feed(codec: &mut PiCodec, line: &Value) -> Result<Vec<CodecEvent>, ProtocolError> {
    let mut io = CodecIo::default();
    codec.receive(&serde_json::to_vec(line).expect("JSON"), &mut io)?;
    Ok(io.take_events())
}

#[test]
fn pending_requests_are_withdrawn_at_the_end() {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec
        .submit(&submission(), "Say hi", &mut io)
        .expect("in order");
    let response = json!({"id": submission().as_uuid(), "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "started"}});
    let dialog = json!({"type": "extension_ui_request", "id": "u1", "method": "confirm",
        "title": "Proceed?", "message": ""});
    let settled = json!({"type": "agent_settled", "aborted": false});
    let mut events = Vec::new();
    for line in [response, dialog, settled] {
        events.extend(feed(&mut codec, &line).expect("Pi's lines read"));
    }
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| match event {
            CodecEvent::Accepted { .. } => "accepted",
            CodecEvent::Request { .. } => "request",
            CodecEvent::RequestWithdrawn { id } if id.as_str() == "u1" => "withdrawn",
            CodecEvent::TurnEnded(_) => "ended",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["accepted", "request", "withdrawn", "ended"]);
}

#[test]
fn long_server_texts_are_cut() {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec.query_servers(&mut io).expect("in order");
    let state = format!("{}{}", "s".repeat(512), "STATE-TAIL");
    let error = format!("{}{}", "e".repeat(512), "ERROR-TAIL");
    let status = json!({"type": "extension_ui_request", "id": "n1", "method": "notify",
        "notifyType": "info", "message": format!("a: {state} (codemode)\n    {error}")});
    let handled = json!({"id": "pandra-4", "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "handled"}});
    feed(&mut codec, &status).expect("a notify reads");
    let events = feed(&mut codec, &handled).expect("the answer reads");
    assert_eq!(
        events,
        [CodecEvent::McpServers(vec![McpServerStatus {
            name: "a".to_owned(),
            status: McpStatus::Other(format!("{}...", "s".repeat(512))),
            error: Some(format!("{}...", "e".repeat(512))),
        }])]
    );
}

#[test]
fn an_mcp_query_pi_does_not_handle_stops_the_run() {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec.query_servers(&mut io).expect("in order");
    let started = json!({"id": "pandra-4", "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "started"}});
    assert!(feed(&mut codec, &started).is_err());
}

#[test]
fn a_turn_pi_retried_ends_completed() {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec
        .submit(&submission(), "Say hi", &mut io)
        .expect("in order");
    let response = json!({"id": submission().as_uuid(), "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "started"}});
    let failed = json!({"type": "message_end", "message": {"role": "assistant", "content": [],
        "stopReason": "error", "errorMessage": "overloaded"}});
    let retry = json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3,
        "delayMs": 2000, "errorMessage": "overloaded"});
    let answered = json!({"type": "message_end", "message": {"role": "assistant",
        "content": [{"type": "text", "text": "hi"}], "stopReason": "stop"}});
    let settled = json!({"type": "agent_settled", "aborted": false});
    let mut events = Vec::new();
    for line in [response, failed, retry, answered, settled] {
        events.extend(feed(&mut codec, &line).expect("Pi's lines read"));
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CodecEvent::Retrying { .. })),
        "{events:?}"
    );
    let Some(CodecEvent::TurnEnded(ended)) = events.last() else {
        panic!("the turn ends: {events:?}");
    };
    assert_eq!(ended.outcome, Outcome::Completed, "{ended:?}");
    assert_eq!(ended.answer.as_deref(), Some("hi"));
}

#[test]
fn status_lines_end_where_pi_s_own_lines_begin() {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec.query_servers(&mut io).expect("in order");
    let status = json!({"type": "extension_ui_request", "id": "n1", "method": "notify",
        "notifyType": "info",
        "message": "a: failed (codemode)\nconfig error: b: connected\noverridden: c: connected"});
    let handled = json!({"id": "pandra-4", "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "handled"}});
    feed(&mut codec, &status).expect("a notify reads");
    let events = feed(&mut codec, &handled).expect("the answer reads");
    assert_eq!(
        events,
        [CodecEvent::McpServers(vec![McpServerStatus {
            name: "a".to_owned(),
            status: McpStatus::Failed,
            error: None,
        }])]
    );
}

/// The codec of a run whose answer server is `pandra-answer-5ab43a2c` tells the driver when a
/// call of that server's tool ends, by Pi's name for it, and of no other tool.
#[test]
fn answer_tool_ended_follows_only_the_run_s_answer_tool() {
    let end = |tool: &str| {
        json!({
            "type": "tool_execution_end",
            "toolCallId": "c",
            "toolName": tool,
            "result": {"content": []},
            "isError": false,
        })
        .to_string()
    };
    let ours = "mcp__pandra_answer_5ab43a2c__submit";
    let cases = [
        ("the run's tool", Some(ours), ours, true),
        (
            "a workspace's tool",
            Some(ours),
            "mcp__pandra_answer__submit",
            false,
        ),
        ("a run without the tool", None, ours, false),
    ];
    for (row, answer_tool, called, ended) in cases {
        let mut codec = PiCodec::new(CodecStart {
            answer_tool: answer_tool.map(str::to_owned),
            ..CodecStart::new(new_session())
        });
        let mut io = CodecIo::default();
        codec.start(&mut io);
        codec
            .receive(end(called).as_bytes(), &mut io)
            .expect("a record");
        let events = io.take_events();
        assert!(
            matches!(
                events.first(),
                Some(CodecEvent::Activity(
                    ConversationUpdate::ToolCallUpdate { .. }
                ))
            ),
            "{row}: {events:?}"
        );
        assert_eq!(
            events
                .get(1)
                .is_some_and(|event| matches!(event, CodecEvent::AnswerToolEnded)),
            ended,
            "{row}: {events:?}"
        );
        assert_eq!(events.len(), 1 + usize::from(ended), "{row}: {events:?}");
    }
}
