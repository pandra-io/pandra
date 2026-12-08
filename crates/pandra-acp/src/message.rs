//! The messages of ACP v1 that Pandra's endpoint reads and writes, as its own serde types.
//!
//! Keys are camelCase on the wire. Unknown fields, `_meta` included, are ignored where a message
//! is read, so a client that sends fields of a later protocol version is still understood. Values
//! of a client's MCP servers become [`SecretValue`]s as they are parsed, so no `Debug` output,
//! log, or error answer can show them.

use std::collections::BTreeMap;

use pandra_protocol::{PlanEntry, ToolKind, ToolStatus};
use pandra_secrets::SecretValue;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

/// The protocol version Pandra speaks, whatever version a client asks for.
pub const PROTOCOL_VERSION: u16 = 1;

/// The JSON-RPC ID of a request: a string, an integer, or null, kept as the client sent it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct RequestId(Value);

impl RequestId {
    /// The ID as JSON.
    pub fn as_value(&self) -> &Value {
        &self.0
    }
}

impl<'de> Deserialize<'de> for RequestId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Null | Value::String(_) => Ok(Self(value)),
            Value::Number(ref number) if number.is_i64() || number.is_u64() => Ok(Self(value)),
            _ => Err(D::Error::custom("an ID is a string, an integer, or null")),
        }
    }
}

/// One message a client sent.
#[derive(Debug)]
pub enum Incoming {
    /// A request, which the endpoint answers.
    Request {
        /// Its ID, which the answer repeats.
        id: RequestId,
        /// The method with its parameters.
        method: Method,
    },
    /// A notification, which nobody answers.
    Notification(Notification),
    /// The answer to a request the endpoint sent.
    Response {
        /// The ID of that request.
        id: RequestId,
        /// The result, or the client's error.
        result: Result<Value, RpcError>,
    },
}

/// A message that is not one the endpoint can act on, with the error that answers it.
#[derive(Debug)]
pub struct Rejected {
    /// The request's ID; `None` for a notification or a line with no ID, which is answered with
    /// a null ID only for a parse error.
    pub id: Option<RequestId>,
    /// The error.
    pub error: RpcError,
}

impl Incoming {
    /// Reads one line a client sent.
    ///
    /// # Errors
    ///
    /// `-32700` when the line is not JSON, `-32600` when it is not a JSON-RPC 2.0 message, and
    /// `-32602` when a request's parameters do not fit its method, with the request's ID.
    pub fn parse(line: &[u8]) -> Result<Incoming, Rejected> {
        // A message whose ID cannot be read is answered with a null ID.
        let unaddressed = |code, message: &str| Rejected {
            id: Some(RequestId(Value::Null)),
            error: RpcError::new(code, message),
        };
        let value: Value = serde_json::from_slice(line)
            .map_err(|_| unaddressed(RpcError::PARSE_ERROR, "the line is not JSON"))?;
        let envelope: Envelope = serde_json::from_value(value)
            .map_err(|_| unaddressed(RpcError::INVALID_REQUEST, "not a JSON-RPC 2.0 message"))?;
        if envelope.jsonrpc != "2.0" {
            return Err(Rejected {
                id: envelope.id.or(Some(RequestId(Value::Null))),
                error: RpcError::new(RpcError::INVALID_REQUEST, "not a JSON-RPC 2.0 message"),
            });
        }
        let params = envelope.params.unwrap_or(Value::Null);
        match (envelope.method, envelope.id) {
            (Some(method), Some(id)) => match Method::parse(&method, params) {
                Ok(method) => Ok(Incoming::Request { id, method }),
                // Without serde's text, which quotes the value it could not read: that can be
                // an MCP server's secret.
                Err(_) => Err(Rejected {
                    id: Some(id),
                    error: RpcError::new(
                        RpcError::INVALID_PARAMS,
                        format!("invalid parameters for {method}"),
                    ),
                }),
            },
            (Some(method), None) => Notification::parse(&method, params)
                .map(Incoming::Notification)
                .map_err(|_| Rejected {
                    id: None,
                    error: RpcError::new(RpcError::INVALID_PARAMS, "invalid parameters"),
                }),
            (None, Some(id)) => {
                let result = match (envelope.result, envelope.error) {
                    (_, Some(error)) => Err(error),
                    (Some(result), None) => Ok(result),
                    (None, None) => Ok(Value::Null),
                };
                Ok(Incoming::Response { id, result })
            }
            (None, None) => Err(unaddressed(
                RpcError::INVALID_REQUEST,
                "a message needs a method or an ID",
            )),
        }
    }
}

