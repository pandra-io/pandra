//! The control socket messages: newline-delimited JSON-RPC 2.0 requests that other processes of
//! the user, agents included, send to a run's owner, and the owner's responses.
//!
//! Every line read from a socket is untrusted. Parsing quotes what it rejects only through
//! [`Untrusted`], so an error message is inert and bounded whoever shows it.

use pandra_package::Untrusted;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::documents::PolicyDocument;
use crate::error::ErrorObject;
use crate::network::NetworkPreset;
use crate::session::{Outcome, RunId, SessionId, SessionName};

/// The control protocol version this Pandra speaks.
pub const CONTROL_PROTOCOL: u32 = 1;

/// The longest message, in bytes, that a reader of a control socket accepts. The reader enforces
/// it, closing the connection after an error, since parsing takes a complete line.
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 1024 * 1024;

/// The longest message, in bytes of UTF-8, that `send` hands to a run: the most Linux passes in one
/// command-line argument.
pub const MESSAGE_MAX: usize = 131_072;

/// A range of control protocol versions, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProtocolRange {
    /// The oldest version.
    pub min: u32,
    /// The newest version.
    pub max: u32,
}

/// A method of the control protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ControlMethod {
    /// Agrees on a protocol version; a connection starts with it.
    Hello,
    /// Reports a run's state and sessions.
    Status,
    /// Asks a run to stop.
    Stop,
    /// Reports a conversation that a TUI run's harness started or switched to.
    TuiSessionStart,
    /// Asks whether a TUI run's harness may send a turn of a conversation to the model.
    TuiTurnCheck,
    /// Hands a message to a headless run's harness.
    Send,
    /// Reserves a place among a headless run's detached children; the connection becomes the
    /// child's link.
    LinkReserve,
    /// Names the session of the child a link reserved a place for.
    LinkBind,
    /// Reports how the child a link names ended.
    LinkOutcome,
    /// Allows destinations for the session of a run's VM.
    AllowHosts,
    /// Takes back destinations approved for the session of a run's VM.
    RemoveHosts,
    /// Sets the network preset of a run's VM.
    SetNetwork,
    /// Reports what a run's VM may reach and what it refused.
    Policy,
}

/// A request a client sends to a run's owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum ControlRequest {
    /// Offers the protocol versions the client speaks.
    Hello {
        /// The versions the client speaks.
        protocol: ProtocolRange,
        /// The client's Pandra version.
        pandra_version: String,
    },
    /// Asks for a run's state and sessions.
    Status {
        /// The run asked about.
        run_id: RunId,
    },
    /// Asks a run to stop.
    Stop {
        /// The run to stop.
        run_id: RunId,
    },
    /// Reports a conversation that the harness of the TUI run `run_id` started or switched to.
    TuiSessionStart {
        /// The run whose harness reports.
        run_id: RunId,
        /// The harness's ID of the conversation, which is untrusted text.
        native_id: String,
        /// How the conversation began.
        source: TuiSource,
        /// Where the harness says it keeps the conversation, which is untrusted text.
        transcript_path: Option<String>,
    },
    /// Asks whether the harness of the TUI run `run_id` may send a turn of a conversation to the
    /// model.
    TuiTurnCheck {
        /// The run whose harness asks.
        run_id: RunId,
        /// The harness's ID of the conversation the turn belongs to, which is untrusted text.
        native_id: String,
    },
    /// Hands a message to the harness of the headless run `run_id`.
    Send {
        /// The run that is to take the message.
        run_id: RunId,
        /// The message, which is untrusted text of at most [`MESSAGE_MAX`] bytes.
        text: String,
        /// The run whose agent sent the message, or `None` from outside every run.
        from_run: Option<RunId>,
    },
    /// Reserves a place among the detached children of the headless run `run_id`, which turns
    /// the connection into the child's link.
    LinkReserve {
        /// The parent run.
        run_id: RunId,
        /// The child's run, whose harness the parent's owner stops when the link ends before the
        /// child's outcome came.
        child_run_id: RunId,
    },
    /// Names the session of the child the link reserved a place for.
    LinkBind {
        /// The child's session.
        session_id: SessionId,
        /// The session's name, if it has one.
        name: Option<SessionName>,
    },
    /// Reports how the child the link names ended.
    LinkOutcome {
        /// How the child's run ended.
        outcome: Outcome,
        /// The child's exit code, if it has one.
        exit_code: Option<i32>,
        /// The start of the child's answer, or of its error's message, which is untrusted text.
        text: Option<String>,
        /// The length in bytes of the whole text `text` was cut from.
        text_bytes: u64,
    },
    /// Allows destinations for the session of the run `run_id`'s VM, at once and for its later
    /// resumes.
    AllowHosts {
        /// The run whose VM is to reach them.
        run_id: RunId,
        /// Each destination as `--allow-host` takes it, which is untrusted text the owner parses.
        destinations: Vec<String>,
    },
    /// Takes destinations back from what was approved for the session of the run `run_id`'s VM,
    /// at once and for its later resumes.
    RemoveHosts {
        /// The run whose VM is to stop reaching them.
        run_id: RunId,
        /// Each destination as `--allow-host` takes it, which is untrusted text the owner parses.
        destinations: Vec<String>,
    },
    /// Sets the network preset of the session of the run `run_id`'s VM.
    SetNetwork {
        /// The run whose VM it is.
        run_id: RunId,
        /// The preset, which may only widen the one in effect.
        preset: NetworkPreset,
    },
    /// Asks what the run `run_id`'s VM may reach and what it refused.
    Policy {
        /// The run asked about.
        run_id: RunId,
    },
}

/// How a conversation of a TUI began, as the harness reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuiSource {
    /// The harness started with it.
    Startup,
    /// The user started a new conversation.
    New,
    /// The user cleared the conversation, which starts a new one.
    Clear,
    /// The user forked the conversation.
    Fork,
    /// The user switched to an existing conversation.
    Resume,
}

