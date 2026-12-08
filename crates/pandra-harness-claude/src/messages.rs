//! The messages of Claude Code's stream JSON protocol that the codec reads and writes.
//!
//! Only the fields the codec uses are declared, so serde skips the rest, and a message, subtype,
//! or content block of a kind not listed here reads as `Other`: newer versions of Claude Code may
//! add kinds and fields without breaking the codec. A listed kind whose fields have the wrong
//! shape fails to read, which the codec reports as a protocol error.

use std::borrow::Cow;

use pandra_protocol::PlanStatus;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The type of a line, read before the rest: its other fields are skipped.
#[derive(Debug, Deserialize)]
struct Head<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
}

/// The subtype of a `system` line, read the same way.
#[derive(Debug, Deserialize)]
struct SystemHead<'a> {
    #[serde(borrow)]
    subtype: Option<Cow<'a, str>>,
}

/// A `control_request` line, read the same way: only the request's ID, subtype, and callback ID,
/// so serde skips the request's `input`, which can hold the agent's whole answer.
#[derive(Debug, Deserialize)]
struct ControlRequestHead<'a> {
    #[serde(borrow)]
    request_id: Cow<'a, str>,
    #[serde(borrow)]
    request: RequestHead<'a>,
}

#[derive(Debug, Deserialize)]
struct RequestHead<'a> {
    #[serde(borrow)]
    subtype: Option<Cow<'a, str>>,
    #[serde(borrow)]
    callback_id: Option<Cow<'a, str>>,
}

/// Which reader a line goes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    /// `system/background_tasks_changed`, which has a reader of its own.
    TaskList,
    /// A `control_request` of subtype `hook_callback`: Claude Code asks what a hook registered
    /// in `initialize` decides.
    HookCallback {
        request_id: Cow<'a, str>,
        callback_id: Option<Cow<'a, str>>,
    },
    /// Any other line, read as a [`Message`].
    Message,
}

/// Where `line` goes, found by scans that keep only its type and, on a `system` line, its
/// subtype, or on a `control_request` line, the request's ID, subtype, and callback ID. A line
/// these scans refuse is not read further, so it never reaches [`Message`], whose tagged parse
/// buffers the whole line.
///
/// # Errors
///
/// When the line is not JSON, its `type` is not a string, a `system` line's `subtype` is not a
/// string, or a `control_request` line has no string `request_id` or no `request` object with
/// string `subtype` and `callback_id` where present.
pub(crate) fn route(line: &[u8]) -> Result<Route<'_>, serde_json::Error> {
    let head: Head<'_> = serde_json::from_slice(line)?;
    match head.kind.as_deref() {
        Some("system") => {
            let system: SystemHead<'_> = serde_json::from_slice(line)?;
            Ok(
                if system.subtype.as_deref() == Some("background_tasks_changed") {
                    Route::TaskList
                } else {
                    Route::Message
                },
            )
        }
        Some("control_request") => {
            let control: ControlRequestHead<'_> = serde_json::from_slice(line)?;
            Ok(
                if control.request.subtype.as_deref() == Some("hook_callback") {
                    Route::HookCallback {
                        request_id: control.request_id,
                        callback_id: control.request.callback_id,
                    }
                } else {
                    Route::Message
                },
            )
        }
        _ => Ok(Route::Message),
    }
}

/// One line of Claude Code's standard output.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Message {
    /// The answer to a control request the codec sent.
    ControlResponse { response: ControlResponse },
    /// A request Claude Code sends, such as asking whether a tool call may run.
    ControlRequest {
        request_id: String,
        request: ControlRequest,
    },
    /// Claude Code no longer waits for the answer to its request.
    ControlCancelRequest { request_id: String },
    /// A notice about the session.
    System(System),
    /// One content block of the model's message.
    Assistant(Assistant),
    /// Tool results, interruption markers, and replayed prompts.
    User(User),
    /// Where a prompt sent with a `uuid` is in Claude Code's queue.
    CommandLifecycle { command_uuid: String, state: String },
    /// The end of a turn.
    Result(Box<TurnResult>),
    #[serde(other)]
    Other,
}

/// The `response` of a `control_response`.
#[derive(Debug, Deserialize)]
pub(crate) struct ControlResponse {
    /// `success` or `error`.
    pub(crate) subtype: String,
    pub(crate) request_id: String,
    /// The answer of a successful request.
    pub(crate) response: Option<Value>,
    /// Why a request was refused, on an `error` reply.
    pub(crate) error: Option<String>,
}

/// The `initialize` response, cut to what the codec reads.
#[derive(Debug, Deserialize)]
pub(crate) struct InitializeResponse {
    pub(crate) account: Option<Account>,
    pub(crate) current_permission_mode: Option<String>,
}

/// The `get_settings` response, cut to what the codec reads.
#[derive(Debug, Deserialize)]
pub(crate) struct SettingsResponse {
    pub(crate) applied: Option<AppliedSettings>,
}

/// The settings Claude Code will send with its next model request.
#[derive(Debug, Deserialize)]
pub(crate) struct AppliedSettings {
    /// The effort level, or `null` when the request carries none, such as for a model without
    /// effort levels.
    pub(crate) effort: Option<String>,
}

