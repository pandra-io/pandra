//! Claude Code's scenarios: the builders tests of runs need most, answering as Claude Code
//! 2.1.285 does over its stream JSON protocol.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::fake_harness::{Branch, Scenario, Step};
use crate::harness_fixture::{INITIALIZED_ACK, MESSAGE_ACK, PROMPT_ACK};

/// The version the builders report.
const DEFAULT_VERSION: &str = "2.1.285 (Claude Code)";

/// What a run of [`Scenario::choosing`] answers a prompt with.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// The answer `text`, as [`Scenario::answer`] gives it.
    Text(String),
    /// The structured output, as [`Scenario::structured`] gives it.
    Structured(Value),
    /// A failed turn, as [`Scenario::failed_turn`] reports it, then exit status `exit`.
    Fail {
        /// The `result` subtype.
        subtype: String,
        /// The message.
        text: String,
        /// The exit status.
        exit: i32,
    },
    /// A turn that never ends until it is interrupted, as [`Scenario::slow_until_interrupt`]
    /// plays it.
    UntilInterrupt,
}

/// Builders for the scenarios tests of runs need most. They answer as Claude Code 2.1.285 does,
/// in the permission mode the run asked for, from the shapes recorded in the codec's transcripts.
impl Scenario {
    /// A run that takes the prompt, answers `text`, and exits 0 once its input closes.
    pub fn answer(text: &str) -> Scenario {
        Scenario::answers(&[text])
    }

    /// A conversation that takes one prompt for each of `texts` and answers it with that text, in
    /// one process, and exits 0 once its input closes.
    pub fn answers(texts: &[&str]) -> Scenario {
        let mut steps = start(&logged_in(), "${arg:--permission-mode}");
        for text in texts {
            steps.extend(take_prompt());
            steps.extend(text_reply(text));
        }
        finish(steps)
    }

    /// A run that takes the prompt and answers with the structured output `value`, which Claude
    /// Code reports beside the same value as the answer's text, then exits 0 once its input
    /// closes.
    pub fn structured(value: &Value) -> Scenario {
        prompted(&Reply::Structured(value.clone()))
    }

    /// A run that takes the prompt and gives the reply of the first of `replies` whose text is
    /// part of it, then exits as [`Self::answer`] and [`Self::failed_turn`] do. A prompt none
    /// matches makes the program exit 97, so each run of a test's several runs can get its own
    /// answer from one scenario.
    pub fn choosing(replies: &[(&str, Reply)]) -> Scenario {
        let mut steps = start(&logged_in(), "${arg:--permission-mode}");
        let branches = replies
            .iter()
            .map(|(contains, reply)| {
                let mut steps = vec![init()];
                steps.extend(reply_steps(reply));
                Branch {
                    contains: Some((*contains).to_owned()),
                    env: BTreeMap::new(),
                    steps,
                }
            })
            .collect();
        steps.push(Step::Choose { branches });
        scenario(steps)
    }

    /// A run of `--resume` whose conversation Claude Code does not have: it reads the
    /// `initialize` request and, instead of answering it, reports the failed result `No
    /// conversation found with session ID: <id>`, then exits 1, as Claude Code 2.1.285 does.
    pub fn no_conversation() -> Scenario {
        let steps = vec![
            control_expect("initialize"),
            Step::Emit(result(
                "error_during_execution",
                json!({
                    "is_error": true,
                    "result": "No conversation found with session ID: ${arg:--resume}",
                }),
            )),
            Step::Exit(1),
        ];
        scenario(steps)
    }

    /// This scenario answering the `get_settings` request a run with an effort level sends
    /// between `initialize` and the prompt: `applied.effort` is `applied`, `null` when `None`,
    /// as Claude Code reports a model that has no effort levels.
    ///
    /// # Panics
    ///
    /// When the scenario does not begin by answering `initialize`.
    #[must_use]
    pub fn with_effort(mut self, applied: Option<&str>) -> Scenario {
        self.after_initialize([
            control_expect("get_settings").bind("settings_id", "/request_id"),
            control_ok(
                "settings_id",
                &json!({
                    "effective": {},
                    "sources": [],
                    "applied": {"model": "fake-model", "effort": applied},
                }),
            ),
        ]);
        self
    }

