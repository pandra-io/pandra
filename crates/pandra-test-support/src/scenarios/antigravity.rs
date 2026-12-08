//! Antigravity CLI's scenarios: runs over `agy acp`, answering as `agy` 1.5.24 does, from the
//! shapes recorded in the codec's transcripts.
//!
//! The codec numbers its requests from 1: `initialize`, then `session/new` or `session/resume`,
//! then `session/set_mode` in `auto` when the session offers it, then each prompt.

use serde_json::{Value, json};

use crate::fake_harness::{Scenario, Step};
use crate::harness_fixture::PROMPT_ACK;

/// The version the builders report, as `agy --version` prints it.
const AGY_VERSION: &str = "1.5.24";

/// The session every builder opens or resumes.
pub const AGY_SESSION: &str = "11111111-2222-4333-8444-555566667777";

/// The model every session reports.
const MODEL: &str = "fake-model-medium";

/// Builders for runs over `agy acp`, for a fake installed as `agy`.
impl Scenario {
    /// A new session of a run in `auto` that answers `text`, then exits 0 once its input closes.
    pub fn agy_answer(text: &str) -> Scenario {
        agy_scenario(Open::New, &["default", "auto"], &answer_turn(4, text))
    }

    /// A resumed session of a run in `auto` that answers `text`.
    pub fn agy_resumed(text: &str) -> Scenario {
        agy_scenario(Open::Resume, &["default", "auto"], &answer_turn(4, text))
    }

    /// A new session of a run in `auto` whose first turn runs a command until it is cancelled,
    /// then answers `text` to the next prompt in the same process.
    pub fn agy_cancelled(text: &str) -> Scenario {
        let mut turn = vec![
            Step::expect(json!({"method": "session/prompt", "id": 4})).ack(PROMPT_ACK),
            update(&json!({
                "sessionUpdate": "tool_call", "toolCallId": "call_1", "name": "run_command",
                "status": "in_progress", "kind": "execute", "title": "sleep 60",
                "rawInput": {"CommandLine": "sleep 60"},
            })),
            Step::expect(json!({"method": "session/cancel"})),
            update(&json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "failed",
            })),
            result(4, &json!({"stopReason": "cancelled", "usage": usage()})),
        ];
        turn.extend(answer_turn(5, text));
        agy_scenario(Open::New, &["default", "auto"], &turn)
    }

    /// A new session that offers the modes `modes`, of a run in `auto` that gets no further than
    /// its checks unless `modes` holds `auto`.
    pub fn agy_modes(modes: &[&str]) -> Scenario {
        let turn = if modes.contains(&"auto") {
            answer_turn(4, "ok")
        } else {
            Vec::new()
        };
        agy_scenario(Open::New, modes, &turn)
    }

    /// A session that cannot open for want of a login.
    pub fn agy_login_missing() -> Scenario {
        super::finish(
            AGY_VERSION,
            vec![
                Step::expect(json!({"method": "initialize", "id": 1})),
                result(1, &json!({"protocolVersion": 1})),
                Step::expect(json!({"method": "session/new", "id": 2})),
                Step::Emit(json!({
                    "jsonrpc": "2.0", "id": 2,
                    "error": {"code": -32000, "message": "Authentication required"},
                })),
            ],
        )
    }

    /// A new session of a run in `auto` whose turn asks to call `tool`, waits for the answer, and
    /// then answers `ok`.
    pub fn agy_asks(tool: &str) -> Scenario {
        let call = json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_1", "name": tool,
            "status": "pending", "kind": "other", "title": format!("Run {tool}"),
            "rawInput": {},
        });
        let mut turn = vec![
            Step::expect(json!({"method": "session/prompt", "id": 4})).ack(PROMPT_ACK),
            update(&call),
            Step::Emit(json!({
                "jsonrpc": "2.0", "id": "1", "method": "session/request_permission",
                "params": {"sessionId": AGY_SESSION, "toolCall": call, "options": [
                    {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
                ]},
            })),
            Step::expect(json!({"id": "1"})),
        ];
        turn.extend(answer_turn(4, "ok").into_iter().skip(1));
        agy_scenario(Open::New, &["default", "auto"], &turn)
    }
}

/// How the session opens.
#[derive(Clone, Copy)]
enum Open {
    New,
    Resume,
}

/// The handshake, with a session that offers `modes`, then `turn`, then the end once the input
/// closes.
fn agy_scenario(open: Open, modes: &[&str], turn: &[Step]) -> Scenario {
    let method = match open {
        Open::New => "session/new",
        Open::Resume => "session/resume",
    };
    let modes: Vec<Value> = modes
        .iter()
        .map(|id| json!({"id": id, "name": id}))
        .collect();
    let auto = modes.iter().any(|mode| mode["id"] == "auto");
    let mut steps = vec![
        Step::expect(json!({"method": "initialize", "id": 1})),
        result(
            1,
            &json!({"protocolVersion": 1, "agentInfo": {"name": "Antigravity ACP Server", "version": AGY_VERSION}}),
        ),
        Step::expect(json!({"method": method, "id": 2})),
        result(
            2,
            &json!({
                "sessionId": AGY_SESSION,
                "models": {"availableModels": [{"modelId": MODEL, "name": MODEL}], "currentModelId": MODEL},
                "modes": {"currentModeId": "default", "availableModes": modes},
                "configOptions": [],
            }),
        ),
    ];
    if auto {
        steps.extend([
            Step::expect(json!({"method": "session/set_mode", "id": 3})),
            result(3, &json!({})),
        ]);
    }
    steps.extend(turn.iter().cloned());
    super::finish(AGY_VERSION, steps)
}

/// The prompt `id`, answered with `text`.
fn answer_turn(id: u64, text: &str) -> Vec<Step> {
    vec![
        Step::expect(json!({"method": "session/prompt", "id": id})).ack(PROMPT_ACK),
        update(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
        ),
        result(id, &json!({"stopReason": "end_turn", "usage": usage()})),
    ]
}

fn usage() -> Value {
    json!({"inputTokens": 10, "outputTokens": 2, "cachedReadTokens": 0, "cachedWriteTokens": 0, "totalTokens": 12})
}

/// The `session/update` notification of `update`.
fn update(update: &Value) -> Step {
    Step::Emit(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": AGY_SESSION, "update": update},
    }))
}

/// The answer to the codec's request `id`, which the codec reads only as a number.
fn result(id: u64, result: &Value) -> Step {
    Step::Emit(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}
