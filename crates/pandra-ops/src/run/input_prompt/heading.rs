//! What the questions about a server's inputs show of it: the heading the first question's
//! message starts with, and the part a frontend draws above every question about the server.

use std::cell::Cell;
use std::fmt::Write as _;
use std::sync::Arc;

use pandra_package::{InputDecl, ServerName, Untrusted};
use pandra_protocol::Identity;

use crate::config::secret_question::{About, Asking};
use crate::prompt::PartFraming;
use crate::run::mcp::ServerDisplay;
use crate::run::mcp::inputs::input_row;
use crate::server_block::{Row, shown_lines};

/// A server's heading, shared by the questions about its inputs. Only its part holds the server's
/// rows: the text the first question shows is built from them when it is asked, so the part adds
/// no copy of a long destination to what the questions hold.
#[derive(Debug)]
pub(crate) struct Heading {
    /// The first line of the text, such as `MCP server "slack" of AGENT`.
    title: String,
    /// The server as a frontend draws it above each question.
    pub(crate) part: Arc<PartFraming>,
    /// The `Input:` rows the text shows after the server's rows.
    inputs: Vec<Row>,
}

impl Heading {
    /// The heading of the server `server` named by `title` alone, its part named `name`, without
    /// rows or details, the `of`th of the servers its sequence asks about.
    pub(crate) fn named(
        title: String,
        name: String,
        server: &ServerName,
        of: Option<(usize, usize)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            title,
            part: Arc::new(PartFraming {
                label: SERVER_LABEL.to_owned(),
                name,
                of,
                details: Vec::new(),
                rows: Vec::new(),
                server: Some(server.as_str().to_owned()),
            }),
            inputs: Vec::new(),
        })
    }

    /// The lines the first question's message starts with: the title, then the server's rows and
    /// the `Input:` rows at 2.
    pub(crate) fn text(&self) -> String {
        let rows: Vec<Row> = self.part.rows.iter().chain(&self.inputs).cloned().collect();
        let mut text = self.title.clone();
        for line in shown_lines(&rows, 2) {
            let _ = write!(text, "\n{line}");
        }
        text
    }
}

/// What a server's part is labeled.
const SERVER_LABEL: &str = "MCP server";

/// The heading of `server`'s questions about `inputs`, the `of`th of the servers its sequence
/// asks about: the server and the agent, then the server's rows with an `Input:` row for each
/// input; its part is the server, with its rows without the `Input:` rows, since each input has a
/// heading of its own, and the brief of them as its details. Package text is escaped.
pub(crate) fn server_heading(
    agent: &Identity,
    server: &ServerName,
    display: &ServerDisplay,
    inputs: &[(&str, &InputDecl)],
    of: Option<(usize, usize)>,
) -> Arc<Heading> {
    let name = Untrusted(server.as_str());
    let rows = display.rows(Vec::new(), Vec::new());
    Arc::new(Heading {
        title: format!("MCP server \"{name}\" of {}", Untrusted(agent.to_string())),
        part: Arc::new(PartFraming {
            label: SERVER_LABEL.to_owned(),
            name: name.to_string(),
            of,
            details: rows.brief(),
            rows: rows.shown(),
            server: Some(server.as_str().to_owned()),
        }),
        inputs: inputs
            .iter()
            .map(|(input, decl)| input_row(input, decl))
            .collect(),
    })
}

/// The questions of one input: each message starts with the input's name, the first carries the
/// lead, and each is framed by what they are about.
pub(crate) struct Questions<'a> {
    /// The server's heading, until the first question takes it.
    pub(crate) lead: Cell<Option<&'a str>>,
    pub(crate) input: &'a str,
    pub(crate) about: About<'a>,
}

impl Questions<'_> {
    /// `question` as it is asked.
    pub(crate) fn message(&self, question: &str) -> Asking {
        self.about
            .asked(self.lead.take(), Some(self.input), question)
    }
}
