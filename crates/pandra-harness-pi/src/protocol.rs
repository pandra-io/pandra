//! Pi's RPC records, as Pi 1.5.2 writes and reads them: the commands the codec sends, and the
//! responses, session events, and extension UI requests it reads. Fields the codec does not use
//! are left out, and records of other kinds read as [`Incoming::Other`].

use std::fmt;

use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// A record Pi wrote on its standard output.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Incoming {
    /// The answer to a command, correlated by its `id`.
    Response(Response),
    /// A message of the conversation ended: the user's, the assistant's, or a tool's result.
    MessageEnd {
        /// The message.
        message: AgentMessage,
    },
    /// A tool call started.
    #[serde(rename_all = "camelCase")]
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        args: Option<Value>,
    },
    /// A tool call ended.
    #[serde(rename_all = "camelCase")]
    ToolExecutionEnd {
        tool_call_id: String,
        #[serde(default)]
        tool_name: String,
        result: Option<Value>,
        #[serde(default)]
        is_error: bool,
    },
    /// A model request failed and Pi retries it.
    AutoRetryStart,
    /// The agent finished everything a prompt started, retries included.
    AgentSettled {
        /// Whether an `abort` ended it.
        #[serde(default)]
        aborted: bool,
    },
    /// An extension asks the client something, or tells it something.
    ExtensionUiRequest(UiRequest),
    /// Pi's steering or follow-up queue changed; `steering` is the whole steering queue, as the
    /// texts the input handlers made of the messages.
    QueueUpdate {
        /// The steering queue, oldest first.
        steering: Vec<String>,
    },
    /// Any other record.
    #[serde(other)]
    Other,
}

/// The answer to a command.
#[derive(Debug, Deserialize)]
pub(crate) struct Response {
    /// The command's `id`.
    pub(crate) id: Option<String>,
    /// Whether the command succeeded.
    pub(crate) success: bool,
    /// The command's result.
    pub(crate) data: Option<Value>,
    /// Why it failed.
    pub(crate) error: Option<String>,
}

/// A message of the conversation, as `message_end` carries it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentMessage {
    /// `user`, `assistant`, `toolResult`, `system`, or another role.
    pub(crate) role: String,
    /// Text, or a list of content blocks.
    #[serde(default)]
    pub(crate) content: Value,
    /// Why an assistant message ended, such as `stop`, `error`, or `aborted`.
    pub(crate) stop_reason: Option<String>,
    /// The error of an assistant message that ended with `error`.
    pub(crate) error_message: Option<String>,
    /// What Pi recorded about a failed or recovered request, such as the HTTP status of a
    /// response that failed.
    #[serde(default)]
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// What an assistant message used.
    pub(crate) usage: Option<MessageUsage>,
}

/// A diagnostic of an assistant message, of which only its type and the HTTP status in its details
/// are read: the rest, such as a provider's error body, is skipped without being kept.
#[derive(Debug, Deserialize)]
pub(crate) struct Diagnostic {
    /// Such as `pi_messages_response_failure`.
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) details: Option<DiagnosticDetails>,
}

/// The details of a diagnostic.
#[derive(Debug, Deserialize)]
pub(crate) struct DiagnosticDetails {
    /// The HTTP status of a response that failed.
    #[serde(default)]
    pub(crate) status: Status,
}

/// An HTTP status, a whole number as Pi writes it. Any other value reads as none, so that the
/// error's text decides, and is skipped without being kept, however large.
#[derive(Debug, Default)]
pub(crate) struct Status(pub(crate) Option<u64>);

impl<'de> Deserialize<'de> for Status {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StatusVisitor)
    }
}

/// Reads a [`Status`]: a whole number is kept, and [`IgnoredAny`] skips any other value.
struct StatusVisitor;

