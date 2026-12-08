//! Checks of Agent Client Protocol messages against the vendored ACP v1 schema.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use jsonschema::Validator;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};

/// The ACP v1 schema that `pandra-acp` vendors.
const SCHEMA: &str = include_str!("../../pandra-acp/vendor/schema.json");

/// The parameters' definition of each method an agent sends to its client.
const AGENT_METHODS: &[(&str, &str)] = &[
    ("session/update", "SessionNotification"),
    ("session/request_permission", "RequestPermissionRequest"),
    ("elicitation/create", "CreateElicitationRequest"),
];

/// The result's definition of each method a client sends to its agent.
const CLIENT_METHODS: &[(&str, &str)] = &[
    ("initialize", "InitializeResponse"),
    ("session/new", "NewSessionResponse"),
    ("session/prompt", "PromptResponse"),
    ("session/list", "ListSessionsResponse"),
    ("session/resume", "ResumeSessionResponse"),
    ("session/close", "CloseSessionResponse"),
];

/// Panics with the validation errors when `line`, one line an agent wrote, is not an ACP v1
/// message, or when it is a request or a notification whose parameters do not fit its method.
/// A response is checked as a response; [`assert_valid_acp_response`] also checks its result.
///
/// # Panics
///
/// When the line is not JSON, does not validate, or names a method agents do not send.
pub fn assert_valid_acp(line: &str) {
    let message: Value =
        serde_json::from_str(line).unwrap_or_else(|error| panic!("not JSON ({error}): {line}"));
    check(&root(), &message, line);
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        let definition = lookup(AGENT_METHODS, method)
            .unwrap_or_else(|| panic!("agents do not send {method}: {line}"));
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        check(&definition_validator(definition), &params, line);
    }
}

/// Panics as [`assert_valid_acp`] does, and also when `line`'s result does not fit the response
/// to `method` or its error is not an ACP error.
///
/// # Panics
///
/// As [`assert_valid_acp`], and when `method` is not a method clients send.
pub fn assert_valid_acp_response(method: &str, line: &str) {
    assert_valid_acp(line);
    let message: Value = serde_json::from_str(line).expect("checked above");
    if let Some(result) = message.get("result") {
        let definition = lookup(CLIENT_METHODS, method)
            .unwrap_or_else(|| panic!("clients do not send {method}"));
        check(&definition_validator(definition), result, line);
    } else {
        let error = message.get("error").expect("a response");
        check(&definition_validator("Error"), error, line);
    }
}

/// Panics with the validation errors when `value` does not fit the schema's definition `name`.
///
/// # Panics
///
/// When it does not, or when the schema has no such definition.
pub fn assert_valid_acp_as(name: &str, value: &Value) {
    check(&definition_validator(name), value, &value.to_string());
}

fn lookup(table: &[(&str, &'static str)], method: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, definition)| *definition)
}

fn check(validator: &Validator, value: &Value, shown: &str) {
    let errors: Vec<String> = validator
        .iter_errors(value)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "not valid ACP: {shown}\n{}",
        errors.join("\n")
    );
}

fn schema() -> &'static Value {
    static PARSED: OnceLock<Value> = OnceLock::new();
    PARSED.get_or_init(|| serde_json::from_str(SCHEMA).expect("the vendored schema is JSON"))
}

/// The validator of the whole schema, which every message fits.
fn root() -> Arc<Validator> {
    validator("", || schema().clone())
}

/// The validator of the schema's definition `name`.
fn definition_validator(name: &str) -> Arc<Validator> {
    let schema = schema();
    assert!(
        schema["$defs"].get(name).is_some(),
        "the schema defines no {name}"
    );
    validator(name, || {
        json!({
            "$schema": schema["$schema"],
            "$defs": schema["$defs"],
            "$ref": format!("#/$defs/{name}"),
        })
    })
}

/// The validator of the schema `build` makes, compiled once per `key` for the whole test process.
fn validator(key: &str, build: impl FnOnce() -> Value) -> Arc<Validator> {
    static COMPILED: OnceLock<Mutex<BTreeMap<String, Arc<Validator>>>> = OnceLock::new();
    let compiled = COMPILED.get_or_init(Mutex::default);
    let mut compiled = compiled
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(compiled.entry(key.to_owned()).or_insert_with(|| {
        Arc::new(
            jsonschema::draft202012::options()
                .offline()
                .build(&build())
                .expect("the vendored schema compiles"),
        )
    }))
}

/// A scripted ACP client: it writes requests, notifications, and responses as JSON lines and
/// reads what the agent writes, checking every line against the schema (a response by the
/// method of the request it answers) and keeping every message for the test to compare. Made with
/// [`AcpClient::over_unchecked`] or [`AcpClient::spawn_unchecked`], it speaks another protocol on
/// the same framing, such as MCP on standard input and output, and checks only that each line is
/// JSON.
pub struct AcpClient {
    reader: Lines<BufReader<Box<dyn AsyncRead + Unpin + Send>>>,
    /// `None` once the input is closed.
    writer: Option<Box<dyn AsyncWrite + Unpin + Send>>,
    next_id: u64,
    /// The method of each request sent, by its ID, so its response is checked as one.
    methods: BTreeMap<String, String>,
    /// Every message the agent wrote, in order.
    received: Vec<Value>,
    /// Whether each line is checked against the ACP schema.
    checked: bool,
}

impl std::fmt::Debug for AcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpClient")
            .field("received", &self.received)
            .finish_non_exhaustive()
    }
}

/// How long a client waits for a line it expects; it only bounds a failing test.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(20);

