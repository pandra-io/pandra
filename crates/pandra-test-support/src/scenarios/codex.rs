//! Codex's scenarios: the builders tests of runs need, answering as the Codex 0.167.2 app server
//! does, from the shapes recorded in the adapter's transcripts.
//!
//! The codec numbers its requests in order (`initialize` 1, `account/read` 2, the thread's request
//! 3, `turn/start` 4 when no effort was asked for), so the answers name those IDs as they are. A
//! run with hooks trusts them first (`hooks/list` 2, `config/batchWrite` 3, `hooks/list` 4), and
//! its later requests count on from 5.

use serde_json::{Value, json};

use crate::fake_harness::{Scenario, Step};
use crate::harness_fixture::{INITIALIZED_ACK, MESSAGE_ACK, PROMPT_ACK};

/// The version the builders report.
const VERSION: &str = "codex-cli 0.167.2";

/// The thread every scenario opens or resumes.
pub const CODEX_THREAD: &str = "019a0000-0000-7000-8000-00000000c0de";

/// Builders for runs on Codex, in `auto` mode.
impl Scenario {
    /// A run that opens a thread, takes the prompt, answers `text`, and exits 0 once its input
    /// closes.
    pub fn codex_headless(text: &str) -> Scenario {
        codex(handshake(&logged_in(), "thread/start"), text)
    }

    /// A run like [`Scenario::codex_headless`] whose MCP `servers` report ready once the thread
    /// is open.
    pub fn codex_with_servers(text: &str, servers: &[&str]) -> Scenario {
        let statuses: Vec<(&str, &str)> = servers.iter().map(|name| (*name, "ready")).collect();
        Self::codex_with_server_statuses(text, &statuses)
    }

    /// A run like [`Scenario::codex_headless`] whose MCP servers each report the status paired
    /// with its name, such as `failed`, once the thread is open.
    pub fn codex_with_server_statuses(text: &str, servers: &[(&str, &str)]) -> Scenario {
        let mut steps = handshake(&logged_in(), "thread/start");
        steps.extend(servers.iter().map(|(name, status)| {
            notification(
                "mcpServer/startupStatus/updated",
                &json!({"threadId": CODEX_THREAD, "name": name, "status": status, "error": null, "failureReason": null}),
            )
        }));
        codex(steps, text)
    }

    /// A run like [`Scenario::codex_headless`] whose thread opens in `read-only` mode, as Codex
    /// 0.167.2 answers a `thread/start` with `never` and `read-only`.
    pub fn codex_read_only(text: &str) -> Scenario {
        let mut steps = handshake(&logged_in(), "thread/start");
        let Some(Step::Emit(answer)) = steps.last_mut() else {
            unreachable!("the handshake ends with the thread's answer");
        };
        let result = &mut answer["result"];
        result["approvalPolicy"] = json!("never");
        result["approvalsReviewer"] = json!("user");
        result["sandbox"] = json!({"type": "readOnly", "networkAccess": false});
        codex(steps, text)
    }

    /// A run like [`Scenario::codex_headless`] whose app server first trusts the run's one hook,
    /// `hook` as [`codex_hook_trust`] lists it.
    pub fn codex_with_hook(text: &str, hook: &Value) -> Scenario {
        let mut steps = vec![initialize_request()];
        steps.extend(codex_hook_trust(hook, "trusted"));
        steps.extend(opening(&logged_in(), "thread/start", 5));
        steps.extend(turn_at(text, 7));
        finish(steps)
    }

    /// A run whose app server lists `hook` untrusted after the trust is written, then waits for
    /// its input to close.
    pub fn codex_with_untrusted_hook(hook: &Value) -> Scenario {
        let mut steps = vec![initialize_request()];
        steps.extend(codex_hook_trust(hook, "untrusted"));
        finish(steps)
    }

    /// A run that resumes [`CODEX_THREAD`] (the `thread/resume` it reads must name it), takes the
    /// prompt, answers `text`, and exits 0 once its input closes.
    pub fn codex_resumed(text: &str) -> Scenario {
        codex(handshake(&logged_in(), "thread/resume"), text)
    }

    /// A run whose `account/read` reports no account while the provider needs an OpenAI login;
    /// it waits for its input to close.
    pub fn codex_logged_out() -> Scenario {
        finish(handshake(&Value::Null, "thread/start"))
    }

