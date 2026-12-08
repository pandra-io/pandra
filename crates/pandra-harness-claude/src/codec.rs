//! The codec for Claude Code's stream JSON protocol, the one `claude -p --input-format
//! stream-json --output-format stream-json --verbose` speaks, as Claude Code 2.1.285 does.

mod background;
mod report;
mod turns;

use std::collections::{BTreeMap, BTreeSet};

use pandra_harness::{
    AllowScope, Codec, CodecError, CodecEvent, CodecIo, EffortReport, FailureKind, HarnessFailure,
    HarnessReport, HarnessRequest, InputAnswer, InputKind, InputQuestion, MAX_REASON,
    ProtocolError, RequestAnswer, RequestId, RetryCause, SubmissionId, TurnEnd, Voice, cut,
    tool_title,
};
use pandra_protocol::{ConversationUpdate, Effort, Outcome, ToolStatus};
use serde::Serialize;
use serde_json::{Value, json};

use self::background::{BackgroundState, read_tasks};
use self::report::{
    effort_report, failure, login_report, mode_report, on_mcp_status, outcome, usage,
};
use crate::messages::{
    Assistant, AssistantBlock, ControlRequest, ControlResponse, InitializeResponse, Message,
    Outgoing, OutgoingRequest, OutgoingResponse, PermissionDecision, Route, System, TurnResult,
    User, UserBlock, UserText, route,
};
use crate::tools::{PLAN_TOOL, main_argument, plan_entries, tool_kind};

/// Where a permission suggestion lasts for the rest of the conversation only.
const SESSION_DESTINATION: &str = "session";

/// The tool through which the model asks the user questions; Claude Code asks for its answers
/// as a permission request.
const ASK_USER_QUESTION: &str = "AskUserQuestion";

/// The most tool call IDs of a turn the codec remembers in each of its sets.
const MAX_REMEMBERED: usize = 1000;

/// The most bytes of a tool call ID the codec remembers; Claude Code's are a few dozen.
const MAX_ID: usize = 256;

/// The `origin.kind` of a turn Claude Code took for a background task's notification.
const TASK_NOTIFICATION: &str = "task-notification";

/// The ID of the `PreToolUse` hook callback through which the codec refuses a structured answer
/// while the main conversation's background work runs.
const STRUCTURED_OUTPUT_HOOK: &str = "pandra-structured-output";

/// The tool through which Claude Code takes a structured answer.
const STRUCTURED_OUTPUT: &str = "StructuredOutput";

/// What the model is told when its structured answer is refused.
const REFUSED_ANSWER: &str = "[Pandra] Your background work is still running, so no structured answer is due yet. If your task still needs that work, end your turn now without calling StructuredOutput: you get a turn when the work reports. If it no longer needs it, such as a server you started for a test, stop that work first. Then finish what is left of your task, and call StructuredOutput once all of it is done.";

/// What the model is told when nobody answered its questions.
const UNANSWERED: &str = "the user did not answer";

/// What the codec knows about the run it speaks for.
#[derive(Debug, Clone, PartialEq)]
pub struct CodecConfig {
    /// The conversation ID Pandra passed with `--session-id` or `--resume`, in UUID form; Claude
    /// Code must report the same one.
    pub session_uuid: String,
    /// The effort level the run asked for with `--effort`, which Claude Code is asked to confirm
    /// for the model before the readiness report.
    pub effort: Option<Effort>,
    /// The JSON Schema the final answer must match, sent in the `initialize` request.
    pub schema: Option<Value>,
    /// The cost Claude Code restores for a resumed conversation and counts in each
    /// `total_cost_usd` it reports, which the first turn's cost leaves out; 0.0 for a new one.
    pub restored_cost: f64,
}

impl CodecConfig {
    /// Returns the configuration of a run of the conversation `session_uuid` that asks for no
    /// effort or schema and restores no cost.
    pub fn new(session_uuid: String) -> CodecConfig {
        CodecConfig {
            session_uuid,
            effort: None,
            schema: None,
            restored_cost: 0.0,
        }
    }
}

