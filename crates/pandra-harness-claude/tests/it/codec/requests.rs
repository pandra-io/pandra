//! Tool calls and denials, lines that break the protocol, MCP server status, and the requests
//! Claude Code puts to the user: permissions, questions, and MCP elicitations.

use super::*;

#[test]
fn denials_are_reported_once() {
    let ours = SubmissionId::from_random_bytes([0x77; 16]);
    let lines = transcript("perm-02-prompts-none");
    let mut codec = codec(PERM_02_SESSION);
    let replay = replay(&mut codec, &lines, &[ours]);
    let denial = CodecEvent::PermissionDenied {
        tool: "Bash".to_owned(),
        call: PERM_02_CALL.to_owned(),
    };
    let denials: Vec<_> = replay
        .events
        .iter()
        .filter(|event| matches!(event, CodecEvent::PermissionDenied { .. }))
        .collect();
    assert_eq!(denials, [&denial]);

    // The turn's denials are forgotten when it ends: a later turn reports its own.
    codec
        .submit(
            &SubmissionId::from_random_bytes([0x78; 16]),
            "again",
            &mut CodecIo::default(),
        )
        .expect("a prompt can be written");
    let denied = find_out(&lines, |message| message["subtype"] == "permission_denied");
    assert_eq!(receive(&mut codec, &denied), [denial]);
}

#[test]
fn a_call_a_hook_blocked_is_no_denial() {
    // perm-02 with its call blocked by a PreToolUse hook instead, in each form Claude Code gives
    // it, while the result still lists the call among its `permission_denials`.
    type Edit = fn(&mut Value);
    let rows: [(&str, Edit); 2] = [
        (
            "the hook's error as the call's result, with no permission_denied line",
            |message| {
                if message["subtype"] == "permission_denied" {
                    *message = json!({"type": "system", "subtype": "status"});
                }
                if message["message"]["content"][0]["type"] == "tool_result" {
                    message["message"]["content"][0]["content"] = json!(
                        "PreToolUse:Bash hook error: [\"$CLAUDE_CONFIG_DIR/pandra-hooks/run/1\"]: blocked by the hook"
                    );
                }
            },
        ),
        ("a permission_denied line that a hook decided", |message| {
            if message["subtype"] == "permission_denied" {
                message["decision_reason_type"] = json!("hook");
            }
        }),
    ];
    for (name, edit) in rows {
        let lines: Vec<Recorded> = transcript("perm-02-prompts-none")
            .into_iter()
            .map(|line| match line.dir {
                Dir::Out => Recorded {
                    text: edited(&line.text, edit),
                    ..line
                },
                Dir::In => line,
            })
            .collect();
        let ours = SubmissionId::from_random_bytes([0x79; 16]);
        let replay = replay(&mut codec(PERM_02_SESSION), &lines, &[ours]);
        let denials: Vec<_> = replay
            .events
            .iter()
            .filter(|event| matches!(event, CodecEvent::PermissionDenied { .. }))
            .collect();
        assert_eq!(denials, Vec::<&CodecEvent>::new(), "{name}");
    }
}

