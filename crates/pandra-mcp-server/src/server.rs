//! The MCP server's handler: what it says of itself on each protocol revision, its tools, and
//! their calls.

use std::borrow::Cow;
use std::future::{self, Future};
use std::io::{self, Write as _};
use std::sync::Arc;

use futures_util::future::join_all;
use pandra_backend::{ProgramRun, ScriptEnd};
use pandra_fs::CancelToken;
use pandra_ops::Context;
use pandra_protocol::{DetachedRunDocument, Issue};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskMethod, CancelTaskParams,
    ClientNotification, ClientRequest, DiscoverResult, GetTaskMethod, GetTaskParams, GetTaskResult,
    Implementation, InitializeRequestParams, InitializeResult, ListToolsResult,
    PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig, ServerResult,
    UpdateTaskMethod, UpdateTaskParams,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use tokio::time::{Instant, timeout_at};

use crate::ServeOptions;
use crate::command::{Slots, run};
use crate::results::{self, interrupted};
use crate::tasks::{self, CANCEL_WAIT, TASK_SLOTS};
use crate::tools::{Call, MAX_WAIT, tool_list};

/// Pandra's version, which `serverInfo` names.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The revisions the server serves: 2026-07-28 first, which only a request's `_meta` selects, then
/// those of `initialize`, newest first.
const VERSIONS: &[ProtocolVersion] = &[
    ProtocolVersion::V_2026_07_28,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
    ProtocolVersion::V_2024_11_05,
];

/// What the client's model is told of the tools, one sentence each.
const INSTRUCTIONS: &str = "Call list_agents first to find the agents Pandra can run. \
    run_agent and resume_session return a session that wait_sessions waits for. \
    A remediation step marked needs_user is the user's to take, not yours.";

/// Writes `warnings` on the server's standard error, as `pandra logs` writes them on its own, on
/// a blocking thread the call waits for, so no write runs on the server's runtime. A client that
/// leaves standard error unread holds the call back, as it holds back a command that writes to
/// the standard error it inherits.
async fn warn(warnings: &[Issue]) {
    if warnings.is_empty() {
        return;
    }
    let mut text = String::new();
    for issue in warnings {
        text.push_str("warning: ");
        text.push_str(&issue.message);
        text.push('\n');
    }
    let written = tokio::task::spawn_blocking(move || io::stderr().write_all(text.as_bytes()));
    let _ = written.await;
}

/// What a call's client takes a run as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asks {
    /// A task: a request of 2026-07-28 whose client declares the Tasks extension.
    Tasks,
    /// The tool's result.
    Results,
}

/// The handler of one connection.
#[derive(Debug, Clone)]
pub(crate) struct Server {
    cx: Context,
    options: ServeOptions,
    slots: Arc<Slots>,
    /// Cancelled once the input ends or a signal comes, which stops every command.
    stop: CancelToken,
}

impl Server {
    pub(crate) fn new(
        cx: Context,
        options: ServeOptions,
        slots: Arc<Slots>,
        stop: CancelToken,
    ) -> Self {
        Self {
            cx,
            options,
            slots,
            stop,
        }
    }