/// Whether a turn may reach the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum TuiTurn {
    /// It may.
    Allowed,
    /// It may not, for `reason`, which the harness shows.
    Blocked {
        /// Why, for people.
        reason: String,
    },
}

/// The id a client gives a request, which the response echoes: a JSON number or string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum RequestKey {
    /// A number, kept as a JSON number so that the response echoes the same value.
    Number(Number),
    /// A string, which is untrusted text.
    String(String),
}

/// A request with the id its response echoes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestEnvelope {
    /// The client's id for the request.
    pub id: RequestKey,
    /// What the client asks.
    pub request: ControlRequest,
}

/// The result of a request that succeeded. The method a response answers decides which variant
/// its result is read as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ControlResponse {
    /// The answer to `hello`.
    Hello {
        /// The version the server chose.
        protocol: u32,
        /// The server's Pandra version.
        pandra_version: String,
        /// The methods the server serves after `hello`.
        methods: Vec<String>,
    },
    /// The answer to `status`.
    Status(RunStatus),
    /// The answer to `stop`.
    Stop {
        /// The run's state after the request.
        state: RunState,
    },
    /// The answer to `tui_session_start`.
    TuiSessionStarted {
        /// The Pandra session the conversation is.
        session_id: SessionId,
    },
    /// The answer to `tui_turn_check`.
    TuiTurn(TuiTurn),
    /// The answer to `send`: the harness took the message.
    Sent {},
    /// The answer to `link_reserve`: the child has its place, and the connection is its link.
    LinkReserved {},
    /// The answer to `link_bind`.
    LinkBound {},
    /// The answer to `link_outcome`: the parent's owner keeps the outcome.
    LinkKept {},
    /// The answer to `allow_hosts`, `set_network`, and `policy`: the policy in effect after the
    /// request.
    Policy(Box<PolicyDocument>),
}

/// A run's state and sessions, as its owner reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStatus {
    /// The run.
    pub run_id: RunId,
    /// Whether the run is working or stopping.
    pub state: RunState,
    /// The session the run is working in, if any.
    pub active_session: Option<SessionId>,
    /// The sessions the run created or activated.
    pub sessions: Vec<SessionId>,
}

/// Where a live run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The run is working.
    Running,
    /// The run was asked to stop and is winding down.
    Stopping,
}

/// Why a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlErrorCode {
    /// The client and the server speak no common protocol version.
    ProtocolUnsupported,
    /// The owner has no run with the requested ID.
    RunNotFound,
    /// The message is JSON but not a valid request (or, for a client, response), or a request
    /// came out of order.
    InvalidRequest,
    /// The request names a method the server does not have.
    MethodNotFound,
    /// The message is not JSON.
    ParseError,
    /// `send` named a run that is not headless: a TUI run or an ACP endpoint takes no message.
    NotHeadless,
    /// The harness refused a message `send` handed it; the run goes on.
    HarnessRefused,
    /// The harness would read a message as one of its commands, so the run did not hand it over;
    /// the run goes on.
    PromptIsCommand,
    /// The run did not begin handing a message to its harness in time, and dropped it unsent.
    NotTaken,
    /// The run began handing a message to its harness, and its answer did not come in time or was
    /// lost, so the harness may hold the message.
    Unconfirmed,
    /// `link_reserve` named a run that has the most detached children it can have.
    LimitReached,
    /// The owner could not carry the request out; `data.error` holds the operation's error.
    Failed,
}

/// Why a request failed: the error object of a JSON-RPC response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlFailure {
    /// What kind of failure it is.
    pub code: ControlErrorCode,
    /// What went wrong, for people. A message read from a socket is untrusted text, shown only
    /// through [`Untrusted`].
    pub message: String,
    /// The versions the server speaks, set for [`ControlErrorCode::ProtocolUnsupported`].
    pub server_range: Option<ProtocolRange>,
    /// The versions the client offered, set for [`ControlErrorCode::ProtocolUnsupported`].
    pub client_range: Option<ProtocolRange>,
    /// The operation's error, set exactly for [`ControlErrorCode::Failed`]; its text is untrusted
    /// when read from a socket.
    pub error: Option<Box<ErrorObject>>,
}

/// A response with the id of the request it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseEnvelope {
    /// The id of the request, or `None` when the request's id could not be read.
    pub id: Option<RequestKey>,
    /// The result, or why the request failed.
    pub outcome: Result<ControlResponse, ControlFailure>,
}

/// A line that is not a valid control message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", .failure.message)]
pub struct ControlParseError {
    /// The message's id, when it could be read, which a server's answer echoes.
    pub id: Option<RequestKey>,
    /// The failure a server answers with: [`ControlErrorCode::ParseError`],
    /// [`ControlErrorCode::InvalidRequest`], or [`ControlErrorCode::MethodNotFound`].
    pub failure: ControlFailure,
}

/// The JSON-RPC version every message names.
const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC's code for an implementation-defined server error, which carries a Pandra code in
/// `data.code`.
const PANDRA_ERROR: i64 = -32000;

/// JSON-RPC's code for a method the server does not have.
const METHOD_NOT_FOUND: i64 = -32601;

/// JSON-RPC's code for a message that is not JSON.
const PARSE_ERROR: i64 = -32700;

impl ControlMethod {
    /// Every method, for looking one up by name.
    const ALL: [Self; 13] = [
        Self::Hello,
        Self::Status,
        Self::Stop,
        Self::TuiSessionStart,
        Self::TuiTurnCheck,
        Self::Send,
        Self::LinkReserve,
        Self::LinkBind,
        Self::LinkOutcome,
        Self::AllowHosts,
        Self::RemoveHosts,
        Self::SetNetwork,
        Self::Policy,
    ];

