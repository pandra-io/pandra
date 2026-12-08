//! The codec for Pi's RPC mode, the protocol `pi --mode rpc` speaks, as Pi 1.5.2 does.

use std::collections::BTreeMap;

use pandra_harness::{
    Codec, CodecError, CodecEvent, CodecIo, ConversationStart, EffortReport, FailureKind,
    HarnessFailure, HarnessReport, HarnessRequest, InputAnswer, InputKind, InputQuestion,
    LoginReport, MAX_REASON, McpServerStatus, McpStatus, ModeReport, ProtocolError, RequestAnswer,
    RequestId, RetryCause, SkillDirs, SubmissionId, TurnEnd, Voice, cut,
};
use pandra_protocol::{ConversationUpdate, Effort, Outcome, ToolStatus, Usage};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::protocol::{
    AgentMessage, Commands, Diagnostic, Disposition, Incoming, Levels, ModelRef, Models, Outgoing,
    Response, State, UiAnswer, UiRequest,
};
use crate::tools::{titled, tool_kind};

/// The provider of the model Pi reports when no model has a login.
const NO_PROVIDER: &str = "unknown";

/// The command whose status message lists the MCP servers outside Pi's terminal interface.
const MCP_STATUS_PROMPT: &str = "/mcp";

/// How Pandra's hooks extension (`assets/pandra-hooks.js`) starts the notice of a prompt that a
/// `UserPromptSubmit` hook dropped, so its reason is told from Pi's own warnings.
const HOOK_DROP: &str = "The UserPromptSubmit hook blocked the prompt: ";

/// The ID of the one question of an extension's dialog.
const QUESTION: &str = "answer";

/// The most lines that are not JSON Pi may print before its first record. Pi 1.5.2's binary
/// prints its migrations' notices (`Migrated Project commands/ → prompts/`) with `console.log`,
/// which writes to standard output past the guard that moves other output of its RPC mode to
/// standard error; there are at most a few, and each is one line. A JSON line that is not a
/// record Pandra reads is a protocol error even then.
const MAX_NOTICES: u8 = 8;

/// What the codec knows about the run it speaks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecStart {
    /// The conversation the run started or resumed, whose session file Pi must report.
    pub conversation: ConversationStart,
    /// The thinking level the run asked for with `--thinking`, which Pi is asked to confirm.
    pub effort: Option<Effort>,
    /// The model the run asked for, as `<provider>/<id>`, or the bare ID when no provider was
    /// named, which Pi must report.
    pub model: Option<String>,
    /// The directories the run gave Pi to load skills from, below which a call that reads a
    /// `SKILL.md` is titled by the skill.
    pub skill_dirs: SkillDirs,
    /// Pi's name for the run's answer tool, whose calls' ends the codec reports; `None` for a run
    /// without one.
    pub answer_tool: Option<String>,
}

impl CodecStart {
    /// Returns the start of a run that asks for no effort, model, or skill directories.
    pub fn new(conversation: ConversationStart) -> CodecStart {
        CodecStart {
            conversation,
            effort: None,
            model: None,
            skill_dirs: SkillDirs::default(),
            answer_tool: None,
        }
    }
}

