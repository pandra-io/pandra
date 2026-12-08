//! What the run does to the messages of Codex's TUI on their way to the run's app server: it adds
//! the run's settings to every thread the TUI opens, which the TUI cannot be given otherwise, and
//! keeps every turn of a `read-only` run read-only.

use std::borrow::Cow;
use std::fmt;

use pandra_harness::{LaunchPlace, ProtocolError, Relay};
use pandra_protocol::PermissionMode;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::config;
use crate::mcp;

/// Adds the run's settings to the requests that open a thread, as the headless codec sends them.
/// Every `thread/resume`, every `thread/fork`, and every `thread/start` the TUI does not mark
/// `ephemeral` get the run's permission and its thread configuration, the MCP servers and the
/// imported provider's keys, merged over the TUI's; an ephemeral `thread/start`, one of the TUI's
/// read-only helpers that names or recaps a conversation, gets only the provider's keys, so it
/// keeps the read-only sandbox the TUI checks for and no server. In `read-only`, every
/// `turn/start` and `thread/settings/update` also has its permission settings replaced by the
/// read-only ones (`config::keep_turn_permission`).
///
/// On the host, every message is parsed and written anew, so none holds a line break. The TUI of
/// a guest is not trusted: its relay reads only the method of a message it does not rewrite and
/// passes its bytes on with each line break made a space, parses only the messages it rewrites,
/// at most [`MAX_REWRITTEN_MESSAGE_BYTES`], and holds its client to [`MAX_CLIENT_MESSAGE_BYTES`].
pub(crate) struct CodexRelay {
    permission: PermissionMode,
    /// The imported provider's keys that travel only in a thread's configuration.
    provider: Map<String, Value>,
    /// The run's MCP servers, when it has any.
    servers: Option<Value>,
    place: LaunchPlace,
}

impl CodexRelay {
    /// The relay of a run with `permission`, the provider's thread configuration `provider`, and
    /// the MCP servers `servers`, for a client that runs at `place`.
    pub(crate) fn new(
        permission: PermissionMode,
        provider: Map<String, Value>,
        servers: Option<Value>,
        place: LaunchPlace,
    ) -> Self {
        Self {
            permission,
            provider,
            servers,
            place,
        }
    }
}

/// Shows the thread configuration by key only: the provider's values can hold secrets.
impl fmt::Debug for CodexRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&String> = self.provider.keys().collect();
        f.debug_struct("CodexRelay")
            .field("permission", &self.permission)
            .field("provider", &keys)
            .field("servers", &self.servers.as_ref().map(|_| "..."))
            .field("place", &self.place)
            .finish()
    }
}

/// The longest message Codex's TUI in a guest may send the relay: Codex's own app server reads at
/// most a 16 MiB WebSocket frame, and the TUI sends each message in one.
pub const MAX_CLIENT_MESSAGE_BYTES: usize = 16 << 20;

/// The longest message the relay of a client in a guest parses into a tree to rewrite: a turn
/// Codex takes holds at most 1 Mi characters of input, with its images as paths.
pub const MAX_REWRITTEN_MESSAGE_BYTES: usize = 4 << 20;

/// The method of a client's message, its only part a guest's relay keeps of a message it does
/// not rewrite; every other field is skipped without being kept, and a method named twice is
/// refused.
#[derive(Deserialize)]
struct Head<'a> {
    #[serde(borrow)]
    method: Option<Cow<'a, str>>,
}

impl Relay for CodexRelay {
    fn client_message(&mut self, message: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        if self.place == LaunchPlace::Host {
            return self.rewrite(message);
        }
        // Read as an object only: a derived struct would read an array's items as its fields.
        if message.trim_ascii_start().first() != Some(&b'{') {
            return Err(refused());
        }
        let head: Head<'_> = serde_json::from_slice(message).map_err(|_| refused())?;
        let rewrites = match head.method.as_deref() {
            Some("thread/start" | "thread/resume" | "thread/fork") => true,
            Some("turn/start" | "thread/settings/update") => {
                self.permission == PermissionMode::ReadOnly
            }
            _ => false,
        };
        if !rewrites {
            // In JSON a line break lies only between tokens, and no byte of a multi-byte UTF-8
            // character is one, so the message means what it meant and is one line.
            return Ok(message
                .iter()
                .map(|&byte| if byte == b'\n' { b' ' } else { byte })
                .collect());
        }
        if message.len() > MAX_REWRITTEN_MESSAGE_BYTES {
            return Err(refused());
        }
        self.rewrite(message)
    }

    fn max_message(&self) -> Option<usize> {
        match self.place {
            LaunchPlace::Host => None,
            LaunchPlace::Guest => Some(MAX_CLIENT_MESSAGE_BYTES),
        }
    }
}

impl CodexRelay {
    /// `message` parsed and written anew with the run's settings added where it opens a thread
    /// or, in `read-only`, changes a turn's permission.
    fn rewrite(&self, message: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        let mut message: Value = serde_json::from_slice(message).map_err(|_| refused())?;
        let method = message.get("method").and_then(Value::as_str);
        let turn = matches!(method, Some("turn/start" | "thread/settings/update"));
        let opens = match method {
            Some("thread/start") => Some(true),
            Some("thread/resume" | "thread/fork") => Some(false),
            _ => None,
        };
        if turn && let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) {
            config::keep_turn_permission(self.permission, params);
        }
        if let Some(start) = opens {
            let Some(message) = message.as_object_mut() else {
                return Err(refused());
            };
            let params = object_at(message, "params").ok_or_else(refused)?;
            let helper = start && params.get("ephemeral") == Some(&Value::Bool(true));
            let config = object_at(params, "config").ok_or_else(refused)?;
            config.extend(self.provider.clone());
            if !helper {
                if let Some(servers) = &self.servers {
                    config.insert(mcp::MCP_SERVERS.to_owned(), servers.clone());
                }
                config::set_permission(self.permission, self.place, params);
            }
        }
        Ok(serde_json::to_vec(&message).expect("a JSON value serializes"))
    }
}

/// The refusal of a message: the run ends the connection on any refusal and reports none of
/// them, so one reason does.
fn refused() -> ProtocolError {
    ProtocolError {
        reason: "the TUI sent a message the relay cannot read".to_owned(),
    }
}

/// The object at `key` of `map`, made an empty one when it is missing or null; `None` when it is
/// another value.
fn object_at<'a>(map: &'a mut Map<String, Value>, key: &str) -> Option<&'a mut Map<String, Value>> {
    let value = map.entry(key).or_insert(Value::Null);
    if value.is_null() {
        *value = Value::Object(Map::new());
    }
    value.as_object_mut()
}