    /// Returns the method's name on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "hello",
            Self::Status => "status",
            Self::Stop => "stop",
            Self::TuiSessionStart => "tui_session_start",
            Self::TuiTurnCheck => "tui_turn_check",
            Self::Send => "send",
            Self::LinkReserve => "link_reserve",
            Self::LinkBind => "link_bind",
            Self::LinkOutcome => "link_outcome",
            Self::AllowHosts => "allow_hosts",
            Self::RemoveHosts => "remove_hosts",
            Self::SetNetwork => "set_network",
            Self::Policy => "policy",
        }
    }

    /// Finds the method with the wire name `name`.
    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.as_str() == name)
    }
}

impl ControlErrorCode {
    /// Returns the JSON-RPC error code that carries this code.
    const fn rpc_code(self) -> i64 {
        match self {
            Self::ProtocolUnsupported
            | Self::RunNotFound
            | Self::InvalidRequest
            | Self::NotHeadless
            | Self::HarnessRefused
            | Self::PromptIsCommand
            | Self::NotTaken
            | Self::Unconfirmed
            | Self::LimitReached
            | Self::Failed => PANDRA_ERROR,
            Self::MethodNotFound => METHOD_NOT_FOUND,
            Self::ParseError => PARSE_ERROR,
        }
    }
}

impl ControlFailure {
    /// Makes a failure with `code` and `message`, which carries no protocol ranges.
    #[must_use]
    pub fn new(code: ControlErrorCode, message: String) -> Self {
        Self {
            code,
            message,
            server_range: None,
            client_range: None,
            error: None,
        }
    }
}

impl ControlParseError {
    /// Makes an error whose failure carries no protocol ranges.
    fn new(id: Option<RequestKey>, code: ControlErrorCode, message: String) -> Self {
        Self {
            id,
            failure: ControlFailure::new(code, message),
        }
    }
}

impl ControlRequest {
    /// The method this request calls.
    #[must_use]
    pub fn method(&self) -> ControlMethod {
        match self {
            Self::Hello { .. } => ControlMethod::Hello,
            Self::Status { .. } => ControlMethod::Status,
            Self::Stop { .. } => ControlMethod::Stop,
            Self::TuiSessionStart { .. } => ControlMethod::TuiSessionStart,
            Self::TuiTurnCheck { .. } => ControlMethod::TuiTurnCheck,
            Self::Send { .. } => ControlMethod::Send,
            Self::LinkReserve { .. } => ControlMethod::LinkReserve,
            Self::LinkBind { .. } => ControlMethod::LinkBind,
            Self::LinkOutcome { .. } => ControlMethod::LinkOutcome,
            Self::AllowHosts { .. } => ControlMethod::AllowHosts,
            Self::RemoveHosts { .. } => ControlMethod::RemoveHosts,
            Self::SetNetwork { .. } => ControlMethod::SetNetwork,
            Self::Policy { .. } => ControlMethod::Policy,
        }
    }
}

impl RequestEnvelope {
    /// Reads one request from a complete line, with or without its newline.
    ///
    /// # Errors
    ///
    /// Returns a [`ControlParseError`] with [`ControlErrorCode::ParseError`] when the line is not
    /// JSON, [`ControlErrorCode::MethodNotFound`] when the method is unknown, and
    /// [`ControlErrorCode::InvalidRequest`] when it is not a JSON-RPC 2.0 request with a number
    /// or string id and the method's parameters (a batch included).
    pub fn parse(line: &[u8]) -> Result<Self, ControlParseError> {
        use ControlErrorCode::{InvalidRequest, MethodNotFound};

        let mut object = read_object(line, "request")?;
        let id = object.remove("id").and_then(into_key);
        if !names_jsonrpc_version(&object) {
            let message = format!("a request needs \"jsonrpc\": \"{JSONRPC_VERSION}\"");
            return Err(ControlParseError::new(id, InvalidRequest, message));
        }
        let Some(id) = id else {
            let message = "a request needs an \"id\" that is a number or a string".to_owned();
            return Err(ControlParseError::new(None, InvalidRequest, message));
        };
        let Some(Value::String(name)) = object.get("method") else {
            let message = "a request needs a \"method\" that is a string".to_owned();
            return Err(ControlParseError::new(Some(id), InvalidRequest, message));
        };
        let Some(method) = ControlMethod::from_name(name) else {
            let message = format!("unknown method \"{}\"", Untrusted(name));
            return Err(ControlParseError::new(Some(id), MethodNotFound, message));
        };
        match ControlRequest::deserialize(Value::Object(object)) {
            Ok(request) => Ok(Self { id, request }),
            Err(error) => {
                let message = format!(
                    "invalid parameters for {}: {}",
                    method.as_str(),
                    Untrusted(error)
                );
                Err(ControlParseError::new(Some(id), InvalidRequest, message))
            }
        }
    }

    /// Writes the request as one line, ending with a newline.
    pub fn to_line(&self) -> Vec<u8> {
        write_line(&RequestLine {
            jsonrpc: JSONRPC_VERSION,
            id: &self.id,
            request: &self.request,
        })
    }
}

