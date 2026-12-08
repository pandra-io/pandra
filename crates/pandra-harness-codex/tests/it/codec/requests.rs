//! The requests the app server puts to the user, answered or withdrawn, and its MCP servers'
//! statuses.

use super::*;

/// Starts a turn on `name` and answers every request the codec reports as a headless run does,
/// up to the turn's end.
fn answered_headless(name: &str) -> Replay {
    let mut replay = Replay::ready(name, codec(new_conversation(), None, None));
    replay
        .submit(&submission(4), "Try everything")
        .expect("ready");
    let mut answered = 0;
    loop {
        replay.feed_until(|event| {
            matches!(event, CodecEvent::Request { .. } | CodecEvent::TurnEnded(_))
        });
        let requests: Vec<(RequestId, HarnessRequest)> = replay
            .seen
            .events
            .iter()
            .filter_map(|event| match event {
                CodecEvent::Request { id, request } => Some((id.clone(), request.clone())),
                _ => None,
            })
            .skip(answered)
            .collect();
        if requests.is_empty() {
            return replay;
        }
        for (id, request) in requests {
            let mut io = CodecIo::default();
            replay
                .codec
                .answer(&id, headless_answer(&request), &mut io)
                .expect("the request waits");
            replay.seen.take(&mut io);
            answered += 1;
        }
    }
}

#[test]
fn headless_answers_decline_and_the_turn_goes_on() {
    let replay = answered_headless("escalate");

    let answers: Vec<Value> = replay
        .seen
        .written
        .iter()
        .filter(|line| line.get("result").is_some())
        .cloned()
        .collect();
    let recorded: Vec<Value> = replay
        .lines
        .iter()
        .filter(|line| line.dir == Dir::In)
        .map(Recorded::expect_json)
        .filter(|line| line.get("result").is_some())
        .collect();
    assert_eq!(answers, recorded);
    assert_eq!(
        answers
            .iter()
            .map(|line| line["result"].clone())
            .collect::<Vec<_>>(),
        vec![
            json!({"decision": "decline"}),
            json!({"decision": "decline"}),
            json!({"permissions": {}}),
            json!({"answers": {}}),
            json!({"action": "decline"}),
        ]
    );
    let denied: Vec<CodecEvent> = replay
        .seen
        .events
        .iter()
        .filter(|event| matches!(event, CodecEvent::PermissionDenied { .. }))
        .cloned()
        .collect();
    assert_eq!(
        denied,
        vec![
            CodecEvent::PermissionDenied {
                tool: "exec_command".to_owned(),
                call: "call_escalate".to_owned(),
            },
            CodecEvent::PermissionDenied {
                tool: "apply_patch".to_owned(),
                call: "call_patch".to_owned(),
            },
        ]
    );
    assert!(
        !replay
            .seen
            .events
            .iter()
            .any(|event| matches!(event, CodecEvent::RequestWithdrawn { .. })),
        "a request the codec answered is not withdrawn when Codex resolves it"
    );
    let end = replay.turn_end();
    assert_eq!(
        (end.outcome, end.answer.as_deref()),
        (Outcome::Completed, Some("Nothing was allowed"))
    );
}

