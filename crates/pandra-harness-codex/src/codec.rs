//! The codec for the app server's JSON-RPC protocol: the handshake that opens the run's thread,
//! its turns, the server's requests, and its failures.
//!
//! The codec opens the thread itself (`thread/start` or `thread/resume`), so the harness is ready
//! only once the thread is: the run's permission mode, its login, its model, and the effort level
//! that applies are all known before the first prompt.

mod hook_trust;
mod report;
mod steer;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use pandra_harness::jsonrpc::{METHOD_NOT_FOUND, PendingRequests};
use pandra_harness::{
    AllowScope, Codec, CodecError, CodecEvent, CodecIo, ConversationStart, DeliveredHook,
    EffortReport, FailureKind, HarnessFailure, HarnessReport, HarnessRequest, InputQuestion,
    LaunchPlace, LoginReport, McpServerStatus, McpStatus, ModeReport, ProtocolError, RequestAnswer,
    RequestId, RetryCause, SkillDirs, SubmissionId, TurnEnd, Voice, nearest_level,
};
use pandra_protocol::{ConversationUpdate, Effort, Outcome, PermissionMode};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

pub(crate) use self::hook_trust::{HookTrustCodec, TrustExchange};
use self::report::{
    is_provider_mismatch, is_unauthorized, login_report, mode_report, thread_failure,
    turn_failure_kind, turn_usage,
};
use crate::config;
use crate::items;
use crate::mcp::MCP_SERVERS;
use crate::protocol::{
    AccountRead, CompletedTurn, ErrorNotification, Incoming, ItemNotification, ListedModel,
    ModelPage, PlanUpdated, RequestResolved, RpcError, ServerStatus, ThreadOpened,
    TokenUsageUpdated, Tokens, TurnCompleted, TurnStarted,
};
use crate::tools;

/// The notifications the run does not read, which the server leaves out: the deltas of messages,
/// reasoning, command output, and diffs, whose complete forms arrive as items.
const OPTED_OUT: [&str; 5] = [
    "item/agentMessage/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/textDelta",
    "item/commandExecution/outputDelta",
    "turn/diff/updated",
];

/// The name the codec gives the app server for its client.
const CLIENT_NAME: &str = "pandra";

/// The parameters of `initialize`, which name Pandra's client.
pub(crate) fn initialize_params() -> Value {
    json!({
        "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
        "capabilities": { "experimentalApi": false, "optOutNotificationMethods": OPTED_OUT },
    })
}

/// The decision of a command approval that allows such commands for the rest of the session.
const ACCEPT_FOR_SESSION: &str = "acceptForSession";

/// What the adapter starts the codec with.
#[derive(Clone)]
pub struct CodecStart {
    /// Whether the run opens a new thread or resumes one.
    pub conversation: ConversationStart,
    /// The run's permission mode.
    pub permission: PermissionMode,
    /// Where Codex runs.
    pub place: LaunchPlace,
    /// The model to request; `None` lets Codex choose.
    pub model: Option<String>,
    /// The effort level to request.
    pub effort: Option<Effort>,
    /// The JSON Schema the final answer must match, sent with every turn.
    pub output_schema: Option<Value>,
    /// Configuration of the thread that travels only to the harness, such as the run's MCP
    /// servers, as dotted keys; empty for none.
    pub thread_config: Map<String, Value>,
    /// The directories the run gave Codex to load skills from, below which a command that reads a
    /// `SKILL.md` is titled by the skill.
    pub skill_dirs: SkillDirs,
    /// The hooks the run gives Codex, which it trusts before it opens the thread; empty for none.
    pub hooks: Vec<DeliveredHook>,
    /// The home's `config.toml` where Codex runs, from which it reads `hooks`.
    pub config: PathBuf,
}

impl CodecStart {
    /// Returns the start of a run on the host that asks for no model, effort, schema, thread
    /// configuration, skill directories, or hooks.
    pub fn new(conversation: ConversationStart, permission: PermissionMode) -> CodecStart {
        CodecStart {
            conversation,
            permission,
            place: LaunchPlace::Host,
            model: None,
            effort: None,
            output_schema: None,
            thread_config: Map::new(),
            skill_dirs: SkillDirs::default(),
            hooks: Vec::new(),
            config: PathBuf::new(),
        }
    }
}

