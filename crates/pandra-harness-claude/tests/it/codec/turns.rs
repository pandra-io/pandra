//! A turn from prompt to result: the lines sent, how results and activity belong to turns, usage
//! and cost, retries, and interrupted and failed turns.

use pandra_harness::BackgroundTasks;

use super::*;

/// The conversation of `queue-01`, and the `uuid` its prompt was sent with.
const QUEUE_01_SESSION: &str = "569622f5-16da-4f04-97cf-15bb3a771990";

const QUEUE_01_PROMPT: &str = "5a5a5a5a-0000-4000-8000-000000000001";

/// A prompt UUID that no transcript sent.
const FOREIGN_PROMPT: &str = "5a5a5a5a-0000-4000-8000-000000000009";

/// What the cost of the first turn of the fake API's runs reads as.
const ONE_TURN_COST: f64 = 3.500_000_000_000_000_4e-5;

/// The lines up to and including the first `result`, which ends the first turn.
fn first_turn(lines: &[Recorded]) -> &[Recorded] {
    let end = lines
        .iter()
        .position(|line| line.is_out("result"))
        .expect("the transcript has a result");
    &lines[..=end]
}

#[test]
fn headless_turn() {
    let lines = transcript("mock-01-oneshot-multiturn");
    let ours = SubmissionId::from_random_bytes([0x22; 16]);
    let replay = replay(&mut codec(MOCK_01_SESSION), first_turn(&lines), &[ours]);
    assert_eq!(
        replay.events,
        [
            CodecEvent::Ready(HarnessReport {
                permission_mode: ModeReport::Other("default".to_owned()),
                login: LoginReport::Present,
                model: None,
                effort: EffortReport::NotRequested,
                commands: Vec::new(),
            }),
            CodecEvent::Conversation {
                id: MOCK_01_SESSION.to_owned(),
                path: None,
            },
            CodecEvent::Accepted { submission: ours },
            CodecEvent::Activity(ConversationUpdate::AgentMessage {
                text: "OK".to_owned()
            }),
            CodecEvent::Persisted,
            CodecEvent::TurnEnded(TurnEnd {
                submission: None,
                outcome: Outcome::Completed,
                answer: Some("OK".to_owned()),
                structured: None,
                usage: Usage {
                    input_tokens: Some(10),
                    output_tokens: Some(5),
                    cached_input_tokens: Some(0),
                    cost_usd: Some(ONE_TURN_COST),
                },
                failure: None,
            }),
        ]
    );
    assert_eq!(
        replay.written[0],
        initialize_line(None),
        "the codec starts with the initialize request"
    );
}

#[test]
fn sent_line_is_exact() {
    let mut io = CodecIo::default();
    codec(MOCK_01_SESSION)
        .submit(
            &SubmissionId::from_random_bytes([0x11; 16]),
            "/context",
            &mut io,
        )
        .expect("a prompt can be written");
    let lines: Vec<String> = io
        .take_lines()
        .into_iter()
        .map(|line| String::from_utf8(line).expect("UTF-8"))
        .collect();
    assert_eq!(
        lines,
        [
            r#"{"type":"user","message":{"role":"user","content":"/context"},"parent_tool_use_id":null,"uuid":"11111111-1111-4111-9111-111111111111","client_composed":true}"#
        ]
    );
}

#[test]
fn lifecycle_accepts_by_uuid() {
    let lines = transcript("queue-01-replay-uuid");
    let ours = submission(QUEUE_01_PROMPT);
    let queued = find_out(&lines, |message| {
        message["type"] == "command_lifecycle" && message["state"] == "queued"
    });
    let foreign = edited(&queued, |message| {
        message["command_uuid"] = json!(FOREIGN_PROMPT);
    });
    let mut codec = submitted(QUEUE_01_SESSION, &ours);
    let events = receive(&mut codec, &foreign);
    assert!(
        events.is_empty(),
        "another prompt's lifecycle is not ours: {events:?}"
    );
    let rest = replay(&mut codec, &lines, &[]);
    let accepted = CodecEvent::Accepted { submission: ours };
    assert_eq!(
        rest.events.first(),
        Some(&accepted),
        "accepted at the first lifecycle frame, before system/init"
    );
    assert_eq!(
        rest.events
            .iter()
            .filter(|event| **event == accepted)
            .count(),
        1,
        "accepted once: {:?}",
        rest.events
    );
}