/// The codec for one Claude Code process in stream JSON mode.
///
/// It sends `initialize` to start, with the schema as `jsonSchema` when there is one, followed by
/// `get_settings` when an effort level was asked for; prompts as user messages with the
/// submission as `uuid` and `client_composed` set; and `interrupt` to stop a turn. Control
/// requests it sends are numbered `pandra-1`, `pandra-2`, and so on. It reads the readiness
/// report from the `initialize` response and, with an effort, the `get_settings` response, whose
/// `applied.effort` must be the level asked for; prompt acceptance from `command_lifecycle` or
/// the next `system/init`; activity from `assistant` and `user` messages; the end of a turn
/// from the `result` that names the prompt, or that names none while a prompt is waiting; and
/// background work from `system/background_tasks_changed`, with the turns Claude Code takes by
/// itself from `system/init` and the `result`s that name no pending prompt.
#[derive(Debug)]
pub struct ClaudeCodec {
    config: CodecConfig,
    /// How many control requests the codec sent.
    requests_sent: u64,
    /// The ID of the `initialize` request until its answer arrives.
    initialize: Option<String>,
    /// The ID of the `get_settings` request until its answer arrives.
    settings: Option<String>,
    /// The IDs of the `mcp_status` requests not answered yet.
    mcp_status: BTreeSet<String>,
    /// What the `initialize` response said, until the readiness report is complete.
    report: Option<HarnessReport>,
    /// What the `get_settings` response said about the effort, until the report is complete.
    effort: Option<EffortReport>,
    /// Whether the conversation ID was reported.
    conversation_reported: bool,
    /// Whether a prompt was written, after which a `result` ends a turn instead of reporting a
    /// failure to start.
    prompted: bool,
    /// Whether the conversation was reported as stored.
    persisted: bool,
    /// The prompts and messages written whose turn has not ended and that were not read, oldest
    /// first.
    pending: Vec<Prompt>,
    /// The submission whose turn runs: set by a submission's `started` while none runs, cleared
    /// by the `result` that ends its turn.
    active: Option<SubmissionId>,
    /// Claude Code's permission requests that wait for an answer.
    requests: BTreeMap<RequestId, Asked>,
    /// The tool calls of the current turn reported as denied, or blocked by a hook, bounded by
    /// [`remember`].
    denied: BTreeSet<String>,
    /// The cost Claude Code reported at the end of the last turn, which it adds up over the
    /// turns of its process, starting from the cost it restored for a resumed conversation.
    spent: f64,
    /// The `TodoWrite` calls of the current turn reported as plans, whose results belong to no
    /// reported tool call, bounded by [`remember`].
    plans: BTreeSet<String>,
    /// The UUIDs of the messages read in the turn Claude Code is taking by itself, bounded by
    /// [`remember`], which tie that turn's result to it.
    read_in_own_turn: BTreeSet<String>,
    /// The error of a message Claude Code made itself during the current turn, such as
    /// `authentication_failed`.
    turn_error: Option<String>,
    /// Claude Code's background work.
    background: BackgroundState,
}

/// A permission request that waits for an answer.
#[derive(Debug)]
struct Asked {
    /// The input the call asks to run with.
    input: Value,
    /// What the request is.
    kind: AskedKind,
}

/// What a waiting `can_use_tool` request asks.
#[derive(Debug)]
enum AskedKind {
    /// Whether a tool call may run; an allow for the session returns `session`, the request's
    /// rules for the call, each limited to the rest of the conversation.
    Permission { session: Vec<Value> },
    /// The model's questions, as they were asked.
    Questions(Vec<InputQuestion>),
    /// An MCP server's request for information.
    Elicitation,
}

/// A prompt or a message written whose turn has not ended.
#[derive(Debug)]
struct Prompt {
    id: SubmissionId,
    /// The ID in the UUID form Claude Code echoes.
    uuid: String,
    accepted: bool,
    /// Whether it was given with `steer`, so it is read when the agent takes it into another
    /// submission's turn.
    message: bool,
}

