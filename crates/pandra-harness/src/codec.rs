//! The codec contract: a harness's native protocol as a state machine that does no I/O.
//!
//! One driver moves bytes between a running harness and its codec: lines from the harness's
//! standard output go to [`Codec::receive`], and the driver's calls ([`Codec::submit`],
//! [`Codec::interrupt`], [`Codec::answer`]) become lines for its standard input. Each call leaves
//! its results in a [`CodecIo`], which the driver empties after it. Standard error belongs to the
//! driver.

use std::fmt;

use pandra_package::Untrusted;
use pandra_protocol::{ConversationUpdate, Effort, Outcome, PermissionMode, SubmissionId, Usage};
use serde::Serialize;
use serde_json::Value;

use crate::mcp::McpServerStatus;
use crate::request::{HarnessRequest, RequestAnswer, RequestId};

/// Harness output that breaks its protocol, which stops the run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the harness broke its protocol: {}", Untrusted(.reason))]
pub struct ProtocolError {
    /// What was wrong, written by the codec; it may quote harness output, so it is shown escaped.
    pub reason: String,
}

impl ProtocolError {
    /// The error with `reason` cut as [`cut`] cuts it at [`MAX_REASON`] bytes.
    #[must_use]
    pub fn bounded(reason: &str) -> Self {
        Self {
            reason: cut(reason, MAX_REASON),
        }
    }
}

/// The most bytes of a text that a codec keeps when it cuts it, such as the reason of
/// [`ProtocolError::bounded`], before the `...` that marks a cut. Such a text can quote harness
/// output, and one line of output may be as long as the driver's line limit.
pub const MAX_REASON: usize = 512;

/// `text` cut to `max` bytes at a character boundary, with `...` after a cut.
#[must_use]
pub fn cut(text: &str, max: usize) -> String {
    let end = text.floor_char_boundary(max);
    let mut kept = text[..end].to_owned();
    if end < text.len() {
        kept.push_str("...");
    }
    kept
}

/// A call the codec cannot turn into protocol lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    /// The call comes when the protocol does not allow it, such as a prompt before the harness is
    /// ready or an interrupt while no turn runs.
    #[error("the harness cannot take this call now")]
    OutOfOrder,
    /// No request with the ID is waiting for an answer.
    #[error("no harness request with this ID is waiting for an answer")]
    UnknownRequest,
    /// The answer is not one the request takes, such as an input answer to a permission request.
    #[error("the answer does not fit the harness request")]
    AnswerMismatch,
}

/// What happened, as a codec reads it from the harness's output.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum CodecEvent {
    /// The harness finished starting and reported its settings; no prompt is handed over before.
    Ready(HarnessReport),
    /// The harness's ID for the conversation, and the file it keeps it in when it says so.
    Conversation {
        /// The native conversation ID.
        id: String,
        /// The file, as the harness wrote it.
        path: Option<String>,
    },
    /// The harness stored the conversation, so it can be resumed.
    Persisted,
    /// The harness took the prompt.
    Accepted {
        /// The prompt.
        submission: SubmissionId,
    },
    /// The harness refused the prompt.
    Rejected {
        /// The prompt.
        submission: SubmissionId,
        /// The harness's reason, which is untrusted.
        reason: String,
    },
    /// A step of the harness's work.
    Activity(ConversationUpdate),
    /// The harness waits for the answer to a request, given with [`Codec::answer`].
    Request {
        /// The ID the answer names.
        id: RequestId,
        /// The question.
        request: HarnessRequest,
    },
    /// The harness no longer waits for the answer to a request.
    RequestWithdrawn {
        /// The request's ID.
        id: RequestId,
    },
    /// The harness's permission system refused a tool call.
    PermissionDenied {
        /// The tool's name.
        tool: String,
        /// The harness's ID for the call.
        call: String,
    },
    /// A model request failed and the harness retries it.
    Retrying {
        /// Why the request failed.
        cause: RetryCause,
    },
    /// The agent read a message given with [`Codec::steer`] in the turn that is running.
    Read {
        /// The message.
        submission: SubmissionId,
    },
    /// The harness holds a message given with [`Codec::steer`] but will not read it in this run.
    Unread {
        /// The message.
        submission: SubmissionId,
    },
    /// A turn ended.
    TurnEnded(TurnEnd),
    /// The harness's background work changed: emitted whenever it does.
    Background(BackgroundWork),
    /// A turn the harness took by itself ended, such as one answering a background task's end;
    /// its `submission` is `None`.
    FollowUpEnded(TurnEnd),
    /// The harness failed outside a turn, such as while starting, and does not go on.
    HarnessFailed(HarnessFailure),
    /// The statuses of the run's MCP servers, answering [`Codec::query_servers`].
    McpServers(Vec<McpServerStatus>),
    /// A call of the run's answer tool ended, whatever its outcome, after the update that ends
    /// it, so the operation reads the answer file.
    AnswerToolEnded,
}