    /// A resume whose thread was started with another model provider, refused as Codex refuses
    /// it, before any prompt.
    pub fn codex_provider_mismatch() -> Scenario {
        let mut steps = handshake(&logged_in(), "");
        steps.extend([
            Step::expect(json!({"method": "thread/resume", "params": {"threadId": CODEX_THREAD}})),
            Step::Emit(json!({
                "id": 3,
                "error": {
                    "code": -32600,
                    "data": {"type": "modelProviderMismatch", "modelProvider": "openai", "currentModelProvider": "pandra-openai"},
                    "message": "This chat uses openai, but your current provider is pandra-openai. Switch to openai to continue.",
                },
            })),
        ]);
        finish(steps)
    }

    /// A run that opens a thread and answers the prompt's `turn/start` with the JSON-RPC
    /// `error`, then waits for its input to close.
    pub fn codex_turn_refused(error: &Value) -> Scenario {
        let mut steps = handshake(&logged_in(), "thread/start");
        steps.extend([
            Step::expect(json!({"method": "turn/start", "id": 4})).ack(PROMPT_ACK),
            Step::Emit(json!({"id": 4, "error": error})),
        ]);
        finish(steps)
    }
}

/// What a [`Scenario::codex_message`] does with the message's `turn/steer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Steer {
    /// Codex takes it into the turn, which records it and then answers.
    Taken,
    /// Codex takes it into the turn, which completes with the answer `Steered.` without recording
    /// it, as when an input hook of the user's dropped it.
    Dropped,
    /// Codex takes it into the turn, which fails before the model reads it: Codex records the
    /// message as it finishes the turn.
    TakenThenFailed,
    /// Codex refuses it as too late for the turn, which then fails.
    TooLateForAFailedTurn,
    /// The turn fails before Codex answers it.
    Unanswered,
    /// Codex closes its input, refuses it as too late for the turn, and completes the turn with
    /// `Done.`, so the `turn/start` that would carry it cannot be written.
    TooLateWithTheInputClosed,
    /// As [`Steer::TooLateWithTheInputClosed`], with the turn completed before Codex refuses it.
    TooLateAfterTheTurnWithTheInputClosed,
}

impl Scenario {
    /// A run whose turn reads a message during the turn: `turn/start`, then the message's
    /// `turn/steer` (acknowledged on [`MESSAGE_ACK`]), answered as `steer` says, then the turn's
    /// end: completed with the answer `Steered.` once Codex took and recorded the message, with
    /// `Done.` after Codex closed its input, and failed otherwise.
    pub fn codex_message(steer: Steer) -> Scenario {
        let mut steps = handshake(&logged_in(), "thread/start");
        steps.extend([
            Step::expect(json!({"method": "turn/start", "id": 4})).ack(PROMPT_ACK),
            Step::Emit(json!({"id": 4, "result": {"turn": turn_in_progress()}})),
            notification(
                "turn/started",
                &json!({"threadId": CODEX_THREAD, "turn": turn_in_progress()}),
            ),
            Step::expect(
                json!({"method": "turn/steer", "id": 5, "params": {"expectedTurnId": "turn-1"}}),
            )
            .bind("message", "/params/clientUserMessageId")
            .ack(MESSAGE_ACK),
        ]);
        let answer = json!({"type": "agentMessage", "id": "msg-1", "text": "Steered."});
        let failed = json!({"threadId": CODEX_THREAD, "turn": {"id": "turn-1", "items": [], "status": "failed", "error": {"message": "the model failed"}}});
        let done = json!({"type": "agentMessage", "id": "msg-1", "text": "Done."});
        let completed = json!({"threadId": CODEX_THREAD, "turn": {"id": "turn-1", "items": [done], "status": "completed", "error": null}});
        let too_late = Step::Emit(
            json!({"id": 5, "error": {"code": -32600, "message": "no active turn to steer"}}),
        );
        match steer {
            Steer::Taken => steps.extend([
                Step::Emit(json!({"id": 5, "result": {"turnId": "turn-1"}})),
                user_message("user-2", "${message}"),
                item_completed(&answer),
                notification("turn/completed", &json!({"threadId": CODEX_THREAD, "turn": {"id": "turn-1", "items": [answer], "status": "completed", "error": null}})),
            ]),
            Steer::Dropped => steps.extend([
                Step::Emit(json!({"id": 5, "result": {"turnId": "turn-1"}})),
                item_completed(&answer),
                notification("turn/completed", &json!({"threadId": CODEX_THREAD, "turn": {"id": "turn-1", "items": [answer], "status": "completed", "error": null}})),
            ]),
            Steer::TooLateForAFailedTurn => steps.extend([
                too_late,
                notification("turn/completed", &failed),
            ]),
            // Codex records pending input as it finishes a failed turn.
            Steer::TakenThenFailed => steps.extend([
                Step::Emit(json!({"id": 5, "result": {"turnId": "turn-1"}})),
                user_message("user-2", "${message}"),
                notification("turn/completed", &failed),
            ]),
            Steer::Unanswered => steps.push(notification("turn/completed", &failed)),
            Steer::TooLateWithTheInputClosed => steps.extend([
                Step::CloseStdin,
                too_late,
                item_completed(&done),
                notification("turn/completed", &completed),
            ]),
            Steer::TooLateAfterTheTurnWithTheInputClosed => steps.extend([
                Step::CloseStdin,
                item_completed(&done),
                notification("turn/completed", &completed),
                too_late,
            ]),
        }
        finish(steps)
    }
}