#[test]
fn results_are_correlated() {
    let lines = transcript("queue-01-replay-uuid");
    let ours = submission(QUEUE_01_PROMPT);
    let result = find_out(&lines, |message| message["type"] == "result");

    let foreign = edited(&result, |message| {
        message["user_message_uuid"] = json!(FOREIGN_PROMPT);
        message["user_message_uuids"] = json!([FOREIGN_PROMPT]);
    });
    let mut waiting = submitted(QUEUE_01_SESSION, &ours);
    let events = receive(&mut waiting, &foreign);
    assert!(
        turn_ends(&events).is_empty(),
        "another turn's result is not ours: {events:?}"
    );
    let events = receive(&mut waiting, &result);
    let ends: Vec<_> = turn_ends(&events)
        .iter()
        .map(|end| end.submission)
        .collect();
    assert_eq!(ends, [Some(ours)], "our result, named by user_message_uuid");

    let rows = [
        (
            "ours only in user_message_uuids",
            edited(&result, |message| {
                message["user_message_uuid"] = json!(FOREIGN_PROMPT);
                message["user_message_uuids"] = json!([FOREIGN_PROMPT, QUEUE_01_PROMPT]);
            }),
            Some(ours),
        ),
        (
            "neither field, after our prompt",
            edited(&result, |message| {
                let fields = message.as_object_mut().expect("an object");
                fields.remove("user_message_uuid");
                fields.remove("user_message_uuids");
            }),
            None,
        ),
    ];
    for (name, line, want) in rows {
        let events = receive(&mut submitted(QUEUE_01_SESSION, &ours), &line);
        let ends: Vec<_> = turn_ends(&events)
            .iter()
            .map(|end| end.submission)
            .collect();
        assert_eq!(ends, [want], "{name}");
    }

    // Two more prompts arrived during the first turn of queue-02; only the first is ours.
    let lines = transcript("queue-02-message-during-turn");
    let first = submission("5a5a5a5a-0000-4000-8000-000000000002");
    let replay = replay(
        &mut codec("75c9fdd8-81ea-4a0c-ae1b-5ca631eb03a4"),
        &lines,
        &[first],
    );
    let ends = replay.turn_ends();
    let counted = "0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 ";
    assert_eq!(ends.len(), 1, "the later results are not ours: {ends:?}");
    assert_eq!(ends[0].submission, Some(first));
    assert_eq!(ends[0].answer.as_deref(), Some(counted));

    // The same, with the two later prompts given as messages of ours: each is accepted when it is
    // queued, and each owns the turn its result names. queue-02 was recorded without
    // `initialize`, so the replay starts with 2.1.327's, which makes the codec ready.
    let ready = &transcript_of("2.1.327", "message-next-turn")[..2];
    let lines: Vec<Recorded> = ready.iter().chain(&lines).cloned().collect();
    let second = submission("5a5a5a5a-0000-4000-8000-000000000003");
    let third = submission("5a5a5a5a-0000-4000-8000-000000000004");
    let replay = replay_steering(
        &mut codec("75c9fdd8-81ea-4a0c-ae1b-5ca631eb03a4"),
        &lines,
        &[first, second, third],
        &[second, third],
    );
    let ends: Vec<_> = replay
        .turn_ends()
        .iter()
        .map(|end| end.submission)
        .collect();
    assert_eq!(
        ends,
        [Some(first), Some(second), Some(third)],
        "each turn's owner"
    );
    let accepted: Vec<_> = replay
        .events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::Accepted { submission } => Some(*submission),
            _ => None,
        })
        .collect();
    assert_eq!(accepted, [first, second, third], "each accepted once");
}