/// Shows the thread's configuration by key only: its values can hold secrets.
impl fmt::Debug for CodecStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&String> = self.thread_config.keys().collect();
        f.debug_struct("CodecStart")
            .field("conversation", &self.conversation)
            .field("permission", &self.permission)
            .field("place", &self.place)
            .field("model", &self.model)
            .field("effort", &self.effort)
            .field("output_schema", &self.output_schema.as_ref().map(|_| "..."))
            .field("thread_config", &keys)
            .field("skill_dirs", &self.skill_dirs)
            .field("hooks", &self.hooks)
            .field("config", &self.config)
            .finish()
    }
}

/// What a request of the codec's waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    /// `initialize`.
    Initialize,
    /// A request of the hooks' trust.
    Trust,
    /// `account/read`.
    Account,
    /// `thread/start` or `thread/resume`.
    Thread,
    /// A page of `model/list`.
    Models,
    /// `turn/start`, of the prompt's turn or a message's.
    TurnStart,
    /// `turn/interrupt`.
    Interrupt,
    /// `turn/steer`.
    Steer,
}

/// A request of the server's that waits for an answer, by the answer it takes.
#[derive(Debug)]
enum Pending {
    /// An approval, answered with a `decision`; `session` when the request offers to allow
    /// such calls for the rest of the session.
    Decision { session: bool },
    /// Extra permissions, answered with the permissions granted.
    Permissions {
        /// What was asked for, which an allow grants.
        requested: Value,
    },
    /// Questions for the user.
    Input {
        /// The questions, whose options an answer picks by index.
        questions: Vec<InputQuestion>,
    },
    /// An MCP server's elicitation.
    Elicitation,
}

/// The turn that runs, from the `turn/start` written until `turn/completed`.
#[derive(Debug)]
struct Turn {
    /// The prompt that started it.
    submission: SubmissionId,
    /// Codex's ID for it, once `turn/start` answered.
    id: Option<String>,
    /// Whether an interrupt waits for the ID.
    interrupt: bool,
    /// The thread's token totals before the turn.
    baseline: Option<Tokens>,
    /// The tokens of the turn's last model request.
    last: Option<Tokens>,
    /// The last agent message of the turn.
    answer: Option<String>,
}

/// What the handshake learned so far.
#[derive(Debug, Default)]
struct Handshake {
    /// The login, once `account/read` answered.
    login: Option<LoginReport>,
    /// The thread, once it is open.
    thread: Option<Opened>,
    /// The models listed so far, while `model/list` pages arrive.
    models: Vec<ListedModel>,
    /// The effort report, once it is known.
    effort: Option<EffortReport>,
}

/// An open thread, as the handshake reports it.
#[derive(Debug, Clone)]
struct Opened {
    id: String,
    path: Option<String>,
    model: Option<String>,
    mode: ModeReport,
}

/// The Codex app server's protocol, read and written without I/O.
#[derive(Debug)]
pub struct CodexCodec {
    start: CodecStart,
    /// The codec's requests that wait for an answer, by ID.
    waiting: PendingRequests<Waiting>,
    /// The handshake, until the harness is ready.
    handshake: Option<Handshake>,
    /// The trust of the run's hooks, until Codex trusts them; `None` without hooks.
    trust: Option<TrustExchange>,
    /// The run's thread, once it is open.
    thread: Option<String>,
    /// The effort level `turn/start` sends, in Codex's name.
    effort: Option<String>,
    /// The turn that runs.
    turn: Option<Turn>,
    /// How the last turn ended, after which a message's turn starts only when it completed.
    ended: Option<Outcome>,
    /// The message whose `turn/steer` Codex has not taken.
    steering: Option<steer::Steering>,
    /// The messages Codex took into the running turn that the model has not read yet.
    taken: Vec<steer::Taken>,
    /// The thread's token totals, as Codex last reported them.
    totals: Option<Tokens>,
    /// The server's requests that wait for an answer, with the ID Codex gave each.
    pending: BTreeMap<RequestId, (Value, Pending)>,
    /// The paths of the file changes the turn started, by item ID, which their approvals name.
    file_changes: BTreeMap<String, String>,
    /// The statuses of the run's MCP servers, by name, as Codex last pushed them.
    servers: BTreeMap<String, McpServerStatus>,
}