/// Whose turn a `result` ends.
enum Owner {
    /// Ours, by the prompt it names.
    Named(SubmissionId),
    /// Ours, because it names no prompt while one of ours waits: the active submission's when
    /// one is known.
    Unnamed(Option<SubmissionId>),
    /// A turn Claude Code took by itself.
    FollowUp,
    /// Another turn's, or none of ours waits.
    Other,
}

impl ClaudeCodec {
    /// Makes the codec for a process launched with `config`'s conversation ID and mode.
    pub fn new(config: CodecConfig) -> Self {
        Self {
            spent: config.restored_cost,
            config,
            requests_sent: 0,
            initialize: None,
            settings: None,
            mcp_status: BTreeSet::new(),
            report: None,
            effort: None,
            conversation_reported: false,
            prompted: false,
            persisted: false,
            pending: Vec::new(),
            active: None,
            requests: BTreeMap::new(),
            denied: BTreeSet::new(),
            plans: BTreeSet::new(),
            read_in_own_turn: BTreeSet::new(),
            turn_error: None,
            background: BackgroundState::default(),
        }
    }

    /// Whether the readiness report was emitted: the startup requests were sent and answered,
    /// and the report they made was handed over.
    fn is_ready(&self) -> bool {
        self.requests_sent > 0
            && self.initialize.is_none()
            && self.settings.is_none()
            && self.report.is_none()
    }

    fn next_request_id(&mut self) -> String {
        self.requests_sent += 1;
        format!("pandra-{}", self.requests_sent)
    }

    fn on_control_response(
        &mut self,
        response: ControlResponse,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        if self.mcp_status.remove(&response.request_id) {
            return on_mcp_status(response, io);
        }
        let id = response.request_id.as_str();
        let is_initialize = self.initialize.as_deref() == Some(id);
        if !is_initialize && self.settings.as_deref() != Some(id) {
            return Ok(());
        }
        if response.subtype != "success" {
            // Claude Code refused a request it must answer for the run to start, such as an
            // initialize whose schema its validator cannot compile: the run fails at once with
            // Claude Code's reason, instead of waiting for the readiness timeout.
            self.initialize = None;
            self.settings = None;
            let reason = response
                .error
                .as_deref()
                .filter(|error| !error.is_empty())
                .unwrap_or("the request was refused without a reason");
            io.emit(CodecEvent::HarnessFailed(HarnessFailure {
                kind: FailureKind::Other,
                message: cut(
                    &format!("Claude Code refused the startup request: {reason}"),
                    MAX_REASON,
                ),
            }));
            return Ok(());
        }
        if is_initialize {
            self.initialize = None;
            let init: InitializeResponse =
                serde_json::from_value(response.response.unwrap_or_default()).map_err(|error| {
                    ProtocolError::bounded(&format!(
                        "the initialize response does not read: {error}"
                    ))
                })?;
            let Some(mode) = init.current_permission_mode else {
                return Err(ProtocolError::bounded(
                    "the initialize response names no permission mode",
                ));
            };
            let mode = mode_report(&mode);
            self.report = Some(HarnessReport {
                permission_mode: mode,
                login: login_report(init.account.as_ref()),
                model: None,
                effort: EffortReport::NotRequested,
                commands: Vec::new(),
            });
        } else {
            self.settings = None;
            let requested = self
                .config
                .effort
                .expect("get_settings is sent only for an effort");
            self.effort = Some(effort_report(response, requested)?);
        }
        // The readiness report waits for every answer it needs.
        if self.initialize.is_none()
            && self.settings.is_none()
            && let Some(mut report) = self.report.take()
        {
            if let Some(effort) = self.effort.take() {
                report.effort = effort;
            }
            io.emit(CodecEvent::Ready(report));
        }
        Ok(())
    }