    /// This scenario answering the `mcp_status` queries a run with MCP servers sends between
    /// readiness and the prompt, one round of `servers` per query, in order. Call it before
    /// [`Self::with_effort`] and [`Self::recording_file`]: they insert their steps at the start too.
    ///
    /// # Panics
    ///
    /// When the scenario does not begin by answering `initialize`.
    #[must_use]
    pub fn with_mcp_status(mut self, rounds: Vec<Vec<Value>>) -> Scenario {
        self.after_initialize(rounds.into_iter().flat_map(|servers| {
            [
                control_expect("mcp_status").bind("mcp_status_id", "/request_id"),
                control_ok("mcp_status_id", &json!({"mcpServers": servers})),
            ]
        }));
        self
    }

    /// Puts `steps` right after the answer to `initialize`.
    fn after_initialize(&mut self, steps: impl IntoIterator<Item = Step>) {
        let answered = self.steps.get(1).is_some_and(
            |step| matches!(step, Step::Emit(line) if line["type"] == "control_response"),
        );
        assert!(answered, "the scenario answers initialize first");
        self.steps.splice(2..2, steps);
    }

    /// This scenario copying the file the value after `arg` names to `to` in the program's
    /// directory, as soon as it starts.
    #[must_use]
    pub fn recording_file(mut self, arg: &str, to: &str) -> Scenario {
        self.steps.insert(
            0,
            Step::RecordFile {
                arg: arg.to_owned(),
                to: to.to_owned(),
            },
        );
        self
    }

    /// This scenario writing its conversation's transcript in its harness home as soon as it
    /// starts, as Claude Code does once a conversation has a message, so the session has a
    /// conversation to resume whatever the run does next. A new conversation is named by
    /// `--session-id`, a resumed one by `--resume`.
    #[must_use]
    pub fn with_transcript(mut self) -> Scenario {
        self.steps.insert(
            0,
            Step::WriteFile {
                path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl"
                    .to_owned(),
                contents: "{}\n".to_owned(),
            },
        );
        self
    }

    /// A run whose turn fails with the `result` subtype `subtype` and the message `text`, and
    /// which then exits with status `exit`.
    pub fn failed_turn(subtype: &str, text: &str, exit: i32) -> Scenario {
        prompted(&Reply::Fail {
            subtype: subtype.to_owned(),
            text: text.to_owned(),
            exit,
        })
    }

    /// A run that reports `current` as its permission mode whatever was asked for, and waits for
    /// its input to close without taking a prompt.
    pub fn mode(current: &str) -> Scenario {
        finish(start(&logged_in(), current))
    }

    /// A run with no login: it reports none, and fails the prompt with "Not logged in" as
    /// Claude Code does, exiting 1.
    pub fn logged_out() -> Scenario {
        let message = "Not logged in \u{b7} Please run /login";
        let mut steps = start(
            &json!({"tokenSource": "none", "apiProvider": "firstParty"}),
            "${arg:--permission-mode}",
        );
        steps.extend(take_prompt());
        steps.push(Step::Emit(json!({
            "type": "assistant",
            "error": "authentication_failed",
            "message": {"role": "assistant", "content": [{"type": "text", "text": message}]},
        })));
        let mut failed = result("success", json!({"is_error": true, "result": message}));
        failed["terminal_reason"] = json!("api_error");
        steps.push(Step::Emit(failed));
        steps.push(Step::Exit(1));
        scenario(steps)
    }

