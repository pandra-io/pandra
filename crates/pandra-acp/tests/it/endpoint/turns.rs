//! A prompt's turn: its answer, tool calls and plans, a second prompt, cancel, and the requests
//! the harness puts to the client: permissions, and questions as forms.

use super::*;

/// A `can_use_tool` request for `tool` with `input`, which suggests a rule for the tool (Claude
/// Code addresses it to a settings file; the session option takes it for the session).
fn tool_request(tool: &str, input: &Value) -> Step {
    suggested_request(
        tool,
        input,
        &json!([
            {"type": "addRules", "rules": [{"toolName": tool}], "behavior": "allow", "destination": "localSettings"},
        ]),
    )
}

/// A `can_use_tool` request for `tool` with `input` and the permission suggestions `suggestions`.
fn suggested_request(tool: &str, input: &Value, suggestions: &Value) -> Step {
    Step::Emit(json!({
        "type": "control_request",
        "request_id": "perm-1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": tool,
            "input": input,
            "tool_use_id": "toolu_1",
            "permission_suggestions": suggestions,
        },
    }))
}

/// The option IDs a permission request offers.
fn offered(asked: &Value) -> Vec<&str> {
    asked["params"]["options"]
        .as_array()
        .expect("options")
        .iter()
        .map(|option| option["optionId"].as_str().expect("an ID"))
        .collect()
}

/// Reads the answer to [`tool_request`], which must contain `response`.
fn expect_response(response: &Value) -> Step {
    Step::Expect {
        pattern: json!({"type": "control_response", "response": {"request_id": "perm-1", "response": response}}),
        bind: BTreeMap::new(),
        ack: None,
    }
}

/// The steps of [`Scenario::slow_until_interrupt`] from reading the interrupt to the end of
/// the interrupted turn, before the wait for the input to close.
fn interrupted_turn() -> Vec<Step> {
    let scenario = Scenario::slow_until_interrupt();
    let interrupt = scenario
        .steps
        .iter()
        .position(|step| {
            matches!(step, Step::Expect { pattern, .. } if pattern["request"]["subtype"] == "interrupt")
        })
        .expect("the interrupt is read");
    scenario.steps[interrupt..scenario.steps.len() - 2].to_vec()
}

#[tokio::test]
async fn a_session_answers_a_prompt() {
    let f = Fixture::new(&Scenario::answer("Looks good.")).await;

    let (session, transcript) = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "Review the diff.").await;
        let (updates, _) = client.until_response(&prompt).await;
        let message = updates[0]["params"]["update"]["messageId"]
            .as_str()
            .expect("a message ID")
            .to_owned();
        let ids = [
            (session.as_str(), "<session>"),
            (message.as_str(), "<message>"),
        ];
        (session.clone(), client.transcript(&ids))
    })
    .await;

    assert_eq!(
        transcript,
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": false,
                    "promptCapabilities": {},
                    "mcpCapabilities": {"http": true},
                    "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
                },
                "authMethods": [],
                "agentInfo": {"name": "pandra", "version": env!("CARGO_PKG_VERSION")},
            }}),
            json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "<session>"}}),
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": "<session>",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Looks good."},
                    "messageId": "<message>",
                },
            }}),
            json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}}),
        ]
    );
    // The input's end closed the session as `session/close` does.
    assert_eq!(f.record(&session).state, SessionState::Idle);
    assert_eq!(f.record(&session).owner, None);
}

#[tokio::test]
async fn tool_calls_and_plans_become_updates() {
    let assistant = |content: Value| {
        Step::Emit(
            json!({"type": "assistant", "message": {"role": "assistant", "content": content}}),
        )
    };
    let mut tail = vec![
        assistant(
            json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}}]),
        ),
        Step::Emit(
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "a.txt", "is_error": false},
            ]}}),
        ),
        assistant(
            json!([{"type": "tool_use", "id": "toolu_2", "name": "TodoWrite", "input": {"todos": [
                {"content": "Read the diff", "status": "completed", "activeForm": "Reading"},
                {"content": "Review it", "status": "in_progress", "activeForm": "Reviewing"},
            ]}}]),
        ),
    ];
    tail.extend(answered("Done."));
    let f = Fixture::new(&after_prompt(tail)).await;

    let updates = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "Review the diff.").await;
        let (updates, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "end_turn");
        updates
            .into_iter()
            .map(|update| update["params"]["update"].clone())
            .filter(|update| update["sessionUpdate"] != "agent_message_chunk")
            .collect::<Vec<_>>()
    })
    .await;

    assert_eq!(
        updates,
        [
            json!({"sessionUpdate": "tool_call", "toolCallId": "toolu_1", "title": "Bash: ls", "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "toolu_1", "status": "completed", "rawOutput": "a.txt", "content": [
                {"type": "content", "content": {"type": "text", "text": "a.txt"}},
            ]}),
            json!({"sessionUpdate": "plan", "entries": [
                {"content": "Read the diff", "priority": "medium", "status": "completed"},
                {"content": "Review it", "priority": "medium", "status": "in_progress"},
            ]}),
        ]
    );
}