    fn on_control_request(
        &mut self,
        request_id: String,
        request: ControlRequest,
        io: &mut CodecIo,
    ) {
        match request {
            ControlRequest::CanUseTool {
                tool_name,
                input,
                tool_use_id,
                permission_suggestions,
            } => {
                let id = RequestId::new(request_id);
                if tool_name == ASK_USER_QUESTION
                    && let Some(questions) = questions_of(&input)
                {
                    self.requests.insert(
                        id.clone(),
                        Asked {
                            input,
                            kind: AskedKind::Questions(questions.clone()),
                        },
                    );
                    io.emit(CodecEvent::Request {
                        id,
                        request: HarnessRequest::Input { questions },
                    });
                    return;
                }
                let session = session_rules(permission_suggestions);
                let session_scope = !session.is_empty();
                self.requests.insert(
                    id.clone(),
                    Asked {
                        input: input.clone(),
                        kind: AskedKind::Permission { session },
                    },
                );
                io.emit(CodecEvent::Request {
                    id,
                    request: HarnessRequest::Permission {
                        // The call's own title, built from its input rather than the model's
                        // description of the call, which could misdescribe it.
                        title: tool_title(&tool_name, main_argument(&tool_name, &input)),
                        tool: tool_name,
                        input: Some(input),
                        call: tool_use_id,
                        session_scope,
                    },
                });
            }
            ControlRequest::Elicitation {
                message,
                requested_schema,
            } => {
                let id = RequestId::new(request_id);
                self.requests.insert(
                    id.clone(),
                    Asked {
                        input: Value::Null,
                        kind: AskedKind::Elicitation,
                    },
                );
                io.emit(CodecEvent::Request {
                    id,
                    request: HarnessRequest::Elicitation {
                        message,
                        schema: requested_schema,
                    },
                });
            }
            ControlRequest::Other => refuse_request(&request_id, io),
        }
    }