/// The `mcp_status` response, cut to each server's name, status, and error: the rest, such as
/// `config` with its expanded headers, is never read.
#[derive(Debug, Deserialize)]
pub(crate) struct McpStatusResponse {
    #[serde(rename = "mcpServers")]
    pub(crate) mcp_servers: Vec<McpServerLine>,
}

/// One server of the `mcp_status` response.
#[derive(Debug, Deserialize)]
pub(crate) struct McpServerLine {
    pub(crate) name: String,
    /// `connected`, `pending`, `failed`, `needs-auth`, or another status.
    pub(crate) status: String,
    /// Why the server did not connect, when Claude Code says.
    pub(crate) error: Option<String>,
}

/// The credentials Claude Code found, as the `initialize` response describes them.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Account {
    /// The account of a Claude login.
    pub(crate) email: Option<String>,
    /// `firstParty` for Anthropic's API, otherwise a cloud provider.
    pub(crate) api_provider: Option<String>,
    /// Where an API key came from, or `none`.
    pub(crate) api_key_source: Option<String>,
    /// Where an OAuth token came from: `none` with no login, absent for some logins (a profile's, a
    /// cloud session's).
    pub(crate) token_source: Option<String>,
    /// The subscription of a Claude login, such as `Claude API`; absent with no login.
    pub(crate) subscription_type: Option<String>,
}

/// The `request` of a `control_request` from Claude Code.
#[derive(Debug, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub(crate) enum ControlRequest {
    /// Whether a tool call may run; sent only with `--permission-prompt-tool stdio`.
    CanUseTool {
        tool_name: String,
        input: Value,
        /// The tool call's ID.
        tool_use_id: Option<String>,
        /// The rules Claude Code would add if the call were allowed, each with where it lasts.
        #[serde(default)]
        permission_suggestions: Vec<Value>,
    },
    /// An MCP server asks for information; sent when no `--permission-prompts none` lets Claude
    /// Code decline it itself.
    Elicitation {
        /// The server's message.
        #[serde(default)]
        message: String,
        /// The JSON Schema of the requested information.
        requested_schema: Option<Value>,
    },
    #[serde(other)]
    Other,
}

/// A `system` message.
#[derive(Debug, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub(crate) enum System {
    /// The start of a turn, once Claude Code took a prompt.
    Init { session_id: String },
    /// A model request failed and is retried.
    ApiRetry { error: Option<String> },
    /// A tool call was denied without asking.
    PermissionDenied {
        tool_name: String,
        tool_use_id: String,
        /// What decided the denial, `hook` for a `PreToolUse` hook's.
        decision_reason_type: Option<String>,
    },
    #[serde(other)]
    Other,
}

/// An `assistant` message.
#[derive(Debug, Deserialize)]
pub(crate) struct Assistant {
    pub(crate) message: AssistantBody,
    /// Set on a message Claude Code made itself to report an error, such as
    /// `authentication_failed`.
    pub(crate) error: Option<String>,
    /// Set on a partial message that an interrupt cut short.
    pub(crate) aborted: Option<bool>,
    /// Set on a subagent's message: the call of the tool that runs the subagent.
    pub(crate) parent_tool_use_id: Option<IgnoredAny>,
}

/// The Anthropic message inside an `assistant` message.
#[derive(Debug, Deserialize)]
pub(crate) struct AssistantBody {
    pub(crate) content: Vec<AssistantBlock>,
}

/// A content block of the model's message.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum AssistantBlock {
    Text {
        text: String,
    },
    /// The model's thinking, which only the record reader shows.
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    #[serde(other)]
    Other,
}

/// A `user` message.
#[derive(Debug, Deserialize)]
pub(crate) struct User {
    pub(crate) message: UserBody,
}

/// The message inside a `user` message.
#[derive(Debug, Deserialize)]
pub(crate) struct UserBody {
    /// Text, such as a replayed prompt, or an array of [`UserBlock`]s.
    pub(crate) content: Value,
}

/// A content block of a user message, or of a tool's result.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum UserBlock {
    /// Text of a prompt, or of a tool's result.
    Text {
        #[serde(default)]
        text: String,
    },
    /// An image, which the record reader shows as `[image]`.
    Image,
    ToolResult {
        tool_use_id: String,
        is_error: Option<bool>,
        content: Option<Value>,
    },
    #[serde(other)]
    Other,
}