/// The state of the harness's background work: the tasks it runs on its own after a turn, such
/// as background commands and subagents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackgroundWork {
    /// What runs.
    pub tasks: BackgroundTasks,
    /// Whether the harness is in a turn it took by itself.
    pub in_turn: bool,
}

/// What background tasks a harness runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundTasks {
    /// None.
    #[default]
    None,
    /// None, but one ended during the current or the last turn, or the last turn was one the
    /// harness took by itself, so the harness may take a turn just after it.
    JustEnded,
    /// Some, all of them tasks that subagents started: no task of the main conversation is
    /// listed.
    Subagents,
    /// Some, and among them a subagent of the main conversation; none holds.
    Running,
    /// Some, and one of them holds the run past the wait's limit.
    Holding,
}

/// Whose words a message given with [`Codec::steer`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    /// The user's, or the run's parent run's, which started the run and is its user.
    User,
    /// Another agent's, which a harness that can mark it as not the user's marks so.
    Agent,
}

/// Why the harness retries a model request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryCause {
    /// The model's API refused the credentials, which retrying does not fix.
    Authentication,
    /// Anything else, such as an overloaded API.
    Other,
}

/// What the harness reported once it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessReport {
    /// The permission mode in effect.
    pub permission_mode: ModeReport,
    /// Whether credentials are configured.
    pub login: LoginReport,
    /// The model the harness uses, when it says.
    pub model: Option<String>,
    /// Whether the effort the run asked for applies to the model.
    pub effort: EffortReport,
    /// The commands the harness reads in a prompt, by name without the `/`; empty for a harness
    /// that reports none.
    pub commands: Vec<String>,
}

/// What a harness says about the effort level a run asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortReport {
    /// The run asked for no effort level.
    NotRequested,
    /// The harness confirmed the level for the model.
    Applied(Effort),
    /// The model lacks the level: the harness runs at another one, or at none, and the run goes
    /// on with a warning.
    Adjusted {
        /// The level the run asked for.
        requested: Effort,
        /// The level the harness applied, in its own name; `None` when it ignored the request.
        applied: Option<String>,
        /// The levels the harness reports for the model, in its own names; empty when it reports
        /// none.
        levels: Vec<String>,
    },
    /// The harness did not say which level applies; the run goes on with a warning.
    Unconfirmed {
        /// The level the run asked for.
        requested: Effort,
    },
}

/// The permission mode a harness reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeReport {
    /// One of Pandra's modes is in effect.
    Effective(PermissionMode),
    /// Another mode is in effect, by the harness's name for it.
    Other(String),
    /// The harness has no permission modes.
    NotApplicable,
}

/// Whether a harness reports credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginReport {
    /// Credentials are configured; whether the API accepts them shows only when a turn runs.
    Present,
    /// No credentials are configured.
    Absent,
    /// The harness does not say.
    Unknown,
}