    /// Answers the hook callback `callback_id`: the structured answer's callback denies the call
    /// while a task of the main conversation is listed, and lets it run otherwise.
    fn on_hook_callback(&self, request_id: &str, callback_id: Option<&str>, io: &mut CodecIo) {
        if callback_id != Some(STRUCTURED_OUTPUT_HOOK) {
            refuse_request(request_id, io);
            return;
        }
        let response = if self.background.main_work_listed() {
            json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": REFUSED_ANSWER,
            }})
        } else {
            json!({})
        };
        io.send_json(&Outgoing::ControlResponse {
            response: OutgoingResponse {
                subtype: "success",
                request_id,
                response: Some(response),
                error: None,
            },
        });
    }

    fn on_system(&mut self, system: System, io: &mut CodecIo) -> Result<(), ProtocolError> {
        match system {
            System::Init { session_id } => {
                if session_id != self.config.session_uuid {
                    return Err(ProtocolError::bounded(&format!(
                        "system/init names the conversation {session_id}, not {}",
                        self.config.session_uuid
                    )));
                }
                if !self.conversation_reported {
                    self.conversation_reported = true;
                    io.emit(CodecEvent::Conversation {
                        id: session_id,
                        path: None,
                    });
                }
                if let Some(work) = self.background.turn_started(self.prompts()) {
                    io.emit(CodecEvent::Background(work));
                }
                // A message is accepted by its own lifecycle, never by another turn's start.
                self.accept(io, |prompt| !prompt.message);
            }
            System::ApiRetry { error } => {
                let cause = if error.as_deref() == Some("authentication_failed") {
                    RetryCause::Authentication
                } else {
                    RetryCause::Other
                };
                io.emit(CodecEvent::Retrying { cause });
            }
            // A call the agent's own hook denied is no refusal of the permission checks.
            System::PermissionDenied {
                tool_use_id,
                decision_reason_type: Some(decided_by),
                ..
            } if decided_by == "hook" => remember(&mut self.denied, &tool_use_id),
            System::PermissionDenied {
                tool_name,
                tool_use_id,
                ..
            } => self.deny(tool_name, tool_use_id, io),
            System::Other => {}
        }
        Ok(())
    }

    fn on_assistant(&mut self, assistant: Assistant, io: &mut CodecIo) {
        if assistant.parent_tool_use_id.is_none() {
            self.background.turn_shown();
        }
        // Claude Code reports some failures as a message of its own; its text arrives again as
        // the turn's failure.
        if assistant.error.is_some() {
            self.turn_error = assistant.error;
            return;
        }
        if assistant.aborted == Some(true) {
            return;
        }
        for block in assistant.message.content {
            match block {
                AssistantBlock::Text { text } => {
                    io.emit(CodecEvent::Activity(ConversationUpdate::AgentMessage {
                        text,
                    }));
                }
                AssistantBlock::ToolUse { id, name, input } => {
                    self.on_tool_use(id, &name, input, io);
                }
                AssistantBlock::Thinking { .. } | AssistantBlock::Other => {}
            }
        }
    }

    fn on_tool_use(&mut self, id: String, name: &str, input: Value, io: &mut CodecIo) {
        if name == PLAN_TOOL
            && let Some(entries) = plan_entries(&input)
        {
            remember(&mut self.plans, &id);
            io.emit(CodecEvent::Activity(ConversationUpdate::Plan { entries }));
            return;
        }
        io.emit(CodecEvent::Activity(ConversationUpdate::ToolCall {
            id,
            kind: tool_kind(name),
            title: tool_title(name, main_argument(name, &input)),
            status: ToolStatus::Pending,
            input: Some(input),
        }));
    }

    fn on_user(&mut self, user: User, io: &mut CodecIo) -> Result<(), ProtocolError> {
        if !user.message.content.is_array() {
            return Ok(());
        }
        let blocks: Vec<UserBlock> =
            serde_json::from_value(user.message.content).map_err(|error| {
                ProtocolError::bounded(&format!("a user message does not read: {error}"))
            })?;
        for block in blocks {
            let UserBlock::ToolResult {
                tool_use_id,
                is_error,
                content,
            } = block
            else {
                continue;
            };
            if self.plans.remove(&tool_use_id) {
                continue;
            }
            // Claude Code lists a call that the agent's own PreToolUse hook blocked among the
            // result's permission denials, though no permission check refused it: marking it as
            // reported keeps it out of them.
            if is_error == Some(true) && content.as_ref().is_some_and(hook_blocked) {
                remember(&mut self.denied, &tool_use_id);
            }
            let status = if is_error == Some(true) {
                ToolStatus::Failed
            } else {
                ToolStatus::Completed
            };
            io.emit(CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                id: tool_use_id,
                status,
                output: content,
            }));
        }
        Ok(())
    }

    fn on_result(&mut self, mut result: TurnResult, io: &mut CodecIo) {
        if !self.prompted {
            let made_error = self.turn_error.take();
            io.emit(CodecEvent::HarnessFailed(failure(
                &result,
                made_error.as_deref(),
            )));
            return;
        }
        let owner = self.take_turn(&result, io);
        // Claude Code answers several notifications in one turn and ends the others with an empty
        // result, which gives no answer. Right after its own `system/init` it is a turn of its
        // own that ends; within a turn that showed something it ends nothing.
        if matches!(owner, Owner::FollowUp) && is_placeholder(&result) {
            if let Some(work) = self.background.empty_turn_ended() {
                io.emit(CodecEvent::Background(work));
            }
            return;
        }
        let made_error = self.turn_error.take();
        let failure = failure(&result, made_error.as_deref());
        if !self.persisted {
            self.persisted = true;
            io.emit(CodecEvent::Persisted);
        }
        if !matches!(owner, Owner::Other) {
            for denial in result.permission_denials.take().into_iter().flatten() {
                self.deny(denial.tool_name, denial.tool_use_id, io);
            }
        }
        // Every result ends a turn, and a turn's denials and plans are reported within it, so
        // nothing of them is kept for the next: what the codec keeps stays bounded by one turn.
        // A turn Claude Code takes by itself while a prompt waits ends inside the prompt's turn,
        // whose result can repeat the calls already reported.
        if !matches!(owner, Owner::FollowUp) || self.pending.is_empty() {
            self.denied.clear();
            self.plans.clear();
        }
        let submission = match owner {
            Owner::Named(id) => Some(id),
            Owner::Unnamed(id) => id,
            Owner::FollowUp => None,
            Owner::Other => return,
        };
        let outcome = outcome(&result);
        let completed = outcome == Outcome::Completed;
        let mut usage = usage(&result);
        // Claude Code's cost is the conversation's total so far, the restored cost included; a
        // turn reports its own part.
        if let Some(total) = usage.cost_usd {
            usage.cost_usd = Some((total - self.spent).max(0.0));
            self.spent = total;
        }
        let end = TurnEnd {
            submission,
            outcome,
            usage,
            failure: (outcome == Outcome::Failed).then_some(failure),
            answer: result.result.filter(|_| completed),
            structured: result.structured_output.filter(|_| completed),
        };
        if matches!(owner, Owner::FollowUp) {
            // A placeholder returned above, so the turn's read messages tie its real result.
            self.read_in_own_turn.clear();
            if let Some(work) = self.background.follow_up_ended() {
                io.emit(CodecEvent::Background(work));
            }
            io.emit(CodecEvent::FollowUpEnded(end));
        } else {
            io.emit(CodecEvent::TurnEnded(end));
        }
    }

    /// Writes `text` as the user message `submission` and waits for its turn: a prompt, or a
    /// message given with `steer` in `voice`.
    fn write_user(
        &mut self,
        submission: &SubmissionId,
        text: &str,
        voice: Option<Voice>,
        io: &mut CodecIo,
    ) {
        let uuid = submission.as_uuid();
        io.send_json(&Outgoing::User {
            message: UserText {
                role: "user",
                content: text,
            },
            parent_tool_use_id: None,
            uuid: uuid.clone(),
            client_composed: true,
            is_synthetic: voice == Some(Voice::Agent),
        });
        self.pending.push(Prompt {
            id: *submission,
            uuid,
            accepted: false,
            message: voice.is_some(),
        });
        self.prompted = true;
    }

    fn deny(&mut self, tool: String, call: String, io: &mut CodecIo) {
        if !self.denied.contains(&call) {
            remember(&mut self.denied, &call);
            io.emit(CodecEvent::PermissionDenied { tool, call });
        }
    }
}