impl AcpClient {
    /// A client that reads the agent's output from `read` and writes to `write`.
    pub fn over(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Self {
        let read: Box<dyn AsyncRead + Unpin + Send> = Box::new(read);
        Self {
            reader: BufReader::new(read).lines(),
            writer: Some(Box::new(write)),
            next_id: 0,
            methods: BTreeMap::new(),
            received: Vec::new(),
            checked: true,
        }
    }

    /// [`Self::over`], checking only that each line is JSON.
    pub fn over_unchecked(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Self {
        Self {
            checked: false,
            ..Self::over(read, write)
        }
    }

    /// [`Self::spawn`], checking only that each line is JSON.
    ///
    /// # Panics
    ///
    /// When the command cannot be started.
    pub fn spawn_unchecked(command: std::process::Command) -> (Self, tokio::process::Child) {
        let (client, child) = Self::spawn(command);
        (
            Self {
                checked: false,
                ..client
            },
            child,
        )
    }

    /// Starts `command` with piped standard streams and speaks to it; standard error is
    /// inherited unless the command says otherwise.
    ///
    /// # Panics
    ///
    /// When the command cannot be started.
    pub fn spawn(command: std::process::Command) -> (Self, tokio::process::Child) {
        let mut command = tokio::process::Command::from(command);
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().expect("the agent starts");
        let stdout = child.stdout.take().expect("piped");
        let stdin = child.stdin.take().expect("piped");
        (Self::over(stdout, stdin), child)
    }

    /// Sends the request `method` with `params` and returns its ID.
    ///
    /// # Panics
    ///
    /// When the agent's input cannot be written.
    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = Value::from(self.next_id);
        self.methods.insert(id.to_string(), method.to_owned());
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    /// Sends the notification `method` with `params`.
    ///
    /// # Panics
    ///
    /// When the agent's input cannot be written.
    pub async fn notify(&mut self, method: &str, params: Value) {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    /// Answers the agent's request `id` with `result`.
    ///
    /// # Panics
    ///
    /// When the agent's input cannot be written.
    pub async fn respond(&mut self, id: &Value, result: Value) {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
            .await;
    }

    /// Closes the agent's input.
    pub async fn close_input(&mut self) {
        // A child's input ends only when its pipe is closed, so the writer is dropped too.
        if let Some(mut writer) = self.writer.take() {
            let _ = writer.shutdown().await;
        }
    }

    /// The next message the agent writes, checked against the schema; `None` at the end of its
    /// output.
    ///
    /// # Panics
    ///
    /// When nothing comes in time, or the line is not valid ACP.
    pub async fn next(&mut self) -> Option<Value> {
        let line = tokio::time::timeout(PATIENCE, self.reader.next_line())
            .await
            .expect("the agent wrote in time")
            .expect("the agent's output reads")?;
        let message: Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {line}"));
        let answers = message
            .get("id")
            .filter(|_| message.get("method").is_none())
            .and_then(|id| self.methods.get(&id.to_string()));
        match answers {
            _ if !self.checked => {}
            Some(method) => assert_valid_acp_response(method, &line),
            None => assert_valid_acp(&line),
        }
        self.received.push(message.clone());
        Some(message)
    }

    /// Reads up to the response to the request `id` and returns it with the messages before it.
    ///
    /// # Panics
    ///
    /// When the output ends first, or as [`Self::next`].
    pub async fn until_response(&mut self, id: &Value) -> (Vec<Value>, Value) {
        self.until(&format!("the response to {id}"), |message| {
            message.get("method").is_none() && message.get("id") == Some(id)
        })
        .await
    }

    /// Reads up to the next request the agent sends, `method`, and returns it with the messages
    /// before it.
    ///
    /// # Panics
    ///
    /// When the output ends first, or as [`Self::next`].
    pub async fn until_request(&mut self, method: &str) -> (Vec<Value>, Value) {
        self.until(&format!("a {method} request"), |message| {
            message.get("method").and_then(Value::as_str) == Some(method)
                && message.get("id").is_some()
        })
        .await
    }

    /// Reads up to the first message `wanted` takes, `awaited`, and returns it with the messages
    /// before it.
    async fn until(
        &mut self,
        awaited: &str,
        wanted: impl Fn(&Value) -> bool,
    ) -> (Vec<Value>, Value) {
        let mut before = Vec::new();
        loop {
            let message = self
                .next()
                .await
                .unwrap_or_else(|| panic!("the output ended before {awaited}"));
            if wanted(&message) {
                return (before, message);
            }
            before.push(message);
        }
    }

    /// Every message the agent wrote so far, with each string equal to one of `ids` replaced by
    /// its placeholder, for a comparison with a transcript written by hand.
    pub fn transcript(&self, ids: &[(&str, &str)]) -> Vec<Value> {
        self.received
            .iter()
            .map(|message| normalized(message, ids))
            .collect()
    }

    async fn write(&mut self, message: &Value) {
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        let writer = self.writer.as_mut().expect("the input is open");
        writer
            .write_all(&line)
            .await
            .expect("the agent reads its input");
        writer.flush().await.expect("the agent reads its input");
    }
}

/// `value` with every string equal to one of `ids` replaced by its placeholder.
fn normalized(value: &Value, ids: &[(&str, &str)]) -> Value {
    match value {
        Value::String(text) => ids.iter().find(|(id, _)| id == text).map_or_else(
            || value.clone(),
            |(_, placeholder)| Value::from(*placeholder),
        ),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| normalized(item, ids)).collect())
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, item)| (key.clone(), normalized(item, ids)))
                .collect(),
        ),
        other => other.clone(),
    }
}