#[test]
fn tool_calls_are_activity() {
    let ours = SubmissionId::from_random_bytes([0x88; 16]);
    let lines = transcript("perm-02-prompts-none");
    let replay = replay(&mut codec(PERM_02_SESSION), &lines, &[ours]);
    let tool_result = find_out(&lines, |message| {
        message["type"] == "user" && message["message"]["content"][0]["type"] == "tool_result"
    });
    let recorded_output = serde_json::from_str::<Value>(&tool_result).expect("JSON")["message"]
        ["content"][0]["content"]
        .clone();
    let activity: Vec<_> = replay
        .events
        .iter()
        .filter(|event| matches!(event, CodecEvent::Activity(_)))
        .collect();
    assert_eq!(
        activity,
        [
            &CodecEvent::Activity(ConversationUpdate::ToolCall {
                id: PERM_02_CALL.to_owned(),
                title: "Bash: touch probe-marker.txt".to_owned(),
                kind: ToolKind::Execute,
                status: ToolStatus::Pending,
                input: Some(
                    json!({"command": "touch probe-marker.txt", "description": "Create marker file"})
                ),
            }),
            &CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                id: PERM_02_CALL.to_owned(),
                status: ToolStatus::Failed,
                output: Some(recorded_output),
            }),
            &CodecEvent::Activity(ConversationUpdate::AgentMessage {
                text: "done".to_owned()
            }),
        ]
    );

    // A result without is_error completed (mock-03's rejection, edited).
    let rejection = find_out(
        &transcript("mock-03-pending-permission-then-interrupt"),
        |message| {
            message["type"] == "user" && message["message"]["content"][0]["type"] == "tool_result"
        },
    );
    let completed = edited(&rejection, |message| {
        let block = message["message"]["content"][0]
            .as_object_mut()
            .expect("a block");
        block.remove("is_error");
        block.insert("content".to_owned(), json!("ok"));
    });
    assert_eq!(
        receive(&mut codec(PERM_02_SESSION), &completed),
        [CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
            id: "toolu_b52a69392e3b4c03b0ac".to_owned(),
            status: ToolStatus::Completed,
            output: Some(json!("ok")),
        })]
    );
}

#[test]
fn hostile_lines() {
    let malformed = &transcript("proto-02-malformed-and-unknown")[0].text;
    let lines = transcript("mock-01-oneshot-multiturn");
    let init = find_out(&lines, |message| message["subtype"] == "init");
    let assistant = find_out(&lines, |message| message["type"] == "assistant");
    let rows = [
        ("not JSON", malformed.clone(), None),
        (
            "another conversation",
            edited(&init, |message| {
                message["session_id"] = json!("99999999-8888-4777-8666-555555555555");
            }),
            None,
        ),
        (
            "a control response to no request",
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "pandra-7", "response": {}}}).to_string(),
            Some(vec![]),
        ),
        (
            "an unknown message type",
            json!({"type": "future_message", "session_id": MOCK_01_SESSION}).to_string(),
            Some(vec![]),
        ),
        (
            "an unknown system subtype",
            json!({"type": "system", "subtype": "future_notice", "session_id": MOCK_01_SESSION}).to_string(),
            Some(vec![]),
        ),
        (
            "an unknown content block",
            edited(&assistant, |message| {
                message["message"]["content"] =
                    json!([{"type": "future_block", "data": 1}, {"type": "text", "text": "OK"}]);
            }),
            Some(vec![CodecEvent::Activity(ConversationUpdate::AgentMessage {
                text: "OK".to_owned(),
            })]),
        ),
    ];
    for (name, line, want) in rows {
        let mut codec = codec(MOCK_01_SESSION);
        let mut io = CodecIo::default();
        codec.start(&mut io);
        io.take_lines();
        let got = codec.receive(line.as_bytes(), &mut io);
        match want {
            None => assert!(got.is_err(), "{name}: a protocol error"),
            Some(want) => {
                assert_eq!(got, Ok(()), "{name}");
                assert_eq!(io.take_events(), want, "{name}");
            }
        }
        assert!(io.take_lines().is_empty(), "{name}: nothing is written");
    }

    let huge = "x".repeat(100_000);
    let line = json!({"type": "result", "subtype": "success", "is_error": huge}).to_string();
    let error = codec(MOCK_01_SESSION)
        .receive(line.as_bytes(), &mut CodecIo::default())
        .expect_err("a result whose is_error is text");
    assert!(
        error.reason.len() < 1_000,
        "the reason quotes at most a bounded part of the line: {} bytes",
        error.reason.len()
    );
}

