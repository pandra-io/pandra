//! The block every human output shows an MCP server in: its name alone, then its rows, each a
//! label and its items. This module alone writes the rows' labels, so every output that says what
//! a server is and where it runs or connects shows it in one layout.
//!
//! Every text a row shows comes from a package, a registry entry, or the user's configuration:
//! the module escapes the name, the identity's parts, a local method's identifier, the URL, and
//! the command line, and shows the items it is given as their callers escaped them. A URL and a
//! command line are never cut, so a long host or argument cannot push the domain or the program
//! that receives the data out of sight.

use std::fmt::Write as _;

use pandra_package::{Digest, Escaped, ShownCommand, Untrusted};
use pandra_protocol::{
    CommandLine, McpDestination, McpDestinationKind, McpIdentityDocument, McpIdentityKind,
    McpRuntime, PlannedMcpServer, RegistryNameState, ServerSummary,
};

use crate::mcp_registry::registry_label;

/// The longest cell, in characters as shown, that widens its column of an `Inputs:` row. A
/// package chooses its input names, so without this one long name would add up to its width,
/// about 2,000 characters once escaped, to every line of the output.
const MAX_ALIGNED_CELL: usize = 40;

/// What `Server:` says of a remote that an MCP configuration puts in the package's server's place;
/// it comes from the user's configuration, not the package.
pub(crate) const REPLACED_REMOTE: &str =
    "remote (an MCP configuration replaces the package's server)";

/// What `Server:` says of a remote the package defines.
const PACKAGE_REMOTE: &str = "remote (defined by the package)";

/// The spaces between a label and its value, and between the cells of an item.
const GAP: usize = 2;

/// The label of one of a server's rows; `text` gives it with its colon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLabel {
    /// The values a server that is not allowed was not given.
    Withheld,
    /// What the server is.
    Server,
    /// The MCP Registry a registry entry comes from.
    Registry,
    /// The URL a remote server connects to.
    Url,
    /// The program a local server runs.
    Command,
    /// The program's arguments.
    Args,
    /// A local method Pandra cannot run.
    Method,
    /// Whether the run fails when the server does not connect.
    Required,
    /// The server's execution methods.
    Methods,
    /// The server's inputs.
    Inputs,
    /// One input a message is about.
    Input,
    /// The server's secret inputs, as the approval summary lists them.
    Secrets,
    /// The MCP configuration assigned to the server.
    Configuration,
    /// Whether the user allowed the server to receive its inputs.
    Allowed,
}

impl RowLabel {
    /// The label as a row shows it, with its colon.
    pub fn text(self) -> &'static str {
        match self {
            Self::Withheld => "Withheld:",
            Self::Server => "Server:",
            Self::Registry => "Registry:",
            Self::Url => "URL:",
            Self::Command => "Command:",
            Self::Args => "Args:",
            Self::Method => "Method:",
            Self::Required => "Required:",
            Self::Methods => "Methods:",
            Self::Inputs => "Inputs:",
            Self::Input => "Input:",
            Self::Secrets => "Secrets:",
            Self::Configuration => "Configuration:",
            Self::Allowed => "Allowed:",
        }
    }
}

/// A row an output adds: its items, each on a line; a row without items is left out. Items are
/// written as given, so a caller passes package text through `Untrusted` first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The row's label.
    pub label: RowLabel,
    /// The row's items, the first beside the label and each later one on a line of its own.
    pub items: Vec<String>,
}

impl Row {
    /// A row of one item.
    pub fn one(label: RowLabel, item: String) -> Self {
        Self {
            label,
            items: vec![item],
        }
    }
}

/// Where a server runs or connects, as its rows show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// The URL or the command line.
    pub place: McpDestination,
    /// The method's identifier, which a local method Pandra cannot run shows instead.
    pub method: String,
    /// Whether Pandra can run the method.
    pub supported: bool,
}

impl Destination {
    /// The destination of the author's default method, as the approval summary has it.
    pub fn of_summary(server: &ServerSummary) -> Self {
        Self {
            place: server.destination.clone(),
            method: server.method.clone(),
            supported: server.supported,
        }
    }