/// The JSON-RPC fields of any message, read before its method decides the rest.
#[derive(Deserialize)]
struct Envelope {
    jsonrpc: String,
    // A present `"id": null` is an ID, which `Option` alone would read as no ID.
    #[serde(default, deserialize_with = "present")]
    id: Option<RequestId>,
    method: Option<String>,
    params: Option<Value>,
    result: Option<Value>,
    error: Option<RpcError>,
}

/// Reads a field that is present, whatever its value, as `Some`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// A request a client sends, with its parameters.
#[derive(Debug)]
pub enum Method {
    /// `initialize`.
    Initialize(InitializeParams),
    /// `session/new`.
    SessionNew(NewParams),
    /// `session/prompt`.
    SessionPrompt(PromptParams),
    /// `session/close`.
    SessionClose(SessionIdParams),
    /// `session/list`.
    SessionList(ListParams),
    /// `session/resume`.
    SessionResume(ResumeParams),
    /// Any other method, by name.
    Unknown(String),
}

impl Method {
    /// The method `name` with `params`.
    fn parse(name: &str, params: Value) -> Result<Method, serde_json::Error> {
        Ok(match name {
            "initialize" => Method::Initialize(from(params)?),
            "session/new" => Method::SessionNew(from(params)?),
            "session/prompt" => Method::SessionPrompt(from(params)?),
            "session/close" => Method::SessionClose(from(params)?),
            "session/list" => Method::SessionList(from(params)?),
            "session/resume" => Method::SessionResume(from(params)?),
            other => Method::Unknown(other.to_owned()),
        })
    }
}

/// A notification a client sends.
#[derive(Debug)]
pub enum Notification {
    /// `session/cancel`.
    SessionCancel(SessionIdParams),
    /// Any other notification, by name.
    Unknown(String),
}

impl Notification {
    fn parse(name: &str, params: Value) -> Result<Notification, serde_json::Error> {
        Ok(match name {
            "session/cancel" => Notification::SessionCancel(from(params)?),
            other => Notification::Unknown(other.to_owned()),
        })
    }
}

/// Parameters that are absent read as an empty object.
fn from<T: DeserializeOwned>(params: Value) -> Result<T, serde_json::Error> {
    let params = if params.is_null() {
        Value::Object(Map::new())
    } else {
        params
    };
    serde_json::from_value(params)
}

/// The parameters of `initialize`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    /// What the client can do; read leniently, since only forms matter to Pandra.
    #[serde(default)]
    client_capabilities: Value,
}

impl InitializeParams {
    /// Whether the client takes `elicitation/create` in the form mode.
    pub fn offers_forms(&self) -> bool {
        self.client_capabilities
            .pointer("/elicitation/form")
            .is_some_and(Value::is_object)
    }
}

/// The parameters of `session/new`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewParams {
    /// The directory the session works in.
    pub cwd: String,
    /// The client's MCP servers.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub mcp_servers: Vec<McpServer>,
}

/// The parameters of `session/resume`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeParams {
    /// The session to resume.
    pub session_id: String,
    /// The client's working directory, which a resumed session does not use.
    pub cwd: String,
    /// The client's MCP servers.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub mcp_servers: Vec<McpServer>,
}

/// The parameters of `session/prompt`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptParams {
    /// The session the prompt is for.
    pub session_id: String,
    /// The prompt's blocks, in order.
    pub prompt: Vec<ContentBlock>,
}

/// The parameters of the methods that name only a session.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionIdParams {
    /// The session.
    pub session_id: String,
}

/// The parameters of `session/list`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    /// Only sessions in this directory, when given.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Where an earlier page ended.
    #[serde(default)]
    pub cursor: Option<String>,
}

fn null_as_empty<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// One block of a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentBlock {
    /// Text.
    Text {
        /// The text.
        text: String,
    },
    /// A link to a resource.
    ResourceLink {
        /// Its URI.
        uri: String,
        /// Its name.
        name: String,
    },
    /// A block of another type, by its type.
    Other(String),
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "type")]
            kind: String,
            text: Option<String>,
            uri: Option<String>,
            name: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.kind.as_str() {
            "text" => Ok(ContentBlock::Text {
                text: raw.text.ok_or_else(|| D::Error::missing_field("text"))?,
            }),
            "resource_link" => Ok(ContentBlock::ResourceLink {
                uri: raw.uri.ok_or_else(|| D::Error::missing_field("uri"))?,
                name: raw.name.ok_or_else(|| D::Error::missing_field("name"))?,
            }),
            _ => Ok(ContentBlock::Other(raw.kind)),
        }
    }
}