/// The codec for one Pi process in RPC mode.
///
/// It sends `get_state`, `get_available_models`, `get_commands`, and, for an effort,
/// `get_available_thinking_levels` to start, and reports `Ready` once each is answered; prompts
/// as `prompt` commands whose `id` is the submission; `abort` to stop a turn; and the prompt
/// `/mcp` to ask for the MCP servers' statuses. Commands it sends itself are numbered `pandra-1`,
/// `pandra-2`, and so on. A turn ends at `agent_settled`, after Pi's retries.
#[derive(Debug)]
pub struct PiCodec {
    start: CodecStart,
    /// The conversation ID: the stem of the session file Pi must report.
    native: String,
    /// How many commands the codec sent itself.
    sent: u64,
    /// The startup commands not answered yet, by their ID.
    startup: BTreeMap<String, Startup>,
    /// The startup answers, until each one is in.
    answers: Answers,
    /// Whether `Ready` was reported or the start failed.
    started: bool,
    /// Whether an RPC record arrived; until one does, a line that is not JSON is a notice.
    heard: bool,
    /// How many notices arrived before the first RPC record.
    notices: u8,
    /// The prompts written whose turn has not ended, oldest first, and the messages that started
    /// a turn of their own.
    pending: Vec<Prompt>,
    /// The messages written that Pi has not answered yet, with the text sent.
    answering: Vec<(Prompt, String)>,
    /// The messages Pi answered `queued` that are still in its steering queue, each with the text
    /// it was queued as.
    queued: Vec<(SubmissionId, String)>,
    /// How many entries Pi's steering queue had at its last `queue_update`.
    steering_len: usize,
    /// The entry the last `queue_update` added to the steering queue, which a `queued` answer
    /// names as its message's text.
    added: Option<String>,
    /// Whether the conversation was reported as stored.
    persisted: bool,
    /// What the current turn's assistant messages said and used.
    turn: Turn,
    /// Extension dialogs that wait for an answer, with the options of a `select`.
    requests: BTreeMap<RequestId, Vec<String>>,
    /// The `/mcp` prompts not answered yet, by their ID, with the last status message each
    /// received.
    mcp: BTreeMap<String, Option<String>>,
    /// The last `warning` notice since the last prompt or message was sent, cut to a reason's
    /// length: the reason Pandra's hooks extension gives when a hook drops it, or Pi's own.
    warning: Option<String>,
}

/// The refusal of `submission`, with Pi's error, or the disposition it answered instead of
/// `started` or `queued` and the warning Pi showed since the prompt was sent. Pi answers
/// `handled` both to a prompt that an input handler dropped, as Pandra's hooks extension does
/// with a warning that starts with [`HOOK_DROP`], and to a command it ran itself, such as `/mcp`,
/// or `/llama` with a warning of Pi's own.
fn rejected(
    submission: SubmissionId,
    error: Option<String>,
    disposition: Option<&str>,
    warning: Option<String>,
) -> CodecEvent {
    let reason = match (error, disposition, warning) {
        (Some(error), _, _) => error,
        (None, Some("handled"), Some(warning)) => match warning.strip_prefix(HOOK_DROP) {
            Some(reason) => format!("Pi dropped the prompt: {reason}"),
            None => format!("Pi handled the prompt without starting a turn: {warning}"),
        },
        (None, Some("handled"), None) => "Pi handled the prompt without starting a turn".to_owned(),
        (None, Some(disposition), _) => format!("Pi's prompt disposition: {disposition}"),
        (None, None, _) => "Pi did not take the prompt".to_owned(),
    };
    CodecEvent::Rejected {
        submission,
        reason: cut(&reason, MAX_REASON),
    }
}

/// A startup command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Startup {
    State,
    Models,
    Commands,
    Levels,
}

/// The startup answers.
#[derive(Debug, Default)]
struct Answers {
    state: Option<State>,
    models: Option<Vec<ModelRef>>,
    commands: Option<Vec<String>>,
    levels: Option<Vec<String>>,
}

/// A prompt written whose turn has not ended.
#[derive(Debug)]
struct Prompt {
    id: SubmissionId,
    uuid: String,
    /// Whether Pi answered that it started a run for it.
    started: bool,
}

/// What the current turn's assistant messages said and used.
#[derive(Debug, Default)]
struct Turn {
    /// The text of the last assistant message.
    answer: Option<String>,
    /// Why the last assistant message failed, when it ended with `error`.
    error: Option<HarnessFailure>,
    usage: Option<Usage>,
}

/// The HTTP status of refused credentials.
const UNAUTHORIZED: u64 = 401;

/// The diagnostics in which Pi records the HTTP status of a response that failed, as
/// `details.status`: its own messages API's and Bedrock's.
const RESPONSE_FAILURES: [&str; 2] = ["pi_messages_response_failure", "bedrock_response_failure"];

/// The HTTP status that a response-failure diagnostic among `diagnostics` gives as a number.
fn response_status(diagnostics: &[Diagnostic]) -> Option<u64> {
    diagnostics
        .iter()
        .filter(|diagnostic| RESPONSE_FAILURES.contains(&diagnostic.kind.as_str()))
        .find_map(|diagnostic| diagnostic.details.as_ref()?.status.0)
}