/// A `TodoWrite` call is the agent's plan, and its result belongs to no reported tool call.
#[test]
fn plans_are_activity() {
    let lines = transcript("perm-02-prompts-none");
    let tool_use = find_out(&lines, |message| {
        message["type"] == "assistant" && message["message"]["content"][0]["type"] == "tool_use"
    });
    let tool_result = find_out(&lines, |message| {
        message["type"] == "user" && message["message"]["content"][0]["type"] == "tool_result"
    });
    let plan = edited(&tool_use, |message| {
        message["message"]["content"][0]["name"] = json!("TodoWrite");
        message["message"]["content"][0]["input"] = json!({"todos": [
            {"content": "Read the code", "status": "completed", "activeForm": "Reading the code"},
            {"content": "Fix the bug", "status": "in_progress", "activeForm": "Fixing the bug"},
        ]});
    });
    let mut planning = codec(PERM_02_SESSION);
    assert_eq!(
        receive(&mut planning, &plan),
        [CodecEvent::Activity(ConversationUpdate::Plan {
            entries: vec![
                PlanEntry {
                    content: "Read the code".to_owned(),
                    priority: PlanPriority::Medium,
                    status: PlanStatus::Completed,
                },
                PlanEntry {
                    content: "Fix the bug".to_owned(),
                    priority: PlanPriority::Medium,
                    status: PlanStatus::InProgress,
                },
            ],
        })]
    );
    let events = receive(&mut planning, &tool_result);
    assert!(events.is_empty(), "the plan's result: {events:?}");
}

#[test]
fn usage_counts_the_cache() {
    let lines = transcript("queue-01-replay-uuid");
    let ours = submission(QUEUE_01_PROMPT);
    let result = edited(
        &find_out(&lines, |message| message["type"] == "result"),
        |message| {
            message["usage"]["input_tokens"] = json!(3);
            message["usage"]["cache_creation_input_tokens"] = json!(5);
            message["usage"]["cache_read_input_tokens"] = json!(7);
            message["usage"]["output_tokens"] = json!(2);
        },
    );
    let events = receive(&mut submitted(QUEUE_01_SESSION, &ours), &result);
    let usage: Vec<_> = turn_ends(&events).iter().map(|end| end.usage).collect();
    assert_eq!(
        usage,
        [Usage {
            input_tokens: Some(15),
            output_tokens: Some(2),
            cached_input_tokens: Some(7),
            cost_usd: Some(ONE_TURN_COST),
        }],
        "input counts the tokens written to and read from the cache"
    );
}

/// Claude Code reports the conversation's cost so far at the end of each turn, counting from the
/// cost it restored when it resumed the conversation, so each turn reports its own part.
#[test]
fn a_turn_reports_its_own_cost() {
    let lines = transcript("queue-01-replay-uuid");
    let ours = submission(QUEUE_01_PROMPT);
    let result = find_out(&lines, |message| message["type"] == "result");
    let first = edited(&result, |message| message["total_cost_usd"] = json!(0.5));
    let second = edited(&result, |message| message["total_cost_usd"] = json!(0.75));
    let rows = [
        ("a new conversation", 0.0, [Some(0.5), Some(0.25)]),
        ("a resumed conversation", 0.375, [Some(0.125), Some(0.25)]),
    ];
    for (name, restored_cost, want) in rows {
        let mut codec = ClaudeCodec::new(CodecConfig {
            restored_cost,
            ..CodecConfig::new(QUEUE_01_SESSION.to_owned())
        });
        let mut costs = Vec::new();
        for line in [&first, &second] {
            codec
                .submit(&ours, "Reply OK", &mut CodecIo::default())
                .expect("a prompt can be written");
            let events = receive(&mut codec, line);
            costs.extend(turn_ends(&events).iter().map(|end| end.usage.cost_usd));
        }
        assert_eq!(costs, want, "{name}: each turn's own part");
    }
}

