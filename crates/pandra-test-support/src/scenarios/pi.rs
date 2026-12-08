//! Pi's scenarios: runs over Pi's RPC mode, answering as Pi 1.5.2 does, from the shapes recorded
//! in the Pi codec's transcripts.

use serde_json::{Value, json};

use crate::fake_harness::{Scenario, Step};
use crate::harness_fixture::{MESSAGE_ACK, PROMPT_ACK};

/// The version the builders report, as `pi --version` prints it.
const PI_VERSION: &str = "1.5.2";

/// The model the builders report when the run names none.
const DEFAULT_MODEL: (&str, &str) = ("fake", "fake-model");

/// Builders for runs over Pi's RPC mode, for a fake installed as `pi`.
impl Scenario {
    /// A new session that answers `text` on Pi's default model, then exits 0 once its input
    /// closes.
    pub fn pi_answer(text: &str) -> Scenario {
        pi_scenario(DEFAULT_MODEL, 0, text)
    }

    /// A new session that answers `text` on the model `id` of `provider`, which the run names.
    pub fn pi_answer_on(provider: &str, id: &str, text: &str) -> Scenario {
        pi_scenario((provider, id), 0, text)
    }

    /// A new session on a model of `provider` that Pi has no login for: its
    /// `get_available_models` answer lists no model of `provider`, so the run stops before its
    /// prompt, and the fake exits 0 once its input closes.
    pub fn pi_logged_out(provider: &str) -> Scenario {
        let mut scenario = pi_scenario((provider, "logged-out-model"), 0, "unused");
        let available = first_emit(&scenario.steps, "/command", "get_available_models");
        scenario.steps[available] = Step::Emit(response(
            "get_available_models",
            &json!({ "models": [{"provider": "fake", "id": "fake-model"}] }),
        ));
        let prompt = first_emit(&scenario.steps, "/command", "get_commands") + 1;
        scenario.steps.truncate(prompt);
        scenario.steps.extend([Step::WaitEof, Step::Exit(0)]);
        scenario
    }

    /// A resumed session, whose file holds two messages, that answers `text`.
    pub fn pi_resumed(text: &str) -> Scenario {
        pi_scenario(DEFAULT_MODEL, 2, text)
    }

    /// A new session that answers Pandra's `/mcp` query with `servers` connected, as Pi's
    /// built-in command does, then answers `text`.
    pub fn pi_answer_with_servers(servers: &[&str], text: &str) -> Scenario {
        let lines: Vec<String> = servers
            .iter()
            .map(|name| format!("{name}: connected, 1 tools (codemode)"))
            .collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        Self::pi_answer_with_server_lines(&lines, text)
    }

    /// A new session that answers Pandra's `/mcp` query with `lines`, each one line of Pi's
    /// notice as written (`files: failed`), then answers `text`.
    pub fn pi_answer_with_server_lines(lines: &[&str], text: &str) -> Scenario {
        let mut scenario = pi_scenario(DEFAULT_MODEL, 0, text);
        let status = lines;
        let query = [
            Step::expect(json!({ "type": "prompt", "message": "/mcp" })).bind("mcp_id", "/id"),
            Step::Emit(json!({
                "type": "extension_ui_request",
                "id": "status-1",
                "method": "notify",
                "notifyType": "info",
                "message": status.join("\n"),
            })),
            Step::Emit(json!({
                "id": "${mcp_id}",
                "type": "response",
                "command": "prompt",
                "success": true,
                "data": { "disposition": "handled" },
            })),
        ];
        // After the startup's three commands and their three answers.
        scenario.steps.splice(6..6, query);
        scenario
    }
}

/// What Pi does with the message a [`Scenario::pi_message`] queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queued {
    /// It delivers the message in the running turn, then takes the next one.
    Delivered,
    /// It settles with the message still queued.
    LeftAtSettle,
}

impl Scenario {
    /// A run that answers its prompt `started` only once the test's file `started` exists, then
    /// takes a message as [`Scenario::pi_message`] does and settles with it delivered.
    pub fn pi_prompt_held() -> Scenario {
        let mut scenario = Scenario::pi_message(Queued::Delivered);
        let started = first_emit(&scenario.steps, "/data/disposition", "started");
        scenario
            .steps
            .insert(started, Step::WaitFile("started".to_owned()));
        scenario
    }

    /// A run that reads a message (acknowledged on [`MESSAGE_ACK`]) without answering it,
    /// settles its turn with the answer `Settled.`, and then refuses the message with the error
    /// `Pi is compacting`.
    pub fn pi_message_refused_after_settle() -> Scenario {
        let mut scenario = pi_scenario(DEFAULT_MODEL, 0, "Settled.");
        let end = first_emit(&scenario.steps, "/type", "message_end");
        scenario.steps.insert(
            end,
            Step::expect(json!({"type": "prompt", "streamingBehavior": "steer"}))
                .bind("message_id", "/id")
                .ack(MESSAGE_ACK),
        );
        let settled = first_emit(&scenario.steps, "/type", "agent_settled");
        scenario.steps.insert(
            settled + 1,
            Step::Emit(json!({
                "id": "${message_id}",
                "type": "response",
                "command": "prompt",
                "success": false,
                "error": "Pi is compacting",
            })),
        );
        scenario
    }
}