impl CodexCodec {
    /// Makes the codec for one run.
    pub fn new(mut start: CodecStart) -> Self {
        // Every server is starting until Codex says otherwise, which it does only after the
        // thread's answer.
        let servers = start
            .thread_config
            .get(MCP_SERVERS)
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|servers| servers.keys())
            .map(|name| {
                let status = McpServerStatus {
                    name: name.clone(),
                    status: McpStatus::Pending,
                    error: None,
                };
                (name.clone(), status)
            })
            .collect();
        let hooks = std::mem::take(&mut start.hooks);
        let trust = (!hooks.is_empty()).then(|| TrustExchange::new(hooks, start.config.clone()));
        Self {
            start,
            waiting: PendingRequests::default(),
            handshake: Some(Handshake::default()),
            trust,
            thread: None,
            effort: None,
            turn: None,
            ended: None,
            steering: None,
            taken: Vec::new(),
            totals: None,
            pending: BTreeMap::new(),
            file_changes: BTreeMap::new(),
            servers,
        }
    }

    /// Writes the request `method` with `params`, waiting for its answer as `waiting`.
    fn request(&mut self, method: &str, params: &Value, waiting: Waiting, io: &mut CodecIo) {
        let id = self.waiting.allocate(waiting);
        io.send_json(&json!({ "id": id, "method": method, "params": params }));
    }

    /// The approval and sandbox parameters of the run's permission mode.
    fn mode_params(&self, params: &mut Map<String, Value>) {
        let config = if self.start.thread_config.is_empty() {
            Value::Null
        } else {
            Value::Object(self.start.thread_config.clone())
        };
        params.insert("config".into(), config);
        config::set_permission(self.start.permission, self.start.place, params);
    }

    /// Writes `account/read` and the request that opens the thread.
    fn open_thread(&mut self, io: &mut CodecIo) {
        self.request(
            "account/read",
            &json!({ "refreshToken": false }),
            Waiting::Account,
            io,
        );
        let mut params = Map::new();
        let method = match &self.start.conversation {
            ConversationStart::New { .. } => {
                params.insert("cwd".into(), Value::Null);
                params.insert("model".into(), self.start.model.clone().into());
                "thread/start"
            }
            ConversationStart::Resume { native, .. } => {
                params.insert("threadId".into(), native.clone().into());
                params.insert("excludeTurns".into(), true.into());
                // Without one, Codex resumes with the model the thread was started with.
                if let Some(model) = &self.start.model {
                    params.insert("model".into(), model.clone().into());
                }
                "thread/resume"
            }
        };
        self.mode_params(&mut params);
        self.request(method, &Value::Object(params), Waiting::Thread, io);
    }

    /// Asks for a page of the models, after `cursor` when it is given.
    fn list_models(&mut self, cursor: Option<String>, io: &mut CodecIo) {
        let mut params = json!({ "includeHidden": true });
        if let Some(cursor) = cursor {
            params["cursor"] = cursor.into();
        }
        self.request("model/list", &params, Waiting::Models, io);
    }

    /// Reads the answer to the codec's request `id`.
    fn on_response(
        &mut self,
        id: &Value,
        outcome: Result<Value, RpcError>,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        let Some(waiting) = id.as_u64().and_then(|id| self.waiting.take(id)) else {
            return Ok(());
        };
        match (waiting, outcome) {
            (Waiting::Initialize, Ok(_)) => self.initialized(io),
            (Waiting::Trust, outcome) => {
                self.on_trust(outcome, io);
                return Ok(());
            }
            (Waiting::Initialize | Waiting::Thread, Err(error)) => {
                self.handshake = None;
                let failure = thread_failure(&error, &self.start.conversation);
                io.emit(CodecEvent::HarnessFailed(failure));
                return Ok(());
            }
            (Waiting::Account, outcome) => {
                let login = match outcome {
                    Ok(result) => login_report(&parse::<AccountRead>(result)?),
                    Err(_) => LoginReport::Unknown,
                };
                if let Some(handshake) = &mut self.handshake {
                    handshake.login = Some(login);
                }
            }
            (Waiting::Thread, Ok(result)) => {
                let opened = parse::<ThreadOpened>(result)?;
                let opened = Opened {
                    mode: mode_report(&opened),
                    id: opened.thread.id,
                    path: opened.thread.path,
                    model: opened.model,
                };
                // The thread's notifications count from here, such as the token totals a resumed
                // thread reports, which can arrive before the harness is ready.
                self.thread = Some(opened.id.clone());
                let effort = if self.start.effort.is_none() {
                    Some(EffortReport::NotRequested)
                } else {
                    self.list_models(None, io);
                    None
                };
                if let Some(handshake) = &mut self.handshake {
                    handshake.thread = Some(opened);
                    handshake.effort = effort;
                }
            }
            (Waiting::Models, outcome) => {
                let page = match outcome {
                    Ok(result) => Some(parse::<ModelPage>(result)?),
                    Err(_) => None,
                };
                self.on_models(page, io);
            }
            (Waiting::TurnStart, outcome) => return self.on_turn_started(outcome, io),
            (Waiting::Interrupt, _) => {}
            (Waiting::Steer, outcome) => {
                self.on_steer_answer(outcome, io);
                return Ok(());
            }
        }
        self.ready(io);
        Ok(())
    }

    /// Takes a page of models, asking for the next one or deciding the effort with the last.
    fn on_models(&mut self, page: Option<ModelPage>, io: &mut CodecIo) {
        let Some(handshake) = &mut self.handshake else {
            return;
        };
        let requested = self.start.effort.expect("models are listed for an effort");
        let next = page.and_then(|page| {
            handshake.models.extend(page.data);
            page.next_cursor
        });
        if next.is_some() {
            self.list_models(next, io);
            return;
        }
        let model = handshake.thread.as_ref().and_then(|t| t.model.as_deref());
        let levels = model.and_then(|model| {
            handshake
                .models
                .iter()
                .find(|entry| entry.model == model || entry.id == model)
                .map(|entry| {
                    entry
                        .supported_reasoning_efforts
                        .iter()
                        .map(|level| level.reasoning_effort.clone())
                        .collect::<Vec<_>>()
                })
        });
        let (report, sent) = match levels {
            None => (
                EffortReport::Unconfirmed { requested },
                Some(requested.as_str().to_owned()),
            ),
            Some(levels) if levels.iter().any(|level| level == requested.as_str()) => (
                EffortReport::Applied(requested),
                Some(requested.as_str().to_owned()),
            ),
            // A model that lists no level gets none, as the report says.
            Some(levels) => {
                let applied = nearest_level(requested, &levels);
                let report = EffortReport::Adjusted {
                    requested,
                    applied: applied.clone(),
                    levels,
                };
                (report, applied)
            }
        };
        handshake.effort = Some(report);
        self.effort = sent;
    }

    /// Emits the conversation and `Ready` once every answer of the handshake arrived.
    fn ready(&mut self, io: &mut CodecIo) {
        let Some(handshake) = &self.handshake else {
            return;
        };
        let (Some(login), Some(thread), Some(effort)) =
            (handshake.login, &handshake.thread, &handshake.effort)
        else {
            return;
        };
        let report = HarnessReport {
            permission_mode: thread.mode.clone(),
            login,
            model: thread.model.clone(),
            effort: effort.clone(),
            commands: Vec::new(),
        };
        io.emit(CodecEvent::Conversation {
            id: thread.id.clone(),
            path: thread.path.clone(),
        });
        io.emit(CodecEvent::Ready(report));
        self.handshake = None;
    }

    /// Reads the answer to `turn/start`: the turn's ID, which an interrupt may wait for, or the
    /// refusal of the prompt.
    fn on_turn_started(
        &mut self,
        outcome: Result<Value, RpcError>,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        let Some(turn) = &mut self.turn else {
            return Ok(());
        };
        let submission = turn.submission;
        match outcome {
            Ok(result) => {
                let started = parse::<TurnStarted>(result)?;
                turn.id = Some(started.turn.id);
                io.emit(CodecEvent::Accepted { submission });
                if turn.interrupt {
                    self.write_interrupt(io);
                }
            }
            Err(error) => {
                self.turn = None;
                // A thread whose provider is not the run's cannot go on, whatever the prompt.
                if is_provider_mismatch(&error) {
                    io.emit(CodecEvent::HarnessFailed(HarnessFailure {
                        kind: FailureKind::ProviderMismatch,
                        message: error.message,
                    }));
                } else {
                    io.emit(CodecEvent::Rejected {
                        submission,
                        reason: error.message,
                    });
                }
            }
        }
        Ok(())
    }

    /// Reads a request of the server's: a question the driver answers, or a method the codec does
    /// not serve, which gets JSON-RPC's error at once so the turn does not wait for it.
    fn on_request(&mut self, id: Value, method: &str, params: &Value, io: &mut CodecIo) {
        let text = |name: &str| items::text(params, name).to_owned();
        // The client generates a call's ID where Codex names none.
        let call = || Some(text("itemId")).filter(|id| !id.is_empty());
        let (request, pending) = match method {
            "item/commandExecution/requestApproval" => {
                let session = offers_session(params);
                (
                    HarnessRequest::Permission {
                        tool: tools::COMMAND_TOOL.to_owned(),
                        // The command's title, which an ACP client keeps for the call, and not a
                        // skill load's: the request asks to run the whole command.
                        title: items::command_title(items::text(params, "command")),
                        input: Some(params.clone()),
                        call: call(),
                        session_scope: session,
                    },
                    Pending::Decision { session },
                )
            }
            "item/fileChange/requestApproval" => {
                let item = text("itemId");
                // The tool and the full paths the change touches, not the model's reason for it and
                // not the call's title, which keeps file names only: a write to `~/.ssh` must not
                // read like a file of the workspace.
                let title = self.file_changes.get(&item).map_or_else(
                    || tools::PATCH_TOOL.to_owned(),
                    |paths| format!("{}: {paths}", tools::PATCH_TOOL),
                );
                (
                    // A file change's decisions always include the session's.
                    HarnessRequest::Permission {
                        tool: tools::PATCH_TOOL.to_owned(),
                        title,
                        input: Some(params.clone()),
                        call: Some(item).filter(|id| !id.is_empty()),
                        session_scope: true,
                    },
                    Pending::Decision { session: true },
                )
            }
            "item/permissions/requestApproval" => {
                let requested = params.get("permissions").cloned().unwrap_or(Value::Null);
                (
                    // The permissions granted may last the turn or the session.
                    HarnessRequest::Permission {
                        tool: tools::PERMISSIONS_TOOL.to_owned(),
                        // What is requested is the input; the model's reason could misdescribe it.
                        title: tools::PERMISSIONS_TOOL.to_owned(),
                        input: Some(requested.clone()),
                        call: call(),
                        session_scope: true,
                    },
                    Pending::Permissions { requested },
                )
            }
            "item/tool/requestUserInput" => {
                let questions = items::questions(params);
                (
                    HarnessRequest::Input {
                        questions: questions.clone(),
                    },
                    Pending::Input { questions },
                )
            }
            "mcpServer/elicitation/request" => (
                HarnessRequest::Elicitation {
                    message: text("message"),
                    schema: params.get("requestedSchema").cloned(),
                },
                Pending::Elicitation,
            ),
            _ => {
                let error = json!({
                    "id": id,
                    "error": { "code": METHOD_NOT_FOUND, "message": format!("method not found: {method}") },
                });
                io.send_json(&error);
                return;
            }
        };
        let request_id = RequestId::new(id.to_string());
        self.pending.insert(request_id.clone(), (id, pending));
        io.emit(CodecEvent::Request {
            id: request_id,
            request,
        });
    }

    /// Writes `turn/interrupt` for the running turn, whose ID is known.
    fn write_interrupt(&mut self, io: &mut CodecIo) {
        let (
            Some(thread),
            Some(Turn {
                id: Some(turn_id), ..
            }),
        ) = (&self.thread, &self.turn)
        else {
            return;
        };
        let params = json!({ "threadId": thread, "turnId": turn_id });
        self.request("turn/interrupt", &params, Waiting::Interrupt, io);
    }

    /// Reads a notification of the run's thread; those of other threads, such as a sub-agent's,
    /// are left out.
    fn on_notification(
        &mut self,
        method: &str,
        params: Value,
        io: &mut CodecIo,
    ) -> Result<(), ProtocolError> {
        // Like the requests themselves, read for every thread: a sub-agent's request can be
        // withdrawn too.
        if method == "serverRequest/resolved" {
            let resolved = parse::<RequestResolved>(params)?;
            let id = RequestId::new(resolved.request_id.to_string());
            // A request the codec answered is gone already; any other was withdrawn.
            if self.pending.remove(&id).is_some() {
                io.emit(CodecEvent::RequestWithdrawn { id });
            }
            return Ok(());
        }
        let thread = params.get("threadId").and_then(Value::as_str);
        // A server can start before the thread's answer names the thread.
        let before_the_thread = self.thread.is_none() || thread == self.thread.as_deref();
        if method == "mcpServer/startupStatus/updated" && before_the_thread {
            let update = parse::<ServerStatus>(params)?;
            let status = match update.status.as_str() {
                "ready" => McpStatus::Connected,
                "starting" => McpStatus::Pending,
                "failed" => McpStatus::Failed,
                other => McpStatus::Other(other.to_owned()),
            };
            // Only the run's own servers: Codex reports none other, and the map stays bounded.
            if let Some(entry) = self.servers.get_mut(&update.name) {
                entry.status = status;
                entry.error = update.error;
            }
            return Ok(());
        }
        if self.thread.is_none() || thread != self.thread.as_deref() {
            return Ok(());
        }
        match method {
            "thread/tokenUsage/updated" => {
                let update = parse::<TokenUsageUpdated>(params)?;
                let usage = update.token_usage;
                // An update of another turn, such as the totals a resumed thread reports for its
                // history, moves the running turn's baseline instead of counting for it.
                match &mut self.turn {
                    Some(turn) if turn.id.is_some() && turn.id == update.turn_id => {
                        turn.last = Some(usage.last);
                    }
                    Some(turn) => turn.baseline = Some(usage.total),
                    None => {}
                }
                self.totals = Some(usage.total);
            }
            "item/started" => {
                let item = parse::<ItemNotification>(params)?.item;
                if items::text(&item, "type") != "userMessage" {
                    self.on_model_item(io);
                }
                if let Some((id, paths)) = items::file_change(&item) {
                    self.file_changes.insert(id, paths);
                }
                if let Some(call) = items::tool_call(&item, &self.start.skill_dirs) {
                    io.emit(CodecEvent::Activity(call));
                }
            }
            "item/completed" => {
                let item = parse::<ItemNotification>(params)?.item;
                self.on_item_completed(&item, io);
            }
            "turn/plan/updated" => {
                let plan = parse::<PlanUpdated>(params)?;
                io.emit(CodecEvent::Activity(items::plan(plan)));
            }
            "error" => {
                let error = parse::<ErrorNotification>(params)?;
                if error.will_retry {
                    let unauthorized = error
                        .error
                        .codex_error_info
                        .as_ref()
                        .is_some_and(is_unauthorized);
                    let cause = if unauthorized {
                        RetryCause::Authentication
                    } else {
                        RetryCause::Other
                    };
                    io.emit(CodecEvent::Retrying { cause });
                }
            }
            "turn/completed" => {
                let completed = parse::<TurnCompleted>(params)?.turn;
                self.on_turn_completed(completed, io);
            }
            _ => {}
        }
        Ok(())
    }

    /// Reads an item that completed: the prompt stored, a message, or a tool call's end.
    fn on_item_completed(&mut self, item: &Value, io: &mut CodecIo) {
        if items::text(item, "type") != "userMessage" {
            // The model went on after the messages the turn recorded.
            self.on_model_item(io);
        }
        match items::text(item, "type") {
            "userMessage" => {
                let client_id = item.get("clientId").and_then(Value::as_str);
                if client_id.is_some_and(|client_id| self.on_message_item(client_id)) {
                    return;
                }
                let submitted = self.turn.as_ref().map(|turn| turn.submission.as_uuid());
                if client_id.is_some() && client_id == submitted.as_deref() {
                    io.emit(CodecEvent::Persisted);
                }
            }
            "agentMessage" => {
                let text = items::text(item, "text");
                if let Some(turn) = &mut self.turn {
                    turn.answer = Some(text.to_owned());
                }
                io.emit(CodecEvent::Activity(ConversationUpdate::AgentMessage {
                    text: text.to_owned(),
                }));
            }
            _ => {
                if let Some(update) = items::tool_call_end(item) {
                    io.emit(CodecEvent::Activity(update));
                }
                if let Some(tool) = items::declined_tool(item) {
                    io.emit(CodecEvent::PermissionDenied {
                        tool: tool.to_owned(),
                        call: items::text(item, "id").to_owned(),
                    });
                }
            }
        }
    }

    /// Ends the running turn as `completed` says.
    fn on_turn_completed(&mut self, completed: CompletedTurn, io: &mut CodecIo) {
        let Some(turn) = self
            .turn
            .take_if(|turn| turn.id.as_deref().is_none_or(|id| id == completed.id))
        else {
            return;
        };
        // A file change's paths are needed only while its turn can still ask about it.
        self.file_changes.clear();
        let outcome = match completed.status.as_str() {
            "completed" => Outcome::Completed,
            "interrupted" => Outcome::Interrupted,
            _ => Outcome::Failed,
        };
        let answer = completed
            .items
            .iter()
            .rev()
            .find(|item| items::text(item, "type") == "agentMessage")
            .and_then(|item| item.get("text").and_then(Value::as_str).map(str::to_owned))
            .or(turn.answer)
            .filter(|_| outcome == Outcome::Completed);
        let failure = completed
            .error
            .filter(|_| outcome == Outcome::Failed)
            .map(|error| HarnessFailure {
                kind: turn_failure_kind(error.codex_error_info.as_ref()),
                message: error.message,
            });
        let usage = turn_usage(turn.baseline, self.totals, turn.last);
        // A message refused as too late for this turn is settled before the turn's end, so the
        // driver answers its sender before a failed turn ends the run.
        let held = self.before_turn_end(outcome, io);
        self.taken_at_turn_end(outcome, io);
        io.emit(CodecEvent::TurnEnded(TurnEnd {
            submission: Some(turn.submission),
            outcome,
            answer,
            // The operation reads a structured answer from the answer's text.
            structured: None,
            usage,
            failure,
        }));
        self.ended = Some(outcome);
        if let Some(held) = held {
            self.after_turn_end(&held, io);
        }
    }

    /// Writes `turn/start` with `text` as the submission `submission`, with the run's effort and
    /// output schema, and makes it the turn that runs.
    fn start_turn(&mut self, submission: SubmissionId, text: &str, io: &mut CodecIo) {
        let params = json!({
            "threadId": self.thread,
            "input": steer::input(text),
            "clientUserMessageId": submission.as_uuid(),
            "effort": self.effort,
            "outputSchema": self.start.output_schema,
        });
        self.request("turn/start", &params, Waiting::TurnStart, io);
        self.turn = Some(Turn {
            submission,
            id: None,
            interrupt: false,
            baseline: self.totals,
            last: None,
            answer: None,
        });
    }
}