/// A `result` message.
#[derive(Debug, Deserialize)]
pub(crate) struct TurnResult {
    /// `success`, or the kind of error, such as `error_during_execution`.
    pub(crate) subtype: String,
    pub(crate) is_error: bool,
    /// The final answer, or the error text of some failures.
    pub(crate) result: Option<String>,
    /// The error texts of failures without a `result`.
    pub(crate) errors: Option<Vec<String>>,
    /// Why the turn ended, such as `aborted_streaming`.
    pub(crate) terminal_reason: Option<String>,
    /// The `uuid` of the prompt that started the turn.
    pub(crate) user_message_uuid: Option<String>,
    /// Every prompt the turn took, prompts folded into it included.
    pub(crate) user_message_uuids: Option<Vec<String>>,
    pub(crate) usage: Option<ResultUsage>,
    /// The cost of the conversation so far: the cost Claude Code restored when the process
    /// resumed the conversation, and the cost of the process's turns.
    pub(crate) total_cost_usd: Option<f64>,
    /// The HTTP status of a failed model request.
    pub(crate) api_error_status: Option<u64>,
    pub(crate) permission_denials: Option<Vec<Denial>>,
    /// The structured answer with `--json-schema`.
    pub(crate) structured_output: Option<Value>,
    /// What started a turn Claude Code took by itself.
    pub(crate) origin: Option<Origin>,
    /// The model requests of the turn.
    pub(crate) num_turns: Option<u64>,
}

/// The `origin` of a `result`.
#[derive(Debug, Deserialize)]
pub(crate) struct Origin {
    /// `task-notification` for a turn that answers background work.
    pub(crate) kind: String,
}

/// The token counts of a `result`.
#[derive(Debug, Deserialize)]
pub(crate) struct ResultUsage {
    /// Input tokens neither written to nor read from the cache.
    #[serde(rename = "input_tokens")]
    pub(crate) input: Option<u64>,
    #[serde(rename = "output_tokens")]
    pub(crate) output: Option<u64>,
    /// Input tokens written to the cache.
    #[serde(rename = "cache_creation_input_tokens")]
    pub(crate) cache_written: Option<u64>,
    /// Input tokens read from the cache.
    #[serde(rename = "cache_read_input_tokens")]
    pub(crate) cache_read: Option<u64>,
}

/// A tool call a `result` lists as denied.
#[derive(Debug, Deserialize)]
pub(crate) struct Denial {
    pub(crate) tool_name: String,
    pub(crate) tool_use_id: String,
}

/// The input of a `TodoWrite` call, which is the agent's plan.
#[derive(Debug, Deserialize)]
pub(crate) struct TodoWriteInput {
    pub(crate) todos: Vec<Todo>,
}

/// One entry of a `TodoWrite` plan.
#[derive(Debug, Deserialize)]
pub(crate) struct Todo {
    pub(crate) content: String,
    /// `pending`, `in_progress`, or `completed`, which are also the Agent Client Protocol's names.
    pub(crate) status: PlanStatus,
}

/// One line the codec writes to Claude Code's standard input.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Outgoing<'a> {
    /// A prompt.
    User {
        message: UserText<'a>,
        /// Required by the protocol; `null` for a prompt of the user's own.
        parent_tool_use_id: Option<&'a str>,
        /// The submission, which Claude Code echoes in `command_lifecycle` and `result`.
        uuid: String,
        /// Takes the text literally: no slash commands and no `@path` expansion.
        client_composed: bool,
        /// Marks a message as not the user's, as another agent's.
        #[serde(rename = "isSynthetic", skip_serializing_if = "std::ops::Not::not")]
        is_synthetic: bool,
    },
    /// A request to Claude Code.
    ControlRequest {
        request_id: String,
        request: OutgoingRequest<'a>,
    },
    /// The answer to Claude Code's request.
    ControlResponse { response: OutgoingResponse<'a> },
}

/// The message of a prompt.
#[derive(Debug, Serialize)]
pub(crate) struct UserText<'a> {
    pub(crate) role: &'static str,
    pub(crate) content: &'a str,
}

/// The `request` of a control request the codec sends.
#[derive(Debug, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub(crate) enum OutgoingRequest<'a> {
    /// Starts the protocol; `hooks` registers Pandra's hook callbacks by event and matcher, or
    /// is `null` when it registers none.
    Initialize {
        hooks: Option<Value>,
        /// The JSON Schema the final answer must match: Claude Code's structured-output feature,
        /// given here instead of `--json-schema` because standard input has no length limit.
        #[serde(rename = "jsonSchema", skip_serializing_if = "Option::is_none")]
        json_schema: Option<&'a Value>,
    },
    /// Asks for the settings in effect, among them the effort level of the next model request.
    GetSettings,
    /// Stops the current turn.
    Interrupt,
    /// Asks for the statuses of the MCP servers.
    McpStatus,
}

/// The `response` of a successful answer to Claude Code's request.
#[derive(Debug, Serialize)]
pub(crate) struct OutgoingResponse<'a> {
    /// `success` with a `response`, or `error` with an `error`.
    pub(crate) subtype: &'static str,
    pub(crate) request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) response: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<&'static str>,
}

/// The answer to `can_use_tool`.
#[derive(Debug, Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub(crate) enum PermissionDecision {
    /// The call runs, with the input it was asked with.
    Allow {
        #[serde(rename = "updatedInput")]
        updated_input: Value,
        /// The suggestions of the request to apply, for an allow that lasts the session.
        #[serde(rename = "updatedPermissions", skip_serializing_if = "Vec::is_empty")]
        updated_permissions: Vec<Value>,
    },
    /// The call does not run, and the model is told why.
    Deny { message: String },
}
