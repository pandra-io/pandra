//! The endpoint: ACP sessions served as Pandra conversations.
//!
//! The endpoint's own loop reads the client's messages and never waits on a session: each
//! session is a task that owns its [`Conversation`], the prompts that wait for the running turn,
//! and the harness's relayed requests, which become the client's permission requests and forms.
//! A session's events become `session/update` notifications; every other event goes to the
//! context's own sink, which writes to standard error. When the client is gone, every session is
//! closed as `session/close` closes it, and the output is flushed before `serve` returns.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pandra_fs::CancelToken;
use pandra_harness::{
    AllowScope, HarnessRequest, InputAnswer, InputKind, InputQuestion, RequestAnswer,
    headless_answer,
};
use pandra_ops::{
    ClientServer, ClientTransport, Context, Conversation, ConversationStart, Endpoint, EventSink,
    OpError, OpenSession, RelayedRequest, Requests, list_conversations,
};
use pandra_package::ServerName;
use pandra_protocol::{ConversationUpdate, ErrorCode, Event, SessionId};
use pandra_secrets::SecretValue;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, LocalSet};

use crate::connection::{Connection, Sender};
use crate::message::{
    ContentBlock, ElicitationCreate, ElicitationResponse, ElicitationSchema, Incoming, ListParams,
    ListResult, McpServer, Method, NameValue, NewParams, NewResult, Notification, PermissionOption,
    PermissionOptionKind, PermissionOutcome, PermissionToolCall, PromptParams, PromptResult,
    PropertySchema, RequestId, RequestPermission, ResumeParams, RpcError, SessionInfo,
    SessionNotification, SessionUpdate, StopReason, TextBlock, ToolCallContent, initialize_result,
};

/// Pandra's version, which `initialize` reports.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The errors that are faults of the request, answered as invalid parameters; every other
/// failure of Pandra's is an internal error.
const INVALID_REQUEST_CODES: &[ErrorCode] = &[ErrorCode::PromptIsCommand];

/// The options of a permission request.
const ALLOW_ONCE: &str = "allow_once";
const ALLOW_ALWAYS: &str = "allow_always";
const REJECT_ONCE: &str = "reject_once";

/// What the model is told of a call the client refused.
const REFUSED: &str = "the user refused";

/// Serves ACP on `input` and `output` for the agent of `endpoint`, until the client is gone and
/// every session is closed. Failures after the start are answers to the client, not errors.
pub async fn serve(
    cx: &Context,
    endpoint: Endpoint,
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin + Send + 'static,
) {
    // Sessions are tasks of this thread: a conversation is driven where it was started.
    LocalSet::new()
        .run_until(serve_local(cx, Rc::new(endpoint), input, output))
        .await;
}

/// The sessions the connection holds, by their ACP session ID.
type Sessions = Rc<RefCell<HashMap<String, mpsc::UnboundedSender<Command>>>>;

/// What the endpoint's loop tells a session's task.
#[derive(Debug)]
enum Command {
    /// A prompt, with the request it answers.
    Prompt { id: RequestId, text: String },
    /// `session/cancel`.
    Cancel,
    /// `session/close`, with the request it answers.
    Close { id: RequestId },
}

/// What every session's task shares with the endpoint's loop.
#[derive(Debug, Clone)]
struct Shared {
    cx: Context,
    endpoint: Rc<Endpoint>,
    sender: Sender,
    sessions: Sessions,
    /// Whether the client takes forms.
    forms: Rc<RefCell<bool>>,
    /// Numbers the tool calls of permission requests that name none.
    calls: Arc<AtomicU64>,
    /// Cancelled once the client is gone, so a session that finishes starting afterwards closes.
    gone: CancelToken,
}