impl Codec for CodexCodec {
    fn start(&mut self, io: &mut CodecIo) {
        self.request("initialize", &initialize_params(), Waiting::Initialize, io);
    }

    fn receive(&mut self, line: &[u8], io: &mut CodecIo) -> Result<(), ProtocolError> {
        let incoming = Incoming::parse(line).map_err(|reason| ProtocolError::bounded(&reason))?;
        match incoming {
            Incoming::Response { id, outcome } => self.on_response(&id, outcome, io),
            Incoming::Notification { method, params } => self.on_notification(&method, params, io),
            Incoming::Request { id, method, params } => {
                self.on_request(id, &method, &params, io);
                Ok(())
            }
        }
    }

    /// Writes `turn/start`; a prompt while a turn runs is refused with nothing written, since a
    /// `turn/start` during a turn would steer it.
    fn submit(
        &mut self,
        submission: &SubmissionId,
        prompt: &str,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        if self.thread.is_none() || self.handshake.is_some() || self.turn.is_some() {
            return Err(CodecError::OutOfOrder);
        }
        self.start_turn(*submission, prompt, io);
        Ok(())
    }

    fn can_steer(&self) -> bool {
        self.steerable()
    }

    /// Writes `turn/steer` into the turn that runs, or `turn/start` when none runs. Codex marks no
    /// message as another agent's, so `voice` changes nothing.
    fn steer(
        &mut self,
        submission: &SubmissionId,
        text: &str,
        _voice: Voice,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        self.write_steer(submission, text, io)
    }