/// `mcp-status` asks twice: while the stdio server is still starting and after Claude Code gave
/// up on it. Each answer becomes the statuses alone; the recorded `config` of each server, which
/// repeats its headers expanded, has no place in them.
#[test]
fn query_servers_sends_mcp_status_and_reduces_the_answer() {
    let lines = transcript("mcp-status");

    let replay = replay(&mut codec(MOCK_01_SESSION), &lines, &[]);

    let queries: Vec<&Value> = replay
        .written
        .iter()
        .filter(|line| line["request"]["subtype"] == "mcp_status")
        .collect();
    assert_eq!(
        queries,
        [
            &json!({"type": "control_request", "request_id": "pandra-2", "request": {"subtype": "mcp_status"}}),
            &json!({"type": "control_request", "request_id": "pandra-3", "request": {"subtype": "mcp_status"}}),
        ],
        "one request per query"
    );
    let refused = "ECONNREFUSED: Unable to connect. Is the computer able to access the url?";
    let statuses: Vec<&Vec<McpServerStatus>> = replay
        .events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::McpServers(statuses) => Some(statuses),
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [
            &vec![
                McpServerStatus {
                    name: "silent".to_owned(),
                    status: McpStatus::Pending,
                    error: None,
                },
                McpServerStatus {
                    name: "down".to_owned(),
                    status: McpStatus::Failed,
                    error: Some(refused.to_owned()),
                },
            ],
            &vec![
                McpServerStatus {
                    name: "silent".to_owned(),
                    status: McpStatus::Failed,
                    error: Some("Request timed out".to_owned()),
                },
                McpServerStatus {
                    name: "down".to_owned(),
                    status: McpStatus::Failed,
                    error: Some(refused.to_owned()),
                },
            ],
        ],
        "each answer as its servers' statuses"
    );
}

/// A status Pandra does not know keeps its text, and a long error text is cut.
#[test]
fn unknown_statuses_keep_their_text() {
    let mut codec = codec(MOCK_01_SESSION);
    let mut io = CodecIo::default();
    codec
        .query_servers(&mut io)
        .expect("the query can be written");
    let long = format!("{}{}", "a".repeat(200), "b".repeat(100));
    let status = format!("{}{}", "c".repeat(200), "d".repeat(100));
    let answer = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "pandra-1", "response": {"mcpServers": [
        {"name": "a", "status": "needs-auth"},
        {"name": "b", "status": "disabled", "error": long},
        {"name": "c", "status": status},
    ]}}});

    let events = receive(&mut codec, &answer.to_string());

    assert_eq!(
        events,
        [CodecEvent::McpServers(vec![
            McpServerStatus {
                name: "a".to_owned(),
                status: McpStatus::NeedsAuth,
                error: None,
            },
            McpServerStatus {
                name: "b".to_owned(),
                status: McpStatus::Other("disabled".to_owned()),
                error: Some(format!("{}...", "a".repeat(200))),
            },
            McpServerStatus {
                name: "c".to_owned(),
                status: McpStatus::Other(format!("{}...", "c".repeat(200))),
                error: None,
            },
        ])],
        "needs-auth known, disabled kept as text, the error and an unknown status cut at 200 bytes"
    );
}

/// An `error` reply to `mcp_status` breaks the protocol: the run cannot tell which servers
/// connected.
#[test]
fn error_subtype_is_a_protocol_error() {
    let mut codec = codec(MOCK_01_SESSION);
    codec
        .query_servers(&mut CodecIo::default())
        .expect("the query can be written");
    let answer = json!({"type": "control_response", "response": {"subtype": "error", "request_id": "pandra-1", "error": "not ready"}});

    let error = codec
        .receive(answer.to_string().as_bytes(), &mut CodecIo::default())
        .expect_err("a protocol error");

    assert_eq!(
        error.reason, "mcp_status failed: not ready",
        "Claude Code's reason"
    );
}

/// The permission request of `permission-session-suggestion` (Claude Code 2.1.322 with
/// `--permission-prompt-tool stdio`), with the request and the probe's answer as recorded.
fn session_suggestion() -> (String, Value) {
    let lines = transcript_of("2.1.322", "permission-session-suggestion");
    let request = find_out(&lines, |message| message["type"] == "control_request");
    let answer = lines
        .iter()
        .find(|line| {
            line.dir == Dir::In && line.json().is_some_and(|m| m["type"] == "control_response")
        })
        .and_then(Recorded::json)
        .expect("the probe answered");
    (request, answer)
}

