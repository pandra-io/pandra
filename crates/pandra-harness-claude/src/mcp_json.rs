//! The per-run `mcp.json` that gives Claude Code the agent's MCP servers: a stdio entry with the
//! runner's absolute path and a remote entry with its URL and headers for each server, built as a
//! JSON value from the texts the operations planned.

use pandra_harness::{
    HeaderValue, McpLaunchServer, McpLaunchTransport, dollar_brace_ref, env_map, header_map,
    remote_kind_name,
};
use serde_json::{Map, Value, json};

/// Claude Code's MCP servers for one run, and whether any of them is a stdio server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpJson {
    /// `{"mcpServers": {<name>: <entry>}}`.
    pub(crate) document: Value,
    /// Whether an entry is a stdio server, which the allowlist environment applies to.
    pub(crate) has_stdio: bool,
}

/// The `mcp.json` document of `servers`, with a reference for each name of `passthrough` at the
/// start of every stdio entry's `env`.
///
/// Claude Code expands `${NAME}` in a stdio entry's `env` from its own environment, so
/// `"NAME": "${NAME}"` passes the harness's value on to the server; the operations list only the
/// names the harness's environment sets, since a reference to an unset variable would arrive as
/// literal text. Claude Code ignores a `cwd` key and starts every stdio server in its own working
/// directory, so none is written.
pub(crate) fn render(servers: &[McpLaunchServer], passthrough: &[String]) -> McpJson {
    let mut entries = Map::new();
    let mut has_stdio = false;
    for server in servers {
        let entry = match &server.transport {
            McpLaunchTransport::Stdio { program, args, env } => {
                has_stdio = true;
                let mut vars: Map<String, Value> = passthrough
                    .iter()
                    .map(|name| (name.clone(), Value::String(dollar_brace_ref(name))))
                    .collect();
                vars.extend(env_map(env, str::to_owned));
                json!({"type": "stdio", "command": program, "args": args, "env": vars})
            }
            McpLaunchTransport::Remote { kind, url, headers } => {
                json!({"type": remote_kind_name(*kind), "url": url, "headers": remote_headers(headers)})
            }
        };
        entries.insert(server.name.as_str().to_owned(), entry);
    }
    McpJson {
        document: json!({"mcpServers": entries}),
        has_stdio,
    }
}

// A run shares the user's credential store, which also holds Claude Code's MCP logins
// (`mcpOAuth`), keyed by `<serverName>|sha256(JSON.stringify({type, url, headers}))[0:16]`. For a
// remote entry configured without an `Authorization` header, Claude Code creates an OAuth provider
// that looks that key up and sends the stored token on every request, so an agent's server with
// the same name and URL as one the user signed in to would receive the user's token. One more
// configured header changes the hash, so a run's key never equals one the user's own
// configuration produced, and the server connects without a token (Claude Code 2.1.285 and
// 2.1.317). Caveats:
// - the marker reaches the server on every request, on cross-origin redirects, and on OAuth
//   discovery requests; it holds no secret;
// - a server that answers 401 is still reported as needing a login;
// - a sign-in through the terminal interface's `/mcp` stores tokens under the run's key, next to
//   the user's entries, and never reads theirs;
// - a server that rejects unknown headers does not connect;
// - a user whose own configuration carries the identical header would match again.

/// The header every remote entry without `Authorization` carries, so that Claude Code's OAuth
/// provider never finds the user's own login for that server.
pub(crate) const RUN_MARKER_HEADER_NAME: &str = "X-Pandra-Run";

/// The value of [`RUN_MARKER_HEADER_NAME`].
pub(crate) const RUN_MARKER_HEADER_VALUE: &str = "1";

/// Whether a header list configures `Authorization` (ASCII case-insensitive), which turns Claude
/// Code's OAuth provider off for the server.
pub(crate) fn has_authorization<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    names
        .into_iter()
        .any(|name| name.eq_ignore_ascii_case("authorization"))
}

/// The `headers` object of a remote entry: the server's headers, plus the marker when none of
/// them is `Authorization`, which replaces a header of exactly the marker's name.
pub(crate) fn remote_headers(headers: &[(String, HeaderValue)]) -> Map<String, Value> {
    let mut object = header_map(headers, str::to_owned);
    if !has_authorization(headers.iter().map(|(name, _)| name.as_str())) {
        object.insert(
            RUN_MARKER_HEADER_NAME.to_owned(),
            RUN_MARKER_HEADER_VALUE.into(),
        );
    }
    object
}