/// Answers a request Pandra does not take with an error, which Claude Code takes as a refusal:
/// Claude Code waits for an answer to every request.
fn refuse_request(request_id: &str, io: &mut CodecIo) {
    io.send_json(&Outgoing::ControlResponse {
        response: OutgoingResponse {
            subtype: "error",
            request_id,
            response: None,
            error: Some("Pandra does not answer this request"),
        },
    });
}

impl Codec for ClaudeCodec {
    fn start(&mut self, io: &mut CodecIo) {
        let request_id = self.next_request_id();
        io.send_json(&Outgoing::ControlRequest {
            request_id: request_id.clone(),
            request: OutgoingRequest::Initialize {
                hooks: self.config.schema.as_ref().map(|_| {
                    json!({"PreToolUse": [{
                        "matcher": STRUCTURED_OUTPUT,
                        "hookCallbackIds": [STRUCTURED_OUTPUT_HOOK],
                    }]})
                }),
                json_schema: self.config.schema.as_ref(),
            },
        });
        self.initialize = Some(request_id);
        if self.config.effort.is_some() {
            let request_id = self.next_request_id();
            io.send_json(&Outgoing::ControlRequest {
                request_id: request_id.clone(),
                request: OutgoingRequest::GetSettings,
            });
            self.settings = Some(request_id);
        }
    }