/// An MCP server a client adds to a session.
#[derive(Debug)]
pub enum McpServer {
    /// A program Pandra starts.
    Stdio {
        /// The server's name.
        name: String,
        /// The program.
        command: String,
        /// Its arguments.
        args: Vec<String>,
        /// Its environment variables.
        env: Vec<NameValue>,
    },
    /// A server reached over streamable HTTP.
    Http {
        /// The server's name.
        name: String,
        /// Its URL.
        url: String,
        /// The headers of every request.
        headers: Vec<NameValue>,
    },
    /// A server reached over SSE, which Pandra refuses.
    Sse {
        /// The server's name.
        name: String,
    },
}

impl<'de> Deserialize<'de> for McpServer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "type")]
            kind: Option<String>,
            name: String,
            command: Option<String>,
            #[serde(default, deserialize_with = "null_as_empty")]
            args: Vec<String>,
            #[serde(default, deserialize_with = "null_as_empty")]
            env: Vec<NameValue>,
            url: Option<String>,
            #[serde(default, deserialize_with = "null_as_empty")]
            headers: Vec<NameValue>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.kind.as_deref() {
            None | Some("stdio") => Ok(McpServer::Stdio {
                name: raw.name,
                command: raw
                    .command
                    .ok_or_else(|| D::Error::missing_field("command"))?,
                args: raw.args,
                env: raw.env,
            }),
            Some("http") => Ok(McpServer::Http {
                name: raw.name,
                url: raw.url.ok_or_else(|| D::Error::missing_field("url"))?,
                headers: raw.headers,
            }),
            Some("sse") => Ok(McpServer::Sse { name: raw.name }),
            Some(other) => Err(D::Error::custom(format!(
                "unknown MCP server type {other:?}"
            ))),
        }
    }
}

/// An environment variable or a header of a client's MCP server.
#[derive(Debug)]
pub struct NameValue {
    /// The variable's or header's name.
    pub name: String,
    /// Its value.
    pub value: SecretValue,
}

impl<'de> Deserialize<'de> for NameValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            name: String,
            value: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(NameValue {
            name: raw.name,
            value: SecretValue::new(raw.value),
        })
    }
}

/// The result of `initialize` of an endpoint of Pandra `version`, the same for every client.
pub fn initialize_result(version: &str) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "agentCapabilities": {
            "loadSession": false,
            "promptCapabilities": {},
            "mcpCapabilities": {"http": true},
            "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
        },
        "authMethods": [],
        "agentInfo": {"name": "pandra", "version": version},
    })
}

/// The result of `session/new`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewResult {
    /// The new session's ID.
    pub session_id: String,
}

/// The result of `session/prompt`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResult {
    /// Why the turn ended.
    pub stop_reason: StopReason,
}

/// Why a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The agent finished.
    EndTurn,
    /// The client cancelled it.
    Cancelled,
}

/// The result of `session/list`.
#[derive(Debug, Serialize)]
pub struct ListResult {
    /// The sessions, newest first.
    pub sessions: Vec<SessionInfo>,
}

/// One session of [`ListResult`].
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    /// The session's ID.
    pub session_id: String,
    /// The directory it works in.
    pub cwd: String,
    /// Its name, or `null`.
    pub title: Option<String>,
    /// Its last activity, in RFC 3339.
    pub updated_at: String,
}

/// The parameters of a `session/update` notification.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotification {
    /// The session the update is about.
    pub session_id: String,
    /// The update.
    pub update: SessionUpdate,
}

/// What changed in a session.
#[derive(Debug, Serialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum SessionUpdate {
    /// A message of the agent.
    #[serde(rename_all = "camelCase")]
    AgentMessageChunk {
        /// The message's text.
        content: TextBlock,
        /// The message's ID, the same for every chunk of one message.
        message_id: String,
    },
    /// A tool call started.
    #[serde(rename_all = "camelCase")]
    ToolCall {
        /// The harness's ID for the call.
        tool_call_id: String,
        /// What the call does.
        title: String,
        /// The kind of tool.
        kind: ToolKind,
        /// Where the call is.
        status: ToolStatus,
        /// The call's input.
        #[serde(skip_serializing_if = "Option::is_none")]
        raw_input: Option<Value>,
    },
    /// A tool call progressed or ended.
    #[serde(rename_all = "camelCase")]
    ToolCallUpdate {
        /// The harness's ID for the call.
        tool_call_id: String,
        /// Where the call is now.
        status: ToolStatus,
        /// The call's output.
        #[serde(skip_serializing_if = "Option::is_none")]
        raw_output: Option<Value>,
        /// The output's text, as one content block.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        content: Vec<ToolCallContent>,
    },
    /// The agent's plan.
    Plan {
        /// Every entry, in order.
        entries: Vec<PlanEntry>,
    },
}