#[test]
fn interrupted_turns() {
    let ours = SubmissionId::from_random_bytes([0x33; 16]);
    let rows = [
        (
            "mock-03-pending-permission-then-interrupt",
            "08bb7034-c71f-4d5d-a58e-ac2983ff3bc8",
            Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cached_input_tokens: Some(0),
                cost_usd: Some(ONE_TURN_COST),
            },
        ),
        (
            "mock-06-streaming-then-interrupt",
            "4693a600-5ab7-4939-af9f-87dfb96f58fe",
            Usage {
                input_tokens: Some(0),
                output_tokens: Some(0),
                cached_input_tokens: Some(0),
                cost_usd: Some(0.0),
            },
        ),
    ];
    for (name, session, usage) in rows {
        let lines = transcript(name);
        let replay = replay(&mut codec(session), first_turn(&lines), &[ours]);
        assert_eq!(
            replay.written.last(),
            Some(
                &json!({"type": "control_request", "request_id": "pandra-2", "request": {"subtype": "interrupt"}})
            ),
            "{name}"
        );
        assert_eq!(
            replay.turn_ends(),
            [&TurnEnd {
                submission: None,
                outcome: Outcome::Interrupted,
                answer: None,
                structured: None,
                usage,
                failure: None,
            }],
            "{name}"
        );
    }

    // The permission request that was pending in mock-03 is withdrawn by the interrupt.
    let lines = transcript("mock-03-pending-permission-then-interrupt");
    let replay = replay(
        &mut codec("08bb7034-c71f-4d5d-a58e-ac2983ff3bc8"),
        first_turn(&lines),
        &[ours],
    );
    let id = RequestId::new("45d8ac64-aa52-4d48-8260-0425a7d7559d".to_owned());
    let requests: Vec<_> = replay
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                CodecEvent::Request { .. } | CodecEvent::RequestWithdrawn { .. }
            )
        })
        .collect();
    assert_eq!(
        requests,
        [
            &CodecEvent::Request {
                id: id.clone(),
                request: HarnessRequest::Permission {
                    tool: "Bash".to_owned(),
                    title: "Bash: touch probe-marker.txt".to_owned(),
                    input: Some(
                        json!({"command": "touch probe-marker.txt", "description": "Create marker file"})
                    ),
                    call: Some("toolu_b52a69392e3b4c03b0ac".to_owned()),
                    session_scope: true,
                },
            },
            &CodecEvent::RequestWithdrawn { id },
        ]
    );
}

#[test]
fn failed_turns_carry_text() {
    let ours = SubmissionId::from_random_bytes([0x44; 16]);
    let rows = [
        (
            "err-08-model-404",
            "c52aafa5-2366-4fca-aaa8-2359a0c80d6b",
            FailureKind::ModelNotFound,
            "There's an issue with the selected model (claude-nonexistent-9). It may not exist or you may not have access to it. Run --model to pick a different model.",
        ),
        (
            "err-09-no-credentials",
            "750aa44e-2727-4cec-8ea2-de0c3d9d6dbb",
            FailureKind::NotLoggedIn,
            "Not logged in \u{b7} Please run /login",
        ),
    ];
    for (name, session, kind, message) in rows {
        let replay = replay(&mut codec(session), &transcript(name), &[ours]);
        let ends = replay.turn_ends();
        assert_eq!(ends.len(), 1, "{name}: {ends:?}");
        assert_eq!(ends[0].outcome, Outcome::Failed, "{name}");
        assert_eq!(ends[0].answer, None, "{name}: the failure is not an answer");
        assert_eq!(
            ends[0].failure,
            Some(HarnessFailure {
                kind,
                message: message.to_owned(),
            }),
            "{name}"
        );
    }
}

#[test]
fn authentication_retries_are_reported() {
    let session = "fd9ee4c7-5714-438f-a084-ae567c24c870";
    let lines = transcript("err-07-api-401");
    let ours = SubmissionId::from_random_bytes([0x55; 16]);
    let replay = replay(&mut codec(session), &lines, &[ours]);
    let mut want = vec![
        CodecEvent::Conversation {
            id: session.to_owned(),
            path: None,
        },
        CodecEvent::Accepted { submission: ours },
    ];
    want.extend(iter::repeat_n(
        CodecEvent::Retrying {
            cause: RetryCause::Authentication,
        },
        7,
    ));
    assert_eq!(
        replay.events, want,
        "reported from the first system/api_retry on"
    );

    let retry = find_out(&lines, |message| message["subtype"] == "api_retry");
    let rate_limited = edited(&retry, |message| {
        message["error_status"] = json!(429);
        message["error"] = json!("rate_limit");
    });
    assert_eq!(
        receive(&mut codec(session), &rate_limited),
        [CodecEvent::Retrying {
            cause: RetryCause::Other
        }]
    );
}