    fn receive(&mut self, line: &[u8], io: &mut CodecIo) -> Result<(), ProtocolError> {
        let route = route(line).map_err(|error| {
            ProtocolError::bounded(&format!("a line is not JSON with a string `type`: {error}"))
        })?;
        match route {
            Route::TaskList => {
                let tasks = read_tasks(line).map_err(|error| {
                    ProtocolError::bounded(&format!(
                        "the background task list does not read: {error}"
                    ))
                })?;
                if let Some(work) = self.background.replace(&tasks, self.prompts()) {
                    io.emit(CodecEvent::Background(work));
                }
                return Ok(());
            }
            Route::HookCallback {
                request_id,
                callback_id,
            } => {
                self.on_hook_callback(&request_id, callback_id.as_deref(), io);
                return Ok(());
            }
            Route::Message => {}
        }
        let message: Message = serde_json::from_slice(line).map_err(|error| {
            ProtocolError::bounded(&format!("a line is not a stream JSON message: {error}"))
        })?;
        match message {
            Message::ControlResponse { response } => self.on_control_response(response, io)?,
            Message::ControlRequest {
                request_id,
                request,
            } => self.on_control_request(request_id, request, io),
            Message::ControlCancelRequest { request_id } => {
                let id = RequestId::new(request_id);
                if self.requests.remove(&id).is_some() {
                    io.emit(CodecEvent::RequestWithdrawn { id });
                }
            }
            Message::System(system) => self.on_system(system, io)?,
            Message::Assistant(assistant) => self.on_assistant(assistant, io),
            Message::User(user) => self.on_user(user, io)?,
            Message::CommandLifecycle {
                command_uuid,
                state,
            } => {
                if state == "queued" || state == "started" {
                    self.accept(io, |prompt| prompt.uuid == command_uuid);
                }
                if state == "started" {
                    self.background.turn_shown();
                    self.on_started(&command_uuid, io);
                }
            }
            Message::Result(result) => self.on_result(*result, io),
            Message::Other => {}
        }
        Ok(())
    }

    fn submit(
        &mut self,
        submission: &SubmissionId,
        prompt: &str,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        self.write_user(submission, prompt, None, io);
        Ok(())
    }

    fn can_steer(&self) -> bool {
        self.is_ready()
    }

    fn steer(
        &mut self,
        submission: &SubmissionId,
        text: &str,
        voice: Voice,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        if !self.is_ready() {
            return Err(CodecError::OutOfOrder);
        }
        self.write_user(submission, text, Some(voice), io);
        Ok(())
    }

    fn interrupt(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        if self.pending.is_empty() {
            return Err(CodecError::OutOfOrder);
        }
        let request_id = self.next_request_id();
        io.send_json(&Outgoing::ControlRequest {
            request_id,
            request: OutgoingRequest::Interrupt,
        });
        Ok(())
    }

    fn answer(
        &mut self,
        request: &RequestId,
        answer: RequestAnswer,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        let Some(asked) = self.requests.get(request) else {
            return Err(CodecError::UnknownRequest);
        };
        let decision = match (&asked.kind, answer) {
            (AskedKind::Permission { session }, RequestAnswer::Allow { scope }) => {
                PermissionDecision::Allow {
                    updated_input: asked.input.clone(),
                    updated_permissions: match scope {
                        AllowScope::Once => Vec::new(),
                        AllowScope::Session => session.clone(),
                    },
                }
            }
            (_, RequestAnswer::Deny { message }) => PermissionDecision::Deny { message },
            (AskedKind::Questions(questions), RequestAnswer::Input { answers }) => {
                let mut input = asked.input.clone();
                input["answers"] = answers_of(questions, &answers);
                PermissionDecision::Allow {
                    updated_input: input,
                    updated_permissions: Vec::new(),
                }
            }
            (AskedKind::Questions(_), RequestAnswer::Cancel) => PermissionDecision::Deny {
                message: UNANSWERED.to_owned(),
            },
            (AskedKind::Elicitation, RequestAnswer::Elicitation(answer)) => {
                self.requests.remove(request);
                io.send_json(&Outgoing::ControlResponse {
                    response: OutgoingResponse {
                        subtype: "success",
                        request_id: request.as_str(),
                        response: Some(answer.to_mcp_result()),
                        error: None,
                    },
                });
                return Ok(());
            }
            _ => return Err(CodecError::AnswerMismatch),
        };
        self.requests.remove(request);
        io.send_json(&Outgoing::ControlResponse {
            response: OutgoingResponse {
                subtype: "success",
                request_id: request.as_str(),
                response: Some(to_json(&decision)),
                error: None,
            },
        });
        Ok(())
    }

    fn query_servers(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        let request_id = self.next_request_id();
        io.send_json(&Outgoing::ControlRequest {
            request_id: request_id.clone(),
            request: OutgoingRequest::McpStatus,
        });
        self.mcp_status.insert(request_id);
        Ok(())
    }
}