async fn serve_local(
    cx: &Context,
    endpoint: Rc<Endpoint>,
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin + Send + 'static,
) {
    let mut connection = Connection::new(input, output);
    let shared = Shared {
        cx: cx.clone(),
        endpoint,
        sender: connection.sender(),
        sessions: Rc::default(),
        forms: Rc::default(),
        calls: Arc::default(),
        gone: CancelToken::new(),
    };
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();
    loop {
        // An interrupt of the endpoint (SIGTERM, SIGHUP, SIGINT) ends it as the input's end does.
        let message = tokio::select! {
            message = connection.next() => message,
            () = cx.cancel().cancelled() => None,
        };
        let Some(message) = message else { break };
        match message {
            Incoming::Request { id, method } => {
                if let Some(task) = request(&shared, id, method) {
                    tasks.push(task);
                }
            }
            Incoming::Notification(Notification::SessionCancel(params)) => {
                if let Some(session) = shared.sessions.borrow().get(&params.session_id) {
                    let _ = session.send(Command::Cancel);
                }
            }
            // The connection keeps unknown notifications and responses for itself.
            Incoming::Notification(Notification::Unknown(_)) | Incoming::Response { .. } => {}
        }
        tasks.retain(|task| !task.is_finished());
    }
    // The client is gone: every session closes as `session/close` closes it, a starting one as
    // soon as it is open.
    shared.gone.cancel();
    shared.sessions.borrow_mut().clear();
    for task in tasks {
        let _ = task.await;
    }
    drop(shared);
    connection.close().await;
}

/// Answers the request `id`, or starts the task that will.
fn request(shared: &Shared, id: RequestId, method: Method) -> Option<JoinHandle<()>> {
    let sender = &shared.sender;
    match method {
        Method::Initialize(params) => {
            *shared.forms.borrow_mut() = params.offers_forms();
            sender.respond(&id, Ok(initialize_result(VERSION)));
        }
        Method::SessionNew(params) => return new_session(shared, id, params),
        Method::SessionResume(params) => return resume_session(shared, id, params),
        Method::SessionPrompt(params) => prompt(shared, id, &params),
        Method::SessionClose(params) => {
            match shared.sessions.borrow().get(&params.session_id) {
                Some(session) => {
                    let _ = session.send(Command::Close { id });
                }
                // Closing a session that is not open changes nothing.
                None => sender.respond(&id, Ok(json!({}))),
            }
        }
        Method::SessionList(params) => sender.respond(&id, list(shared, &params)),
        // The connection answers unknown methods itself.
        Method::Unknown(_) => {}
    }
    None
}

fn new_session(shared: &Shared, id: RequestId, params: NewParams) -> Option<JoinHandle<()>> {
    if !Path::new(&params.cwd).is_absolute() {
        let error = RpcError::new(RpcError::INVALID_PARAMS, "cwd must be an absolute path");
        shared.sender.respond(&id, Err(error));
        return None;
    }
    let session = OpenSession::New {
        workspace: params.cwd.into(),
    };
    spawn_session(shared, id, session, params.mcp_servers)
}

fn resume_session(shared: &Shared, id: RequestId, params: ResumeParams) -> Option<JoinHandle<()>> {
    // A session the connection holds is answered as it is: nothing restarts.
    if shared.sessions.borrow().contains_key(&params.session_id) {
        shared.sender.respond(&id, Ok(json!({})));
        return None;
    }
    let Ok(session) = params.session_id.parse::<SessionId>() else {
        shared
            .sender
            .respond(&id, Err(unknown_session(&params.session_id)));
        return None;
    };
    spawn_session(shared, id, OpenSession::Resume(session), params.mcp_servers)
}

/// Starts the task of `session` with the client's `servers`, or answers `id` when one of them is
/// refused.
fn spawn_session(
    shared: &Shared,
    id: RequestId,
    session: OpenSession,
    servers: Vec<McpServer>,
) -> Option<JoinHandle<()>> {
    match client_servers(servers) {
        Ok(servers) => Some(tokio::task::spawn_local(run_session(
            shared.clone(),
            id,
            session,
            servers,
        ))),
        Err(error) => {
            shared.sender.respond(&id, Err(error));
            None
        }
    }
}