impl ResponseEnvelope {
    /// Reads one response from a complete line, reading its result as the answer to `method`.
    ///
    /// # Errors
    ///
    /// Returns a [`ControlParseError`] with [`ControlErrorCode::ParseError`] when the line is not
    /// JSON and [`ControlErrorCode::InvalidRequest`] when it is not a JSON-RPC 2.0 response with
    /// either a result that answers `method` or an error this protocol defines.
    pub fn parse(line: &[u8], method: ControlMethod) -> Result<Self, ControlParseError> {
        let mut object = read_object(line, "response")?;
        let id = match object.remove("id") {
            Some(Value::Null) => None,
            Some(value @ (Value::Number(_) | Value::String(_))) => into_key(value),
            _ => {
                let message =
                    "a response needs an \"id\" that is a number, a string, or null".to_owned();
                return Err(ControlParseError::new(
                    None,
                    ControlErrorCode::InvalidRequest,
                    message,
                ));
            }
        };
        let invalid = |message: String| {
            ControlParseError::new(id.clone(), ControlErrorCode::InvalidRequest, message)
        };
        if !names_jsonrpc_version(&object) {
            return Err(invalid(format!(
                "a response needs \"jsonrpc\": \"{JSONRPC_VERSION}\""
            )));
        }
        let outcome = match (object.remove("result"), object.remove("error")) {
            (Some(result), None) => Ok(read_result(method, result).map_err(|error| {
                invalid(format!(
                    "invalid result for {}: {}",
                    method.as_str(),
                    Untrusted(error)
                ))
            })?),
            (None, Some(error)) => Err(read_failure(error).map_err(invalid)?),
            _ => {
                return Err(invalid(
                    "a response needs exactly one of \"result\" and \"error\"".to_owned(),
                ));
            }
        };
        Ok(Self { id, outcome })
    }

    /// Writes the response as one line, ending with a newline.
    pub fn to_line(&self) -> Vec<u8> {
        let (result, error) = match &self.outcome {
            Ok(response) => (Some(response), None),
            Err(failure) => (None, Some(WireError::from(failure))),
        };
        write_line(&ResponseLine {
            jsonrpc: JSONRPC_VERSION,
            id: self.id.as_ref(),
            result,
            error,
        })
    }
}

/// The wire form of a request.
#[derive(Serialize)]
struct RequestLine<'a> {
    jsonrpc: &'static str,
    id: &'a RequestKey,
    #[serde(flatten)]
    request: &'a ControlRequest,
}

/// The wire form of a response, which has exactly one of `result` and `error`.
#[derive(Serialize)]
struct ResponseLine<'a> {
    jsonrpc: &'static str,
    id: Option<&'a RequestKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a ControlResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<WireError>,
}

/// The wire form of a [`ControlFailure`]: a JSON-RPC error object.
#[derive(Serialize, Deserialize)]
struct WireError {
    code: i64,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<ErrorData>,
}

/// The `data` of an error with a Pandra code.
#[derive(Serialize, Deserialize)]
struct ErrorData {
    code: ControlErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<ProtocolRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client: Option<ProtocolRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Box<ErrorObject>>,
}

impl From<&ControlFailure> for WireError {
    fn from(failure: &ControlFailure) -> Self {
        let code = failure.code.rpc_code();
        let data = (code == PANDRA_ERROR).then_some(ErrorData {
            code: failure.code,
            server: failure.server_range,
            client: failure.client_range,
            error: failure.error.clone(),
        });
        Self {
            code,
            message: failure.message.clone(),
            data,
        }
    }
}

/// The wire form of [`ControlResponse::Hello`].
#[derive(Deserialize)]
struct HelloResult {
    protocol: u32,
    pandra_version: String,
    methods: Vec<String>,
}

/// The wire form of [`ControlResponse::Stop`].
#[derive(Deserialize)]
struct StopResult {
    state: RunState,
}

/// The wire form of [`ControlResponse::TuiSessionStarted`].
#[derive(Deserialize)]
struct TuiSessionStartedResult {
    session_id: SessionId,
}

/// The wire form of [`ControlResponse::Sent`] and of the link's answers: an empty object.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyResult {}

/// Reads `line` as one JSON object; `kind` names the message in errors.
fn read_object(line: &[u8], kind: &str) -> Result<Map<String, Value>, ControlParseError> {
    match serde_json::from_slice(line) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(ControlParseError::new(
            None,
            ControlErrorCode::InvalidRequest,
            format!("a {kind} must be one JSON object"),
        )),
        Err(error) => Err(ControlParseError::new(
            None,
            ControlErrorCode::ParseError,
            format!("the message is not JSON: {}", Untrusted(error)),
        )),
    }
}

/// Reports whether a message names the JSON-RPC version this protocol uses.
fn names_jsonrpc_version(object: &Map<String, Value>) -> bool {
    object.get("jsonrpc").and_then(Value::as_str) == Some(JSONRPC_VERSION)
}

/// Turns a JSON number or string into a request id.
fn into_key(value: Value) -> Option<RequestKey> {
    match value {
        Value::Number(number) => Some(RequestKey::Number(number)),
        Value::String(text) => Some(RequestKey::String(text)),
        _ => None,
    }
}

/// Reads a result as the answer to `method`.
fn read_result(method: ControlMethod, result: Value) -> Result<ControlResponse, serde_json::Error> {
    Ok(match method {
        ControlMethod::Hello => {
            let HelloResult {
                protocol,
                pandra_version,
                methods,
            } = HelloResult::deserialize(result)?;
            ControlResponse::Hello {
                protocol,
                pandra_version,
                methods,
            }
        }
        ControlMethod::Status => ControlResponse::Status(RunStatus::deserialize(result)?),
        ControlMethod::Stop => ControlResponse::Stop {
            state: StopResult::deserialize(result)?.state,
        },
        ControlMethod::TuiSessionStart => ControlResponse::TuiSessionStarted {
            session_id: TuiSessionStartedResult::deserialize(result)?.session_id,
        },
        ControlMethod::TuiTurnCheck => ControlResponse::TuiTurn(TuiTurn::deserialize(result)?),
        ControlMethod::Send => {
            let EmptyResult {} = EmptyResult::deserialize(result)?;
            ControlResponse::Sent {}
        }
        ControlMethod::LinkReserve => {
            let EmptyResult {} = EmptyResult::deserialize(result)?;
            ControlResponse::LinkReserved {}
        }
        ControlMethod::LinkBind => {
            let EmptyResult {} = EmptyResult::deserialize(result)?;
            ControlResponse::LinkBound {}
        }
        ControlMethod::LinkOutcome => {
            let EmptyResult {} = EmptyResult::deserialize(result)?;
            ControlResponse::LinkKept {}
        }
        ControlMethod::AllowHosts
        | ControlMethod::RemoveHosts
        | ControlMethod::SetNetwork
        | ControlMethod::Policy => {
            ControlResponse::Policy(Box::new(PolicyDocument::deserialize(result)?))
        }
    })
}