#[tokio::test]
async fn a_second_prompt_waits_for_the_turn() {
    // The first turn waits on a permission request, which keeps it running while the second
    // prompt arrives.
    let mut tail = vec![
        tool_request("Bash", &json!({"command": "ls"})),
        expect_response(&json!({"behavior": "allow"})),
    ];
    tail.extend(answered("first"));
    let mut scenario = after_prompt(tail);
    let ends = [Step::WaitEof, Step::Exit(0)];
    scenario.steps.truncate(scenario.steps.len() - ends.len());
    let second = Scenario::answers(&["second"]);
    let prompt = second
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { pattern, .. } if pattern["type"] == "user"))
        .expect("the prompt is read");
    scenario
        .steps
        .extend(second.steps[prompt..].iter().cloned());
    let f = Fixture::new(&scenario).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let first = send_prompt(client, &session, "one").await;
        let (_, asked) = client.until_request("session/request_permission").await;
        let second = send_prompt(client, &session, "two").await;
        client
            .respond(
                &asked["id"],
                json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}),
            )
            .await;

        let (_, first_answer) = client.until_response(&first).await;
        let (_, second_answer) = client.until_response(&second).await;
        assert_eq!(stop_reason(&first_answer), "end_turn");
        assert_eq!(stop_reason(&second_answer), "end_turn");
    })
    .await;

    let [invocation] = f.conversations().try_into().expect("one harness process");
    assert_eq!(
        prompts(&invocation),
        [r#""one""#, r#""two""#],
        "in order, one at a time"
    );
}

#[tokio::test]
async fn cancel_answers_cancelled() {
    // The interrupted turn, then a turn that answers the next prompt.
    let mut scenario = Scenario::slow_until_interrupt();
    scenario.steps.truncate(scenario.steps.len() - 2);
    let answer = Scenario::answer("Done.");
    let read = answer
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { pattern, .. } if pattern["type"] == "user"))
        .expect("the prompt is read");
    scenario.steps.extend(answer.steps[read..].iter().cloned());
    let f = Fixture::new(&scenario).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let running = send_prompt(client, &session, "one").await;
        f.acknowledged(PROMPT_ACK).await;
        let waiting = send_prompt(client, &session, "two").await;
        client
            .notify("session/cancel", json!({"sessionId": session}))
            .await;

        // A waiting prompt is answered at the cancel, before the interrupted turn ends.
        let (_, waiting_answer) = client.until_response(&waiting).await;
        // A prompt sent after the cancel is handed over once the turn ends.
        let after = send_prompt(client, &session, "three").await;
        let (_, running_answer) = client.until_response(&running).await;
        assert_eq!(stop_reason(&running_answer), "cancelled");
        assert_eq!(stop_reason(&waiting_answer), "cancelled");
        let (_, after_answer) = client.until_response(&after).await;
        assert_eq!(stop_reason(&after_answer), "end_turn", "{after_answer}");
    })
    .await;

    let [invocation] = f.conversations().try_into().expect("one harness process");
    assert_eq!(
        prompts(&invocation),
        [r#""one""#, r#""three""#],
        "the waiting prompt was never handed over, the later one was"
    );
}

#[tokio::test]
async fn a_cancel_while_a_permission_waits() {
    let mut tail = vec![
        tool_request("Bash", &json!({"command": "rm -rf build"})),
        expect_response(&json!({"behavior": "deny"})),
    ];
    tail.extend(interrupted_turn());
    tail.extend([Step::WaitEof, Step::Exit(0)]);
    let f = Fixture::new(&after_prompt(tail)).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "clean up").await;
        let (_, asked) = client.until_request("session/request_permission").await;
        // The client never answers; it cancels instead.
        client
            .notify("session/cancel", json!({"sessionId": session}))
            .await;
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "cancelled");
        // An answer after that changes nothing.
        client
            .respond(
                &asked["id"],
                json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}),
            )
            .await;
        let list = client.request("session/list", json!({})).await;
        let (before, _) = client.until_response(&list).await;
        assert_eq!(before, Vec::<Value>::new(), "nothing else was written");
    })
    .await;
}