/// The client's MCP servers as runtime servers; an SSE server, or a name Pandra cannot give a
/// server, is an invalid request.
fn client_servers(servers: Vec<McpServer>) -> Result<Vec<ClientServer>, RpcError> {
    let values = |pairs: Vec<NameValue>| -> Vec<(String, SecretValue)> {
        pairs
            .into_iter()
            .map(|pair| (pair.name, pair.value))
            .collect()
    };
    servers
        .into_iter()
        .map(|server| {
            let (name, transport) = match server {
                McpServer::Sse { name } => {
                    return Err(RpcError::new(
                        RpcError::INVALID_PARAMS,
                        "an MCP server over SSE is not supported; use streamable HTTP",
                    )
                    .with_data(json!({ "server": name })));
                }
                McpServer::Stdio {
                    name,
                    command,
                    args,
                    env,
                } => (
                    name,
                    ClientTransport::Stdio {
                        command,
                        args,
                        env: values(env),
                    },
                ),
                McpServer::Http { name, url, headers } => (
                    name,
                    ClientTransport::Http {
                        url,
                        headers: values(headers),
                    },
                ),
            };
            let name = name.parse::<ServerName>().map_err(|_| {
                RpcError::new(
                    RpcError::INVALID_PARAMS,
                    "an MCP server's name must match [a-z0-9][a-z0-9_-]*",
                )
                .with_data(json!({ "server": name }))
            })?;
            Ok(ClientServer { name, transport })
        })
        .collect()
}

fn prompt(shared: &Shared, id: RequestId, params: &PromptParams) {
    let text = match prompt_text(&params.prompt) {
        Ok(text) => text,
        Err(error) => {
            shared.sender.respond(&id, Err(error));
            return;
        }
    };
    match shared.sessions.borrow().get(&params.session_id) {
        // A session in the table takes commands: its task leaves the table and closes its inbox
        // in one step.
        Some(session) => {
            let _ = session.send(Command::Prompt { id, text });
        }
        None => shared
            .sender
            .respond(&id, Err(unknown_session(&params.session_id))),
    }
}

/// The prompt's text: text blocks as they are, a resource link as its URI on a line of its own.
fn prompt_text(blocks: &[ContentBlock]) -> Result<String, RpcError> {
    let mut text = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text: part } => text.push_str(part),
            ContentBlock::ResourceLink { uri, .. } => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(uri);
                text.push('\n');
            }
            ContentBlock::Other(kind) => {
                return Err(RpcError::new(
                    RpcError::INVALID_PARAMS,
                    format!("a prompt cannot hold a {kind} block"),
                ));
            }
        }
    }
    if text.is_empty() {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "the prompt is empty",
        ));
    }
    Ok(text)
}

fn list(shared: &Shared, params: &ListParams) -> Result<Value, RpcError> {
    if params.cursor.is_some() {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "every session is on the first page",
        ));
    }
    let cwd = params.cwd.as_deref().map(Path::new);
    let found = list_conversations(&shared.cx, &shared.endpoint, cwd).map_err(|e| rpc_error(&e))?;
    let sessions = found
        .into_iter()
        .map(|summary| SessionInfo {
            session_id: summary.id.to_string(),
            cwd: summary.workspace,
            title: summary.name,
            updated_at: summary.updated_at.to_string(),
        })
        .collect();
    Ok(to_value(ListResult { sessions }))
}