/// Reads an error object, which must use a code this protocol defines and carry the operation's
/// error exactly when its code is `failed`.
fn read_failure(error: Value) -> Result<ControlFailure, String> {
    let error = WireError::deserialize(error)
        .map_err(|error| format!("invalid error: {}", Untrusted(error)))?;
    let (code, data) = match (error.code, error.data) {
        (METHOD_NOT_FOUND, _) => (ControlErrorCode::MethodNotFound, None),
        (PARSE_ERROR, _) => (ControlErrorCode::ParseError, None),
        (PANDRA_ERROR, Some(data)) if data.code.rpc_code() == PANDRA_ERROR => {
            (data.code, Some(data))
        }
        (code, _) => {
            return Err(format!(
                "error code {code} names no failure of this protocol"
            ));
        }
    };
    let (server_range, client_range, object) = data.map_or((None, None, None), |data| {
        (data.server, data.client, data.error)
    });
    if (code == ControlErrorCode::Failed) != object.is_some() {
        return Err(
            "an error carries the operation's error exactly when its code is failed".to_owned(),
        );
    }
    Ok(ControlFailure {
        code,
        message: error.message,
        server_range,
        client_range,
        error: object,
    })
}

/// Writes `message` as JSON on one line, ending with a newline. JSON escapes every newline inside
/// a string, so the message cannot span lines.
fn write_line(message: &impl Serialize) -> Vec<u8> {
    let mut line = serde_json::to_vec(message)
        .expect("control messages have string keys and no floats JSON cannot hold");
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(n: u64) -> RequestKey {
        RequestKey::Number(n.into())
    }

    fn text(s: &str) -> RequestKey {
        RequestKey::String(s.to_owned())
    }

    fn run() -> RunId {
        "0123456789abcdef0123456789abcdef"
            .parse()
            .expect("the run ID is valid")
    }

    fn session() -> SessionId {
        "fedcba9876543210fedcba9876543210"
            .parse()
            .expect("the session ID is valid")
    }

    fn failure(code: ControlErrorCode, message: &str) -> ControlFailure {
        ControlFailure {
            code,
            message: message.to_owned(),
            server_range: None,
            client_range: None,
            error: None,
        }
    }

    #[test]
    fn requests_read_from_lines_and_write_them_back() {
        let rows: [(&[u8], RequestEnvelope); 3] = [
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":{"min":1,"max":1},"pandra_version":"0.0.0"}}"#,
                RequestEnvelope {
                    id: number(1),
                    request: ControlRequest::Hello {
                        protocol: ProtocolRange { min: 1, max: 1 },
                        pandra_version: "0.0.0".to_owned(),
                    },
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":"a","method":"stop","params":{"run_id":"0123456789abcdef0123456789abcdef"}}"#,
                RequestEnvelope {
                    id: text("a"),
                    request: ControlRequest::Stop { run_id: run() },
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":2,"method":"status","params":{"run_id":"0123456789abcdef0123456789abcdef"}}"#,
                RequestEnvelope {
                    id: number(2),
                    request: ControlRequest::Status { run_id: run() },
                },
            ),
        ];
        for (line, request) in rows {
            let shown = String::from_utf8_lossy(line);
            assert_eq!(RequestEnvelope::parse(line), Ok(request.clone()), "{shown}");
            assert_eq!(request.to_line(), [line, b"\n"].concat(), "{shown}");
        }
    }

    #[test]
    fn malformed_requests_get_typed_errors() {
        use ControlErrorCode::{InvalidRequest, MethodNotFound, ParseError};
        let rows: [(&[u8], ControlErrorCode, Option<RequestKey>); 7] = [
            (b"not json", ParseError, None),
            (
                br#"[{"jsonrpc":"2.0","id":1,"method":"stop","params":{"run_id":"0123456789abcdef0123456789abcdef"}}]"#,
                InvalidRequest,
                None,
            ),
            (
                br#"{"jsonrpc":"1.0","id":1,"method":"stop","params":{"run_id":"0123456789abcdef0123456789abcdef"}}"#,
                InvalidRequest,
                Some(number(1)),
            ),
            (
                br#"{"jsonrpc":"2.0","id":2,"method":"release","params":{}}"#,
                MethodNotFound,
                Some(number(2)),
            ),
            (
                br#"{"jsonrpc":"2.0","id":3,"method":"\u001b]0;owned\u0007\n","params":{}}"#,
                MethodNotFound,
                Some(number(3)),
            ),
            (
                br#"{"jsonrpc":"2.0","id":4,"method":"stop","params":{"run_id":"x"}}"#,
                InvalidRequest,
                Some(number(4)),
            ),
            (
                br#"{"jsonrpc":"2.0","id":5,"method":"stop"}"#,
                InvalidRequest,
                Some(number(5)),
            ),
        ];
        for (line, code, id) in rows {
            let shown = String::from_utf8_lossy(line);
            let error = RequestEnvelope::parse(line).expect_err(&shown);
            assert_eq!((error.failure.code, &error.id), (code, &id), "{shown}");
            assert!(
                !error.to_string().contains(char::is_control),
                "the message shows raw control characters: {shown}"
            );
        }
    }

    #[test]
    fn responses_write_pinned_lines_that_read_back() {
        let rows: [(ControlMethod, &[u8], ResponseEnvelope); 8] = [
            (
                ControlMethod::Hello,
                br#"{"jsonrpc":"2.0","id":1,"result":{"protocol":1,"pandra_version":"0.0.0","methods":["status","stop"]}}"#,
                ResponseEnvelope {
                    id: Some(number(1)),
                    outcome: Ok(ControlResponse::Hello {
                        protocol: 1,
                        pandra_version: "0.0.0".to_owned(),
                        methods: vec!["status".to_owned(), "stop".to_owned()],
                    }),
                },
            ),
            (
                ControlMethod::Status,
                br#"{"jsonrpc":"2.0","id":"a","result":{"run_id":"0123456789abcdef0123456789abcdef","state":"running","active_session":"fedcba9876543210fedcba9876543210","sessions":["fedcba9876543210fedcba9876543210"]}}"#,
                ResponseEnvelope {
                    id: Some(text("a")),
                    outcome: Ok(ControlResponse::Status(RunStatus {
                        run_id: run(),
                        state: RunState::Running,
                        active_session: Some(session()),
                        sessions: vec![session()],
                    })),
                },
            ),
            (
                ControlMethod::Stop,
                br#"{"jsonrpc":"2.0","id":2,"result":{"state":"stopping"}}"#,
                ResponseEnvelope {
                    id: Some(number(2)),
                    outcome: Ok(ControlResponse::Stop {
                        state: RunState::Stopping,
                    }),
                },
            ),
            (
                ControlMethod::Hello,
                br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no common version","data":{"code":"protocol_unsupported","server":{"min":1,"max":1},"client":{"min":2,"max":3}}}}"#,
                ResponseEnvelope {
                    id: Some(number(1)),
                    outcome: Err(ControlFailure {
                        server_range: Some(ProtocolRange { min: 1, max: 1 }),
                        client_range: Some(ProtocolRange { min: 2, max: 3 }),
                        ..failure(ControlErrorCode::ProtocolUnsupported, "no common version")
                    }),
                },
            ),
            (
                ControlMethod::Stop,
                br#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"no such run","data":{"code":"run_not_found"}}}"#,
                ResponseEnvelope {
                    id: Some(number(3)),
                    outcome: Err(failure(ControlErrorCode::RunNotFound, "no such run")),
                },
            ),
            (
                ControlMethod::Status,
                br#"{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"say hello first","data":{"code":"invalid_request"}}}"#,
                ResponseEnvelope {
                    id: Some(number(4)),
                    outcome: Err(failure(ControlErrorCode::InvalidRequest, "say hello first")),
                },
            ),
            (
                ControlMethod::Stop,
                br#"{"jsonrpc":"2.0","id":5,"error":{"code":-32601,"message":"unknown method"}}"#,
                ResponseEnvelope {
                    id: Some(number(5)),
                    outcome: Err(failure(ControlErrorCode::MethodNotFound, "unknown method")),
                },
            ),
            (
                ControlMethod::Status,
                br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"not JSON"}}"#,
                ResponseEnvelope {
                    id: None,
                    outcome: Err(failure(ControlErrorCode::ParseError, "not JSON")),
                },
            ),
        ];
        for (method, line, response) in rows {
            let shown = String::from_utf8_lossy(line);
            assert_eq!(response.to_line(), [line, b"\n"].concat(), "{shown}");
            assert_eq!(
                ResponseEnvelope::parse(line, method),
                Ok(response),
                "{shown}"
            );
        }
    }

    #[test]
    fn send_requests_and_answers_round_trip() {
        let requests: [(&[u8], ControlRequest); 2] = [
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"send","params":{"run_id":"0123456789abcdef0123456789abcdef","text":"use v2","from_run":null}}"#,
                ControlRequest::Send {
                    run_id: run(),
                    text: "use v2".to_owned(),
                    from_run: None,
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"send","params":{"run_id":"0123456789abcdef0123456789abcdef","text":"use v2","from_run":"fedcba9876543210fedcba9876543210"}}"#,
                ControlRequest::Send {
                    run_id: run(),
                    text: "use v2".to_owned(),
                    from_run: Some(
                        "fedcba9876543210fedcba9876543210"
                            .parse()
                            .expect("the run ID is valid"),
                    ),
                },
            ),
        ];
        for (line, request) in requests {
            let shown = String::from_utf8_lossy(line);
            let envelope = RequestEnvelope {
                id: number(1),
                request,
            };
            assert_eq!(
                RequestEnvelope::parse(line),
                Ok(envelope.clone()),
                "{shown}"
            );
            assert_eq!(envelope.to_line(), [line, b"\n"].concat(), "{shown}");
        }
        // `from_run` may be left out, as a client outside every run may write it.
        let without = br#"{"jsonrpc":"2.0","id":1,"method":"send","params":{"run_id":"0123456789abcdef0123456789abcdef","text":"use v2"}}"#;
        assert_eq!(
            RequestEnvelope::parse(without).map(|envelope| envelope.request),
            Ok(ControlRequest::Send {
                run_id: run(),
                text: "use v2".to_owned(),
                from_run: None,
            })
        );
        let sent = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let envelope = ResponseEnvelope {
            id: Some(number(1)),
            outcome: Ok(ControlResponse::Sent {}),
        };
        assert_eq!(envelope.to_line(), [&sent[..], b"\n"].concat());
        assert_eq!(
            ResponseEnvelope::parse(sent, ControlMethod::Send),
            Ok(envelope)
        );
        assert!(
            ResponseEnvelope::parse(sent, ControlMethod::Stop).is_err(),
            "an empty result answers only send"
        );
    }

    #[test]
    fn send_failures_round_trip() {
        let rows = [
            (ControlErrorCode::NotHeadless, "not_headless"),
            (ControlErrorCode::HarnessRefused, "harness_refused"),
            (ControlErrorCode::PromptIsCommand, "prompt_is_command"),
            (ControlErrorCode::NotTaken, "not_taken"),
            (ControlErrorCode::Unconfirmed, "unconfirmed"),
        ];
        for (code, wire) in rows {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32000,"message":"m","data":{{"code":"{wire}"}}}}}}"#
            );
            let envelope = ResponseEnvelope {
                id: Some(number(1)),
                outcome: Err(failure(code, "m")),
            };
            assert_eq!(
                envelope.to_line(),
                format!("{line}\n").into_bytes(),
                "{wire}"
            );
            assert_eq!(
                ResponseEnvelope::parse(line.as_bytes(), ControlMethod::Send),
                Ok(envelope),
                "{wire}"
            );
        }
    }

    #[test]
    fn link_requests_and_answers_round_trip() {
        let child: RunId = "00112233445566778899aabbccddeeff"
            .parse()
            .expect("the run ID is valid");
        let requests: [(&[u8], ControlRequest); 5] = [
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"link_reserve","params":{"run_id":"0123456789abcdef0123456789abcdef","child_run_id":"00112233445566778899aabbccddeeff"}}"#,
                ControlRequest::LinkReserve {
                    run_id: run(),
                    child_run_id: child,
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"link_bind","params":{"session_id":"fedcba9876543210fedcba9876543210","name":"rev"}}"#,
                ControlRequest::LinkBind {
                    session_id: session(),
                    name: Some("rev".parse().expect("the name is valid")),
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"link_bind","params":{"session_id":"fedcba9876543210fedcba9876543210","name":null}}"#,
                ControlRequest::LinkBind {
                    session_id: session(),
                    name: None,
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"link_outcome","params":{"outcome":"completed","exit_code":0,"text":"LGTM","text_bytes":4}}"#,
                ControlRequest::LinkOutcome {
                    outcome: crate::Outcome::Completed,
                    exit_code: Some(0),
                    text: Some("LGTM".to_owned()),
                    text_bytes: 4,
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"link_outcome","params":{"outcome":"interrupted","exit_code":null,"text":null,"text_bytes":0}}"#,
                ControlRequest::LinkOutcome {
                    outcome: crate::Outcome::Interrupted,
                    exit_code: None,
                    text: None,
                    text_bytes: 0,
                },
            ),
        ];
        for (line, request) in requests {
            let shown = String::from_utf8_lossy(line);
            let envelope = RequestEnvelope {
                id: number(1),
                request,
            };
            assert_eq!(
                RequestEnvelope::parse(line),
                Ok(envelope.clone()),
                "{shown}"
            );
            assert_eq!(envelope.to_line(), [line, b"\n"].concat(), "{shown}");
        }
        let empty = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let answers = [
            (ControlMethod::LinkReserve, ControlResponse::LinkReserved {}),
            (ControlMethod::LinkBind, ControlResponse::LinkBound {}),
            (ControlMethod::LinkOutcome, ControlResponse::LinkKept {}),
        ];
        for (method, answer) in answers {
            let envelope = ResponseEnvelope {
                id: Some(number(1)),
                outcome: Ok(answer),
            };
            assert_eq!(
                envelope.to_line(),
                [&empty[..], b"\n"].concat(),
                "{method:?}"
            );
            assert_eq!(
                ResponseEnvelope::parse(empty, method),
                Ok(envelope),
                "{method:?}"
            );
        }
        let refused = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"m","data":{"code":"limit_reached"}}}"#;
        let envelope = ResponseEnvelope {
            id: Some(number(1)),
            outcome: Err(failure(ControlErrorCode::LimitReached, "m")),
        };
        assert_eq!(envelope.to_line(), [&refused[..], b"\n"].concat());
        assert_eq!(
            ResponseEnvelope::parse(refused, ControlMethod::LinkReserve),
            Ok(envelope)
        );
    }

    #[test]
    fn tui_requests_round_trip() {
        let requests: [(&[u8], RequestEnvelope); 3] = [
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"tui_session_start","params":{"run_id":"0123456789abcdef0123456789abcdef","native_id":"abc","source":"clear","transcript_path":"/h/t.jsonl"}}"#,
                RequestEnvelope {
                    id: number(1),
                    request: ControlRequest::TuiSessionStart {
                        run_id: run(),
                        native_id: "abc".to_owned(),
                        source: TuiSource::Clear,
                        transcript_path: Some("/h/t.jsonl".to_owned()),
                    },
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":2,"method":"tui_session_start","params":{"run_id":"0123456789abcdef0123456789abcdef","native_id":"abc","source":"startup","transcript_path":null}}"#,
                RequestEnvelope {
                    id: number(2),
                    request: ControlRequest::TuiSessionStart {
                        run_id: run(),
                        native_id: "abc".to_owned(),
                        source: TuiSource::Startup,
                        transcript_path: None,
                    },
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":3,"method":"tui_turn_check","params":{"run_id":"0123456789abcdef0123456789abcdef","native_id":"abc"}}"#,
                RequestEnvelope {
                    id: number(3),
                    request: ControlRequest::TuiTurnCheck {
                        run_id: run(),
                        native_id: "abc".to_owned(),
                    },
                },
            ),
        ];
        for (line, request) in requests {
            let shown = String::from_utf8_lossy(line);
            assert_eq!(RequestEnvelope::parse(line), Ok(request.clone()), "{shown}");
            assert_eq!(request.to_line(), [line, b"\n"].concat(), "{shown}");
        }
        let responses: [(ControlMethod, &[u8], ControlResponse); 3] = [
            (
                ControlMethod::TuiSessionStart,
                br#"{"jsonrpc":"2.0","id":1,"result":{"session_id":"fedcba9876543210fedcba9876543210"}}"#,
                ControlResponse::TuiSessionStarted {
                    session_id: session(),
                },
            ),
            (
                ControlMethod::TuiTurnCheck,
                br#"{"jsonrpc":"2.0","id":1,"result":{"decision":"allowed"}}"#,
                ControlResponse::TuiTurn(TuiTurn::Allowed),
            ),
            (
                ControlMethod::TuiTurnCheck,
                br#"{"jsonrpc":"2.0","id":1,"result":{"decision":"blocked","reason":"in use"}}"#,
                ControlResponse::TuiTurn(TuiTurn::Blocked {
                    reason: "in use".to_owned(),
                }),
            ),
        ];
        for (method, line, response) in responses {
            let shown = String::from_utf8_lossy(line);
            let envelope = ResponseEnvelope {
                id: Some(number(1)),
                outcome: Ok(response),
            };
            assert_eq!(envelope.to_line(), [line, b"\n"].concat(), "{shown}");
            assert_eq!(
                ResponseEnvelope::parse(line, method),
                Ok(envelope),
                "{shown}"
            );
        }
    }

    /// A policy document with one destination, as the three policy methods answer.
    fn policy_document() -> PolicyDocument {
        PolicyDocument {
            schema_version: "1.0".to_owned(),
            session_id: session(),
            run_id: Some(run()),
            network: Some(crate::NetworkSection {
                preset: NetworkPreset::Minimal,
                destinations: vec![crate::NetworkDestination {
                    destination: "example.com:443".to_owned(),
                    source: "approved for the session".to_owned(),
                    origin: None,
                }],
                publish: Vec::new(),
            }),
            destinations_beyond_limit: 0,
            refused: crate::PolicyRefused::default(),
            saved: None,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn policy_requests_and_answers_round_trip() {
        let requests: [(&[u8], ControlRequest); 4] = [
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"allow_hosts","params":{"run_id":"0123456789abcdef0123456789abcdef","destinations":["example.com","*.example.org:8443"]}}"#,
                ControlRequest::AllowHosts {
                    run_id: run(),
                    destinations: vec!["example.com".to_owned(), "*.example.org:8443".to_owned()],
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"remove_hosts","params":{"run_id":"0123456789abcdef0123456789abcdef","destinations":["example.com","10.0.0.5:80"]}}"#,
                ControlRequest::RemoveHosts {
                    run_id: run(),
                    destinations: vec!["example.com".to_owned(), "10.0.0.5:80".to_owned()],
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"set_network","params":{"run_id":"0123456789abcdef0123456789abcdef","preset":"open"}}"#,
                ControlRequest::SetNetwork {
                    run_id: run(),
                    preset: NetworkPreset::Open,
                },
            ),
            (
                br#"{"jsonrpc":"2.0","id":1,"method":"policy","params":{"run_id":"0123456789abcdef0123456789abcdef"}}"#,
                ControlRequest::Policy { run_id: run() },
            ),
        ];
        for (line, request) in requests {
            let shown = String::from_utf8_lossy(line);
            let envelope = RequestEnvelope {
                id: number(1),
                request,
            };
            assert_eq!(
                RequestEnvelope::parse(line),
                Ok(envelope.clone()),
                "{shown}"
            );
            assert_eq!(envelope.to_line(), [line, b"\n"].concat(), "{shown}");
        }
        let answer = br#"{"jsonrpc":"2.0","id":1,"result":{"schema_version":"1.0","session_id":"fedcba9876543210fedcba9876543210","run_id":"0123456789abcdef0123456789abcdef","network":{"preset":"minimal","destinations":[{"destination":"example.com:443","source":"approved for the session","origin":null}],"publish":[]},"destinations_beyond_limit":0,"refused":{"destinations":[],"refused_beyond_limit":0},"saved":null,"warnings":[]}}"#;
        let envelope = ResponseEnvelope {
            id: Some(number(1)),
            outcome: Ok(ControlResponse::Policy(Box::new(policy_document()))),
        };
        assert_eq!(envelope.to_line(), [&answer[..], b"\n"].concat());
        for method in [
            ControlMethod::AllowHosts,
            ControlMethod::RemoveHosts,
            ControlMethod::SetNetwork,
            ControlMethod::Policy,
        ] {
            assert_eq!(
                ResponseEnvelope::parse(answer, method),
                Ok(envelope.clone()),
                "{method:?}"
            );
        }
        assert!(
            ResponseEnvelope::parse(answer, ControlMethod::Status).is_err(),
            "a policy document answers only the policy methods"
        );
    }

    #[test]
    fn a_failed_answer_carries_the_operations_error() {
        let failed = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"m","data":{"code":"failed","error":{"code":"usage_error","origin":"pandra","message":"m","issues":[{"code":"value_invalid","message":"i","details":null}],"details":null,"remediation":[]}}}}"#;
        let object = ErrorObject {
            code: crate::ErrorCode::UsageError,
            origin: crate::Origin::Pandra,
            message: "m".to_owned(),
            issues: vec![crate::Issue {
                code: crate::IssueCode::ValueInvalid,
                message: "i".to_owned(),
                details: None,
            }],
            details: None,
            remediation: Vec::new(),
        };
        let envelope = ResponseEnvelope {
            id: Some(number(1)),
            outcome: Err(ControlFailure {
                error: Some(Box::new(object)),
                ..failure(ControlErrorCode::Failed, "m")
            }),
        };
        assert_eq!(envelope.to_line(), [&failed[..], b"\n"].concat());
        assert_eq!(
            ResponseEnvelope::parse(failed, ControlMethod::AllowHosts),
            Ok(envelope)
        );
        let invalid: [&[u8]; 2] = [
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"m","data":{"code":"failed"}}}"#,
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"m","data":{"code":"run_not_found","error":{"code":"usage_error","origin":"pandra","message":"m","issues":[],"details":null,"remediation":[]}}}}"#,
        ];
        for line in invalid {
            let shown = String::from_utf8_lossy(line);
            let error = ResponseEnvelope::parse(line, ControlMethod::Policy).expect_err(&shown);
            assert_eq!(
                error.failure.code,
                ControlErrorCode::InvalidRequest,
                "{shown}"
            );
        }
    }
}