/// Feeds the permission request `line` to a codec whose prompt runs, returning the codec and the
/// request it reported.
fn ask(line: &str) -> (ClaudeCodec, RequestId, HarnessRequest) {
    let mut codec = submitted(
        MOCK_01_SESSION,
        &SubmissionId::from_random_bytes([0x45; 16]),
    );
    let events = receive(&mut codec, line);
    let [CodecEvent::Request { id, request }] = events.as_slice() else {
        panic!("one request: {events:?}");
    };
    (codec, id.clone(), request.clone())
}

#[test]
fn a_session_suggestion_offers_a_session_scope() {
    let (request, recorded_answer) = session_suggestion();
    let (mut codec, id, asked) = ask(&request);
    assert_eq!(
        asked,
        HarnessRequest::Permission {
            tool: "Bash".to_owned(),
            title: "Bash: touch probe-marker.txt".to_owned(),
            input: Some(
                json!({"command": "touch probe-marker.txt", "description": "Create marker file"})
            ),
            call: Some("toolu_01PandraProbe0001".to_owned()),
            session_scope: true,
        }
    );

    let mut io = CodecIo::default();
    codec
        .answer(
            &id,
            RequestAnswer::Allow {
                scope: AllowScope::Session,
            },
            &mut io,
        )
        .expect("the request waits");

    // The probe answered with the request's rule for the call, limited to the session, as the
    // codec does: Claude Code ran the command, and ran it again in the next turn without asking.
    let written: Vec<Value> = io
        .take_lines()
        .iter()
        .map(|line| serde_json::from_slice(line).expect("JSON"))
        .collect();
    assert_eq!(written, [recorded_answer]);

    // An allow once gives no rule at all, whatever the request suggests.
    let (mut codec, id, _) = ask(&request);
    let mut io = CodecIo::default();
    codec
        .answer(
            &id,
            RequestAnswer::Allow {
                scope: AllowScope::Once,
            },
            &mut io,
        )
        .expect("the request waits");
    let [line] = io.take_lines().try_into().expect("one answer");
    let once: Value = serde_json::from_slice(&line).expect("JSON");
    let decision = &once["response"]["response"];
    assert_eq!(decision["behavior"], "allow", "{once}");
    assert!(
        decision.get("updatedPermissions").is_none(),
        "allow once remembers nothing: {once}"
    );

    // Without a rule for the call there is no session scope: the directories and the mode the
    // other suggestions name reach beyond the call.
    let no_rule = edited(&request, |message| {
        let suggestions = message["request"]["permission_suggestions"]
            .as_array_mut()
            .expect("suggestions");
        suggestions.retain(|suggestion| suggestion["type"] != "addRules");
    });
    let (_, _, asked) = ask(&no_rule);
    let HarnessRequest::Permission { session_scope, .. } = asked else {
        panic!("a permission request: {asked:?}");
    };
    assert!(
        !session_scope,
        "only a rule for the call is a session scope"
    );
}

#[test]
fn questions_become_input() {
    let (request, _) = session_suggestion();
    let question = edited(&request, |message| {
        message["request"]["tool_name"] = json!("AskUserQuestion");
        message["request"]["input"] = json!({"questions": [
            {
                "question": "Which color?",
                "header": "Color",
                "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}],
                "multiSelect": false,
            },
            {"question": "Why?", "header": "Reason", "options": [], "multiSelect": false},
        ]});
    });
    let rows = [
        (
            "answered",
            RequestAnswer::Input {
                answers: vec![
                    ("0".to_owned(), InputAnswer::Choice(vec![1])),
                    ("1".to_owned(), InputAnswer::Text("contrast".to_owned())),
                ],
            },
            json!({"behavior": "allow", "updatedInput": {
                "questions": json!(serde_json::from_str::<Value>(&question).expect("JSON")["request"]["input"]["questions"]),
                "answers": {"Which color?": "Blue", "Why?": "contrast"},
            }}),
        ),
        (
            "cancelled",
            RequestAnswer::Cancel,
            json!({"behavior": "deny", "message": "the user did not answer"}),
        ),
    ];
    for (name, answer, decision) in rows {
        let (mut codec, id, asked) = ask(&question);
        assert_eq!(
            asked,
            HarnessRequest::Input {
                questions: vec![
                    InputQuestion {
                        id: "0".to_owned(),
                        text: "Which color?".to_owned(),
                        kind: InputKind::Choice {
                            options: vec!["Red".to_owned(), "Blue".to_owned()],
                            multiple: false,
                        },
                    },
                    InputQuestion {
                        id: "1".to_owned(),
                        text: "Why?".to_owned(),
                        kind: InputKind::Text,
                    },
                ],
            },
            "{name}"
        );
        let mut io = CodecIo::default();

        codec
            .answer(&id, answer, &mut io)
            .expect("the request waits");

        let written: Vec<Value> = io
            .take_lines()
            .iter()
            .map(|line| serde_json::from_slice(line).expect("JSON"))
            .collect();
        assert_eq!(written.len(), 1, "{name}");
        assert_eq!(written[0]["response"]["response"], decision, "{name}");
    }
}

