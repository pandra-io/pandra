//! A fake MCP Registry: a handler for [`PlainServer`](crate::PlainServer) that serves a scenario
//! of entries, version listings, and searches of the latest versions in the registry's shapes.

use serde_json::{Value, json};

use crate::{HttpRequest, HttpResponse};

/// One version of a server the fake registry serves.
#[derive(Debug, Clone)]
pub struct ScenarioEntry {
    /// The server's name, such as `io.github.acme/notes`.
    pub name: String,
    /// The version.
    pub version: String,
    /// The registry's status: `active`, `deprecated`, or `deleted`.
    pub status: &'static str,
    /// Whether the registry marks this version as the latest.
    pub is_latest: bool,
    /// The `server` object as served.
    pub server: Value,
}

/// What the fake registry serves.
#[derive(Debug, Clone, Default)]
pub struct RegistryScenario {
    /// Every version of every server, in listing order.
    pub entries: Vec<ScenarioEntry>,
    /// How many versions one listing page holds; 0 means all of them.
    pub page_size: usize,
}

/// The fake MCP Registry.
#[derive(Debug, Clone)]
pub struct FakeRegistry {
    scenario: RegistryScenario,
}

impl FakeRegistry {
    /// A registry serving `scenario`.
    pub fn new(scenario: RegistryScenario) -> Self {
        Self { scenario }
    }

    /// The handler to pass to [`PlainServer::start`](crate::PlainServer::start).
    pub fn handler(&self) -> impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static {
        let scenario = self.scenario.clone();
        move |request| answer(&scenario, request)
    }
}

fn answer(scenario: &RegistryScenario, request: &HttpRequest) -> HttpResponse {
    let (path, _) = request.path_and_query();
    if path == "/v0.1/servers" {
        return search(scenario, request);
    }
    let Some(rest) = path.strip_prefix("/v0.1/servers/") else {
        return HttpResponse::new(404);
    };
    let segments: Vec<String> = rest.split('/').map(decode).collect();
    match segments.as_slice() {
        [name, versions] if versions == "versions" => list(scenario, name, request),
        [name, versions, version] if versions == "versions" => scenario
            .entries
            .iter()
            .find(|entry| entry.name == *name && entry.version == *version)
            .map_or_else(
                || HttpResponse::new(404),
                |entry| HttpResponse::json(200, &entry_body(entry)),
            ),
        _ => HttpResponse::new(404),
    }
}

fn list(scenario: &RegistryScenario, name: &str, request: &HttpRequest) -> HttpResponse {
    let entries: Vec<&ScenarioEntry> = scenario
        .entries
        .iter()
        .filter(|entry| entry.name == name)
        .collect();
    if entries.is_empty() {
        return HttpResponse::new(404);
    }
    let (_, query) = request.path_and_query();
    let page = query
        .strip_prefix("cursor=")
        .and_then(|cursor| cursor.parse().ok())
        .unwrap_or(0);
    paged(scenario, &entries, page)
}

/// The latest versions whose name contains the `search` parameter in any letter case, in name
/// order, paged by `cursor` as [`list`] pages.
fn search(scenario: &RegistryScenario, request: &HttpRequest) -> HttpResponse {
    let parameter = |key: &str| request.query_param(key).map(decode);
    let term = parameter("search").unwrap_or_default().to_lowercase();
    let mut entries: Vec<&ScenarioEntry> = scenario
        .entries
        .iter()
        .filter(|entry| entry.is_latest && entry.name.to_lowercase().contains(&term))
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let page = parameter("cursor")
        .and_then(|cursor| cursor.parse().ok())
        .unwrap_or(0);
    paged(scenario, &entries, page)
}

/// Page `page` of `entries`, of the scenario's page size or all of them, with the next page's
/// cursor when more remain.
fn paged(scenario: &RegistryScenario, entries: &[&ScenarioEntry], page: usize) -> HttpResponse {
    let size = if scenario.page_size == 0 {
        entries.len()
    } else {
        scenario.page_size
    };
    let start = page.saturating_mul(size);
    let servers: Vec<Value> = entries
        .iter()
        .skip(start)
        .take(size)
        .map(|entry| entry_body(entry))
        .collect();
    let next = (start + size < entries.len()).then(|| (page + 1).to_string());
    HttpResponse::json(
        200,
        &json!({"servers": servers, "metadata": {"nextCursor": next}}),
    )
}

fn entry_body(entry: &ScenarioEntry) -> Value {
    json!({
        "server": entry.server,
        "_meta": {"io.modelcontextprotocol.registry/official": {
            "status": entry.status,
            "isLatest": entry.is_latest,
        }},
    })
}

/// Percent-decodes one path segment.
pub(crate) fn decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = segment
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy_owned(out)
}

/// The `server` object of the GitHub MCP server's registry entry at `version`, as the spec's
/// examples show it: an `oci` package that takes the token in an environment variable, which is
/// unsupported, and the remote at `https://api.githubcopilot.com/mcp/`, whose `Authorization`
/// header is the input, optional and secret as the real registry's 2.1.0 entry declares it.
pub fn github_server(version: &str) -> Value {
    json!({
        "$schema": "https://static.modelcontextprotocol.io/schemas/2025-10-17/server.schema.json",
        "name": "io.github.github/github-mcp-server",
        "description": "Connect AI assistants to GitHub",
        "version": version,
        "packages": [{
            "registryType": "oci",
            "identifier": "ghcr.io/github/github-mcp-server",
            "version": version,
            "transport": {"type": "stdio"},
            "environmentVariables": [{
                "name": "GITHUB_PERSONAL_ACCESS_TOKEN",
                "description": "Your GitHub personal access token",
                "isRequired": true,
                "isSecret": true
            }]
        }],
        "remotes": [{
            "type": "streamable-http",
            "url": "https://api.githubcopilot.com/mcp/",
            "headers": [{
                "name": "Authorization",
                "description": "Authorization header with authentication token (PAT or App token)",
                "isSecret": true
            }]
        }]
    })
}

/// The `server` object of the spec's Slack MCP server at `version`: one remote at
/// `https://mcp.slack.com/mcp` whose `Authorization` header takes the secret `token` and whose
/// `X-Tenant` header takes `tenant-id`, so `tenant-id` is a header input, not a URL variable.
pub fn slack_server(version: &str) -> Value {
    json!({
        "$schema": "https://static.modelcontextprotocol.io/schemas/2025-10-17/server.schema.json",
        "name": "com.slack/slack-mcp",
        "description": "Slack",
        "version": version,
        "remotes": [{
            "type": "streamable-http",
            "url": "https://mcp.slack.com/mcp",
            "headers": [
                {
                    "name": "Authorization",
                    "value": "{token}",
                    "variables": {"token": {
                        "description": "Slack bot token",
                        "isRequired": true,
                        "isSecret": true
                    }}
                },
                {
                    "name": "X-Tenant",
                    "value": "{tenant-id}",
                    "variables": {"tenant-id": {
                        "description": "Slack workspace ID",
                        "isRequired": true
                    }}
                }
            ]
        }]
    })
}