impl Scenario {
    /// A run whose prompt's turn answers `Waiting.` only once the test's file `parent.go` exists,
    /// then takes the `turn/start` of a message sent after that turn ended (acknowledged on
    /// [`MESSAGE_ACK`]) and answers it `then` in the turn `turn-2`.
    pub fn codex_turn_for_a_message(then: &str) -> Scenario {
        let mut steps = handshake(&logged_in(), "thread/start");
        let mut first = turn("Waiting.");
        let completed = first.len() - 1;
        first.insert(completed, Step::WaitFile("parent.go".to_owned()));
        steps.extend(first);
        let started = json!({"id": "turn-2", "items": [], "status": "inProgress", "error": null});
        let answer = json!({"type": "agentMessage", "id": "msg-2", "text": then});
        let item = |item: &Value| {
            notification(
                "item/completed",
                &json!({"threadId": CODEX_THREAD, "turnId": "turn-2", "item": item}),
            )
        };
        steps.extend([
            Step::expect(json!({"method": "turn/start", "id": 5}))
                .bind("message", "/params/clientUserMessageId")
                .ack(MESSAGE_ACK),
            Step::Emit(json!({"id": 5, "result": {"turn": started}})),
            notification(
                "turn/started",
                &json!({"threadId": CODEX_THREAD, "turn": started}),
            ),
        ]);
        steps.extend([
            item(&json!({"type": "userMessage", "id": "user-2", "clientId": "${message}"})),
            item(&answer),
            notification(
                "turn/completed",
                &json!({"threadId": CODEX_THREAD, "turn": {"id": "turn-2", "items": [answer], "status": "completed", "error": null}}),
            ),
        ]);
        finish(steps)
    }
}

fn finish(steps: Vec<Step>) -> Scenario {
    super::finish(VERSION, steps)
}

/// `steps`, then the turn that answers `text`, then the end.
fn codex(mut steps: Vec<Step>, text: &str) -> Scenario {
    steps.extend(turn(text));
    finish(steps)
}

/// An API key's account.
fn logged_in() -> Value {
    json!({"type": "apiKey"})
}

/// The step that reads `initialize`.
fn initialize_request() -> Step {
    Step::expect(json!({"method": "initialize", "id": 1})).ack(INITIALIZED_ACK)
}

/// What follows `initialize` in a run with the one hook `hook` (Codex's `eventName`, `matcher`,
/// `command`, and `timeoutSec` of the hook), as Codex 0.167.0 answers it: the answer and
/// `initialized`, `hook` listed untrusted from the home's `config.toml`, named with the home's
/// links resolved, the trust written, and `hook` listed with `trust` as its trust status.
pub fn codex_hook_trust(hook: &Value, trust: &str) -> Vec<Step> {
    let listed = |trust: &str| {
        let mut entry = hook.clone();
        entry["key"] = json!("${canonical:env:CODEX_HOME}/config.toml:hook:0:0");
        entry["handlerType"] = json!("command");
        entry["source"] = json!("user");
        entry["sourcePath"] = json!("${canonical:env:CODEX_HOME}/config.toml");
        entry["enabled"] = json!(true);
        entry["isManaged"] = json!(false);
        entry["currentHash"] = json!("sha256:fake");
        entry["trustStatus"] = json!(trust);
        json!({"data": [{"cwd": "/w", "hooks": [entry], "warnings": [], "errors": []}]})
    };
    let mut steps = initialized();
    steps.extend([
        Step::expect(json!({"method": "hooks/list", "id": 2})),
        Step::Emit(json!({"id": 2, "result": listed("untrusted")})),
        Step::expect(json!({"method": "config/batchWrite", "id": 3})),
        Step::Emit(json!({"id": 3, "result": {"status": "ok"}})),
        Step::expect(json!({"method": "hooks/list", "id": 4})),
        Step::Emit(json!({"id": 4, "result": listed(trust)})),
    ]);
    steps
}

