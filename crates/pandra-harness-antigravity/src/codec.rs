//! The codec for `agy acp`, `agy`'s Agent Client Protocol server, as `agy` 1.5.24 speaks it.

use std::collections::{BTreeMap, BTreeSet};

use pandra_harness::jsonrpc::{METHOD_NOT_FOUND, PendingRequests};
use pandra_harness::{
    Codec, CodecError, CodecEvent, CodecIo, EffortReport, FailureKind, HarnessFailure,
    HarnessReport, HarnessRequest, LoginReport, MAX_REASON, ModeReport, ProtocolError,
    RequestAnswer, RequestId, SubmissionId, TurnEnd, Voice, cut,
};
use pandra_protocol::{ConversationUpdate, Effort, Outcome, PermissionMode, ToolStatus, Usage};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::effort;
use crate::launch::{AcpStart, SessionStart};
use crate::protocol::{
    Commands, ConfigOption, ConfigSet, Message, PermissionOption, PermissionRequest, PromptEnded,
    RpcError, SessionOpened, ToolCall, Update,
};
use crate::tools::{Permissions, kind_of, titled, tool_kind, tool_status};

/// The JSON-RPC error `agy` answers `session/new` with when it has no login.
const AUTH_REQUIRED: i64 = -32000;

/// The most bytes of one message the codec puts together from its chunks: as much as one line the
/// driver reads, which bounds a whole message from every other harness.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// The answer calls a turn may leave open at once: the answer tool takes one answer and refuses
/// at most five calls, so a turn makes six at most.
const MAX_ANSWER_CALLS: usize = 16;

/// The longest ID of an answer call the codec keeps; `agy` gives UUIDs.
const MAX_CALL_ID: usize = 1024;

/// The option of a session's model, by its name without its level.
const MODEL_OPTION: &str = "model";

/// The option of the model's thinking level.
const EFFORT_OPTION: &str = "thought_level";

/// The mode Pandra's `auto` is in `agy`.
const AUTO_MODE: &str = "auto";

/// The usage of a turn `agy` reported none for.
const NO_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

/// The codec for one `agy acp` process.
///
/// It sends `initialize`, then `session/new` or `session/resume` with the run's servers and
/// instructions, then the model, the effort, and the mode, one request at a time, and reports
/// `Ready` once each is answered; prompts as `session/prompt`, whose answer ends the turn;
/// `session/cancel` to stop a turn. Its requests are numbered from 1.
#[derive(Debug)]
pub struct AntigravityCodec {
    start: AcpStart,
    permissions: Permissions,
    /// The requests not answered yet, by their ID.
    pending: PendingRequests<Pending>,
    /// The session's ID, once it opened.
    session: Option<String>,
    /// What `session/new` or `session/resume` offered.
    offered: Offered,
    /// The configuration steps not sent yet, in order.
    steps: Vec<Step>,
    /// What `Ready` reports, filled in as the steps are answered.
    report: Option<HarnessReport>,
    /// Whether `Ready` was reported or the start failed.
    started: bool,
    /// Whether the conversation was reported as stored.
    persisted: bool,
    /// The commands `agy` listed last.
    commands: Vec<String>,
    /// The running turn.
    turn: Option<Turn>,
    /// The permission requests that wait for the driver's answer, with `agy`'s ID and options.
    requests: BTreeMap<RequestId, (Value, Vec<PermissionOption>)>,
    /// The answer tool's calls that have not ended.
    answer_calls: BTreeSet<String>,
}

/// What a request the codec sent waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    Initialize,
    Open,
    Step(Step),
    Prompt,
}

/// One step of the configuration after the session opened.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// `session/set_model` of a model named with its level.
    Model(String),
    /// `session/set_config_option` of the model by its name without its level.
    ModelOption(String),
    /// `session/set_config_option` of the thinking level.
    Effort(Effort),
    /// `session/set_mode` to `auto`.
    Mode,
}