    /// A run whose credential is rejected: it retries the model request twice, reports each
    /// failure as an authentication one, then waits for SIGTERM or SIGINT and exits 1.
    pub fn auth_retry() -> Scenario {
        let mut steps = start(&logged_in(), "${arg:--permission-mode}");
        steps.extend(take_prompt());
        for attempt in [1, 2] {
            steps.push(Step::Emit(json!({
                "type": "system",
                "subtype": "api_retry",
                "attempt": attempt,
                "max_retries": 10,
                "error_status": 401,
                "error": "authentication_failed",
            })));
        }
        steps.extend([Step::WaitSignal, Step::Exit(1)]);
        scenario(steps)
    }

    /// A run that takes the prompt, binding its `uuid` as `${prompt}` and reporting it started,
    /// plays `steps`, then exits 0 once its input closes.
    pub fn claude_taking(steps: impl IntoIterator<Item = Step>) -> Scenario {
        let mut all = start(&logged_in(), "${arg:--permission-mode}");
        all.extend(take_named_prompt());
        all.extend(steps);
        finish(all)
    }

    /// A run that takes the prompt, reads a message during its turn (acknowledged on
    /// [`MESSAGE_ACK`]), as Claude Code reads one at a tool boundary, and answers `Read both.`.
    pub fn reading_message() -> Scenario {
        Self::claude_taking([
            expect_message("message", Some(MESSAGE_ACK)),
            lifecycle("${message}", "queued"),
            lifecycle("${message}", "started"),
            Step::Emit(assistant_text("Read both.")),
            Step::Emit(named_result("Read both.", &["${prompt}"])),
        ])
    }

    /// A run that takes the prompt and a message during its turn (acknowledged on
    /// [`MESSAGE_ACK`]), answers the prompt `First.` without reading the message, then runs the
    /// message's own turn and answers it `Second.`, as Claude Code does with a message queued
    /// past the turn's `result`.
    pub fn message_next_turn() -> Scenario {
        Self::claude_taking([
            expect_message("message", Some(MESSAGE_ACK)),
            lifecycle("${message}", "queued"),
            Step::Emit(assistant_text("First.")),
            Step::Emit(named_result("First.", &["${prompt}"])),
            lifecycle("${message}", "started"),
            init(),
            Step::Emit(assistant_text("Second.")),
            Step::Emit(named_result("Second.", &["${message}"])),
        ])
    }

    /// A run whose turn never ends until it is interrupted with a control request, after which
    /// it reports the interrupted turn and waits for its input to close.
    pub fn slow_until_interrupt() -> Scenario {
        prompted(&Reply::UntilInterrupt)
    }

    /// A run that takes the prompt, writes the lines `before` (such as [`background_tasks`]),
    /// answers `first` with a result that names the prompt, then plays `steps`, such as a
    /// [`follow_up`], and exits 0 once its input closes, as Claude Code 2.1.327 does with
    /// background work.
    pub fn background(before: &[Value], first: &str, steps: Vec<Step>) -> Scenario {
        let mut steps_before = start(&logged_in(), "${arg:--permission-mode}");
        steps_before.push(Step::Expect {
            pattern: json!({"type": "user", "message": {"role": "user"}}),
            bind: [("prompt_uuid".to_owned(), "/uuid".to_owned())].into(),
            ack: Some(PROMPT_ACK.to_owned()),
        });
        steps_before.push(init());
        steps_before.extend(before.iter().cloned().map(Step::Emit));
        steps_before.push(Step::Emit(assistant_text(first)));
        steps_before.push(Step::Emit(result(
            "success",
            json!({
                "is_error": false,
                "result": first,
                "num_turns": 1,
                "user_message_uuid": "${prompt_uuid}",
                "user_message_uuids": ["${prompt_uuid}"],
            }),
        )));
        steps_before.extend(steps);
        finish(steps_before)
    }
}

/// A `system/background_tasks_changed` line listing `tasks`, the whole set of background tasks
/// that run.
pub fn background_tasks(tasks: &[Value]) -> Value {
    json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
}

/// A background subagent's entry in [`background_tasks`].
pub fn local_agent(id: &str) -> Value {
    json!({"task_id": id, "task_type": "local_agent", "description": "a subagent"})
}

