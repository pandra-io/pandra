//! `pandra search --mcp`: its arguments and how its results are shown.

use std::io;

use clap::Args;
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::McpSearchDocument;

use crate::output;
use crate::render::{Shown, Style, json_or_warnings, lines, terminal_table};

/// The arguments of `pandra search`.
#[derive(Debug, Args)]
pub(crate) struct SearchArgs {
    /// Search the MCP Registry; required.
    #[arg(long, required = true)]
    pub(crate) mcp: bool,
    /// Part of a server's name, at least 3 characters.
    #[arg(value_name = "TERM")]
    pub(crate) term: String,
    /// How many servers to print, 1 to 100.
    #[arg(long, value_name = "N", default_value_t = 10, value_parser = clap::value_parser!(u8).range(1..=100))]
    pub(crate) limit: u8,
}

/// Shows `pandra search --mcp`: a table of the servers, or a line on stderr when none matched.
pub(crate) fn render_search(style: Style, document: &McpSearchDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if style.quiet {
        let names = document
            .servers
            .iter()
            .map(|server| Escaped(&server.name).to_string());
        return output::stdout_text(&lines(names));
    }
    if document.servers.is_empty() {
        return output::stderr_text(&format!(
            "No MCP Registry server name contains \"{}\".\n",
            Untrusted(&document.term)
        ));
    }
    let mut rows = vec![["NAME", "VERSION", "METHODS", "DESCRIPTION"].map(str::to_owned)];
    rows.extend(
        document
            .servers
            .iter()
            .map(|server| pandra_ops::search_cells(server).map(|cell| Escaped(&cell).to_string())),
    );
    // The description is free text; the name, version, and methods stay whole.
    let mut text = terminal_table(style, rows, &[3]);
    if document.truncated {
        text.push_str("More servers match; narrow the term or raise --limit.\n");
    }
    text.push_str("To add one:\n  pandra add --mcp NAME\n");
    output::stdout_text(&text)
}