    /// The answer to `request`, whose commands `cancel` stops: a task for a run that `asks` takes
    /// as one, otherwise the tool's result.
    async fn call(
        &self,
        request: CallToolRequestParams,
        asks: Asks,
        cancel: &CancelToken,
    ) -> CallToolResponse {
        let arrived = Instant::now();
        let call = match Call::parse(&request.name, request.arguments) {
            Ok(call) => call,
            Err(error) => return results::failed(&error).into(),
        };
        if let Some(wait) = call.wait() {
            return self.wait(&call, arrived + wait, cancel).await.into();
        }
        // Checked before a slot is taken, so a refused call never waits.
        let invocations = match call.invocations(&self.cx, &self.options, 0) {
            Ok(invocations) => invocations,
            Err(error) => return results::failed(&error).into(),
        };
        let count = u32::try_from(invocations.len()).expect("a call runs at most 8 commands");
        let _slots = tokio::select! {
            slots = self.slots.take(count) => slots,
            () = cancel.cancelled() => return results::failed(&interrupted()).into(),
        };
        let runs = join_all(
            invocations
                .iter()
                .map(|invocation| run(&self.cx, invocation, cancel)),
        )
        .await;
        let runs = match runs.into_iter().collect::<Result<Vec<_>, _>>() {
            Ok(runs) => runs,
            Err(error) => return results::failed(&error).into(),
        };
        match (&call, runs.as_slice()) {
            (Call::ListAgents(_), [guild, agents]) => results::agents(guild, agents).into(),
            (Call::ReadLogs(_), [log]) => {
                let (result, warnings) = results::logs(log);
                warn(&warnings).await;
                result.into()
            }
            (_, [run]) if asks == Asks::Tasks && call.starts_run() => self.task(run),
            (_, [run]) => results::output(run).into(),
            _ => unreachable!("only list_agents runs two commands"),
        }
    }

    /// The task of the run a command started, from the detach document it printed; the tool's
    /// result when it printed none or the run's record cannot be read, so the client still
    /// learns the session.
    fn task(&self, run: &ProgramRun) -> CallToolResponse {
        let detached = (run.end == ScriptEnd::Exited(0))
            .then_some(run.stdout.as_deref())
            .flatten()
            .and_then(|stdout| serde_json::from_slice::<DetachedRunDocument>(stdout).ok());
        if let Some(detached) = detached
            && let Ok(task) = tasks::created(&self.cx, &detached)
        {
            return CallToolResponse::Task(task);
        }
        results::output(run).into()
    }

    /// Runs `work` for a task request with [`TASK_SLOTS`] slots; [`Revisions`] has refused one
    /// of another revision.
    async fn task_request<T>(
        &self,
        work: impl Future<Output = Result<T, McpError>>,
    ) -> Result<T, McpError> {
        let _slots = self.slots.take(TASK_SLOTS).await;
        work.await
    }

    /// The result of `wait_sessions`, made by `deadline`: a session whose command has not
    /// answered by then gets the `interrupted` document, and its command is dropped, which kills
    /// its process group.
    async fn wait(&self, call: &Call, deadline: Instant, cancel: &CancelToken) -> CallToolResult {
        let Call::WaitSessions(args) = call else {
            unreachable!("only wait_sessions waits");
        };
        // Checked with the longest timeout before a slot is taken, so a refused call never waits.
        if let Err(error) = call.invocations(&self.cx, &self.options, MAX_WAIT.as_secs()) {
            return results::failed(&error);
        }
        let count = u32::try_from(args.sessions.len()).expect("a wait names at most 8 sessions");
        let unanswered = || args.sessions.iter().map(|_| None).collect();
        let _slots = tokio::select! {
            slots = self.slots.take(count) => slots,
            () = tokio::time::sleep_until(deadline) => {
                return results::waited(&args.sessions, unanswered());
            }
            () = cancel.cancelled() => return results::failed(&interrupted()),
        };
        // A second is kept for the answer, and a session whose run has ended is read at once.
        let left = deadline.saturating_duration_since(Instant::now()).as_secs();
        let seconds = left.saturating_sub(1).max(1);
        let invocations = match call.invocations(&self.cx, &self.options, seconds) {
            Ok(invocations) => invocations,
            Err(error) => return results::failed(&error),
        };
        let runs = join_all(invocations.iter().map(|invocation| async {
            timeout_at(deadline, run(&self.cx, invocation, cancel))
                .await
                .ok()
        }))
        .await;
        results::waited(&args.sessions, runs)
    }
}