impl<'de> Visitor<'de> for StatusVisitor {
    type Value = Status;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_u64<E: de::Error>(self, status: u64) -> Result<Status, E> {
        Ok(Status(Some(status)))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Status, E> {
        Ok(Status(None))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Status, E> {
        Ok(Status(None))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Status, E> {
        Ok(Status(None))
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Status, E> {
        Ok(Status(None))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Status, E> {
        Ok(Status(None))
    }

    fn visit_none<E: de::Error>(self) -> Result<Status, E> {
        Ok(Status(None))
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Status, D::Error> {
        Status::deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Status, A::Error> {
        IgnoredAny.visit_seq(seq).map(|_| Status(None))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Status, A::Error> {
        IgnoredAny.visit_map(map).map(|_| Status(None))
    }
}

/// What one assistant message used.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MessageUsage {
    #[serde(default)]
    pub(crate) input: u64,
    #[serde(default)]
    pub(crate) output: u64,
    #[serde(default)]
    pub(crate) cache_read: u64,
    #[serde(default)]
    pub(crate) cache_write: u64,
    pub(crate) cost: Option<MessageCost>,
}

/// The cost of one assistant message.
#[derive(Debug, Deserialize)]
pub(crate) struct MessageCost {
    pub(crate) total: Option<f64>,
}

/// An extension's request.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UiRequest {
    pub(crate) id: String,
    /// `confirm`, `select`, `input`, and `editor` wait for an answer; the others do not.
    pub(crate) method: String,
    pub(crate) title: Option<String>,
    pub(crate) message: Option<String>,
    pub(crate) options: Option<Vec<String>>,
    /// `info`, `warning`, or `error`, for `notify`.
    pub(crate) notify_type: Option<String>,
}

/// The `data` of a `get_state` response.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct State {
    pub(crate) model: Option<ModelRef>,
    pub(crate) thinking_level: String,
    pub(crate) session_file: Option<String>,
    pub(crate) message_count: u64,
}

/// A model, by its provider and ID.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ModelRef {
    pub(crate) provider: String,
    pub(crate) id: String,
}

/// The `data` of a `get_available_models` response.
#[derive(Debug, Deserialize)]
pub(crate) struct Models {
    pub(crate) models: Vec<ModelRef>,
}

/// The `data` of a `get_commands` response.
#[derive(Debug, Deserialize)]
pub(crate) struct Commands {
    pub(crate) commands: Vec<Command>,
}

/// A command a prompt can name.
#[derive(Debug, Deserialize)]
pub(crate) struct Command {
    pub(crate) name: String,
}

/// The `data` of a `get_available_thinking_levels` response.
#[derive(Debug, Deserialize)]
pub(crate) struct Levels {
    pub(crate) levels: Vec<String>,
}

/// The `data` of a `prompt` response.
#[derive(Debug, Deserialize)]
pub(crate) struct Disposition {
    /// `started`, `queued`, or `handled`.
    pub(crate) disposition: String,
}

/// A record the codec writes on Pi's standard input.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Outgoing<'a> {
    GetState {
        id: &'a str,
    },
    GetAvailableModels {
        id: &'a str,
    },
    GetCommands {
        id: &'a str,
    },
    GetAvailableThinkingLevels {
        id: &'a str,
    },
    Prompt {
        id: &'a str,
        message: &'a str,
        /// `steer` for a message during a run, which Pi queues while a run streams; `None` for a
        /// prompt.
        #[serde(rename = "streamingBehavior", skip_serializing_if = "Option::is_none")]
        streaming_behavior: Option<&'a str>,
    },
    Abort {
        id: &'a str,
    },
    ExtensionUiResponse {
        id: &'a str,
        #[serde(flatten)]
        answer: UiAnswer,
    },
}

/// The answer to an extension's dialog.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum UiAnswer {
    /// A `select`, `input`, or `editor` answered with text.
    Value { value: String },
    /// A `confirm` answered.
    Confirmed { confirmed: bool },
    /// Any dialog dismissed.
    Cancelled { cancelled: bool },
}