/// Whether the error of a failed request says that the model's API rejected the credential with a
/// 401, for a request whose diagnostics give no status. The status is then read where Pi writes it
/// and as Pi's own status check (`isContextOverflow`'s 413) reads it: after a provider's
/// `NAME API error (` prefix in any case, or as the bare status an SDK's error starts with.
fn is_unauthorized(error: &str) -> bool {
    let named = error
        .to_ascii_lowercase()
        .split_once(" api error (")
        .is_some_and(|(name, rest)| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '-'))
                && rest.starts_with("401):")
        });
    let bare = error.strip_prefix("401").is_some_and(|rest| {
        rest.is_empty() || rest.starts_with(|c: char| c == ':' || c.is_whitespace())
    });
    named || bare
}

/// The ID of the conversation a run starts or resumes: the session's UUID for a new one.
pub(crate) fn native_id(conversation: &ConversationStart) -> String {
    match conversation {
        ConversationStart::New { session } => session.as_uuid(),
        ConversationStart::Resume { native, .. } => native.clone(),
    }
}

impl PiCodec {
    /// Makes the codec for a process launched as `start` says.
    pub fn new(start: CodecStart) -> Self {
        let native = native_id(&start.conversation);
        Self {
            start,
            native,
            sent: 0,
            startup: BTreeMap::new(),
            answers: Answers::default(),
            started: false,
            heard: false,
            notices: 0,
            pending: Vec::new(),
            answering: Vec::new(),
            queued: Vec::new(),
            steering_len: 0,
            added: None,
            persisted: false,
            turn: Turn::default(),
            requests: BTreeMap::new(),
            mcp: BTreeMap::new(),
            warning: None,
        }
    }

    fn next_id(&mut self) -> String {
        self.sent += 1;
        format!("pandra-{}", self.sent)
    }

    fn on_response(&mut self, response: Response, io: &mut CodecIo) -> Result<(), ProtocolError> {
        let Some(id) = response.id.clone() else {
            return Ok(());
        };
        if let Some(command) = self.startup.remove(&id) {
            return self.on_startup(command, response, io);
        }
        if let Some(status) = self.mcp.remove(&id) {
            // An extension of the user's that took `/mcp` over would have started a turn.
            if disposition_of(response.data).as_deref() != Some("handled") {
                return Err(ProtocolError::bounded(
                    "Pi did not handle /mcp as its command",
                ));
            }
            io.emit(CodecEvent::McpServers(
                status.as_deref().map_or_default(mcp_statuses),
            ));
            return Ok(());
        }
        if let Some(index) = self
            .answering
            .iter()
            .position(|(message, _)| message.uuid == id)
        {
            let (message, text) = self.answering.remove(index);
            self.on_message_answer(message, text, response, io);
            return Ok(());
        }
        let Some(prompt) = self.pending.iter_mut().find(|prompt| prompt.uuid == id) else {
            return Ok(());
        };
        let submission = prompt.id;
        let disposition = disposition_of(response.data);
        match disposition.as_deref() {
            // Pi answers `queued` only to a prompt sent with a streaming behavior, which `submit`
            // never sends; a prompt while Pi works is refused.
            Some("started") if response.success => {
                prompt.started = true;
                io.emit(CodecEvent::Accepted { submission });
            }
            _ => {
                self.pending.retain(|prompt| prompt.id != submission);
                let warning = self.warning.take();
                io.emit(rejected(
                    submission,
                    response.error,
                    disposition.as_deref(),
                    warning,
                ));
            }
        }
        Ok(())
    }

    /// Reads Pi's answer to the message `message`, sent as `text`: queued in the steering queue as
    /// the entry its `queue_update` added, the start of a turn it owns, or refused.
    fn on_message_answer(
        &mut self,
        message: Prompt,
        text: String,
        response: Response,
        io: &mut CodecIo,
    ) {
        let submission = message.id;
        let disposition = disposition_of(response.data);
        match disposition.as_deref() {
            Some("queued") if response.success => {
                io.emit(CodecEvent::Accepted { submission });
                let queued = self.added.take().unwrap_or(text);
                self.queued.push((submission, queued));
            }
            Some("started") if response.success => {
                io.emit(CodecEvent::Accepted { submission });
                self.pending.push(Prompt {
                    started: true,
                    ..message
                });
            }
            _ => {
                let warning = self.warning.take();
                io.emit(rejected(
                    submission,
                    response.error,
                    disposition.as_deref(),
                    warning,
                ));
            }
        }
    }