/// The end of a turn.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnEnd {
    /// The prompt that started the turn, when the harness says which.
    pub submission: Option<SubmissionId>,
    /// How the turn ended.
    pub outcome: Outcome,
    /// The final answer of a completed turn.
    pub answer: Option<String>,
    /// The structured answer, when one was asked for.
    pub structured: Option<Value>,
    /// What the turn used.
    pub usage: Usage,
    /// Why a failed turn failed.
    pub failure: Option<HarnessFailure>,
}

/// A failure the harness reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessFailure {
    /// What kind of failure it is.
    pub kind: FailureKind,
    /// The harness's text, which is untrusted.
    pub message: String,
}

/// The kinds of failure a harness reports that Pandra tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// No credentials are configured.
    NotLoggedIn,
    /// The model's API refused the credentials.
    AuthenticationFailed,
    /// The conversation to resume does not exist.
    ConversationNotFound,
    /// The model does not exist or is not available.
    ModelNotFound,
    /// The model's API failed.
    Api,
    /// The structured answer did not match its schema.
    StructuredOutput,
    /// The conversation was started with another model provider than the run's, which the
    /// harness does not switch.
    ProviderMismatch,
    /// The harness did not trust a hook Pandra gave it.
    HookTrust,
    /// Any other failure.
    Other,
}

/// The results of one codec call: lines for the harness's standard input and events for the
/// driver, each in order.
///
/// A line is written without its `\n`, which the driver adds, so it must not contain one.
#[derive(Debug, Default)]
pub struct CodecIo {
    lines: Vec<Vec<u8>>,
    events: Vec<CodecEvent>,
}

impl CodecIo {
    /// Queues `message` as one JSON line for the harness's standard input.
    ///
    /// # Panics
    ///
    /// When `message` does not serialize, which a codec's own messages always do.
    pub fn send_json(&mut self, message: &impl Serialize) {
        let line = serde_json::to_vec(message).expect("a codec's messages serialize");
        self.lines.push(line);
    }

    /// Queues `event` for the driver.
    pub fn emit(&mut self, event: CodecEvent) {
        self.events.push(event);
    }

    /// Takes the queued lines.
    pub fn take_lines(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.lines)
    }

    /// Takes the queued events.
    pub fn take_events(&mut self) -> Vec<CodecEvent> {
        std::mem::take(&mut self.events)
    }
}