impl Scenario {
    /// A run whose turn takes a message (acknowledged on [`MESSAGE_ACK`]) into Pi's steering
    /// queue, as the text its input handlers made, `QUEUED TEXT`, and answers `queued`; then
    /// waits for the test's file `release` and does as `queued` says. A delivered message is
    /// followed by a second one, also queued and delivered, before the turn settles.
    pub fn pi_message(queued: Queued) -> Scenario {
        let mut scenario = pi_scenario(DEFAULT_MODEL, 0, "Settled.");
        let settle = first_emit(&scenario.steps, "/type", "message_end");
        let take = |name: &str, ack: Option<&str>| {
            let expect = Step::expect(json!({"type": "prompt", "streamingBehavior": "steer"}))
                .bind(&format!("{name}_id"), "/id");
            [
                match ack {
                    Some(ack) => expect.ack(ack),
                    None => expect,
                },
                Step::Emit(
                    json!({"type": "queue_update", "steering": ["QUEUED TEXT"], "followUp": []}),
                ),
                Step::Emit(json!({
                    "id": format!("${{{name}_id}}"),
                    "type": "response",
                    "command": "prompt",
                    "success": true,
                    "data": { "disposition": "queued" },
                })),
            ]
        };
        let delivered = [
            Step::Emit(json!({"type": "queue_update", "steering": [], "followUp": []})),
            Step::Emit(message_end(&json!({
                "role": "user",
                "content": [{"type": "text", "text": "QUEUED TEXT"}],
            }))),
        ];
        let mut steps: Vec<Step> = take("first", Some(MESSAGE_ACK)).into();
        steps.push(Step::WaitFile("release".to_owned()));
        if queued == Queued::Delivered {
            steps.extend(delivered.clone());
            steps.extend(take("second", None));
            steps.extend(delivered);
        }
        scenario.steps.splice(settle..settle, steps);
        scenario
    }
}

impl Scenario {
    /// A run whose prompt's turn answers `Waiting.` only once the test's file `parent.go` exists,
    /// then takes a message sent after Pi settled (acknowledged on [`MESSAGE_ACK`]) as a run of its
    /// own and answers it `then`.
    pub fn pi_turn_for_a_message(then: &str) -> Scenario {
        let mut scenario = pi_scenario(DEFAULT_MODEL, 0, "Waiting.");
        let answer = first_emit(&scenario.steps, "/message/role", "assistant");
        scenario
            .steps
            .insert(answer, Step::WaitFile("parent.go".to_owned()));
        let end = scenario.steps.len() - 2;
        scenario.steps.splice(
            end..end,
            [
                Step::expect(json!({"type": "prompt", "streamingBehavior": "steer"}))
                    .bind("message_id", "/id")
                    .bind("message_text", "/message")
                    .ack(MESSAGE_ACK),
                Step::Emit(json!({
                    "id": "${message_id}",
                    "type": "response",
                    "command": "prompt",
                    "success": true,
                    "data": { "disposition": "started" },
                })),
                Step::Emit(message_end(&json!({
                    "role": "user",
                    "content": [{"type": "text", "text": "${message_text}"}],
                }))),
                Step::Emit(message_end(&json!({
                    "role": "assistant",
                    "content": [{"type": "text", "text": then}],
                    "stopReason": "stop",
                    "usage": {"input": 10, "output": 2, "cacheRead": 0, "cacheWrite": 0, "cost": {"total": 0}},
                }))),
                Step::Emit(json!({"type": "agent_settled", "aborted": false})),
            ],
        );
        scenario
    }
}

/// Answers the startup commands with a session at the file the run passed to `--session`, then
/// takes one prompt and answers `text`.
fn pi_scenario(model: (&str, &str), message_count: u64, text: &str) -> Scenario {
    let (provider, id) = model;
    let model = json!({"provider": provider, "id": id});
    let mut steps: Vec<Step> = ["get_state", "get_available_models", "get_commands"]
        .into_iter()
        .map(|command| {
            Step::expect(json!({ "type": command })).bind(&format!("{command}_id"), "/id")
        })
        .collect();
    steps.extend([
        Step::Emit(response(
            "get_state",
            &json!({
                "model": model,
                "thinkingLevel": "off",
                "sessionFile": "${arg:--session}",
                "sessionId": "01a1d1e1-6416-730e-9454-16084d4f6b83",
                "messageCount": message_count,
            }),
        )),
        Step::Emit(response(
            "get_available_models",
            &json!({ "models": [model] }),
        )),
        Step::Emit(response(
            "get_commands",
            &json!({ "commands": [{"name": "llama"}, {"name": "mcp"}] }),
        )),
        Step::expect(json!({ "type": "prompt" }))
            .bind("prompt_id", "/id")
            .bind("prompt_text", "/message")
            .ack(PROMPT_ACK),
        Step::Emit(response("prompt", &json!({ "disposition": "started" }))),
        Step::Emit(message_end(&json!({
            "role": "user",
            "content": [{"type": "text", "text": "${prompt_text}"}],
        }))),
        Step::Emit(message_end(&json!({
            "role": "assistant",
            "content": [{"type": "text", "text": text}],
            "stopReason": "stop",
            "usage": {"input": 10, "output": 2, "cacheRead": 0, "cacheWrite": 0, "cost": {"total": 0}},
        }))),
        Step::Emit(json!({"type": "agent_settled", "aborted": false})),
    ]);
    super::finish(PI_VERSION, steps)
}

/// The index of the first `Emit` whose line has `value` at the JSON pointer `pointer`, or the
/// end of `steps` when none has.
fn first_emit(steps: &[Step], pointer: &str, value: &str) -> usize {
    steps
        .iter()
        .position(|step| {
            matches!(step, Step::Emit(line) if line.pointer(pointer).is_some_and(|found| found == value))
        })
        .unwrap_or(steps.len())
}

/// The successful response to `command`, whose `id` the matching `expect` bound.
fn response(command: &str, data: &Value) -> Value {
    json!({
        "id": format!("${{{command}_id}}"),
        "type": "response",
        "command": command,
        "success": true,
        "data": data,
    })
}

fn message_end(message: &Value) -> Value {
    json!({ "type": "message_end", "message": message })
}