/// A session's task: starts its conversation and answers `id`, then takes the session's
/// prompts, one turn at a time, until it is closed or the client is gone.
async fn run_session(
    shared: Shared,
    id: RequestId,
    session: OpenSession,
    servers: Vec<ClientServer>,
) {
    let client_names: Vec<String> = servers
        .iter()
        .map(|server| server.name.as_str().to_owned())
        .collect();
    let resumed_id = match &session {
        OpenSession::Resume(session) => Some(session.to_string()),
        OpenSession::New { .. } => None,
    };
    let (requests, mut relayed) = Requests::relay();
    let (commands, mut inbox) = mpsc::unbounded_channel();
    // The session's ID is known once the conversation starts, which its events need first: the
    // sink learns it then.
    let sink = Arc::new(SessionSink {
        session: std::sync::OnceLock::new(),
        sender: shared.sender.clone(),
        base: shared.cx.shared_events(),
        conversation: conversation_tag(),
        messages: AtomicU64::new(0),
    });
    let cx = shared
        .cx
        .clone()
        .with_events(Arc::<SessionSink>::clone(&sink));
    if let Some(session) = &resumed_id {
        let _ = sink.session.set(session.clone());
    }
    let start = ConversationStart {
        session,
        requests,
        servers,
    };
    let mut conversation = match Conversation::start(&cx, &shared.endpoint, start).await {
        Ok(conversation) => conversation,
        Err(error) => {
            let answer = match &resumed_id {
                Some(session) if error.code() == ErrorCode::SessionNotFound => {
                    unknown_session(session)
                }
                _ => start_error(&error, &client_names),
            };
            shared.sender.respond(&id, Err(answer));
            return;
        }
    };
    let session_id = conversation.session_id().to_string();
    let _ = sink.session.set(session_id.clone());
    if shared.gone.is_cancelled() {
        if let Err(error) = conversation.close(&cx).await {
            shared.cx.emit(Event::Error(error.to_error_object()));
        }
        return;
    }
    shared
        .sessions
        .borrow_mut()
        .insert(session_id.clone(), commands);
    let answer = if resumed_id.is_some() {
        json!({})
    } else {
        to_value(NewResult {
            session_id: session_id.clone(),
        })
    };
    shared.sender.respond(&id, Ok(answer));

    let mut closes = take_prompts(
        &shared,
        &cx,
        &mut conversation,
        &session_id,
        &mut inbox,
        &mut relayed,
    )
    .await;
    shared.sessions.borrow_mut().remove(&session_id);
    // What came for the session after it stopped taking prompts still gets its answer.
    inbox.close();
    while let Ok(command) = inbox.try_recv() {
        match command {
            Command::Prompt { id, .. } => shared
                .sender
                .respond(&id, Err(unknown_session(&session_id))),
            Command::Close { id } => closes.push(id),
            Command::Cancel => {}
        }
    }
    // A failure to close is reported on standard error; the session is released either way.
    if let Err(error) = conversation.close(&cx).await {
        shared.cx.emit(Event::Error(error.to_error_object()));
    }
    for id in closes {
        shared.sender.respond(&id, Ok(json!({})));
    }
}