/// A structured answer arrives in the `result`; one that never matched the schema fails the turn
/// as a structured-output failure, with Claude Code's text.
#[test]
fn structured_answers() {
    let ours = SubmissionId::from_random_bytes([0xbb; 16]);
    let completed = replay(
        &mut codec("d962608b-10a1-4d6f-9325-f06d628adec7"),
        &transcript("real-05-json-schema"),
        &[ours],
    );
    let ends = completed.turn_ends();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].outcome, Outcome::Completed);
    assert_eq!(
        ends[0].structured,
        Some(json!({"color": "blue", "count": 4}))
    );
    assert_eq!(
        ends[0].answer.as_deref(),
        Some(r#"{"color":"blue","count":4}"#),
        "the answer text is the structured value as Claude Code wrote it"
    );

    let failed = replay(
        &mut codec("84826dc7-8f8b-4328-9b0a-82ee15ef9a56"),
        &transcript("schema-kw-02-minimum"),
        &[ours],
    );
    let ends = failed.turn_ends();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].outcome, Outcome::Failed);
    assert_eq!(ends[0].structured, None);
    assert_eq!(
        ends[0].failure,
        Some(HarnessFailure {
            kind: FailureKind::StructuredOutput,
            message: "Failed to provide valid structured output after 5 attempts \u{2014} last StructuredOutput error: Output does not match required schema: /n: must be >= 5".to_owned(),
        })
    );
}

/// What a replay of `structured-output-refused` shows of each event: the background work, and the
/// outcome and structured answer each turn ended with.
#[derive(Debug, PartialEq)]
enum Refused {
    Work(BackgroundTasks, bool),
    Turn(Outcome, Option<Value>),
    FollowUp(Outcome, Option<Value>),
}

/// Claude Code 2.1.337's `hook_callback` for a `StructuredOutput` call made while the agent's
/// background command ran, recorded: the codec denies it, the prompt's turn completes in text with
/// no structured answer while the command holds, though its `result` lists the refused call in
/// `permission_denials`, and once the list empties, the turn Claude Code
/// takes for the command's notification gives the answer, whose callback the codec allows.
#[test]
fn a_refused_answer_ends_the_turn_without_one() {
    let lines = transcript_of("2.1.337", "structured-output-refused");
    let schema = json!({
        "type": "object",
        "properties": {
            "status": {"type": "string", "enum": ["done", "blocked"]},
            "word": {"type": "string"},
        },
        "required": ["status", "word"],
    });
    let mut codec = codec_with("11111111-2222-4333-8444-555555555555", None, Some(schema));
    let mut io = CodecIo::default();
    codec
        .submit(
            &submission("11111111-1111-4111-8111-111111111111"),
            "Build",
            &mut io,
        )
        .expect("a prompt can be written");
    io.take_lines();

    let mut written: Vec<Value> = Vec::new();
    let mut seen = Vec::new();
    for line in lines.iter().filter(|line| line.dir == Dir::Out) {
        codec
            .receive(line.text.as_bytes(), &mut io)
            .unwrap_or_else(|error| panic!("{error}: {}", line.text));
        written.extend(
            io.take_lines()
                .iter()
                .map(|line| serde_json::from_slice::<Value>(line).expect("the codec writes JSON")),
        );
        seen.extend(
            io.take_events()
                .into_iter()
                .filter_map(|event| match event {
                    CodecEvent::Background(work) => Some(Refused::Work(work.tasks, work.in_turn)),
                    CodecEvent::TurnEnded(end) => Some(Refused::Turn(end.outcome, end.structured)),
                    CodecEvent::FollowUpEnded(end) => {
                        Some(Refused::FollowUp(end.outcome, end.structured))
                    }
                    _ => None,
                }),
        );
    }

    assert_eq!(
        written,
        [
            json!({"type": "control_response", "response": {
                "subtype": "success",
                "request_id": "0660bc0f-dc7d-479c-bf2f-2768f9729999",
                "response": {"hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": "[Pandra] Your background work is still running, so no structured answer is due yet. If your task still needs that work, end your turn now without calling StructuredOutput: you get a turn when the work reports. If it no longer needs it, such as a server you started for a test, stop that work first. Then finish what is left of your task, and call StructuredOutput once all of it is done.",
                }},
            }}),
            json!({"type": "control_response", "response": {
                "subtype": "success",
                "request_id": "d1d98140-2730-4dae-846f-50bc106ff27c",
                "response": {},
            }}),
        ]
    );
    assert_eq!(
        seen,
        [
            Refused::Work(BackgroundTasks::Holding, false),
            Refused::Turn(Outcome::Completed, None),
            Refused::Work(BackgroundTasks::None, false),
            Refused::Work(BackgroundTasks::None, true),
            Refused::Work(BackgroundTasks::JustEnded, false),
            Refused::FollowUp(
                Outcome::Completed,
                Some(json!({"status": "done", "word": "built"}))
            ),
        ]
    );
}