/// What the session offered.
#[derive(Debug, Default)]
struct Offered {
    models: Vec<String>,
    current_model: Option<String>,
    modes: Vec<String>,
    current_mode: String,
    options: Vec<ConfigOption>,
}

impl Offered {
    fn levels(&self) -> Vec<String> {
        (self.options.iter())
            .find(|option| option.id == EFFORT_OPTION)
            .map_or_default(|option| option.options.iter().map(|o| o.value.clone()).collect())
    }
}

/// The running turn.
#[derive(Debug)]
struct Turn {
    submission: SubmissionId,
    /// The text of the message being streamed.
    message: String,
    /// The last complete message.
    answer: Option<String>,
}

impl AntigravityCodec {
    /// The codec for a run that `start` describes.
    pub fn new(start: AcpStart) -> Self {
        Self {
            permissions: Permissions::new(&start),
            start,
            pending: PendingRequests::default(),
            session: None,
            offered: Offered::default(),
            steps: Vec::new(),
            report: None,
            started: false,
            persisted: false,
            commands: Vec::new(),
            turn: None,
            requests: BTreeMap::new(),
            answer_calls: BTreeSet::new(),
        }
    }

    fn request(&mut self, io: &mut CodecIo, method: &str, params: &Value, pending: Pending) {
        let id = self.pending.allocate(pending);
        io.send_json(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn session_id(&self) -> &str {
        self.session.as_deref().unwrap_or_default()
    }

    fn open(&mut self, io: &mut CodecIo) {
        let mut params = json!({"cwd": self.start.cwd, "mcpServers": self.start.servers});
        if let Some(append) = &self.start.append {
            params["_meta"] = json!({"antigravity": {"systemPrompt": {"append": append}}});
        }
        let method = match &self.start.session {
            SessionStart::New => "session/new",
            SessionStart::Resume(native) => {
                params["sessionId"] = json!(native);
                "session/resume"
            }
        };
        self.request(io, method, &params, Pending::Open);
    }

    fn opened(&mut self, opened: SessionOpened, io: &mut CodecIo) -> Result<(), ProtocolError> {
        let id = match (&self.start.session, opened.session_id) {
            (_, Some(id)) => id,
            (SessionStart::Resume(native), None) => native.clone(),
            (SessionStart::New, None) => {
                return Err(ProtocolError::bounded(
                    "session/new answered without a sessionId",
                ));
            }
        };
        io.emit(CodecEvent::Conversation {
            id: id.clone(),
            path: None,
        });
        self.session = Some(id);
        let models = opened.models.unwrap_or_default();
        let permission_modes = opened.modes.unwrap_or_default();
        self.offered = Offered {
            models: models
                .available_models
                .into_iter()
                .map(|m| m.model_id)
                .collect(),
            current_model: models.current_model_id,
            modes: permission_modes
                .available_modes
                .into_iter()
                .map(|m| m.id)
                .collect(),
            current_mode: permission_modes.current_mode_id,
            options: opened.config_options,
        };
        let mut report = HarnessReport {
            permission_mode: ModeReport::Effective(self.start.mode),
            login: LoginReport::Present,
            model: self.offered.current_model.clone(),
            effort: self
                .start
                .effort
                .map_or(EffortReport::NotRequested, EffortReport::Applied),
            commands: Vec::new(),
        };
        let mut steps = Vec::new();
        match &self.start.model {
            Some(model) if self.offered.models.contains(model) => {
                steps.push(Step::Model(model.clone()));
                report.model = Some(model.clone());
                if let Some(requested) = self.start.effort {
                    match carried_effort(requested, model, &self.offered) {
                        Some(carried) => report.effort = carried,
                        None => steps.push(Step::Effort(requested)),
                    }
                }
            }
            Some(model) => {
                steps.push(Step::ModelOption(model.clone()));
                report.model = Some(model.clone());
                steps.extend(self.start.effort.map(Step::Effort));
            }
            None => steps.extend(self.start.effort.map(Step::Effort)),
        }
        if self.start.mode == PermissionMode::Auto {
            if self.offered.modes.iter().any(|mode| mode == AUTO_MODE) {
                steps.push(Step::Mode);
            } else {
                report.permission_mode = ModeReport::Other(self.offered.current_mode.clone());
            }
        }
        steps.reverse();
        self.steps = steps;
        self.report = Some(report);
        self.next_step(io);
        Ok(())
    }

    /// Sends the next configuration step, or reports `Ready` when none is left.
    fn next_step(&mut self, io: &mut CodecIo) {
        let Some(step) = self.steps.pop() else {
            let mut report = self.report.take().expect("the session opened");
            report.commands.clone_from(&self.commands);
            self.started = true;
            io.emit(CodecEvent::Ready(report));
            return;
        };
        let session = self.session_id().to_owned();
        let (method, params) = match &step {
            Step::Model(model) => (
                "session/set_model",
                json!({"sessionId": session, "modelId": model}),
            ),
            Step::ModelOption(model) => (
                "session/set_config_option",
                json!({"sessionId": session, "configId": MODEL_OPTION, "value": model}),
            ),
            Step::Effort(requested) => {
                let levels = self.offered.levels();
                let report = self.report.as_mut().expect("the session opened");
                let applied = effort::level(*requested, &levels);
                if applied.as_deref() != Some(requested.as_str()) {
                    report.effort = EffortReport::Adjusted {
                        requested: *requested,
                        applied: applied.clone(),
                        levels,
                    };
                }
                let Some(level) = applied else {
                    return self.next_step(io);
                };
                (
                    "session/set_config_option",
                    json!({"sessionId": session, "configId": EFFORT_OPTION, "value": level}),
                )
            }
            Step::Mode => (
                "session/set_mode",
                json!({"sessionId": session, "modeId": AUTO_MODE}),
            ),
        };
        self.request(io, method, &params, Pending::Step(step));
    }

    fn step_answered(
        &mut self,
        step: Step,
        result: Result<Value, RpcError>,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        match (step, result) {
            (Step::Model(_) | Step::ModelOption(_), Err(error)) => {
                self.fail(FailureKind::ModelNotFound, &error.message, io);
                return Ok(());
            }
            (Step::ModelOption(_), Ok(result)) => {
                let set: ConfigSet = parse(result, "session/set_config_option")?;
                self.offered.options = set.config_options;
            }
            (Step::Effort(requested), Err(_)) => {
                let report = self.report.as_mut().expect("the session opened");
                report.effort = EffortReport::Adjusted {
                    requested,
                    applied: None,
                    levels: self.offered.levels(),
                };
            }
            (Step::Mode, Err(_)) => {
                let report = self.report.as_mut().expect("the session opened");
                report.permission_mode = ModeReport::Other(self.offered.current_mode.clone());
            }
            (Step::Model(_) | Step::Effort(_) | Step::Mode, Ok(_)) => {}
        }
        self.next_step(io);
        Ok(())
    }

    fn fail(&mut self, kind: FailureKind, message: &str, io: &mut CodecIo) {
        self.started = true;
        io.emit(CodecEvent::HarnessFailed(HarnessFailure {
            kind,
            message: cut(message, MAX_REASON),
        }));
    }

    fn response(
        &mut self,
        id: u64,
        message: Message,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        let Some(pending) = self.pending.take(id) else {
            return Err(ProtocolError::bounded(&format!(
                "agy answered a request it was never sent: {id}"
            )));
        };
        let result = match (message.result, message.error) {
            (_, Some(error)) => Err(error),
            (Some(result), None) => Ok(result),
            (None, None) => Ok(Value::Null),
        };
        match (pending, result) {
            (Pending::Initialize, Ok(_)) => self.open(io),
            (Pending::Open, Ok(result)) => self.opened(parse(result, "the session")?, io)?,
            (Pending::Open, Err(error)) if error.code == AUTH_REQUIRED => {
                self.started = true;
                io.emit(CodecEvent::Ready(HarnessReport {
                    permission_mode: ModeReport::NotApplicable,
                    login: LoginReport::Absent,
                    model: None,
                    effort: EffortReport::NotRequested,
                    commands: Vec::new(),
                }));
            }
            (Pending::Initialize | Pending::Open, Err(error)) => {
                self.fail(FailureKind::Other, &error.message, io);
            }
            (Pending::Step(step), result) => self.step_answered(step, result, io)?,
            (Pending::Prompt, result) => self.turn_ended(result, io)?,
        }
        Ok(())
    }

    fn turn_ended(
        &mut self,
        result: Result<Value, RpcError>,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        let Some(mut turn) = self.turn.take() else {
            return Err(ProtocolError::bounded(
                "agy ended a turn that was not running",
            ));
        };
        flush(&mut turn, io);
        self.withdraw_requests(io);
        if !self.persisted {
            self.persisted = true;
            io.emit(CodecEvent::Persisted);
        }
        let end = match result {
            Ok(result) => {
                let ended: PromptEnded = parse(result, "session/prompt")?;
                let usage = ended.usage.map_or(NO_USAGE, |used| {
                    let read = used.cached_read.unwrap_or(0);
                    let written = used.cached_write.unwrap_or(0);
                    Usage {
                        input_tokens: used
                            .input
                            .map(|input| input.saturating_add(read).saturating_add(written)),
                        output_tokens: used.output,
                        cached_input_tokens: used.cached_read,
                        cost_usd: None,
                    }
                });
                let (outcome, failure) = match ended.stop_reason.as_str() {
                    "end_turn" => (Outcome::Completed, None),
                    "cancelled" => (Outcome::Interrupted, None),
                    other => (
                        Outcome::Failed,
                        Some(HarnessFailure {
                            kind: FailureKind::Other,
                            message: cut(&format!("the turn stopped: {other}"), MAX_REASON),
                        }),
                    ),
                };
                TurnEnd {
                    submission: Some(turn.submission),
                    answer: (outcome == Outcome::Completed)
                        .then_some(turn.answer)
                        .flatten(),
                    outcome,
                    structured: None,
                    usage,
                    failure,
                }
            }
            Err(error) => TurnEnd {
                submission: Some(turn.submission),
                outcome: Outcome::Failed,
                answer: None,
                structured: None,
                usage: NO_USAGE,
                failure: Some(HarnessFailure {
                    kind: FailureKind::Api,
                    message: cut(&error.message, MAX_REASON),
                }),
            },
        };
        // A call of the answer tool that never ended belongs to the turn that ended.
        self.answer_calls.clear();
        io.emit(CodecEvent::TurnEnded(end));
        Ok(())
    }

    /// Answers each permission request still waiting as cancelled, which `agy` takes as a
    /// refusal, and tells the driver it no longer waits.
    fn withdraw_requests(&mut self, io: &mut CodecIo) {
        for (id, (native, _)) in std::mem::take(&mut self.requests) {
            io.send_json(&json!({"jsonrpc": "2.0", "id": native, "result": {"outcome": {"outcome": "cancelled"}}}));
            io.emit(CodecEvent::RequestWithdrawn { id });
        }
    }

    fn update(&mut self, update: Value, io: &mut CodecIo) -> Result<(), ProtocolError> {
        // Owned, so that the update itself moves into its parse.
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match kind.as_deref() {
            Some("agent_message_chunk") => {
                let text = update.pointer("/content/text").and_then(Value::as_str);
                if let (Some(turn), Some(text)) = (self.turn.as_mut(), text) {
                    if turn.message.len() + text.len() > MAX_MESSAGE {
                        return Err(ProtocolError::bounded(
                            "agy sent a message longer than 64 MiB",
                        ));
                    }
                    turn.message.push_str(text);
                }
            }
            Some("tool_call") => {
                let call: ToolCall = parse(update, "a tool call")?;
                if let Some(turn) = self.turn.as_mut() {
                    flush(turn, io);
                    // Only a turn's answer calls are kept, and the turn's end forgets them.
                    if call.name.is_some() && call.name == self.start.answer_tool {
                        if self.answer_calls.len() >= MAX_ANSWER_CALLS
                            || call.id.len() > MAX_CALL_ID
                        {
                            return Err(ProtocolError::bounded(
                                "agy left more than 16 answer calls open, or gave one an ID over 1 KiB",
                            ));
                        }
                        self.answer_calls.insert(call.id.clone());
                    }
                }
                // Titled by the tool's name and arguments, as the record reader titles it; a call
                // without a name keeps `agy`'s title.
                let (title, _) = match &call.name {
                    Some(name) => titled(name, call.raw_input.as_ref(), &self.start.skill_dirs),
                    None => (call.title.unwrap_or_default(), Vec::new()),
                };
                let kind = (call.name.as_deref().and_then(kind_of))
                    .unwrap_or_else(|| tool_kind(call.kind.as_deref()));
                io.emit(CodecEvent::Activity(ConversationUpdate::ToolCall {
                    title,
                    kind,
                    status: tool_status(call.status.as_deref()).unwrap_or(ToolStatus::Pending),
                    input: call.raw_input,
                    id: call.id,
                }));
            }
            Some("tool_call_update") => {
                let call: ToolCall = parse(update, "a tool call")?;
                let Some(status) = tool_status(call.status.as_deref()) else {
                    return Ok(());
                };
                let ended = matches!(status, ToolStatus::Completed | ToolStatus::Failed);
                let answer = ended && self.answer_calls.remove(&call.id);
                io.emit(CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                    id: call.id,
                    status,
                    output: call.raw_output,
                }));
                if answer {
                    io.emit(CodecEvent::AnswerToolEnded);
                }
            }
            Some("available_commands_update") => {
                let commands: Commands = parse(update, "the commands")?;
                self.commands = (commands.available_commands.into_iter())
                    .map(|command| command.name)
                    .collect();
            }
            _ => {}
        }
        Ok(())
    }