    /// A planned server's destination; a planned server's method can run.
    pub fn of_planned(server: &PlannedMcpServer) -> Self {
        Self {
            place: server.destination.clone(),
            method: server.method.clone(),
            supported: true,
        }
    }

    /// `URL:` for a remote, `Command:` and `Args:` for a local program, `Args:` left out without
    /// arguments, or `Method:` for a local method Pandra cannot run.
    fn rows(&self) -> Vec<Row> {
        let command = self
            .place
            .command
            .as_deref()
            .and_then(<[String]>::split_first);
        match (&self.place.url, command) {
            (Some(url), _) => {
                let unsupported = if self.supported {
                    ""
                } else {
                    " (unsupported method)"
                };
                vec![Row::one(
                    RowLabel::Url,
                    format!("{}{unsupported}", Escaped(url)),
                )]
            }
            (None, Some((program, args))) => {
                let shell =
                    |words: &[String]| ShownCommand(CommandLine::new(words).render()).to_string();
                let mut rows = vec![Row::one(
                    RowLabel::Command,
                    shell(std::slice::from_ref(program)),
                )];
                if !args.is_empty() {
                    rows.push(Row::one(RowLabel::Args, shell(args)));
                }
                rows
            }
            (None, None) => vec![Row::one(
                RowLabel::Method,
                format!("{} (unsupported)", Untrusted(&self.method)),
            )],
        }
    }
}

/// What every output shows of one server below its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRows {
    /// The rows before `Server:`, such as `Withheld:`.
    pub lead: Vec<Row>,
    /// The `Server:` value, escaped.
    pub identity: String,
    /// The `Registry:` value of a registry entry, `MCP Registry, HOST`, escaped.
    pub registry: Option<String>,
    /// What the fetch's check of the server's registry entry found, said below the registry.
    pub check: Option<RegistryNameState>,
    /// Where it runs or connects; `None` shows no destination rows.
    pub destination: Option<Destination>,
    /// The rows after the destination.
    pub extra: Vec<Row>,
}

impl ServerRows {
    /// The `Server:` and `Registry:` rows of `identity`, and nothing else.
    pub fn of_identity(identity: &McpIdentityDocument) -> Self {
        let (identity, registry) = mcp_server_text(identity);
        Self {
            lead: Vec::new(),
            identity,
            registry,
            check: None,
            destination: None,
            extra: Vec::new(),
        }
    }

    /// The summary's identity, its registry entry's state, and its destination.
    pub fn of_summary(server: &ServerSummary) -> Self {
        Self {
            check: server
                .registry
                .as_ref()
                .and_then(|registry| registry.state.clone()),
            destination: Some(Destination::of_summary(server)),
            ..Self::of_identity(&server.identity)
        }
    }

    /// The planned identity, or the words for a replacement's remote, and its destination; no
    /// check.
    pub fn of_planned(server: &PlannedMcpServer) -> Self {
        let rows = if server.replaced && server.destination.kind == McpDestinationKind::Remote {
            Self {
                identity: REPLACED_REMOTE.to_owned(),
                registry: None,
                ..Self::of_identity(&server.identity)
            }
        } else {
            Self::of_identity(&server.identity)
        };
        Self {
            destination: Some(Destination::of_planned(server)),
            ..rows
        }
    }

    /// What it is and where it runs or connects, in brief: the `Server:` value, or `remote` for a
    /// remote the package or an MCP configuration defines, then the URL, the command without its
    /// arguments, or the method; nothing without a destination.
    pub fn brief(&self) -> Vec<String> {
        let Some(destination) = &self.destination else {
            return Vec::new();
        };
        let what = if [PACKAGE_REMOTE, REPLACED_REMOTE].contains(&self.identity.as_str()) {
            "remote".to_owned()
        } else {
            self.identity.clone()
        };
        let place = destination
            .rows()
            .into_iter()
            .next()
            .and_then(|row| row.items.into_iter().next());
        std::iter::once(what).chain(place).collect()
    }