#[tokio::test]
async fn an_unknown_permission_option_is_a_denial() {
    let mut tail = vec![
        tool_request("Bash", &json!({"command": "rm -rf build"})),
        expect_response(&json!({"behavior": "deny"})),
    ];
    tail.extend(answered("done"));
    let f = Fixture::new(&after_prompt(tail)).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "clean up").await;
        let (_, asked) = client.until_request("session/request_permission").await;
        assert_eq!(
            offered(&asked),
            ["allow_once", "allow_always", "reject_once"],
            "a rule suggestion offers the session option"
        );
        assert_eq!(asked["params"]["toolCall"]["toolCallId"], "toolu_1");
        client
            .respond(
                &asked["id"],
                json!({"outcome": {"outcome": "selected", "optionId": "allow_forever"}}),
            )
            .await;
        // The fake harness reads the denial before it ends the turn.
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "end_turn");
    })
    .await;
}

#[tokio::test]
async fn directory_and_mode_suggestions_offer_no_session_option() {
    // Claude Code's session-wide suggestions for a Bash call (2.1.322): each widens more than
    // the call, so none becomes the session option, and selecting it anyway is a denial.
    let suggestions = json!([
        {"type": "addDirectories", "directories": ["/w"], "destination": "session"},
        {"type": "setMode", "mode": "acceptEdits", "destination": "session"},
    ]);
    let mut tail = vec![
        suggested_request("Bash", &json!({"command": "touch x"}), &suggestions),
        expect_response(&json!({"behavior": "deny"})),
    ];
    tail.extend(answered("done"));
    let f = Fixture::new(&after_prompt(tail)).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "touch").await;
        let (_, asked) = client.until_request("session/request_permission").await;
        assert_eq!(offered(&asked), ["allow_once", "reject_once"]);
        client
            .respond(
                &asked["id"],
                json!({"outcome": {"outcome": "selected", "optionId": "allow_always"}}),
            )
            .await;
        // The fake harness reads the denial before it ends the turn.
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "end_turn");
    })
    .await;
}

/// The form a client fills for `questions`, answered with `action` and `content`, and what the
/// fake harness must read back.
struct FormRow {
    name: &'static str,
    questions: Value,
    offers: Offers,
    client: Option<Value>,
    harness_reads: Value,
}

#[tokio::test]
async fn an_input_question_becomes_a_form() {
    let choice = json!([{"question": "Which color?", "header": "Color", "options": [{"label": "Red"}, {"label": "Blue"}], "multiSelect": false}]);
    let rows = [
        FormRow {
            name: "a choice answered by its position",
            questions: choice.clone(),
            offers: Offers::Forms,
            client: Some(json!({"action": "accept", "content": {"0": "Blue"}})),
            harness_reads: json!({"behavior": "allow", "updatedInput": {"answers": {"Which color?": "Blue"}}}),
        },
        FormRow {
            name: "a value that does not fit",
            questions: choice.clone(),
            offers: Offers::Forms,
            client: Some(json!({"action": "accept", "content": {"0": "Green"}})),
            harness_reads: json!({"behavior": "deny"}),
        },
        FormRow {
            name: "a choice of several answers",
            questions: json!([{"question": "Which?", "header": "H", "options": [{"label": "A"}, {"label": "B"}], "multiSelect": true}]),
            offers: Offers::Forms,
            client: None,
            harness_reads: json!({"behavior": "deny"}),
        },
        FormRow {
            name: "a declined form",
            questions: choice.clone(),
            offers: Offers::Forms,
            client: Some(json!({"action": "decline"})),
            harness_reads: json!({"behavior": "deny"}),
        },
        FormRow {
            name: "a cancelled form",
            questions: choice.clone(),
            offers: Offers::Forms,
            client: Some(json!({"action": "cancel"})),
            harness_reads: json!({"behavior": "deny"}),
        },
        FormRow {
            name: "an option listed twice",
            questions: json!([{"question": "Which?", "header": "H", "options": [{"label": "Red"}, {"label": "Red"}], "multiSelect": false}]),
            offers: Offers::Forms,
            client: None,
            harness_reads: json!({"behavior": "deny"}),
        },
        FormRow {
            name: "a client without forms",
            questions: choice,
            offers: Offers::Nothing,
            client: None,
            harness_reads: json!({"behavior": "deny"}),
        },
    ];
    for row in rows {
        let mut tail = vec![
            tool_request("AskUserQuestion", &json!({"questions": row.questions})),
            expect_response(&row.harness_reads),
        ];
        tail.extend(answered("done"));
        let f = Fixture::new(&after_prompt(tail)).await;

        serving(&f, None, async |client| {
            initialize(client, row.offers).await;
            let session = new_session(client, &f.work_text()).await;
            let prompt = send_prompt(client, &session, "pick").await;
            if let Some(reply) = &row.client {
                let (_, asked) = client.until_request("elicitation/create").await;
                assert_eq!(asked["params"]["mode"], "form", "{}", row.name);
                assert_eq!(
                    asked["params"]["sessionId"],
                    session.as_str(),
                    "{}",
                    row.name
                );
                client.respond(&asked["id"], reply.clone()).await;
            }
            // The fake harness reads the expected answer before it ends the turn.
            let (before, answer) = client.until_response(&prompt).await;
            assert_eq!(stop_reason(&answer), "end_turn", "{}: {answer}", row.name);
            if row.client.is_none() {
                assert!(
                    !before.iter().any(|message| message.get("id").is_some()),
                    "{}: no request reached the client",
                    row.name
                );
            }
        })
        .await;
    }
}