    /// Follows Pi's steering queue: a message of ours whose queued text left it was delivered to
    /// the agent, which read it.
    fn on_queue_update(&mut self, steering: &[String], io: &mut CodecIo) {
        self.added = (steering.len() > self.steering_len)
            .then(|| steering.last().cloned())
            .flatten();
        self.steering_len = steering.len();
        self.queued.retain(|(submission, text)| {
            let left = !steering.contains(text);
            if left {
                io.emit(CodecEvent::Read {
                    submission: *submission,
                });
            }
            !left
        });
    }

    fn on_startup(
        &mut self,
        command: Startup,
        response: Response,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        if !response.success {
            let error = response.error.unwrap_or_default();
            return Err(ProtocolError::bounded(&format!(
                "Pi refused a startup command: {error}"
            )));
        }
        let data = response.data.unwrap_or_default();
        match command {
            Startup::State => self.answers.state = Some(read(data, "get_state")?),
            Startup::Models => {
                self.answers.models = Some(read::<Models>(data, "get_available_models")?.models);
            }
            Startup::Commands => {
                let commands: Commands = read(data, "get_commands")?;
                self.answers.commands =
                    Some(commands.commands.into_iter().map(|c| c.name).collect());
            }
            Startup::Levels => {
                self.answers.levels =
                    Some(read::<Levels>(data, "get_available_thinking_levels")?.levels);
            }
        }
        if self.startup.is_empty() {
            self.started = true;
            self.ready(io)?;
        }
        Ok(())
    }

    /// Reports the conversation and `Ready` from the startup answers, or why the run cannot start.
    fn ready(&mut self, io: &mut CodecIo) -> Result<(), ProtocolError> {
        let answers = std::mem::take(&mut self.answers);
        let state = answers.state.expect("get_state is a startup command");
        let models = answers
            .models
            .expect("get_available_models is a startup command");
        let file = state.session_file.unwrap_or_default();
        let expected = format!("{}.jsonl", self.native);
        if file.rsplit('/').next() != Some(expected.as_str()) {
            return Err(ProtocolError::bounded(&format!(
                "Pi opened the session file {file}, not {expected}"
            )));
        }
        if matches!(self.start.conversation, ConversationStart::Resume { .. })
            && state.message_count == 0
        {
            io.emit(CodecEvent::HarnessFailed(HarnessFailure {
                kind: FailureKind::ConversationNotFound,
                message: format!("Pi's session file {expected} holds no conversation"),
            }));
            return Ok(());
        }
        let model = state.model.filter(|model| model.provider != NO_PROVIDER);
        let named = model
            .as_ref()
            .map(|model| format!("{}/{}", model.provider, model.id));
        // A model named without its provider is Pi's to find by its ID.
        if let Some(wanted) = &self.start.model
            && named.as_ref() != Some(wanted)
            && model.as_ref().is_none_or(|model| &model.id != wanted)
        {
            io.emit(CodecEvent::HarnessFailed(HarnessFailure {
                kind: FailureKind::ModelNotFound,
                message: format!(
                    "Pi runs the model {}, not {wanted}",
                    named.as_deref().unwrap_or("none")
                ),
            }));
            return Ok(());
        }
        let login = match &model {
            Some(model) if models.iter().any(|m| m.provider == model.provider) => {
                LoginReport::Present
            }
            _ => LoginReport::Absent,
        };
        let known = model.as_ref().is_some_and(|model| models.contains(model));
        let effort = match self.start.effort {
            None => EffortReport::NotRequested,
            Some(requested) if !known => EffortReport::Unconfirmed { requested },
            Some(requested) if state.thinking_level == requested.as_str() => {
                EffortReport::Applied(requested)
            }
            Some(requested) => EffortReport::Adjusted {
                requested,
                applied: Some(state.thinking_level),
                levels: answers.levels.unwrap_or_default(),
            },
        };
        io.emit(CodecEvent::Conversation {
            id: self.native.clone(),
            path: Some(file),
        });
        io.emit(CodecEvent::Ready(HarnessReport {
            permission_mode: ModeReport::NotApplicable,
            login,
            model: named,
            effort,
            commands: answers.commands.unwrap_or_default(),
        }));
        Ok(())
    }