    /// Every row with items, in the one order: `lead`, `Server:`, `Registry:` with the check
    /// sentence, the destination, then `extra`.
    pub fn shown(&self) -> Vec<Row> {
        let server = Row::one(RowLabel::Server, self.identity.clone());
        let registry = Row {
            label: RowLabel::Registry,
            items: self
                .registry
                .iter()
                .cloned()
                .chain(
                    self.check
                        .as_ref()
                        .map(|state| registry_check_sentence(state).to_owned()),
                )
                .collect(),
        };
        let destination = self.destination.iter().flat_map(Destination::rows);
        self.lead
            .iter()
            .cloned()
            .chain([server, registry])
            .chain(destination)
            .chain(self.extra.iter().cloned())
            .filter(|row| !row.items.is_empty())
            .collect()
    }
}

/// A server's block: its name, an optional note after it such as ` (new)`, and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerBlock {
    /// The agent's name for the server, as the package wrote it.
    pub name: String,
    /// What follows the name on its line.
    pub note: Option<&'static str>,
    /// The rows below the name.
    pub rows: ServerRows,
}

/// The heading a section of blocks stands under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionHeading {
    /// `MCP servers`, in `agent inspect`, the dry run, and `config show --agent`.
    McpServers,
    /// `MCP servers the base brings:`, after `pandra add` and `pandra lock`.
    BaseBrings,
}

impl SectionHeading {
    fn text(self) -> &'static str {
        match self {
            Self::McpServers => "MCP servers",
            Self::BaseBrings => "MCP servers the base brings:",
        }
    }
}

/// The rows of `rows` without a name, each after `indent` spaces, the values two past the
/// longest label among them.
pub fn server_lines(rows: &ServerRows, indent: usize) -> Vec<String> {
    shown_lines(&rows.shown(), indent)
}

/// `rows`, which [`ServerRows::shown`] gave, each after `indent` spaces, the values two past the
/// longest label among them.
pub(crate) fn shown_lines(rows: &[Row], indent: usize) -> Vec<String> {
    let column = indent + longest_label(rows) + GAP;
    row_lines(rows, indent, column)
}

/// A blank line, the heading, and each block, names at 2 and rows at 4, values two past the
/// longest label of any block; empty without blocks.
pub fn section_text(heading: SectionHeading, blocks: &[ServerBlock]) -> String {
    if blocks.is_empty() {
        return String::new();
    }
    let shown: Vec<Vec<Row>> = blocks.iter().map(|block| block.rows.shown()).collect();
    let longest = shown.iter().map(|rows| longest_label(rows)).max();
    let column = 4 + longest.unwrap_or_default() + GAP;
    let mut text = format!("\n{}\n", heading.text());
    for (block, rows) in blocks.iter().zip(&shown) {
        for line in block_lines(block, rows, 2, column) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    text
}

/// `  MCP servers:` and each block, names at 4 and rows at 6, values at `column`; nothing
/// without blocks.
pub(crate) fn summary_server_lines(blocks: &[ServerBlock], column: usize) -> Vec<String> {
    if blocks.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["  MCP servers:".to_owned()];
    for block in blocks {
        lines.extend(block_lines(block, &block.rows.shown(), 4, column));
    }
    lines
}

/// The name line after `indent` spaces, then `rows` two spaces further in, values at `column`.
fn block_lines(block: &ServerBlock, rows: &[Row], indent: usize, column: usize) -> Vec<String> {
    let note = block.note.unwrap_or_default();
    let mut lines = vec![format!("{:indent$}{}{note}", "", Untrusted(&block.name))];
    lines.extend(row_lines(rows, indent + GAP, column));
    lines
}

/// The length of the longest label of `rows`.
fn longest_label(rows: &[Row]) -> usize {
    rows.iter()
        .map(|row| row.label.text().len())
        .max()
        .unwrap_or_default()
}

/// Each row's label after `indent` spaces with its first item at `column`, and each later item
/// on a line of its own at `column`.
fn row_lines(rows: &[Row], indent: usize, column: usize) -> Vec<String> {
    let width = column - indent;
    let mut lines = Vec::new();
    for row in rows {
        let label = row.label.text();
        for (at, item) in row.items.iter().enumerate() {
            lines.push(if at == 0 {
                format!("{:indent$}{label:<width$}{item}", "")
            } else {
                format!("{:column$}{item}", "")
            });
        }
    }
    lines
}

/// The cells of `Inputs:` items lined up over every item of an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Columns {
    /// The width of each column, two past its widest cell that is not too long to widen it.
    widths: Vec<usize>,
}