/// A harness's native protocol, read and written without I/O.
///
/// The contract was checked against the protocols of Claude Code 2.1.285, Codex 0.167.2, and Pi
/// 1.3.0, which map onto it so:
///
/// | Contract | Claude Code stream JSON | Codex app server | Pi RPC |
/// |---|---|---|---|
/// | `start` | `initialize` control request, with the structured answer's schema as `jsonSchema`, then `get_settings` when an effort was asked for | `initialize`; on its answer `initialized`, `account/read`, and `thread/start` (`cwd: null`) or `thread/resume` (`excludeTurns`); `model/list` after the thread's answer when an effort was asked for | `get_state`, `get_available_models`, `get_commands`, and `get_available_thinking_levels` when an effort was asked for |
/// | `Ready` | both responses; mode from `current_permission_mode`, login from `account`, effort `Applied` when `applied.effort` is the level asked for, else `NotApplied` with no levels | every answer of the handshake; mode from the thread's `approvalPolicy`, `approvalsReviewer`, and `sandbox`, login from `account/read` (`account: null` with `requiresOpenaiAuth` is `Absent`, without it `Unknown`), effort `Applied` when `model/list` lists the level for the thread's model, `Adjusted` to the nearest listed level, `Unconfirmed` for a model it does not list | every startup answer; mode `NotApplicable`; login `Absent` when no available model is of the model's provider; effort from `thinkingLevel` and the levels |
/// | `Conversation` | `system/init.session_id` (must equal the chosen ID); the path from `conversation_file` | `thread/start` or `thread/resume` response `thread.id` and `thread.path`, before `Ready` | `get_state` `sessionFile`, whose stem is the ID |
/// | `Persisted` | first `result`; the transcript file | `item/completed` of the `userMessage` whose `clientId` is the submission | user `message_end` |
/// | `steer` | the user message `submit` writes, with `isSynthetic` for [`Voice::Agent`]; possible once ready | `turn/steer` with `expectedTurnId` while a turn with an ID runs, `turn/start` with the run's effort and schema while none runs; not possible while the handshake or a `turn/start` without its answer runs | `prompt` with `streamingBehavior: "steer"`; not possible while a message of ours waits in Pi's steering queue |
/// | `Read` | the message's `command_lifecycle` `started` while another submission's turn runs, or its `uuid` among a `result`'s `user_message_uuids` beside the turn's own | the message's `userMessage` item, by its `clientId`, followed by a model item of the turn, or the turn's completion; `Accepted` is the `turn/steer` response | a `queue_update` that no longer holds the text the message was queued as, while a run streams |
/// | `Unread` | none | a completed turn that never recorded a message Codex took | `agent_settled` while the message is still queued |
/// | `submit` | user message, `uuid` = the submission, `client_composed` | `turn/start` with `clientUserMessageId` = the submission; refused while a turn runs | `prompt` with `id` = the submission |
/// | `Accepted` / `Rejected` | `command_lifecycle` with the `uuid`, or the next `system/init` | `turn/start` response, or its error | `prompt` response `started`; any other disposition or `success:false` is `Rejected` |
/// | `Activity` | `assistant` blocks, `tool_result` | `item/*` notifications and `turn/plan/updated` of the run's thread only (a sub-agent's thread shares the stream); the answer is the last `agentMessage` of the turn, and its usage the difference of the thread's token totals | `message_end`, `tool_execution_*` |
/// | `Request` | `can_use_tool` as `Permission` (only with a prompt tool, unused in headless) | `item/*/requestApproval` as `Permission`, `item/tool/requestUserInput` as `Input` (question IDs and options), `mcpServer/elicitation/request` as `Elicitation`; any other request is answered `-32601` | `extension_ui_request` `confirm`, `select`, `input`, or `editor` as `Input`, or as `Permission` when Pandra's generated tool-call extension asks |
/// | `RequestWithdrawn` | `control_cancel_request` | `serverRequest/resolved` | `agent_settled` withdraws every dialog left |
/// | `answer` | `can_use_tool` response (`Allow`, `Deny`) | JSON-RPC response with `decision`, the answers by question ID, or the elicitation result | `extension_ui_response` (`confirmed`, `value`, `cancelled`) |
/// | `PermissionDenied` | `system/permission_denied`, `result.permission_denials` | a declined item | none (no permission system) |
/// | `Retrying` | `system/api_retry` (`authentication_failed` is `Authentication`) | `error` with `willRetry: true` (401 is `Authentication`) | `auto_retry_start` |
/// | `TurnEnded` | `result` correlated by `user_message_uuid` or `user_message_uuids` | `turn/completed` `status` | `agent_settled` (`aborted`) with the last `message_end` (an `errorMessage` that starts with a 401 status is `AuthenticationFailed`) |
/// | `Background` | `system/background_tasks_changed` and `system/init` | none | none |
/// | `FollowUpEnded` | a `result` that names no pending prompt | none | none |
/// | `HarnessFailed` | a `result` before any submission (`No conversation found` is `ConversationNotFound`) | an error answering `thread/start` or `thread/resume` (`no rollout found` is `ConversationNotFound`, a `modelProvider*` type `ProviderMismatch`) | a resume with `messageCount` 0, a model other than the one named; startup exit with stderr only |
/// | `interrupt` | `interrupt` control request | `turn/interrupt`, once `turn/start` answered with the turn's ID | `abort` |
/// | `query_servers` / `McpServers` | `mcp_status` control request and its response | answered at once from the `mcpServer/startupStatus/updated` statuses Codex sends unasked (servers start as pending) | the prompt `/mcp`, its `info` notify, and its `handled` response |
pub trait Codec: Send + fmt::Debug {
    /// Writes the lines that begin the protocol, such as a handshake. The driver calls it once,
    /// before any line is received.
    fn start(&mut self, io: &mut CodecIo);