    fn on_message_end(&mut self, message: AgentMessage, io: &mut CodecIo) {
        match message.role.as_str() {
            "user" if !self.persisted && !self.pending.is_empty() => {
                self.persisted = true;
                io.emit(CodecEvent::Persisted);
            }
            "assistant" => {
                let text = text_of(&message.content);
                if let Some(text) = &text {
                    io.emit(CodecEvent::Activity(ConversationUpdate::AgentMessage {
                        text: text.clone(),
                    }));
                }
                if let Some(used) = &message.usage {
                    let usage = self.turn.usage.get_or_insert(Usage {
                        input_tokens: Some(0),
                        output_tokens: Some(0),
                        cached_input_tokens: Some(0),
                        cost_usd: None,
                    });
                    add(
                        &mut usage.input_tokens,
                        used.input + used.cache_read + used.cache_write,
                    );
                    add(&mut usage.output_tokens, used.output);
                    add(&mut usage.cached_input_tokens, used.cache_read);
                    if let Some(cost) = used.cost.as_ref().and_then(|cost| cost.total) {
                        usage.cost_usd = Some(usage.cost_usd.unwrap_or(0.0) + cost);
                    }
                }
                self.turn.error = (message.stop_reason.as_deref() == Some("error")).then(|| {
                    let error = message.error_message.unwrap_or_default();
                    let unauthorized = response_status(&message.diagnostics)
                        .map_or_else(|| is_unauthorized(&error), |status| status == UNAUTHORIZED);
                    HarnessFailure {
                        kind: if unauthorized {
                            FailureKind::AuthenticationFailed
                        } else {
                            FailureKind::Api
                        },
                        message: error,
                    }
                });
                self.turn.answer = text;
            }
            _ => {}
        }
    }