/// Takes the session's prompts, one turn at a time, until the session is closed, the client is
/// gone, or the harness stopped; returns the requests that close the session.
async fn take_prompts(
    shared: &Shared,
    cx: &Context,
    conversation: &mut Conversation,
    session_id: &str,
    inbox: &mut mpsc::UnboundedReceiver<Command>,
    relayed: &mut mpsc::Receiver<RelayedRequest>,
) -> Vec<RequestId> {
    let mut waiting: VecDeque<(RequestId, String)> = VecDeque::new();
    let stopping = conversation.stop_token();
    loop {
        let Some((prompt_id, text)) = waiting.pop_front() else {
            // Between turns, a destination the VM refuses asks the client, and a change of the
            // VM's policy is applied, at once.
            tokio::select! {
                biased;
                command = inbox.recv() => match command {
                    Some(Command::Prompt { id, text }) => waiting.push_back((id, text)),
                    Some(Command::Cancel) => {}
                    Some(Command::Close { id }) => return vec![id],
                    None => return Vec::new(),
                },
                // The run was asked to stop between turns: the session closes.
                () = stopping.cancelled() => return Vec::new(),
                Some(request) = relayed.recv() => {
                    tokio::task::spawn_local(relay(shared.clone(), session_id.to_owned(), request));
                }
                () = conversation.serve_policy(cx) => {}
            }
            continue;
        };
        let turn_cancel = CancelToken::new();
        let mut closing = Vec::new();
        let mut gone = false;
        let result = {
            let turn = conversation.prompt(cx, &text, &turn_cancel);
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    // A command that came first is taken first: a cancel then ends the turn,
                    // whatever the turn ended with meanwhile.
                    biased;
                    command = inbox.recv(), if !gone => {
                        gone = command.is_none();
                        if on_turn_command(shared, session_id, command, &mut waiting, &mut closing) {
                            // The turn and every prompt that waits now end; a prompt sent
                            // after this is handed over when the turn ends.
                            turn_cancel.cancel();
                            cancel_waiting(shared, &mut waiting);
                        }
                    }
                    result = &mut turn => break result,
                    request = relayed.recv() => {
                        if let Some(request) = request {
                            tokio::task::spawn_local(relay(shared.clone(), session_id.to_owned(), request));
                        }
                    }
                }
            }
        };
        // A turn the endpoint's interrupt stopped is cancelled too.
        let cancelled = turn_cancel.is_cancelled() || shared.cx.cancel().is_cancelled();
        let answer = match result {
            _ if cancelled => Ok(stop(StopReason::Cancelled)),
            Ok(()) => Ok(stop(StopReason::EndTurn)),
            Err(error) => Err(rpc_error(&error)),
        };
        shared.sender.respond(&prompt_id, answer.clone());
        if shared.cx.cancel().is_cancelled() {
            cancel_waiting(shared, &mut waiting);
        }
        if !conversation.is_open() {
            // The harness stopped: each waiting prompt gets the answer the running one got, and
            // the session is free for a later `session/resume`.
            for (id, _) in waiting.drain(..) {
                shared.sender.respond(&id, answer.clone());
            }
            return closing;
        }
        if gone || !closing.is_empty() {
            return closing;
        }
    }
}

/// Takes `command`, which came while a turn runs: a prompt waits for the turn, or finds the
/// session closed once it is closing; a cancel, a close, and the end of the inbox (`None`) end the
/// turn. Returns whether the turn ends.
fn on_turn_command(
    shared: &Shared,
    session_id: &str,
    command: Option<Command>,
    waiting: &mut VecDeque<(RequestId, String)>,
    closing: &mut Vec<RequestId>,
) -> bool {
    match command {
        Some(Command::Prompt { id, .. }) if !closing.is_empty() => {
            shared.sender.respond(&id, Err(unknown_session(session_id)));
            false
        }
        Some(Command::Prompt { id, text }) => {
            waiting.push_back((id, text));
            false
        }
        Some(Command::Cancel) | None => true,
        Some(Command::Close { id }) => {
            closing.push(id);
            true
        }
    }
}

/// Answers every prompt that waits `cancelled`.
fn cancel_waiting(shared: &Shared, waiting: &mut VecDeque<(RequestId, String)>) {
    for (id, _) in waiting.drain(..) {
        shared.sender.respond(&id, Ok(stop(StopReason::Cancelled)));
    }
}

fn stop(reason: StopReason) -> Value {
    to_value(PromptResult {
        stop_reason: reason,
    })
}

/// Asks the client to answer the harness's `request`, and hands the answer back; the harness
/// gets the headless answer when the client cannot be asked, and nothing is waited for once the
/// controller stopped waiting.
async fn relay(shared: Shared, session: String, relayed: RelayedRequest) {
    let RelayedRequest {
        request,
        mut answer,
    } = relayed;
    let asked = ask(&shared, session, &request);
    let reply = tokio::select! {
        biased;
        // A request the harness no longer waits for is not shown to the client.
        () = answer.closed() => return,
        reply = asked => reply,
    };
    let _ = answer.send(reply);
}