/// Keeps `id` in `set`, one turn's tool call IDs, while the set holds fewer than
/// [`MAX_REMEMBERED`] IDs and `id` has at most [`MAX_ID`] bytes, so what the codec keeps for a
/// turn stays bounded in total, however many results arrive while a prompt waits. An ID not kept
/// is only not recognized again: its call can be reported twice.
fn remember(set: &mut BTreeSet<String>, id: &str) {
    if set.len() < MAX_REMEMBERED && id.len() <= MAX_ID {
        set.insert(id.to_owned());
    }
}

/// Whether `content`, a call's result, is the error Claude Code gives a call that a `PreToolUse`
/// hook blocked, `PreToolUse:<tool> hook error: ...`, which Claude Code itself recognizes by that
/// prefix.
fn hook_blocked(content: &Value) -> bool {
    content
        .as_str()
        .and_then(|text| text.strip_prefix("PreToolUse:"))
        .and_then(|rest| rest.split_once(" hook error: "))
        .is_some_and(|(tool, _)| !tool.is_empty() && !tool.contains(char::is_whitespace))
}

/// Whether `result`, of a turn Claude Code took by itself, is an empty success that took no
/// model request.
fn is_placeholder(result: &TurnResult) -> bool {
    result.subtype == "success"
        && !result.is_error
        && result.num_turns == Some(0)
        && result.result.as_deref().is_none_or(str::is_empty)
}

/// The rules of `suggestions` that allow the call, each limited to the rest of the conversation:
/// Claude Code suggests such a rule for a settings file, which would outlive the session, and
/// its other suggestions widen more than the call (directories, a permission mode).
fn session_rules(suggestions: Vec<Value>) -> Vec<Value> {
    suggestions
        .into_iter()
        .filter(|suggestion| suggestion["type"] == "addRules" && suggestion["behavior"] == "allow")
        .map(|mut suggestion| {
            suggestion["destination"] = Value::from(SESSION_DESTINATION);
            suggestion
        })
        .collect()
}

/// The questions of an `AskUserQuestion` call's input, each by its position; `None` when the
/// input does not hold them, so the call is asked about as any tool call.
fn questions_of(input: &Value) -> Option<Vec<InputQuestion>> {
    let questions = input["questions"].as_array()?;
    questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let text = question["question"].as_str()?.to_owned();
            let options: Vec<String> = question["options"].as_array().map_or_default(|options| {
                options
                    .iter()
                    .filter_map(|option| option["label"].as_str().map(str::to_owned))
                    .collect()
            });
            let kind = if options.is_empty() {
                InputKind::Text
            } else {
                InputKind::Choice {
                    options,
                    multiple: question["multiSelect"].as_bool().unwrap_or(false),
                }
            };
            Some(InputQuestion {
                id: index.to_string(),
                text,
                kind,
            })
        })
        .collect()
}

/// The `answers` of an `AskUserQuestion` call: each question's text with the chosen labels,
/// joined with `, ` when there are several, or the text written. An answer whose question or
/// option does not exist is left out.
fn answers_of(questions: &[InputQuestion], answers: &[(String, InputAnswer)]) -> Value {
    let mut map = serde_json::Map::new();
    for (id, answer) in answers {
        let Some(question) = id.parse::<usize>().ok().and_then(|i| questions.get(i)) else {
            continue;
        };
        let labels: &[String] = match &question.kind {
            InputKind::Choice { options, .. } => options,
            _ => &[],
        };
        let value = match answer {
            InputAnswer::Choice(chosen) => chosen
                .iter()
                .map(|position| labels.get(*position).map(String::as_str))
                .collect::<Option<Vec<&str>>>()
                .map(|chosen| chosen.join(", ")),
            InputAnswer::Text(text) => Some(text.clone()),
            InputAnswer::Confirm(yes) => Some(if *yes { "yes" } else { "no" }.to_owned()),
        };
        if let Some(value) = value {
            map.insert(question.text.clone(), Value::String(value));
        }
    }
    Value::Object(map)
}

/// `value` as JSON; the codec's own types always serialize.
fn to_json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("the codec's messages serialize")
}
