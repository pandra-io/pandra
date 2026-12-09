//! The app server's JSON-RPC messages that the codec reads, as typed values, and the classification
//! of a line into a response, a server request, or a notification.
//!
//! Unknown fields are ignored, so a newer Codex that adds some still reads; a field the codec needs
//! that is missing or of another type breaks the protocol.

use pandra_harness::{HarnessModel, MAX_MODELS};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::codec::initialize_params;

/// One line of the app server's output.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// The answer to a request of the codec's.
    Response {
        /// The request's ID, as the codec wrote it.
        id: Value,
        /// Its result, or its error.
        outcome: Result<Value, RpcError>,
    },
    /// A request of the server's, which waits for an answer.
    Request {
        /// The ID the answer names.
        id: Value,
        /// The request's method.
        method: String,
        /// Its parameters.
        params: Value,
    },
    /// A notification.
    Notification {
        /// Its method.
        method: String,
        /// Its parameters.
        params: Value,
    },
}

/// A JSON-RPC error.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RpcError {
    /// The error's code.
    pub(crate) code: i64,
    /// The server's text.
    #[serde(default)]
    pub(crate) message: String,
    /// More about it, such as Codex's error type.
    #[serde(default)]
    pub(crate) data: Option<Value>,
}

/// The shape of any line, before it is told apart.
#[derive(Deserialize)]
struct Raw {
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Value,
    result: Option<Value>,
    error: Option<RpcError>,
}

impl Incoming {
    /// Reads one line of the app server's output.
    pub(crate) fn parse(line: &[u8]) -> Result<Self, String> {
        let raw: Raw = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        match (raw.id, raw.method) {
            (Some(id), Some(method)) => Ok(Incoming::Request {
                id,
                method,
                params: raw.params,
            }),
            (None, Some(method)) => Ok(Incoming::Notification {
                method,
                params: raw.params,
            }),
            (Some(id), None) => {
                let outcome = match (raw.result, raw.error) {
                    (_, Some(error)) => Err(error),
                    (Some(result), None) => Ok(result),
                    (None, None) => return Err("a response has neither result nor error".into()),
                };
                Ok(Incoming::Response { id, outcome })
            }
            (None, None) => Err("a message has neither an ID nor a method".into()),
        }
    }
}

/// The answer to `account/read`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AccountRead {
    /// The account, `null` when there is none.
    pub(crate) account: Option<Value>,
    /// Whether the provider needs an OpenAI login.
    #[serde(default)]
    pub(crate) requires_openai_auth: bool,
}

/// The answer to `thread/start` and `thread/resume`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ThreadOpened {
    /// The thread.
    pub(crate) thread: Thread,
    /// The model the thread runs.
    pub(crate) model: Option<String>,
    /// The approval policy in effect, a name or a granular table.
    #[serde(default)]
    pub(crate) approval_policy: Value,
    /// Who reviews approvals.
    #[serde(default)]
    pub(crate) approvals_reviewer: Value,
    /// The sandbox in effect, whose `type` names it.
    #[serde(default)]
    pub(crate) sandbox: Value,
}

/// A thread, as its answers and notifications describe it.
#[derive(Debug, Deserialize)]
pub(crate) struct Thread {
    /// The thread's ID.
    pub(crate) id: String,
    /// The rollout file Codex keeps it in.
    pub(crate) path: Option<String>,
}

/// A page of `model/list`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelPage {
    /// The models.
    pub(crate) data: Vec<ListedModel>,
    /// Where the next page starts, when there is one.
    pub(crate) next_cursor: Option<String>,
}

/// A model of `model/list`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListedModel {
    /// The model's ID.
    pub(crate) id: String,
    /// The model's name, as a thread reports it.
    pub(crate) model: String,
    /// What Codex says of it.
    #[serde(default)]
    pub(crate) description: String,
    /// Whether Codex's own `/model` leaves it out.
    #[serde(default)]
    pub(crate) hidden: bool,
    /// The effort levels it offers, lowest first.
    #[serde(default)]
    pub(crate) supported_reasoning_efforts: Vec<ModelEffort>,
}

/// One effort level of a model.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelEffort {
    /// Codex's name for the level.
    pub(crate) reasoning_effort: String,
}

/// The answer to `turn/start`.
#[derive(Debug, Deserialize)]
pub(crate) struct TurnStarted {
    /// The turn.
    pub(crate) turn: TurnId,
}

/// A turn, by its ID.
#[derive(Debug, Deserialize)]
pub(crate) struct TurnId {
    /// Codex's ID for the turn.
    pub(crate) id: String,
}

/// `thread/tokenUsage/updated`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TokenUsageUpdated {
    /// The turn the update is for.
    pub(crate) turn_id: Option<String>,
    /// The thread's tokens.
    pub(crate) token_usage: TokenUsage,
}

/// A thread's tokens: its totals, and its last model request's.
#[derive(Debug, Deserialize)]
pub(crate) struct TokenUsage {
    /// Every request of the thread together.
    pub(crate) total: Tokens,
    /// The last request.
    pub(crate) last: Tokens,
}