/// The client's answer to `request`.
async fn ask(shared: &Shared, session: String, request: &HarnessRequest) -> RequestAnswer {
    match request {
        HarnessRequest::Permission {
            title,
            input,
            call,
            session_scope,
            ..
        } => {
            let widest = if *session_scope {
                AllowScope::Session
            } else {
                AllowScope::Once
            };
            let tool_call_id = call.clone().unwrap_or_else(|| {
                format!(
                    "pandra-call-{}",
                    shared.calls.fetch_add(1, Ordering::Relaxed)
                )
            });
            let request = RequestPermission {
                session_id: session,
                tool_call: PermissionToolCall {
                    tool_call_id,
                    title: title.clone(),
                    raw_input: input.clone(),
                },
                options: permission_options(widest),
            };
            let outcome = shared.sender.request_permission(request).await;
            permission_answer(&outcome, widest)
        }
        HarnessRequest::Input { questions } if *shared.forms.borrow() => {
            let Some(schema) = form_of(questions) else {
                return headless_answer(request);
            };
            let message = questions
                .iter()
                .map(|question| question.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let form = ElicitationCreate::form(session, message, schema);
            match shared.sender.elicit(form).await {
                ElicitationResponse::Accept(content) => input_answer(questions, &content),
                ElicitationResponse::Decline | ElicitationResponse::Cancel => {
                    headless_answer(request)
                }
            }
        }
        _ => headless_answer(request),
    }
}

/// The options of a permission request whose widest allow is `widest`.
fn permission_options(widest: AllowScope) -> Vec<PermissionOption> {
    let option = |id: &str, name: &str, kind| PermissionOption {
        option_id: id.to_owned(),
        name: name.to_owned(),
        kind,
    };
    let mut options = vec![option(ALLOW_ONCE, "Allow", PermissionOptionKind::AllowOnce)];
    if widest == AllowScope::Session {
        options.push(option(
            ALLOW_ALWAYS,
            "Allow for this session",
            PermissionOptionKind::AllowAlways,
        ));
    }
    options.push(option(
        REJECT_ONCE,
        "Reject",
        PermissionOptionKind::RejectOnce,
    ));
    options
}

/// The answer an outcome gives when the widest allow offered was `widest`: an option that was
/// not offered, or none, is a denial.
fn permission_answer(outcome: &PermissionOutcome, widest: AllowScope) -> RequestAnswer {
    match outcome {
        PermissionOutcome::Selected(option) if option == ALLOW_ONCE => RequestAnswer::Allow {
            scope: AllowScope::Once,
        },
        PermissionOutcome::Selected(option)
            if option == ALLOW_ALWAYS && widest == AllowScope::Session =>
        {
            RequestAnswer::Allow {
                scope: AllowScope::Session,
            }
        }
        _ => RequestAnswer::Deny {
            message: REFUSED.to_owned(),
        },
    }
}

/// The form of `questions`, one field per question by its ID; `None` when a question takes
/// several answers or lists an option twice, which a form cannot ask.
fn form_of(questions: &[InputQuestion]) -> Option<ElicitationSchema> {
    let mut properties = BTreeMap::new();
    for question in questions {
        let description = question.text.clone();
        let property = match &question.kind {
            InputKind::Confirm => PropertySchema::Boolean { description },
            InputKind::Choice { multiple: true, .. } => return None,
            InputKind::Choice { options, .. } => {
                let mut seen = std::collections::BTreeSet::new();
                if !options.iter().all(|option| seen.insert(option)) {
                    return None;
                }
                PropertySchema::String {
                    description,
                    choices: Some(options.clone()),
                }
            }
            InputKind::Text | InputKind::Editor => PropertySchema::String {
                description,
                choices: None,
            },
        };
        properties.insert(question.id.clone(), property);
    }
    Some(ElicitationSchema::new(properties))
}

/// The harness's answer from the form's `content`; a value that is missing or does not fit its
/// question cancels the request, as in a headless run.
fn input_answer(questions: &[InputQuestion], content: &Map<String, Value>) -> RequestAnswer {
    let answers: Option<Vec<(String, InputAnswer)>> = questions
        .iter()
        .map(|question| {
            let value = content.get(&question.id)?;
            let answer = match &question.kind {
                InputKind::Confirm => InputAnswer::Confirm(value.as_bool()?),
                InputKind::Choice { options, .. } => {
                    let chosen = value.as_str()?;
                    InputAnswer::Choice(vec![options.iter().position(|option| option == chosen)?])
                }
                InputKind::Text | InputKind::Editor => {
                    InputAnswer::Text(value.as_str()?.to_owned())
                }
            };
            Some((question.id.clone(), answer))
        })
        .collect();
    match answers {
        Some(answers) => RequestAnswer::Input { answers },
        None => RequestAnswer::Cancel,
    }
}

/// The answer of an unknown session.
fn unknown_session(session: &str) -> RpcError {
    RpcError::new(RpcError::RESOURCE_NOT_FOUND, "no such session")
        .with_data(json!({ "sessionId": session }))
}

/// The answer of a session that could not start: a value of one of the request's own MCP
/// servers that cannot reach the harness is the request's fault; a packaged server's is not.
fn start_error(error: &OpError, client_names: &[String]) -> RpcError {
    let mut answer = rpc_error(error);
    let object = error.to_error_object();
    let names_client = object
        .details
        .as_ref()
        .and_then(|details| details["servers"].as_array())
        .is_some_and(|servers| {
            servers
                .iter()
                .any(|server| client_names.iter().any(|name| server == name.as_str()))
        });
    if object.code == ErrorCode::McpValueUndeliverable && names_client {
        answer.code = RpcError::INVALID_PARAMS;
    }
    answer
}

/// Pandra's failure as an answer: Pandra's error object as its data, and the code of an invalid
/// request for a failure that is the request's own.
fn rpc_error(error: &OpError) -> RpcError {
    let object = error.to_error_object();
    let code = if INVALID_REQUEST_CODES.contains(&object.code) {
        RpcError::INVALID_PARAMS
    } else {
        RpcError::INTERNAL_ERROR
    };
    RpcError::new(code, object.message.clone()).with_data(to_value(&object))
}

fn to_value(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).expect("a message serializes")
}