#[test]
fn an_mcp_elicitation_is_relayed_and_other_requests_are_refused() {
    let (request, _) = session_suggestion();
    let elicitation = edited(&request, |message| {
        message["request"] = json!({
            "subtype": "elicitation",
            "mcp_server_name": "notes",
            "message": "Which notebook?",
            "mode": "form",
            "requested_schema": {"type": "object", "properties": {}},
        });
    });
    let (mut codec, id, asked) = ask(&elicitation);
    assert_eq!(
        asked,
        HarnessRequest::Elicitation {
            message: "Which notebook?".to_owned(),
            schema: Some(json!({"type": "object", "properties": {}})),
        }
    );
    let mut io = CodecIo::default();
    codec
        .answer(
            &id,
            RequestAnswer::Elicitation(ElicitationAnswer::Decline),
            &mut io,
        )
        .expect("the request waits");
    let [line] = io.take_lines().try_into().expect("one answer");
    let answer: Value = serde_json::from_slice(&line).expect("JSON");
    assert_eq!(
        answer["response"],
        json!({"subtype": "success", "request_id": id.as_str(), "response": {"action": "decline"}})
    );

    // A request Pandra does not take is answered at once, so Claude Code does not wait for it.
    let other = edited(&request, |message| {
        message["request"] = json!({"subtype": "request_user_dialog", "dialog": "pick"});
    });
    let mut codec = submitted(
        MOCK_01_SESSION,
        &SubmissionId::from_random_bytes([0x45; 16]),
    );
    let mut io = CodecIo::default();
    codec
        .receive(other.as_bytes(), &mut io)
        .expect("not a protocol error");
    assert!(io.take_events().is_empty(), "nothing to relay");
    let [line] = io.take_lines().try_into().expect("one answer");
    let answer: Value = serde_json::from_slice(&line).expect("JSON");
    assert_eq!(answer["response"]["subtype"], "error", "{answer}");
}

/// While a task of the main conversation is listed, a subagent or a command that no subagent
/// started, the codec answers the `StructuredOutput` hook callback with a denial; with only a
/// subagent's command or nothing listed, it lets the call run.
#[test]
fn a_structured_answer_is_refused_while_the_main_conversation_s_work_is_listed() {
    let deny = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": "[Pandra] Your background work is still running, so no structured answer is due yet. If your task still needs that work, end your turn now without calling StructuredOutput: you get a turn when the work reports. If it no longer needs it, such as a server you started for a test, stop that work first. Then finish what is left of your task, and call StructuredOutput once all of it is done.",
    }});
    let callback = json!({
        "type": "control_request",
        "request_id": "hook-1",
        "request": {
            "subtype": "hook_callback",
            "callback_id": "pandra-structured-output",
            "input": {
                "session_id": MOCK_01_SESSION,
                "hook_event_name": "PreToolUse",
                "tool_name": "StructuredOutput",
                "tool_input": {"word": "EARLY"},
                "tool_use_id": "toolu_1",
            },
            "tool_use_id": "toolu_1",
        },
    })
    .to_string();
    for (name, tasks, response) in [
        (
            "a main subagent",
            json!([{"task_id": "a1", "task_type": "local_agent"}]),
            deny.clone(),
        ),
        (
            "a main command",
            json!([{"task_id": "b1", "task_type": "local_bash"}]),
            deny,
        ),
        (
            "only a subagent's command",
            json!([{"task_id": "b2", "task_type": "local_bash", "parent_task_id": "a1"}]),
            json!({}),
        ),
        ("nothing", json!([]), json!({})),
    ] {
        let mut codec = codec_with(MOCK_01_SESSION, None, Some(json!({"type": "object"})));
        codec
            .submit(
                &SubmissionId::from_random_bytes([0x46; 16]),
                "Reply OK",
                &mut CodecIo::default(),
            )
            .expect("a prompt can be written");
        let list = json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks});
        receive(&mut codec, &list.to_string());

        let mut io = CodecIo::default();
        codec
            .receive(callback.as_bytes(), &mut io)
            .expect("not a protocol error");

        let lines: Vec<Value> = io
            .take_lines()
            .iter()
            .map(|line| serde_json::from_slice(line).expect("JSON"))
            .collect();
        assert_eq!(
            lines,
            [json!({"type": "control_response", "response": {
                "subtype": "success",
                "request_id": "hook-1",
                "response": response,
            }})],
            "{name}"
        );
    }
}