/// A background command's entry in [`background_tasks`]; `parent` is the subagent that started
/// it, if one did.
pub fn local_bash(id: &str, parent: Option<&str>) -> Value {
    let mut task = json!({"task_id": id, "task_type": "local_bash", "description": "a command"});
    if let Some(parent) = parent {
        task["parent_task_id"] = json!(parent);
    }
    task
}

/// A `control_request` in which Claude Code asks Pandra's `PreToolUse` hook callback whether the
/// agent's `StructuredOutput` call may run, as `request_id`.
pub fn hook_callback(request_id: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "hook_callback",
            "callback_id": "pandra-structured-output",
            "input": {
                "hook_event_name": "PreToolUse",
                "tool_name": "StructuredOutput",
                "tool_input": {"word": "EARLY"},
                "tool_use_id": "toolu_structured",
            },
            "tool_use_id": "toolu_structured",
        },
    })
}

/// A turn Claude Code takes by itself when background work ends: `system/init`, the text, and a
/// `result` whose origin is a task notification and which names no prompt. `outcome`'s fields
/// (`usage`, `total_cost_usd`, `permission_denials`, `subtype`, `structured_output`, and any
/// other) replace the result's.
pub fn follow_up(text: &str, outcome: Value) -> Vec<Step> {
    let mut end = result(
        "success",
        json!({
            "is_error": false,
            "result": text,
            "num_turns": 1,
            "origin": {"kind": "task-notification"},
        }),
    );
    if let (Value::Object(fields), Value::Object(outcome)) = (&mut end, outcome) {
        fields.extend(outcome);
    }
    vec![init(), Step::Emit(assistant_text(text)), Step::Emit(end)]
}

/// A run that takes the prompt and gives `reply`.
fn prompted(reply: &Reply) -> Scenario {
    let mut steps = start(&logged_in(), "${arg:--permission-mode}");
    steps.extend(take_prompt());
    steps.extend(reply_steps(reply));
    scenario(steps)
}

/// What a run does once it took the prompt and reported the turn started, to give `reply`.
fn reply_steps(reply: &Reply) -> Vec<Step> {
    match reply {
        Reply::Text(text) => {
            let mut steps: Vec<Step> = text_reply(text).into();
            steps.extend([Step::WaitEof, Step::Exit(0)]);
            steps
        }
        Reply::Structured(value) => vec![
            Step::Emit(assistant_text(&value.to_string())),
            Step::Emit(result(
                "success",
                json!({"is_error": false, "result": value.to_string(), "structured_output": value}),
            )),
            Step::WaitEof,
            Step::Exit(0),
        ],
        Reply::Fail {
            subtype,
            text,
            exit,
        } => vec![
            Step::Emit(result(subtype, json!({"is_error": true, "result": text}))),
            Step::Exit(*exit),
        ],
        Reply::UntilInterrupt => until_interrupt(),
    }
}

/// The answer `text` and the end of its turn.
fn text_reply(text: &str) -> [Step; 2] {
    [
        Step::Emit(assistant_text(text)),
        Step::Emit(result(
            "success",
            json!({"is_error": false, "result": text}),
        )),
    ]
}

/// The rest of a turn that took its prompt and never ends until it is interrupted with a control
/// request: the interrupted turn, then the wait for the input to close.
fn until_interrupt() -> Vec<Step> {
    let mut partial = assistant_text("0 1 2 ");
    partial["aborted"] = json!(true);
    let mut interrupted = result("error_during_execution", json!({"is_error": true}));
    interrupted["terminal_reason"] = json!("aborted_streaming");
    vec![
        control_expect("interrupt").bind("interrupt_id", "/request_id"),
        control_ok("interrupt_id", &json!({"still_queued": []})),
        Step::Emit(partial),
        Step::Emit(json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": "[Request interrupted by user]"}],
            },
        })),
        Step::Emit(interrupted),
        Step::WaitEof,
        Step::Exit(0),
    ]
}