    /// Writes `turn/interrupt` once the turn's ID is known; before, the interrupt waits for it.
    fn interrupt(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        let Some(turn) = &mut self.turn else {
            return Err(CodecError::OutOfOrder);
        };
        if turn.id.is_none() {
            turn.interrupt = true;
            return Ok(());
        }
        self.write_interrupt(io);
        Ok(())
    }

    fn answer(
        &mut self,
        request: &RequestId,
        answer: RequestAnswer,
        io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        let Some((_, pending)) = self.pending.get(request) else {
            return Err(CodecError::UnknownRequest);
        };
        let result = answer_result(pending, answer)?;
        let (id, _) = self.pending.remove(request).expect("checked above");
        io.send_json(&json!({ "id": id, "result": result }));
        Ok(())
    }

    /// Answers at once from the statuses Codex pushed: it reports each server as it starts.
    fn query_servers(&mut self, io: &mut CodecIo) -> Result<(), CodecError> {
        io.emit(CodecEvent::McpServers(
            self.servers.values().cloned().collect(),
        ));
        Ok(())
    }
}

/// Reads `value` as `T`, or breaks the protocol.
fn parse<T: DeserializeOwned>(value: Value) -> Result<T, ProtocolError> {
    serde_json::from_value(value).map_err(|error| ProtocolError::bounded(&error.to_string()))
}