    fn on_ui_request(&mut self, request: UiRequest, io: &mut CodecIo) {
        let title = request.title.unwrap_or_default();
        let kind = match request.method.as_str() {
            "confirm" => InputKind::Confirm,
            "select" => InputKind::Choice {
                options: request.options.clone().unwrap_or_default(),
                multiple: false,
            },
            "input" => InputKind::Text,
            "editor" => InputKind::Editor,
            "notify" => {
                match (request.notify_type.as_deref(), request.message) {
                    (Some("info"), Some(message)) => {
                        for status in self.mcp.values_mut() {
                            *status = Some(message.clone());
                        }
                    }
                    (Some("warning"), Some(message)) => {
                        self.warning = Some(cut(&message, MAX_REASON));
                    }
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        let text = match request.message {
            Some(message) if !message.is_empty() => format!("{title}\n{message}"),
            _ => title,
        };
        let id = RequestId::new(request.id);
        self.requests
            .insert(id.clone(), request.options.unwrap_or_default());
        io.emit(CodecEvent::Request {
            id,
            request: HarnessRequest::Input {
                questions: vec![InputQuestion {
                    id: QUESTION.to_owned(),
                    text,
                    kind,
                }],
            },
        });
    }

    /// Ends the oldest prompt's turn: `Interrupted` after an `abort`, otherwise `Completed`
    /// unless its last assistant message failed.
    fn on_settled(&mut self, settled: Outcome, io: &mut CodecIo) {
        for id in std::mem::take(&mut self.requests).into_keys() {
            io.emit(CodecEvent::RequestWithdrawn { id });
        }
        let turn = std::mem::take(&mut self.turn);
        // A message still queued stays in Pi's queue unread: Pi started no turn for it, and
        // sending it again would run Pi's command check and input handlers on the processed text.
        for (submission, _) in std::mem::take(&mut self.queued) {
            io.emit(CodecEvent::Unread { submission });
        }
        self.added = None;
        if self.pending.is_empty() {
            return;
        }
        let prompt = self.pending.remove(0);
        let (outcome, failure) = match (settled, turn.error) {
            (Outcome::Completed, Some(failure)) => (Outcome::Failed, Some(failure)),
            (outcome, _) => (outcome, None),
        };
        io.emit(CodecEvent::TurnEnded(TurnEnd {
            submission: Some(prompt.id),
            answer: turn.answer.filter(|_| outcome == Outcome::Completed),
            outcome,
            structured: None,
            usage: turn.usage.unwrap_or(Usage {
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
            }),
            failure,
        }));
    }
}

impl Codec for PiCodec {
    fn start(&mut self, io: &mut CodecIo) {
        let mut commands = vec![Startup::State, Startup::Models, Startup::Commands];
        if self.start.effort.is_some() {
            commands.push(Startup::Levels);
        }
        for command in commands {
            let id = self.next_id();
            io.send_json(&match command {
                Startup::State => Outgoing::GetState { id: &id },
                Startup::Models => Outgoing::GetAvailableModels { id: &id },
                Startup::Commands => Outgoing::GetCommands { id: &id },
                Startup::Levels => Outgoing::GetAvailableThinkingLevels { id: &id },
            });
            self.startup.insert(id, command);
        }
    }

    fn receive(&mut self, line: &[u8], io: &mut CodecIo) -> Result<(), ProtocolError> {
        let record: Incoming = match serde_json::from_slice(line) {
            Ok(record) => record,
            Err(error) if !error.is_data() && !self.heard && self.notices < MAX_NOTICES => {
                self.notices += 1;
                return Ok(());
            }
            Err(error) => {
                return Err(ProtocolError::bounded(&format!(
                    "a line is not an RPC record: {error}"
                )));
            }
        };
        self.heard = true;
        match record {
            Incoming::Response(response) => self.on_response(response, io)?,
            Incoming::MessageEnd { message } => self.on_message_end(message, io),
            Incoming::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => io.emit(CodecEvent::Activity(ConversationUpdate::ToolCall {
                id: tool_call_id,
                kind: tool_kind(&tool_name),
                title: titled(&tool_name, args.as_ref(), &self.start.skill_dirs).0,
                status: ToolStatus::InProgress,
                input: args,
            })),
            Incoming::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => {
                io.emit(CodecEvent::Activity(ConversationUpdate::ToolCallUpdate {
                    id: tool_call_id,
                    status: if is_error {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Completed
                    },
                    output: result,
                }));
                if self.start.answer_tool.as_deref() == Some(tool_name.as_str()) {
                    io.emit(CodecEvent::AnswerToolEnded);
                }
            }
            Incoming::AutoRetryStart => io.emit(CodecEvent::Retrying {
                cause: RetryCause::Other,
            }),
            Incoming::AgentSettled { aborted } => {
                let settled = if aborted {
                    Outcome::Interrupted
                } else {
                    Outcome::Completed
                };
                self.on_settled(settled, io);
            }
            Incoming::ExtensionUiRequest(request) => self.on_ui_request(request, io),
            Incoming::QueueUpdate { steering } => self.on_queue_update(&steering, io),
            Incoming::Other => {}
        }
        Ok(())
    }

    fn submit(
        &mut self,
        submission: &SubmissionId,
        prompt: &str,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        if !self.started {
            return Err(CodecError::OutOfOrder);
        }
        let uuid = submission.as_uuid();
        io.send_json(&Outgoing::Prompt {
            id: &uuid,
            message: prompt,
            streaming_behavior: None,
        });
        self.warning = None;
        self.pending.push(Prompt {
            id: *submission,
            uuid,
            started: false,
        });
        Ok(())
    }

    /// True once Pi is ready, while every prompt of ours has started its run, and no message of
    /// ours waits for Pi's answer or in its steering queue: Pi prepares prompts concurrently, so
    /// a message could start a turn before the prompt, and a later one could start a turn that
    /// reads a message the run reports unread.
    fn can_steer(&self) -> bool {
        self.started
            && self.pending.iter().all(|prompt| prompt.started)
            && self.answering.is_empty()
            && self.queued.is_empty()
    }

    /// Sends `prompt` with `streamingBehavior: "steer"`, which Pi queues while a run streams and
    /// starts a run with otherwise. Pi marks no message as another agent's, so `voice` changes
    /// nothing.
    fn steer(
        &mut self,
        submission: &SubmissionId,
        text: &str,
        _voice: Voice,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        if !self.can_steer() {
            return Err(CodecError::OutOfOrder);
        }
        let uuid = submission.as_uuid();
        io.send_json(&Outgoing::Prompt {
            id: &uuid,
            message: text,
            streaming_behavior: Some("steer"),
        });
        self.warning = None;
        let message = Prompt {
            id: *submission,
            uuid,
            started: false,
        };
        self.answering.push((message, text.to_owned()));
        Ok(())
    }

    fn interrupt(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        if self.pending.is_empty() {
            return Err(CodecError::OutOfOrder);
        }
        let id = self.next_id();
        io.send_json(&Outgoing::Abort { id: &id });
        Ok(())
    }

    fn answer(
        &mut self,
        request: &RequestId,
        answer: RequestAnswer,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        let Some(options) = self.requests.get(request) else {
            return Err(CodecError::UnknownRequest);
        };
        let answer = match answer {
            RequestAnswer::Cancel => UiAnswer::Cancelled { cancelled: true },
            RequestAnswer::Input { answers } => match answers.as_slice() {
                [(_, InputAnswer::Confirm(confirmed))] => UiAnswer::Confirmed {
                    confirmed: *confirmed,
                },
                [(_, InputAnswer::Text(value))] => UiAnswer::Value {
                    value: value.clone(),
                },
                [(_, InputAnswer::Choice(chosen))] => match chosen.as_slice() {
                    [index] => UiAnswer::Value {
                        value: options
                            .get(*index)
                            .ok_or(CodecError::AnswerMismatch)?
                            .clone(),
                    },
                    _ => return Err(CodecError::AnswerMismatch),
                },
                _ => return Err(CodecError::AnswerMismatch),
            },
            _ => return Err(CodecError::AnswerMismatch),
        };
        self.requests.remove(request);
        io.send_json(&Outgoing::ExtensionUiResponse {
            id: request.as_str(),
            answer,
        });
        Ok(())
    }

    /// Sends the prompt `/mcp`, which Pi handles as its command: it answers with an `info`
    /// message of one line per server and the disposition `handled`, which ends no turn.
    fn query_servers(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        if !self.started {
            return Err(CodecError::OutOfOrder);
        }
        let id = self.next_id();
        io.send_json(&Outgoing::Prompt {
            id: &id,
            message: MCP_STATUS_PROMPT,
            streaming_behavior: None,
        });
        self.mcp.insert(id, None);
        Ok(())
    }
}

/// The servers of Pi's `/mcp` status message: each line `<name>: <state>...`, followed by
/// indented lines of its error. The state is the text up to the first `,` or ` (`.
fn mcp_statuses(message: &str) -> Vec<McpServerStatus> {
    let mut statuses: Vec<McpServerStatus> = Vec::new();
    for line in message.lines() {
        // The servers' lines come first; Pi's own lines after them hold text from `mcp.json`.
        if line.starts_with("config error: ") || line.starts_with("overridden: ") {
            break;
        }
        if let Some(error) = line.strip_prefix("    ") {
            if let Some(last) = statuses.last_mut() {
                let joined = match last.error.take() {
                    Some(earlier) => format!("{earlier}\n{error}"),
                    None => error.to_owned(),
                };
                last.error = Some(cut(&joined, MAX_REASON));
            }
            continue;
        }
        let Some((name, rest)) = line.split_once(": ") else {
            continue;
        };
        let end = [rest.find(','), rest.find(" (")]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(rest.len());
        let state = &rest[..end];
        statuses.push(McpServerStatus {
            name: name.to_owned(),
            status: match state {
                "connected" => McpStatus::Connected,
                "starting" | "connecting" => McpStatus::Pending,
                "failed" => McpStatus::Failed,
                "needs sign-in" => McpStatus::NeedsAuth,
                other => McpStatus::Other(cut(other, MAX_REASON)),
            },
            error: None,
        });
    }
    statuses
}

/// The disposition of a `prompt` response's `data`.
fn disposition_of(data: Option<Value>) -> Option<String> {
    data.and_then(|data| serde_json::from_value::<Disposition>(data).ok())
        .map(|data| data.disposition)
}

/// The text blocks of a message's content, joined, or `None` when it has none.
fn text_of(content: &Value) -> Option<String> {
    let texts: Vec<&str> = content
        .as_array()?
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.concat())
}

fn add(total: &mut Option<u64>, more: u64) {
    *total = Some(total.unwrap_or(0).saturating_add(more));
}

fn read<T: DeserializeOwned>(data: Value, command: &str) -> Result<T, ProtocolError> {
    serde_json::from_value(data).map_err(|error| {
        ProtocolError::bounded(&format!("the {command} response does not read: {error}"))
    })
}