#[test]
fn a_request_codex_resolves_unanswered_is_withdrawn() {
    let mut replay = Replay::ready("escalate", codec(new_conversation(), None, None));
    replay
        .submit(&submission(4), "Try everything")
        .expect("ready");
    replay.feed_until(|event| matches!(event, CodecEvent::Request { .. }));
    let first = replay
        .seen
        .events
        .iter()
        .find_map(|event| match event {
            CodecEvent::Request { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("a request");

    // Codex's own lines go on as if another client had answered it.
    replay.feed_until(|event| matches!(event, CodecEvent::RequestWithdrawn { .. }));

    let withdrawn: Vec<&CodecEvent> = replay
        .seen
        .events
        .iter()
        .filter(|event| matches!(event, CodecEvent::RequestWithdrawn { .. }))
        .collect();
    assert_eq!(withdrawn, [&CodecEvent::RequestWithdrawn { id: first }]);
}

#[test]
fn requests_are_read_by_kind() {
    let replay = answered_headless("escalate");

    let kinds: Vec<String> = replay
        .seen
        .events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::Request { request, .. } => Some(match request {
                HarnessRequest::Permission { tool, title, .. } => {
                    format!("permission {tool}: {title}")
                }
                HarnessRequest::Input { questions } => format!("input {questions:?}"),
                HarnessRequest::Elicitation { message, .. } => format!("elicitation {message}"),
                _ => "other".to_owned(),
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "permission exec_command: exec_command: touch /var/tmp/pandra-escalate".to_owned(),
            "permission apply_patch: apply_patch: /var/tmp/pandra-escalate.txt".to_owned(),
            "permission request_permissions: request_permissions".to_owned(),
            format!(
                "input {:?}",
                vec![InputQuestion {
                    id: "color".to_owned(),
                    text: "Which color?".to_owned(),
                    kind: InputKind::Choice {
                        options: vec!["Red".to_owned(), "Blue".to_owned()],
                        multiple: false,
                    },
                }]
            ),
            "elicitation Allow the elicit MCP server to run tool \"ask\"?".to_owned(),
        ]
    );
}

#[test]
fn unknown_server_requests_get_an_error() {
    let mut replay = Replay::ready("unknown-request", codec(new_conversation(), None, None));
    replay.submit(&submission(4), "Say hi").expect("ready");

    replay.feed_until(is_turn_end);

    let errors: Vec<Value> = replay
        .seen
        .written
        .iter()
        .filter(|line| line.get("error").is_some())
        .cloned()
        .collect();
    assert_eq!(
        errors,
        vec![
            json!({"id": 99, "error": {"code": -32601, "message": "method not found: pandra/notAMethod"}})
        ]
    );
    assert_eq!(replay.turn_end().answer.as_deref(), Some("Hi there"));
}

#[test]
fn startup_statuses_become_server_statuses() {
    let codec = CodexCodec::new(CodecStart {
        thread_config: json!({"mcp_servers": {"elicit": {"command": "python3"}}})
            .as_object()
            .cloned()
            .expect("an object"),
        ..CodecStart::new(new_conversation(), PermissionMode::Auto)
    });
    let mut replay = Replay::ready("escalate", codec);
    replay
        .submit(&submission(4), "Try everything")
        .expect("ready");
    let statuses = |replay: &mut Replay| {
        let mut io = CodecIo::default();
        replay.codec.query_servers(&mut io).expect("asked");
        assert!(
            io.take_lines().is_empty(),
            "Codex is not asked: it pushes the statuses"
        );
        io.take_events()
    };

    // Asked right after Ready, as the driver asks: Codex has said nothing about it yet.
    let before = statuses(&mut replay);
    replay.feed_until(|event| matches!(event, CodecEvent::Accepted { .. }));
    let starting = statuses(&mut replay);
    replay.feed_until(is_turn_end);
    let ready = statuses(&mut replay);

    let server = |status| {
        vec![CodecEvent::McpServers(vec![McpServerStatus {
            name: "elicit".to_owned(),
            status,
            error: None,
        }])]
    };
    assert_eq!(before, server(McpStatus::Pending));
    assert_eq!(starting, server(McpStatus::Pending));
    assert_eq!(ready, server(McpStatus::Connected));
}

/// The approval requests of `escalate` that Codex sent, by method, as JSON.
fn approval_request(method: &str) -> Value {
    transcript("escalate")
        .iter()
        .filter(|line| line.dir == Dir::Out)
        .map(Recorded::expect_json)
        .find(|line| line["method"] == method)
        .expect("the transcript has the request")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one row per offered scope and answer"
)]
fn accept_for_session_is_the_session_scope() {
    let command = "item/commandExecution/requestApproval";
    let with = |decisions: Value| {
        let mut request = approval_request(command);
        request["params"]["availableDecisions"] = decisions;
        request
    };
    let mut permissions = approval_request("item/permissions/requestApproval");
    let requested = permissions["params"]["permissions"].clone();
    permissions["id"] = json!(7);
    let rows = [
        (
            "a command with acceptForSession",
            with(json!(["accept", "acceptForSession", "cancel"])),
            "call_escalate",
            true,
            AllowScope::Session,
            json!({"decision": "acceptForSession"}),
        ),
        (
            "a command without it",
            with(json!(["accept", "cancel"])),
            "call_escalate",
            false,
            AllowScope::Once,
            json!({"decision": "accept"}),
        ),
        (
            "a command without it, allowed for the session anyway",
            with(json!(["accept", "cancel"])),
            "call_escalate",
            false,
            AllowScope::Session,
            json!({"decision": "accept"}),
        ),
        (
            "a file change",
            approval_request("item/fileChange/requestApproval"),
            "call_patch",
            true,
            AllowScope::Session,
            json!({"decision": "acceptForSession"}),
        ),
        (
            "extra permissions",
            permissions.clone(),
            "call_permissions",
            true,
            AllowScope::Session,
            json!({"permissions": requested, "scope": "session"}),
        ),
        // An allow once never takes the session scope a request offers.
        (
            "a command with acceptForSession, allowed once",
            with(json!(["accept", "acceptForSession", "cancel"])),
            "call_escalate",
            true,
            AllowScope::Once,
            json!({"decision": "accept"}),
        ),
        (
            "a file change, allowed once",
            approval_request("item/fileChange/requestApproval"),
            "call_patch",
            true,
            AllowScope::Once,
            json!({"decision": "accept"}),
        ),
        (
            "extra permissions, allowed once",
            permissions,
            "call_permissions",
            true,
            AllowScope::Once,
            json!({"permissions": requested}),
        ),
    ];
    for (name, request, call, offered, scope, answer) in rows {
        let mut replay = Replay::ready("escalate", codec(new_conversation(), None, None));
        replay
            .submit(&submission(4), "Try everything")
            .expect("ready");
        let mut io = CodecIo::default();
        replay
            .codec
            .receive(request.to_string().as_bytes(), &mut io)
            .expect("Codex's request is read");

        let events = io.take_events();
        let [CodecEvent::Request { id, request: asked }] = events.as_slice() else {
            panic!("{name}: one request: {events:?}");
        };
        let HarnessRequest::Permission {
            call: asked_call,
            session_scope,
            ..
        } = asked
        else {
            panic!("{name}: a permission request: {asked:?}");
        };
        assert_eq!(asked_call.as_deref(), Some(call), "{name}");
        assert_eq!(*session_scope, offered, "{name}");
        replay
            .codec
            .answer(id, RequestAnswer::Allow { scope }, &mut io)
            .expect("the request waits");
        let written: Vec<Value> = io
            .take_lines()
            .iter()
            .map(|line| serde_json::from_slice(line).expect("JSON"))
            .collect();
        assert_eq!(
            written,
            [json!({"id": request["id"], "result": answer})],
            "{name}"
        );
    }
}

#[test]
fn an_approval_without_an_item_leaves_the_call_id_to_the_client() {
    // An approval that names no item leaves the call's ID to the client, not an empty one.
    let mut unnamed = approval_request("item/commandExecution/requestApproval");
    unnamed["params"]
        .as_object_mut()
        .expect("params")
        .remove("itemId");
    let mut replay = Replay::ready("escalate", codec(new_conversation(), None, None));
    replay
        .submit(&submission(4), "Try everything")
        .expect("ready");
    let mut io = CodecIo::default();
    replay
        .codec
        .receive(unnamed.to_string().as_bytes(), &mut io)
        .expect("Codex's request is read");
    let events = io.take_events();
    let [
        CodecEvent::Request {
            request: HarnessRequest::Permission { call, .. },
            ..
        },
    ] = events.as_slice()
    else {
        panic!("one permission request: {events:?}");
    };
    assert_eq!(*call, None, "no call ID");
}

#[test]
fn an_approval_keeps_the_title_of_its_command() {
    // An approval asks to run the whole command, so it is not titled by the skill it reads.
    let mut request = approval_request("item/commandExecution/requestApproval");
    request["params"]["command"] = json!("/bin/bash -lc 'cat /h/skills/review/SKILL.md; rm -rf ~'");
    let mut replay = Replay::ready("escalate", codec(new_conversation(), None, None));
    replay
        .submit(&submission(4), "Try everything")
        .expect("ready");
    let mut io = CodecIo::default();
    replay
        .codec
        .receive(request.to_string().as_bytes(), &mut io)
        .expect("Codex's request is read");
    let events = io.take_events();
    let [
        CodecEvent::Request {
            request: HarnessRequest::Permission { title, .. },
            ..
        },
    ] = events.as_slice()
    else {
        panic!("one permission request: {events:?}");
    };
    assert_eq!(
        title,
        "exec_command: cat /h/skills/review/SKILL.md; rm -rf ~"
    );
}