/// Token counts.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(crate) struct Tokens {
    /// Tokens sent to the model.
    #[serde(default, rename = "inputTokens")]
    pub(crate) input: u64,
    /// Of those, the ones served from the model's cache.
    #[serde(default, rename = "cachedInputTokens")]
    pub(crate) cached_input: u64,
    /// Tokens the model wrote.
    #[serde(default, rename = "outputTokens")]
    pub(crate) output: u64,
}

impl Tokens {
    /// The tokens counted since `before`, or `None` when a count shrank.
    pub(crate) fn since(&self, before: &Tokens) -> Option<Tokens> {
        Some(Tokens {
            input: self.input.checked_sub(before.input)?,
            cached_input: self.cached_input.checked_sub(before.cached_input)?,
            output: self.output.checked_sub(before.output)?,
        })
    }
}

/// `item/started` and `item/completed`.
#[derive(Debug, Deserialize)]
pub(crate) struct ItemNotification {
    /// The item, read by its `type`.
    pub(crate) item: Value,
}

/// `turn/plan/updated`.
#[derive(Debug, Deserialize)]
pub(crate) struct PlanUpdated {
    /// Every step of the plan, in order.
    pub(crate) plan: Vec<PlanStep>,
}

/// One step of a plan.
#[derive(Debug, Deserialize)]
pub(crate) struct PlanStep {
    /// What the step is.
    pub(crate) step: String,
    /// `pending`, `inProgress`, or `completed`.
    pub(crate) status: String,
}

/// `turn/completed`.
#[derive(Debug, Deserialize)]
pub(crate) struct TurnCompleted {
    /// The turn.
    pub(crate) turn: CompletedTurn,
}

/// A turn that ended.
#[derive(Debug, Deserialize)]
pub(crate) struct CompletedTurn {
    /// Codex's ID for it.
    pub(crate) id: String,
    /// Its items, when Codex lists them.
    #[serde(default)]
    pub(crate) items: Vec<Value>,
    /// `completed`, `interrupted`, or `failed`.
    pub(crate) status: String,
    /// Why it failed.
    pub(crate) error: Option<TurnError>,
}

/// A turn's error.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnError {
    /// Codex's text.
    #[serde(default)]
    pub(crate) message: String,
    /// Codex's kind of error, a name or a table.
    pub(crate) codex_error_info: Option<Value>,
}

/// `error`: a failure during a turn, which Codex may retry.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ErrorNotification {
    /// The error.
    pub(crate) error: TurnError,
    /// Whether Codex retries the request.
    #[serde(default)]
    pub(crate) will_retry: bool,
}

/// `serverRequest/resolved`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RequestResolved {
    /// The request's ID.
    pub(crate) request_id: Value,
}

/// `mcpServer/startupStatus/updated`.
#[derive(Debug, Deserialize)]
pub(crate) struct ServerStatus {
    /// The server's name.
    pub(crate) name: String,
    /// `starting`, `ready`, `failed`, or `cancelled`.
    pub(crate) status: String,
    /// Why it failed.
    pub(crate) error: Option<String>,
}

/// The ID of `model/list` in a listing of the models.
const MODEL_LIST_ID: u64 = 2;

/// What a listing of the models writes to the app server: the handshake, then one `model/list`
/// of up to [`MAX_MODELS`] models, one message per line.
pub(crate) fn model_list_input() -> Vec<u8> {
    let messages = [
        json!({"id": 1, "method": "initialize", "params": initialize_params()}),
        json!({"method": "initialized"}),
        json!({"id": MODEL_LIST_ID, "method": "model/list", "params": {"limit": MAX_MODELS}}),
    ];
    let mut input = Vec::new();
    for message in messages {
        input.extend(message.to_string().bytes());
        input.push(b'\n');
    }
    input
}

/// A line's ID, read without the rest of it.
#[derive(Deserialize)]
struct AnswerId {
    id: Option<u64>,
}

/// Whether `line` is the answer to the listing's `model/list`.
pub(crate) fn model_list_answered(line: &[u8]) -> bool {
    serde_json::from_slice::<AnswerId>(line).is_ok_and(|answer| answer.id == Some(MODEL_LIST_ID))
}

/// The answer to `model/list`.
#[derive(Deserialize)]
struct ModelListAnswer {
    result: Option<ModelPage>,
    error: Option<RpcError>,
}

/// The models of the answer `line` that Codex's own `/model` lists, at most [`MAX_MODELS`] of
/// them, or the message of an `error` answer, as the server wrote it.
pub(crate) fn parse_model_list(line: &[u8]) -> Result<Vec<HarnessModel>, String> {
    let answer: ModelListAnswer =
        serde_json::from_slice(line).map_err(|error| error.to_string())?;
    if let Some(error) = answer.error {
        return Err(error.message);
    }
    let page = answer.result.ok_or("the answer has no result")?;
    Ok(page
        .data
        .into_iter()
        .filter(|model| !model.hidden)
        .take(MAX_MODELS)
        .map(|model| HarnessModel {
            name: model.model,
            description: model.description,
        })
        .collect())
}