/// The kind and title of a tool call by tool name: a title names the tool's main argument, and a
/// tool whose argument the adapter does not know, such as an MCP server's, has its name alone.
#[test]
fn tool_calls_are_titled_by_their_main_argument() {
    let lines = transcript("perm-02-prompts-none");
    let tool_use = find_out(&lines, |message| {
        message["type"] == "assistant" && message["message"]["content"][0]["type"] == "tool_use"
    });
    let rows = [
        (
            "Read",
            json!({"file_path": "src/auth.rs"}),
            ToolKind::Read,
            "Read: src/auth.rs",
        ),
        (
            "Write",
            json!({"file_path": "a.txt", "content": "x"}),
            ToolKind::Edit,
            "Write: a.txt",
        ),
        (
            "Glob",
            json!({"pattern": "**/*.rs"}),
            ToolKind::Search,
            "Glob: **/*.rs",
        ),
        (
            "WebSearch",
            json!({"query": "rust"}),
            ToolKind::Fetch,
            "WebSearch: rust",
        ),
        (
            "Task",
            json!({"description": "Find the bug", "prompt": "p"}),
            ToolKind::Other,
            "Task: Find the bug",
        ),
        (
            "Edit",
            json!({"file_path": "b.rs", "old_string": "x", "new_string": "y"}),
            ToolKind::Edit,
            "Edit: b.rs",
        ),
        (
            "MultiEdit",
            json!({"file_path": "c.rs", "edits": []}),
            ToolKind::Edit,
            "MultiEdit: c.rs",
        ),
        (
            "NotebookEdit",
            json!({"notebook_path": "n.ipynb", "new_source": "x"}),
            ToolKind::Edit,
            "NotebookEdit: n.ipynb",
        ),
        (
            "Grep",
            json!({"pattern": "fn main"}),
            ToolKind::Search,
            "Grep: fn main",
        ),
        (
            "WebFetch",
            json!({"url": "https://example.com", "prompt": "p"}),
            ToolKind::Fetch,
            "WebFetch: https://example.com",
        ),
        (
            "Agent",
            json!({"description": "Check the docs", "prompt": "p"}),
            ToolKind::Other,
            "Agent: Check the docs",
        ),
        (
            "Skill",
            json!({"skill": "pdf"}),
            ToolKind::Other,
            "Skill: pdf",
        ),
        (
            "mcp__github__get_issue",
            json!({"issue_number": 1}),
            ToolKind::Other,
            "mcp__github__get_issue",
        ),
        ("Read", json!({"file_path": 7}), ToolKind::Read, "Read"),
    ];
    for (name, input, kind, want) in rows {
        let line = edited(&tool_use, |message| {
            message["message"]["content"][0]["name"] = json!(name);
            message["message"]["content"][0]["input"] = input.clone();
        });
        let events = receive(&mut codec(PERM_02_SESSION), &line);
        assert!(
            matches!(
                events.as_slice(),
                [CodecEvent::Activity(ConversationUpdate::ToolCall { kind: got, title, .. })]
                    if *got == kind && title == want
            ),
            "{name}: {events:?}"
        );
    }
}
