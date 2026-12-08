//! What a server would receive once allowed, which `config mcp set` prints, `Allow it?` asks
//! about, and a save shows.

use crate::server_block::{ServerRows, server_lines};

/// What a server would receive once allowed, as `config mcp set` prints it and `Allow it?` asks
/// about it; every string is escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowanceView {
    /// The server's name.
    pub server: String,
    /// The agent's identity.
    pub agent: String,
    /// The server's rows, its `Inputs:` row last.
    pub rows: ServerRows,
    /// What the configuration puts in the server's place, such as
    /// `the npm package @acme/slack-mcp 2.1.0`.
    pub replaces: Option<String>,
}

impl AllowanceView {
    /// `MCP server "NAME" of AGENT would receive:`, the line above [`lines`](Self::lines) where
    /// `Allow it?` or a save asks about them.
    pub fn heading(&self) -> String {
        format!(
            "MCP server \"{}\" of {} would receive:",
            self.server, self.agent
        )
    }

    /// The lines `config mcp set` prints under its first line: the rows, then the replacement.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = server_lines(&self.rows, 2);
        lines.extend(self.replacement());
        lines
    }

    /// The sentence that says which server the configuration replaces the agent's with, if any.
    pub fn replacement(&self) -> Option<String> {
        self.replaces
            .as_ref()
            .map(|replaces| format!("Replaces the agent's server with {replaces}."))
    }
}