#[tokio::test]
async fn a_confirmation_becomes_a_boolean_field() {
    let mut scenario = Scenario::pi_answer("done");
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["command"] == "prompt"))
        .expect("the prompt starts")
        + 1;
    scenario.steps.splice(
        started..started,
        [
            Step::Emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "confirm", "title": "Delete the build?"})),
            Step::Expect {
                pattern: json!({"type": "extension_ui_response", "id": "ui-1", "confirmed": true}),
                bind: BTreeMap::new(),
                ack: None,
            },
        ],
    );
    let f = Fixture::installed_as("pi", &scenario).await;

    serving(&f, Some(HarnessKind::Pi), async |client| {
        initialize(client, Offers::Forms).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "clean up").await;
        let (_, asked) = client.until_request("elicitation/create").await;
        let fields = &asked["params"]["requestedSchema"]["properties"];
        let (key, field) = fields
            .as_object()
            .and_then(|fields| fields.iter().next())
            .expect("one field");
        assert_eq!(field["type"], "boolean", "{asked}");
        let key = key.clone();
        client
            .respond(
                &asked["id"],
                json!({"action": "accept", "content": {key: true}}),
            )
            .await;
        // The fake harness reads the confirmation before it ends the turn.
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "end_turn", "{answer}");
    })
    .await;
}

#[tokio::test]
async fn a_cancel_after_the_end_answers_once() {
    let f = Fixture::new(&Scenario::answer("done")).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "one").await;
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "end_turn");
        client
            .notify("session/cancel", json!({"sessionId": session}))
            .await;
        let list = client.request("session/list", json!({})).await;
        let (before, _) = client.until_response(&list).await;
        assert_eq!(before, Vec::<Value>::new(), "the prompt was answered once");
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_antigravity_turn_keeps_the_session() {
    let f = Fixture::installed_as("agy", &Scenario::agy_cancelled("Done.")).await;

    serving(&f, Some(HarnessKind::Antigravity), async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let running = send_prompt(client, &session, "one").await;
        f.acknowledged(PROMPT_ACK).await;
        client
            .notify("session/cancel", json!({"sessionId": session}))
            .await;
        let (_, cancelled) = client.until_response(&running).await;
        assert_eq!(stop_reason(&cancelled), "cancelled", "{cancelled}");
        let next = send_prompt(client, &session, "two").await;
        let (_, answer) = client.until_response(&next).await;
        assert_eq!(stop_reason(&answer), "end_turn", "{answer}");
    })
    .await;

    let [invocation] = f.conversations().try_into().expect("one harness process");
    let prompts: Vec<String> = (invocation.stdin.iter())
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).ok()?;
            (line["method"] == "session/prompt")
                .then(|| line["params"]["prompt"][0]["text"].to_string())
        })
        .collect();
    assert_eq!(prompts, [r#""one""#, r#""two""#]);
}