    fn permission(
        &mut self,
        id: Value,
        params: Value,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        let asked: PermissionRequest = parse(params, "a permission request")?;
        let tool = asked.tool_call.name.clone().unwrap_or_default();
        if self.permissions.allows(&tool) {
            let answer = option_answer(&asked.options, "allow_once");
            io.send_json(&json!({"jsonrpc": "2.0", "id": id, "result": answer}));
            return Ok(());
        }
        let request = RequestId::new(id.to_string());
        io.emit(CodecEvent::Request {
            id: request.clone(),
            request: HarnessRequest::Permission {
                title: (asked.tool_call.title.clone()).unwrap_or_else(|| tool.clone()),
                tool,
                input: asked.tool_call.raw_input,
                call: Some(asked.tool_call.id),
                session_scope: false,
            },
        });
        self.requests.insert(request, (id, asked.options));
        Ok(())
    }
}

/// The effort a model named with its level gives: its level, and whether that is the one asked
/// for, with the levels of the models `offered` that differ from it only in their level; `None`
/// for a model whose name does not end with one of the session's levels.
fn carried_effort(requested: Effort, model: &str, offered: &Offered) -> Option<EffortReport> {
    let levels = offered.levels();
    let stem_of = |model: &'_ str, level: &str| {
        model
            .strip_suffix(level)
            .and_then(|rest| rest.strip_suffix('-'))
            .map(str::to_owned)
    };
    let (stem, carried) = levels
        .iter()
        .find_map(|level| Some((stem_of(model, level)?, level.clone())))?;
    if carried == requested.as_str() {
        return Some(EffortReport::Applied(requested));
    }
    // One pass over the models finds the family's levels, kept in the session's order.
    let prefix = format!("{stem}-");
    let named: BTreeSet<&str> = (offered.models.iter())
        .filter_map(|other| other.strip_prefix(&prefix))
        .collect();
    let family = (levels.iter())
        .filter(|level| named.contains(level.as_str()))
        .cloned()
        .collect();
    Some(EffortReport::Adjusted {
        requested,
        applied: Some(carried),
        levels: family,
    })
}

