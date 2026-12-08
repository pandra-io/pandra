//! The parts of the Agent Client Protocol that `agy acp` 1.5.24 writes and the codec reads.

use serde::Deserialize;
use serde_json::Value;

/// One JSON-RPC message from `agy`: a response (`id` with `result` or `error`), a notification
/// (`method` without `id`), or a request (`method` with `id`).
#[derive(Debug, Deserialize)]
pub(crate) struct Message {
    #[serde(default)]
    pub(crate) id: Option<Value>,
    #[serde(default)]
    pub(crate) method: Option<String>,
    #[serde(default)]
    pub(crate) params: Option<Value>,
    #[serde(default)]
    pub(crate) result: Option<Value>,
    #[serde(default)]
    pub(crate) error: Option<RpcError>,
}

/// A JSON-RPC error.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    #[serde(default)]
    pub(crate) message: String,
}

/// The answer to `session/new` and `session/resume`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionOpened {
    #[serde(default)]
    pub(crate) session_id: Option<String>,
    #[serde(default)]
    pub(crate) models: Option<Models>,
    #[serde(default)]
    pub(crate) modes: Option<Modes>,
    #[serde(default)]
    pub(crate) config_options: Vec<ConfigOption>,
}

/// The models a session offers, each named with its level, such as `gemini-4-neon-medium`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Models {
    #[serde(default)]
    pub(crate) available_models: Vec<ModelInfo>,
    #[serde(default)]
    pub(crate) current_model_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelInfo {
    pub(crate) model_id: String,
}

/// The permission modes a session offers.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Modes {
    #[serde(default)]
    pub(crate) current_mode_id: String,
    #[serde(default)]
    pub(crate) available_modes: Vec<ModeInfo>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ModeInfo {
    pub(crate) id: String,
}

/// A session's configuration option, such as `model` or `thought_level`, with its offered values.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConfigOption {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) options: Vec<OptionValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OptionValue {
    pub(crate) value: String,
}

/// The answer to `session/set_config_option`: every option as it now stands.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConfigSet {
    #[serde(default)]
    pub(crate) config_options: Vec<ConfigOption>,
}

/// The parameters of `session/update`.
#[derive(Debug, Deserialize)]
pub(crate) struct Update {
    pub(crate) update: Value,
}

/// A tool call as `tool_call`, `tool_call_update`, and `session/request_permission` give it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCall {
    #[serde(rename = "toolCallId")]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) kind: Option<String>,
    #[serde(default)]
    pub(crate) raw_input: Option<Value>,
    #[serde(default)]
    pub(crate) raw_output: Option<Value>,
}

/// The parameters of `session/request_permission`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionRequest {
    pub(crate) tool_call: ToolCall,
    #[serde(default)]
    pub(crate) options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionOption {
    pub(crate) option_id: String,
    pub(crate) kind: String,
}

/// The answer to `session/prompt`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PromptEnded {
    pub(crate) stop_reason: String,
    #[serde(default)]
    pub(crate) usage: Option<TurnUsage>,
}

/// What a turn used, as `agy` counts it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnUsage {
    #[serde(default, rename = "inputTokens")]
    pub(crate) input: Option<u64>,
    #[serde(default, rename = "outputTokens")]
    pub(crate) output: Option<u64>,
    #[serde(default, rename = "cachedReadTokens")]
    pub(crate) cached_read: Option<u64>,
    #[serde(default, rename = "cachedWriteTokens")]
    pub(crate) cached_write: Option<u64>,
}

/// The `availableCommands` of `available_commands_update`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Commands {
    #[serde(default)]
    pub(crate) available_commands: Vec<CommandInfo>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CommandInfo {
    pub(crate) name: String,
}