/// A session's events: its activity becomes `session/update` notifications, and everything
/// else goes to the context's own sink.
#[derive(Debug)]
struct SessionSink {
    session: std::sync::OnceLock<String>,
    sender: Sender,
    base: Arc<dyn EventSink>,
    /// Tells this start of the session's conversation from its earlier ones, which numbered
    /// their messages from one too.
    conversation: String,
    /// Numbers the agent's messages.
    messages: AtomicU64,
}

/// A tag for the messages of one start of a conversation: random, so a resumed session's
/// message IDs never repeat the ones an earlier endpoint gave.
fn conversation_tag() -> String {
    let bytes: [u8; 6] = pandra_fs::random_bytes().unwrap_or_default();
    pandra_fs::to_hex(&bytes)
}

impl EventSink for SessionSink {
    fn emit(&self, event: Event) {
        let (Event::Activity(update), Some(session)) = (&event, self.session.get()) else {
            self.base.emit(event);
            return;
        };
        let update = match update.clone() {
            ConversationUpdate::AgentMessage { text } => SessionUpdate::AgentMessageChunk {
                content: TextBlock { text },
                message_id: format!(
                    "{}-{}",
                    self.conversation,
                    self.messages.fetch_add(1, Ordering::Relaxed) + 1
                ),
            },
            ConversationUpdate::ToolCall {
                id,
                title,
                kind,
                status,
                input,
            } => SessionUpdate::ToolCall {
                tool_call_id: id,
                title,
                kind,
                status,
                raw_input: input,
            },
            ConversationUpdate::ToolCallUpdate { id, status, output } => {
                let content = output
                    .as_ref()
                    .map(|output| ToolCallContent {
                        content: TextBlock {
                            text: match output {
                                Value::String(text) => text.clone(),
                                other => other.to_string(),
                            },
                        },
                    })
                    .into_iter()
                    .collect();
                SessionUpdate::ToolCallUpdate {
                    tool_call_id: id,
                    status,
                    raw_output: output,
                    content,
                }
            }
            ConversationUpdate::Plan { entries } => SessionUpdate::Plan { entries },
            // An update ACP has no shape for is not shown.
            _ => return,
        };
        self.sender.notify(&SessionNotification {
            session_id: session.clone(),
            update,
        });
    }
}