fn scenario(steps: Vec<Step>) -> Scenario {
    super::scenario(DEFAULT_VERSION, steps)
}

fn finish(steps: Vec<Step>) -> Scenario {
    super::finish(DEFAULT_VERSION, steps)
}

/// The `account` of a Claude login.
fn logged_in() -> Value {
    json!({"email": "fake@example.test", "apiProvider": "firstParty", "tokenSource": "claude.ai"})
}

/// Reads the `initialize` request and answers it with `account` and the permission mode `mode`.
fn start(account: &Value, mode: &str) -> Vec<Step> {
    vec![
        control_expect("initialize")
            .bind("initialize_id", "/request_id")
            .ack(INITIALIZED_ACK),
        control_ok(
            "initialize_id",
            &json!({"account": account, "current_permission_mode": mode}),
        ),
    ]
}

/// Reads a control request of `subtype`.
fn control_expect(subtype: &str) -> Step {
    Step::expect(json!({"type": "control_request", "request": {"subtype": subtype}}))
}

/// The successful answer `response` to the control request whose ID is bound to `id`.
fn control_ok(id: &str, response: &Value) -> Step {
    Step::Emit(json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": format!("${{{id}}}"),
            "response": response,
        },
    }))
}

/// Reads the prompt, then reports the turn as started.
fn take_prompt() -> Vec<Step> {
    vec![user_message().ack(PROMPT_ACK), init()]
}

/// Reads the prompt, binds its `uuid` as `${prompt}`, reports it started, then the turn's start.
fn take_named_prompt() -> Vec<Step> {
    vec![
        expect_message("prompt", Some(PROMPT_ACK)),
        lifecycle("${prompt}", "started"),
        init(),
    ]
}

/// Reads a message, binding its `uuid` as `${name}`, acknowledged on `ack` when given.
pub fn expect_message(name: &str, ack: Option<&str>) -> Step {
    let step = user_message().bind(name, "/uuid");
    match ack {
        Some(ack) => step.ack(ack),
        None => step,
    }
}

/// Reads a prompt or a message.
fn user_message() -> Step {
    Step::expect(json!({"type": "user", "message": {"role": "user"}}))
}

/// Claude Code's `command_lifecycle` line for the prompt or message `uuid` in `state`.
pub fn lifecycle(uuid: &str, state: &str) -> Step {
    Step::Emit(json!({
        "type": "command_lifecycle",
        "command_uuid": uuid,
        "state": state,
        "session_id": "${arg:--session-id|--resume}",
    }))
}

/// A completed turn's `result` that answers `text`, names the first of `uuids` as the turn's
/// prompt, and lists them all.
pub fn named_result(text: &str, uuids: &[&str]) -> Value {
    let mut ended = result("success", json!({"is_error": false, "result": text}));
    ended["user_message_uuid"] = json!(uuids.first());
    ended["user_message_uuids"] = json!(uuids);
    ended
}

/// The `system` `init` line Claude Code writes once it took a prompt.
pub fn init() -> Step {
    Step::Emit(json!({
        "type": "system",
        "subtype": "init",
        "session_id": "${arg:--session-id|--resume}",
        "permissionMode": "${arg:--permission-mode}",
    }))
}

/// An `assistant` message that says `text`.
pub fn assistant_text(text: &str) -> Value {
    json!({
        "type": "assistant",
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
    })
}

/// The end of a turn: `outcome` holds its `is_error` and `result`, and the token counts are the
/// ones the usage tests expect (10 in, 5 out).
fn result(subtype: &str, outcome: Value) -> Value {
    let mut result = json!({
        "type": "result",
        "subtype": subtype,
        "terminal_reason": "completed",
        "total_cost_usd": 0.000_035,
        "usage": {
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
        },
    });
    if let (Value::Object(fields), Value::Object(outcome)) = (&mut result, outcome) {
        fields.extend(outcome);
    }
    result
}