/// Ends the message being streamed, if any, as the turn's latest complete message.
fn flush(turn: &mut Turn, io: &mut CodecIo) {
    if turn.message.is_empty() {
        return;
    }
    let text = std::mem::take(&mut turn.message);
    io.emit(CodecEvent::Activity(ConversationUpdate::AgentMessage {
        text: text.clone(),
    }));
    turn.answer = Some(text);
}

/// The answer that picks the option of `kind`, or cancels when `agy` offered none.
fn option_answer(options: &[PermissionOption], kind: &str) -> Value {
    match options.iter().find(|option| option.kind == kind) {
        Some(option) => json!({"outcome": {"outcome": "selected", "optionId": option.option_id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

fn parse<T: DeserializeOwned>(value: Value, what: &str) -> Result<T, ProtocolError> {
    serde_json::from_value(value).map_err(|error| {
        ProtocolError::bounded(&format!("agy sent {what} Pandra cannot read: {error}"))
    })
}

impl Codec for AntigravityCodec {
    fn start(&mut self, io: &mut CodecIo) {
        self.request(
            io,
            "initialize",
            &json!({"protocolVersion": 1, "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false}}),
            Pending::Initialize,
        );
    }

    fn receive(&mut self, line: &[u8], io: &mut CodecIo) -> Result<(), ProtocolError> {
        let message: Message = serde_json::from_slice(line).map_err(|error| {
            ProtocolError::bounded(&format!("agy wrote a line that is not JSON-RPC: {error}"))
        })?;
        match (message.method.clone(), message.id.clone()) {
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else {
                    return Err(ProtocolError::bounded(&format!(
                        "agy answered a request it was never sent: {id}"
                    )));
                };
                self.response(id, message, io)
            }
            (Some(method), None) if method == "session/update" => {
                let update: Update = parse(message.params.unwrap_or_default(), "an update")?;
                self.update(update.update, io)
            }
            (Some(method), Some(id)) if method == "session/request_permission" => {
                self.permission(id, message.params.unwrap_or_default(), io)
            }
            (Some(_), Some(id)) => {
                io.send_json(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": METHOD_NOT_FOUND, "message": "Method not found"}}));
                Ok(())
            }
            (_, None) => Ok(()),
        }
    }

    fn submit(
        &mut self,
        submission: &SubmissionId,
        prompt: &str,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        if !self.started || self.session.is_none() || self.turn.is_some() {
            return Err(CodecError::OutOfOrder);
        }
        let params =
            json!({"sessionId": self.session_id(), "prompt": [{"type": "text", "text": prompt}]});
        self.request(io, "session/prompt", &params, Pending::Prompt);
        self.turn = Some(Turn {
            submission: *submission,
            message: String::new(),
            answer: None,
        });
        Ok(())
    }

    fn can_steer(&self) -> bool {
        false
    }

    fn steer(
        &mut self,
        _submission: &SubmissionId,
        _text: &str,
        _voice: Voice,
        _io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }

    fn interrupt(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        if self.turn.is_none() {
            return Err(CodecError::OutOfOrder);
        }
        io.send_json(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session_id()}}));
        self.withdraw_requests(io);
        Ok(())
    }

    fn answer(
        &mut self,
        request: &RequestId,
        answer: RequestAnswer,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        let Some((_, options)) = self.requests.get(request) else {
            return Err(CodecError::UnknownRequest);
        };
        let result = match answer {
            RequestAnswer::Allow { .. } => option_answer(options, "allow_once"),
            RequestAnswer::Deny { .. } => option_answer(options, "reject_once"),
            RequestAnswer::Cancel => json!({"outcome": {"outcome": "cancelled"}}),
            _ => return Err(CodecError::AnswerMismatch),
        };
        let (native, _) = self.requests.remove(request).expect("the request waits");
        io.send_json(&json!({"jsonrpc": "2.0", "id": native, "result": result}));
        Ok(())
    }

    /// Never called: the run finds `agy`'s servers from the folders it writes
    /// (`Adapter::server_status_dir`).
    fn query_servers(&mut self, _io: &mut CodecIo) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }
}