/// The answer to `initialize`, then `initialized`.
fn initialized() -> Vec<Step> {
    vec![
        Step::Emit(json!({
            "id": 1,
            "result": {"userAgent": "fake", "codexHome": "${env:CODEX_HOME}", "platformFamily": "unix", "platformOs": "linux"},
        })),
        Step::expect(json!({"method": "initialized"})),
    ]
}

/// `initialize` and `account/read`, answered with `account`, then the request `open`
/// (`thread/start`, or `thread/resume` of [`CODEX_THREAD`]) answered with the thread in `auto`
/// mode; no request is read for an empty `open`.
fn handshake(account: &Value, open: &str) -> Vec<Step> {
    let mut steps = vec![initialize_request()];
    steps.extend(initialized());
    steps.extend(opening(account, open, 2));
    steps
}

/// `account/read` with the ID `id`, answered with `account`, then the request `open` with the next
/// ID, answered as [`handshake`] says.
fn opening(account: &Value, open: &str, id: u64) -> Vec<Step> {
    let mut steps = vec![
        Step::expect(json!({"method": "account/read", "id": id})),
        Step::Emit(json!({
            "id": id,
            "result": {"account": account, "requiresOpenaiAuth": true},
        })),
    ];
    if open.is_empty() {
        return steps;
    }
    let id = id + 1;
    let pattern = match open {
        "thread/resume" => json!({"method": open, "id": id, "params": {"threadId": CODEX_THREAD}}),
        _ => json!({"method": open, "id": id}),
    };
    steps.extend([
        Step::expect(pattern),
        Step::Emit(json!({
            "id": id,
            "result": {
                "thread": {"id": CODEX_THREAD, "path": "${env:CODEX_HOME}/sessions/rollout-c0de.jsonl"},
                "model": "gpt-fake",
                "approvalPolicy": "on-request",
                "approvalsReviewer": "auto_review",
                "sandbox": {"type": "workspaceWrite"},
            },
        })),
    ]);
    steps
}

/// Reads `turn/start` and runs the turn that answers `text`: the prompt stored, the answer, 10
/// tokens in and 5 out, and the turn completed.
fn turn(text: &str) -> Vec<Step> {
    turn_at(text, 4)
}

/// [`turn`], whose `turn/start` has the ID `id`.
fn turn_at(text: &str, id: u64) -> Vec<Step> {
    let answer = json!({"type": "agentMessage", "id": "msg-1", "text": text});
    vec![
        Step::expect(json!({"method": "turn/start", "id": id}))
            .bind("client", "/params/clientUserMessageId")
            .ack(PROMPT_ACK),
        Step::Emit(json!({"id": id, "result": {"turn": turn_in_progress()}})),
        notification(
            "turn/started",
            &json!({"threadId": CODEX_THREAD, "turn": turn_in_progress()}),
        ),
        user_message("user-1", "${client}"),
        item_completed(&answer),
        notification(
            "thread/tokenUsage/updated",
            &json!({"threadId": CODEX_THREAD, "turnId": "turn-1", "tokenUsage": {
                "total": {"totalTokens": 15, "inputTokens": 10, "cachedInputTokens": 0, "outputTokens": 5, "reasoningOutputTokens": 0},
                "last": {"totalTokens": 15, "inputTokens": 10, "cachedInputTokens": 0, "outputTokens": 5, "reasoningOutputTokens": 0},
            }}),
        ),
        notification(
            "turn/completed",
            &json!({"threadId": CODEX_THREAD, "turn": {"id": "turn-1", "items": [answer], "status": "completed", "error": null}}),
        ),
    ]
}

/// A notification of `method` with `params`.
fn notification(method: &str, params: &Value) -> Step {
    Step::Emit(json!({"method": method, "params": params}))
}

/// The turn `turn-1` as it starts.
fn turn_in_progress() -> Value {
    json!({"id": "turn-1", "items": [], "status": "inProgress", "error": null})
}

/// The user message `id` recorded in `turn-1`, with the client's ID `client`.
fn user_message(id: &str, client: &str) -> Step {
    item_completed(&json!({"type": "userMessage", "id": id, "clientId": client}))
}

/// `item` completed in `turn-1`.
fn item_completed(item: &Value) -> Step {
    notification(
        "item/completed",
        &json!({"threadId": CODEX_THREAD, "turnId": "turn-1", "item": item}),
    )
}