impl Columns {
    /// The columns of `rows`, each cell counted in characters as shown; a cell longer than 40
    /// characters does not widen its column.
    pub fn over<'a>(rows: impl IntoIterator<Item = &'a [String]>) -> Self {
        let mut widths: Vec<usize> = Vec::new();
        for cells in rows {
            if widths.len() < cells.len() {
                widths.resize(cells.len(), 0);
            }
            for (width, cell) in widths.iter_mut().zip(cells) {
                let shown = cell.chars().count();
                if shown <= MAX_ALIGNED_CELL {
                    *width = (*width).max(shown + GAP);
                }
            }
        }
        Self { widths }
    }

    /// `cells` in these columns; a cell wider than its column is followed by two spaces, and the
    /// last cell is not padded.
    pub fn line(&self, cells: &[String]) -> String {
        let mut line = String::new();
        let Some((last, padded)) = cells.split_last() else {
            return line;
        };
        for (at, cell) in padded.iter().enumerate() {
            let width = self
                .widths
                .get(at)
                .copied()
                .unwrap_or_default()
                .max(cell.chars().count() + GAP);
            let _ = write!(line, "{cell:<width$}");
        }
        line.push_str(last);
        line
    }
}

/// What `identity` is, as the `Server:` and `Registry:` rows show it, every text from the package
/// shown inert: `<name> <version>` and `MCP Registry, <registry>` for a registry entry,
/// `<npm|pypi|oci> package <name> <version>`, `remote (defined by the package)`,
/// `command <name>`, or `bundled <runtime> server (sha256:<12 hex digits>)`, without a
/// `Registry:` row.
pub fn mcp_server_text(identity: &McpIdentityDocument) -> (String, Option<String>) {
    let text = |value: &Option<String>| Untrusted(value.as_deref().unwrap_or_default()).to_string();
    let package = |kind: &str| match &identity.version {
        Some(version) => format!(
            "{kind} package {} {}",
            text(&identity.name),
            Untrusted(version)
        ),
        None => format!("{kind} package {}", text(&identity.name)),
    };
    let server = match identity.kind {
        McpIdentityKind::Registry => {
            let registry = registry_label(identity.registry.as_deref().unwrap_or_default());
            return (
                format!("{} {}", text(&identity.name), text(&identity.version)),
                Some(format!("MCP Registry, {}", Untrusted(registry))),
            );
        }
        McpIdentityKind::Npm => package("npm"),
        McpIdentityKind::Pypi => package("pypi"),
        McpIdentityKind::Oci => package("oci"),
        McpIdentityKind::Remote => PACKAGE_REMOTE.to_owned(),
        McpIdentityKind::Command => format!("command {}", text(&identity.name)),
        McpIdentityKind::Bundle => {
            let runtime = match identity.runtime {
                Some(McpRuntime::Node) => "node",
                Some(McpRuntime::Uv) => "uv",
                Some(McpRuntime::Binary) => "binary",
                None => "",
            };
            let digest = identity.digest.as_ref().map(Digest::short);
            format!("bundled {runtime} server ({})", digest.unwrap_or_default())
        }
    };
    (server, None)
}

/// What the fetch's check of a server's registry entry found, in the sentence the approval
/// summary and `agent inspect` show below the server's identity.
fn registry_check_sentence(state: &RegistryNameState) -> &'static str {
    match state {
        RegistryNameState::Verified => "the registry serves this entry (checked when fetched)",
        RegistryNameState::Differs => {
            "the registry did not serve this entry for its name and version (checked when fetched)"
        }
        RegistryNameState::NotVerified { .. } => {
            "not checked: the registry could not be asked when fetched"
        }
    }
}