/// The result that answers a request waiting as `pending` with `answer`.
fn answer_result(pending: &Pending, answer: RequestAnswer) -> Result<Value, CodecError> {
    let result = match (pending, answer) {
        // Codex takes a decision it did not offer as it is, so an allow for the session that
        // was not offered allows this call only.
        (
            Pending::Decision { session: true },
            RequestAnswer::Allow {
                scope: AllowScope::Session,
            },
        ) => json!({ "decision": ACCEPT_FOR_SESSION }),
        (Pending::Decision { .. }, RequestAnswer::Allow { .. }) => json!({ "decision": "accept" }),
        (Pending::Decision { .. }, RequestAnswer::Deny { .. }) => json!({ "decision": "decline" }),
        (Pending::Decision { .. }, RequestAnswer::Cancel) => json!({ "decision": "cancel" }),
        (Pending::Permissions { requested }, RequestAnswer::Allow { scope }) => match scope {
            AllowScope::Once => json!({ "permissions": requested }),
            AllowScope::Session => json!({ "permissions": requested, "scope": "session" }),
        },
        // Nothing granted: the answer is the permissions granted, with no decision.
        (Pending::Permissions { .. }, RequestAnswer::Deny { .. } | RequestAnswer::Cancel) => {
            json!({ "permissions": {} })
        }
        (Pending::Input { questions }, RequestAnswer::Input { answers }) => {
            json!({ "answers": items::input_answers(questions, &answers) })
        }
        (Pending::Input { .. }, RequestAnswer::Cancel) => json!({ "answers": {} }),
        (Pending::Elicitation, RequestAnswer::Elicitation(answer)) => answer.to_mcp_result(),
        (Pending::Elicitation, RequestAnswer::Cancel) => json!({ "action": "cancel" }),
        _ => return Err(CodecError::AnswerMismatch),
    };
    Ok(result)
}

/// Whether a command approval offers to allow such commands for the rest of the session.
fn offers_session(params: &Value) -> bool {
    params["availableDecisions"]
        .as_array()
        .is_some_and(|decisions| decisions.iter().any(|d| d == ACCEPT_FOR_SESSION))
}
