//! The MCP servers of a run as an adapter receives them: plain text for each server's program,
//! arguments, environment, URL, and headers, which the operations planned and expanded, and the
//! statuses a harness reports for them.
//!
//! Nothing here holds a secret value: a secret reaches a server as a placeholder the proxy
//! replaces, or as a reference to a variable the operations set in the harness's environment
//! after the adapter built the launch. An adapter writes these texts into the harness's
//! configuration as they are.

use pandra_mcp::RemoteKind;
use pandra_package::ServerName;
use serde_json::{Map, Value};

/// Formats `variable` as `${variable}` for harnesses that expand environment references in MCP
/// server configurations.
#[must_use]
pub fn dollar_brace_ref(variable: &str) -> String {
    format!("${{{variable}}}")
}

/// The wire type name of `kind` (`"http"` or `"sse"`).
#[must_use]
pub fn remote_kind_name(kind: RemoteKind) -> &'static str {
    match kind {
        RemoteKind::StreamableHttp => "http",
        RemoteKind::Sse => "sse",
    }
}

/// Maps a stdio server's `env` entries into a JSON object, escaping literal values with
/// `escape_literal` and formatting references as `${variable}`.
pub fn env_map(
    env: &[(String, EnvValue)],
    escape_literal: impl Fn(&str) -> String,
) -> Map<String, Value> {
    env.iter()
        .map(|(name, value)| {
            let text = match value {
                EnvValue::Text(text) => escape_literal(text),
                EnvValue::Reference { variable } => dollar_brace_ref(variable),
            };
            (name.clone(), Value::String(text))
        })
        .collect()
}

/// Maps a remote server's `headers` entries into a JSON object, escaping literal and placeholder
/// values with `escape_literal` and formatting environment references as `${variable}`.
pub fn header_map(
    headers: &[(String, HeaderValue)],
    escape_literal: impl Fn(&str) -> String,
) -> Map<String, Value> {
    headers
        .iter()
        .map(|(name, value)| {
            let text = match value {
                HeaderValue::Text(text) | HeaderValue::Placeholder(text) => escape_literal(text),
                HeaderValue::EnvReference { variable } => dollar_brace_ref(variable),
            };
            (name.clone(), Value::String(text))
        })
        .collect()
}

/// One MCP server of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpLaunchServer {
    /// The agent's name for the server, which the harness's configuration uses.
    pub name: ServerName,
    /// How the harness reaches the server.
    pub transport: McpLaunchTransport,
}

/// How a harness reaches an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpLaunchTransport {
    /// A local process the harness starts and talks to over its standard streams.
    Stdio {
        /// The runner's absolute path, found when the run was planned.
        program: String,
        /// The runner's arguments: the package and its own arguments.
        args: Vec<String>,
        /// The server's own environment variables, in order.
        env: Vec<(String, EnvValue)>,
    },
    /// A remote endpoint the harness connects to.
    Remote {
        /// The transport.
        kind: RemoteKind,
        /// The expanded URL.
        url: String,
        /// The headers sent with each request, in order.
        headers: Vec<(String, HeaderValue)>,
    },
}

/// What the adapter writes for a header value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderValue {
    /// Text written as it is.
    Text(String),
    /// The text of a placeholder that the run's proxy replaces with the secret value: random,
    /// and not a secret itself.
    Placeholder(String),
    /// A reference to the variable of this name, which the operations set in the harness's
    /// environment to the header's value (with the secret proxy off).
    EnvReference {
        /// The variable's name.
        variable: String,
    },
}

/// What the adapter writes for a stdio server's environment value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvValue {
    /// Text written as it is.
    Text(String),
    /// A reference to the variable of this name, which the operations set in the harness's
    /// environment to the value.
    Reference {
        /// The variable's name.
        variable: String,
    },
}

/// The variables a stdio server receives from the harness's environment when they are set there:
/// the proxy variables, then the certificate variables, so that a server's own requests take the
/// run's proxy and trust its certificate authority.
pub const MCP_PASSTHROUGH: &[&str] = &[
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "https_proxy",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "NODE_USE_ENV_PROXY",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "CODEX_CA_CERTIFICATE",
    "GIT_SSL_CAINFO",
    "CARGO_HTTP_CAINFO",
    "PIP_CERT",
    "BUNDLE_SSL_CA_CERT",
    "npm_config_cafile",
];

/// A server's status as the harness reports it, reduced to its name, its status, and the
/// harness's error text when it gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatus {
    /// The server's name, as the harness reports it.
    pub name: String,
    /// Whether it connected.
    pub status: McpStatus,
    /// The harness's error text, which is untrusted.
    pub error: Option<String>,
}

/// The status of an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpStatus {
    /// The server is connected.
    Connected,
    /// The server is still starting.
    Pending,
    /// The server could not be started or reached.
    Failed,
    /// The server asks for a login.
    NeedsAuth,
    /// A status Pandra does not know, by the harness's text for it, which messages show.
    Other(String),
}