/// A text content block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename = "text")]
pub struct TextBlock {
    /// The text.
    pub text: String,
}

/// Content a tool call produced.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename = "content")]
pub struct ToolCallContent {
    /// The content.
    pub content: TextBlock,
}

/// The parameters of `session/request_permission`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermission {
    /// The session the request is about.
    pub session_id: String,
    /// The tool call that asks.
    pub tool_call: PermissionToolCall,
    /// The answers the client may choose.
    pub options: Vec<PermissionOption>,
}

/// The tool call of a [`RequestPermission`].
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionToolCall {
    /// The call's ID.
    pub tool_call_id: String,
    /// What it does.
    pub title: String,
    /// Its input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
}

/// An answer a client may choose for a permission request.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    /// The answer's ID, which the outcome names.
    pub option_id: String,
    /// The answer, for people.
    pub name: String,
    /// What the answer does.
    pub kind: PermissionOptionKind,
}

/// What a [`PermissionOption`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    /// Allow this call.
    AllowOnce,
    /// Allow such calls for the rest of the session.
    AllowAlways,
    /// Refuse this call.
    RejectOnce,
}

/// The client's answer to a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionOutcome {
    /// The request was cancelled, or no answer can come any more.
    Cancelled,
    /// The client chose the option with this ID.
    Selected(String),
}

impl PermissionOutcome {
    /// Reads the result of a `session/request_permission` response; anything else is
    /// [`Cancelled`](Self::Cancelled), which denies the call.
    pub fn from_result(result: &Value) -> Self {
        let outcome = &result["outcome"];
        match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
            (Some("selected"), Some(id)) => Self::Selected(id.to_owned()),
            _ => Self::Cancelled,
        }
    }
}

/// The parameters of `elicitation/create` in the form mode.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationCreate {
    /// The session the questions belong to.
    pub session_id: String,
    mode: &'static str,
    /// What the form asks, for people.
    pub message: String,
    /// The form's fields.
    pub requested_schema: ElicitationSchema,
}

impl ElicitationCreate {
    /// A form for `session_id`.
    pub fn form(session_id: String, message: String, requested_schema: ElicitationSchema) -> Self {
        Self {
            session_id,
            mode: "form",
            message,
            requested_schema,
        }
    }
}

/// The fields of a form.
#[derive(Debug, Serialize)]
pub struct ElicitationSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Each field by its key.
    pub properties: BTreeMap<String, PropertySchema>,
    /// The keys every answer has.
    pub required: Vec<String>,
}

impl ElicitationSchema {
    /// A form of `properties`, each of them required.
    pub fn new(properties: BTreeMap<String, PropertySchema>) -> Self {
        let required = properties.keys().cloned().collect();
        Self {
            kind: "object",
            properties,
            required,
        }
    }
}

/// One field of a form.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PropertySchema {
    /// Yes or no.
    Boolean {
        /// The question.
        description: String,
    },
    /// Text, or one of `enum`'s values.
    String {
        /// The question.
        description: String,
        /// The values allowed, when the field is a choice.
        #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
        choices: Option<Vec<String>>,
    },
}

/// The client's answer to `elicitation/create`.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationResponse {
    /// The values, by field.
    Accept(Map<String, Value>),
    /// The user declined.
    Decline,
    /// The user dismissed the form, or no answer can come any more.
    Cancel,
}

impl ElicitationResponse {
    /// Reads the result of an `elicitation/create` response; anything else is
    /// [`Cancel`](Self::Cancel).
    pub fn from_result(result: &Value) -> Self {
        match result["action"].as_str() {
            Some("accept") => {
                Self::Accept(result["content"].as_object().cloned().unwrap_or_default())
            }
            Some("decline") => Self::Decline,
            _ => Self::Cancel,
        }
    }
}

/// A JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// The error's code.
    pub code: i64,
    /// What went wrong, for people.
    pub message: String,
    /// Details; Pandra's own error object for Pandra's failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// The line is not JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// The message is not a valid request, or no `initialize` came first.
    pub const INVALID_REQUEST: i64 = -32600;
    /// The method is unknown.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// The parameters are not valid.
    pub const INVALID_PARAMS: i64 = -32602;
    /// The agent failed.
    pub const INTERNAL_ERROR: i64 = -32603;
    /// The session is unknown.
    pub const RESOURCE_NOT_FOUND: i64 = -32002;

    /// An error without details.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// The error with `data` as its details.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}