    /// Reads one line of the harness's standard output, without its line end, and emits the events
    /// and writes the lines it implies. Lines of unknown kinds are ignored.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] when the line breaks the protocol, such as a line that is not
    /// one JSON value; the run then stops.
    fn receive(&mut self, line: &[u8], io: &mut CodecIo) -> Result<(), ProtocolError>;

    /// Writes `prompt` as the submission `submission`; whether the harness took it arrives as
    /// [`CodecEvent::Accepted`] or [`CodecEvent::Rejected`].
    ///
    /// # Errors
    ///
    /// Returns [`CodecError::OutOfOrder`] when the protocol cannot take a prompt now.
    fn submit(
        &mut self,
        submission: &SubmissionId,
        prompt: &str,
        io: &mut CodecIo,
    ) -> Result<(), CodecError>;

    /// Whether [`steer`](Self::steer) would write a message's lines now. While it is false, the
    /// caller keeps the message, which it can then still withdraw.
    fn can_steer(&self) -> bool;

    /// Writes `text` as the message `submission`, spoken in `voice`, for the agent to read during
    /// the running turn, or as the next turn when none runs.
    ///
    /// A message ends in exactly one of [`CodecEvent::Rejected`]; [`CodecEvent::Read`], when the
    /// agent took it into a turn that was already running; owning a later turn, whose
    /// [`CodecEvent::TurnEnded`] names it as `submission`, which the harness or the codec starts;
    /// or [`CodecEvent::Unread`], when the harness holds it but will not read it in this run. A
    /// codec never reports `Read` for a message that owns a turn, and forgets a message once it
    /// reported `Read` or `Unread`. [`CodecEvent::Accepted`] comes before the end, or not at all
    /// on a harness that does not say. A codec starts a turn for a message only after a turn that
    /// ended [`Outcome::Completed`].
    ///
    /// # Errors
    ///
    /// Returns [`CodecError::OutOfOrder`] when [`can_steer`](Self::can_steer) is false.
    fn steer(
        &mut self,
        submission: &SubmissionId,
        text: &str,
        voice: Voice,
        io: &mut CodecIo,
    ) -> Result<(), CodecError>;

    /// Writes the request that stops the current turn; its end arrives as
    /// [`CodecEvent::TurnEnded`].
    ///
    /// # Errors
    ///
    /// Returns [`CodecError::OutOfOrder`] when the protocol has no turn to stop.
    fn interrupt(&mut self, io: &mut CodecIo) -> Result<(), CodecError>;

    /// Writes `answer` to the request `request`.
    ///
    /// # Errors
    ///
    /// Returns [`CodecError::UnknownRequest`] when no request with that ID waits, and
    /// [`CodecError::AnswerMismatch`] when the answer does not fit the request.
    fn answer(
        &mut self,
        request: &RequestId,
        answer: RequestAnswer,
        io: &mut CodecIo,
    ) -> Result<(), CodecError>;

    /// Writes the request that asks for the statuses of the run's MCP servers; the answer arrives
    /// as [`CodecEvent::McpServers`], in `io` at once when the codec knows the statuses from what
    /// the harness reported unasked.
    ///
    /// # Errors
    ///
    /// Returns [`CodecError::OutOfOrder`] when the protocol cannot take the request now.
    fn query_servers(&mut self, io: &mut CodecIo) -> Result<(), CodecError>;
}