impl ServerHandler for Server {
    /// The tools and the Tasks extension; `initialize` and `server/discover` take the extension
    /// out for every revision but 2026-07-28.
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tasks()
            .build();
        ServerConfig::new(capabilities)
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new("pandra", VERSION))
            .with_instructions(INSTRUCTIONS)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(VERSIONS)
    }

    fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<InitializeResult, McpError>> + Send + '_ {
        context.peer.set_peer_info(request.clone());
        let result = self.negotiate_initialize(&request).map(|mut result| {
            result.capabilities.extensions = None;
            result
        });
        future::ready(result)
    }

    fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<DiscoverResult, McpError>> + Send + '_ {
        let mut info = self.get_info();
        if context.protocol_version() != Some(ProtocolVersion::V_2026_07_28) {
            info.capabilities.extensions = None;
        }
        future::ready(Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            info,
        )))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        future::ready(Ok(ListToolsResult::with_all_items(tool_list())))
    }

    /// Runs the call's commands. A cancelled call's commands get SIGTERM, and the handler waits
    /// for them to end, so that their slots stay taken until then; `rmcp` drops the answer of a
    /// cancelled request.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let asks = if context.protocol_version() == Some(ProtocolVersion::V_2026_07_28)
            && context
                .client_capabilities()
                .is_some_and(|capabilities| capabilities.supports_tasks())
        {
            Asks::Tasks
        } else {
            Asks::Results
        };
        let cancel = self.stop.child();
        let call = self.call(request, asks, &cancel);
        tokio::pin!(call);
        let result = tokio::select! {
            result = &mut call => result,
            () = context.ct.cancelled() => {
                cancel.cancel();
                call.await
            }
        };
        Ok(result)
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        let run = tasks::parse(&request.task_id)?;
        self.task_request(tasks::get(&self.cx, run)).await
    }

    /// No task asks for input, so an update changes nothing and reads nothing, and takes no slot.
    fn update_task(
        &self,
        _request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<(), McpError>> + Send + '_ {
        future::ready(Ok(()))
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        // A malformed ID is refused before the wait for slots, which the deadline would end.
        let run = tasks::parse(&request.task_id)?;
        let cancel = self.task_request(tasks::cancel(&self.cx, run));
        // One deadline for the slots, the lookup, and the stop: an answer after it is empty, as
        // every outcome of the stop is, and the stop goes on in the run's owner.
        tokio::time::timeout(CANCEL_WAIT, cancel)
            .await
            .unwrap_or(Ok(()))
    }
}

/// The server as `rmcp` serves it: the handler, behind a refusal of the Tasks extension's
/// methods on the revisions that lack them, which `rmcp` would otherwise answer with its check of
/// the client's capabilities.
#[derive(Debug)]
pub(crate) struct Revisions(pub(crate) Server);

impl rmcp::Service<RoleServer> for Revisions {
    async fn handle_request(
        &self,
        request: ClientRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<ServerResult, McpError> {
        if let Some(refused) = lacking(&request, &context) {
            return Err(refused);
        }
        rmcp::Service::handle_request(&self.0, request, context).await
    }

    async fn handle_notification(
        &self,
        notification: ClientNotification,
        context: NotificationContext<RoleServer>,
    ) -> Result<(), McpError> {
        rmcp::Service::handle_notification(&self.0, notification, context).await
    }

    fn get_info(&self) -> ServerConfig {
        ServerHandler::get_info(&self.0)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        ServerHandler::supported_protocol_versions(&self.0)
    }
}

/// `-32601` for a method of the Tasks extension on a supported revision older than 2026-07-28;
/// `rmcp` answers an unsupported one with `-32022` itself.
fn lacking(request: &ClientRequest, context: &RequestContext<RoleServer>) -> Option<McpError> {
    let version = context.protocol_version()?;
    if version == ProtocolVersion::V_2026_07_28 || !VERSIONS.contains(&version) {
        return None;
    }
    match request {
        ClientRequest::GetTaskRequest(_) => Some(McpError::method_not_found::<GetTaskMethod>()),
        ClientRequest::UpdateTaskRequest(_) => {
            Some(McpError::method_not_found::<UpdateTaskMethod>())
        }
        ClientRequest::CancelTaskRequest(_) => {
            Some(McpError::method_not_found::<CancelTaskMethod>())
        }
        _ => None,
    }
}
