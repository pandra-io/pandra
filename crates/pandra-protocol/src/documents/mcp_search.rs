//! The document of `pandra search --mcp`.

use serde::{Deserialize, Serialize};

use crate::Issue;

/// What `pandra search --mcp TERM --json` prints: the MCP Registry's servers whose name contains
/// the term, in the printed order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = McpSearchDocument::example()))]
pub struct McpSearchDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The registry searched.
    pub registry_url: String,
    /// The term, with surrounding whitespace trimmed.
    pub term: String,
    /// The servers, ranked: namespace owner, derived name, prefix, then the rest.
    pub servers: Vec<SearchedServer>,
    /// Whether more servers matched than are listed.
    pub truncated: bool,
    /// Problems that do not stop the command, such as entries left out.
    pub warnings: Vec<Issue>,
}

/// One server a search lists, at the version the registry marks as latest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchedServer {
    /// The server's full registry name.
    pub name: String,
    /// The latest version.
    pub version: String,
    /// The registry's status of that version.
    pub status: SearchedStatus,
    /// The entry's title, or `null`.
    pub title: Option<String>,
    /// The entry's description, or `null`.
    pub description: Option<String>,
    /// The entry's repository URL, or `null`.
    pub repository_url: Option<String>,
    /// The entry's execution methods, in its order.
    pub methods: Vec<SearchedMethod>,
}

/// The registry's status of a listed version; deleted versions are not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SearchedStatus {
    /// Served and current.
    Active,
    /// Served, but its publisher advises against it.
    Deprecated,
}

/// An execution method of a listed server, and whether Pandra can run it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchedMethod {
    /// The method's identifier.
    pub id: String,
    /// Whether it can run.
    pub supported: bool,
    /// Why it cannot run; empty when it can.
    pub reasons: Vec<String>,
}

#[cfg(feature = "schema")]
impl McpSearchDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            registry_url: "https://registry.modelcontextprotocol.io".to_owned(),
            term: "stripe".to_owned(),
            servers: vec![SearchedServer {
                name: "com.stripe/mcp".to_owned(),
                version: "0.2.4".to_owned(),
                status: SearchedStatus::Active,
                title: None,
                description: Some("MCP server integrating with Stripe".to_owned()),
                repository_url: None,
                methods: vec![SearchedMethod {
                    id: "remote:https://mcp.stripe.com".to_owned(),
                    supported: true,
                    reasons: Vec::new(),
                }],
            }],
            truncated: true,
            warnings: Vec::new(),
        }
    }
}
