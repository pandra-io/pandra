//! Pickers: a field that names another part, chosen from the parts that fit, never typed, with a
//! last row that creates a new one in a form of its own.

use std::sync::Arc;

use pandra_ops::{
    BuiltProject, Choice, ConfigChange, McpUseRequest, Question, Selection, ShownPackage,
    TargetUseRequest,
};
use pandra_package::Digest;

use super::mcp::McpForm;
use super::{Answers, Created, Facts, Field, Kind, NewPart, Row};
use crate::text::cell;
use crate::widgets::question::Asked;

/// The row that creates a new part of `part`'s kind.
fn new_row(part: &NewPart) -> &'static str {
    match part {
        NewPart::Target => "+ New target",
        NewPart::Secret(_) => "+ New secret",
    }
}

/// A picker field `id` asking `message`: a row for each of `parts`, each its name first and then
/// its state as its panel shows it, then the part `created` names when the field's `+ New` row
/// made one, then that row; the part `current` names, the one the field names now, selected first.
pub(crate) fn picker(
    id: &str,
    message: String,
    parts: impl IntoIterator<Item = Vec<String>>,
    created: Option<&str>,
    part: NewPart,
    current: Option<&str>,
) -> Field {
    let mut choices = Vec::new();
    let mut rows = Vec::new();
    for cells in parts {
        rows.push(Row::Pick(cells[0].clone()));
        choices.push(Choice { cells });
    }
    if let Some(name) = created {
        rows.push(Row::Pick(name.to_owned()));
        choices.push(Choice {
            cells: vec![name.to_owned(), "(new)".to_owned()],
        });
    }
    choices.push(Choice {
        cells: vec![new_row(&part).to_owned()],
    });
    rows.push(Row::New(part));
    let checked = current
        .and_then(|current| {
            rows.iter()
                .position(|row| *row == Row::Pick(current.to_owned()))
        })
        .into_iter()
        .collect();
    Field {
        id: id.to_owned(),
        asked: Asked::Question(Question::Select {
            message,
            header: Vec::new(),
            choices,
            selection: Selection::One,
            cuttable: vec![0],
            checked,
        }),
        rows,
        framing: None,
    }
}

/// The rows of a secret picker: each secret with its store, as the Secrets panel shows it.
pub(crate) fn secret_rows(facts: &Facts) -> impl Iterator<Item = Vec<String>> + '_ {
    facts
        .secrets
        .iter()
        .map(|[name, store, _]| vec![name.clone(), store.clone()])
}

/// The target an agent's runs use, or `defaults.target`, chosen from the file's targets or
/// created.
pub(crate) struct TargetPicker {
    /// The agent, as a command names it, or `None` for `defaults.target`.
    pub(crate) agent: Option<String>,
    /// The target in use now, selected first.
    pub(crate) current: Option<String>,
}

impl Kind for TargetPicker {
    fn fields(&self, _answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        // Each target with its harness, as the Targets panel shows it.
        let targets = facts.targets.iter().map(|target| target.to_vec());
        vec![picker(
            "target",
            "Target".to_owned(),
            targets,
            created.name("target"),
            NewPart::Target,
            self.current.as_deref(),
        )]
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        answers
            .picked("target")
            // `defaults.target` chosen as it is changes nothing; an agent's target that comes
            // from `[defaults]` is still set on the agent when chosen.
            .filter(|name| self.agent.is_some() || Some(*name) != self.current.as_deref())
            .map(|name| {
                ConfigChange::TargetUse(TargetUseRequest {
                    name: name.to_owned(),
                    agent: self.agent.clone(),
                })
            })
            .into_iter()
            .collect()
    }
}

/// The key of the row that goes on to a new MCP configuration's form, which no configuration's
/// name can be.
const NEW_MCP: &str = "\0new";

/// The package an agent's tree shows, which declares its servers: a stored revision by its
/// digest, or the panel's build of the local project.
#[derive(Debug, Clone)]
pub(crate) enum FitSource {
    Stored(Digest),
    Built(Arc<BuiltProject>),
}

impl FitSource {
    pub(crate) fn shown(&self) -> ShownPackage<'_> {
        match self {
            Self::Stored(digest) => ShownPackage::Stored { digest },
            Self::Built(built) => ShownPackage::Built(built),
        }
    }
}

/// The MCP configuration an agent's server uses, chosen from the saved ones that fit the server,
/// as `config setup` lists them, or a new one, whose form follows the choice.
pub(crate) struct McpPicker {
    /// The agent, as a command names it.
    pub(crate) agent: String,
    pub(crate) server: String,
    /// The package that declares the server, whose fitting configurations the form's facts read;
    /// `None` when it is unknown, which lists only a new configuration.
    pub(crate) source: Option<FitSource>,
    /// The configuration the server uses now, selected first.
    pub(crate) current: Option<String>,
    /// The form of a new configuration of the server's values.
    pub(crate) new: McpForm,
}

impl Kind for McpPicker {
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let mut rows: Vec<Row> = facts
            .fitting
            .iter()
            .map(|name| Row::Pick(name.clone()))
            .collect();
        rows.push(Row::Pick(NEW_MCP.to_owned()));
        let choices = facts
            .fitting
            .iter()
            .cloned()
            .chain(["+ New MCP configuration".to_owned()])
            .map(|text| Choice { cells: vec![text] })
            .collect();
        let checked = self
            .current
            .as_ref()
            .and_then(|current| facts.fitting.iter().position(|name| name == current))
            .into_iter()
            .collect();
        let mut fields = vec![Field {
            id: "configuration".to_owned(),
            asked: Asked::Question(Question::Select {
                message: format!("MCP server {}\nConfiguration", cell(&self.server)),
                header: Vec::new(),
                choices,
                selection: Selection::One,
                cuttable: vec![0],
                checked,
            }),
            rows,
            framing: None,
        }];
        if answers.picked("configuration") == Some(NEW_MCP) {
            fields.extend(self.new.fields(answers, facts, created));
        }
        fields
    }

    fn fitting(&self) -> Option<(FitSource, String)> {
        self.source
            .clone()
            .map(|source| (source, self.server.clone()))
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        match answers.picked("configuration") {
            Some(NEW_MCP) => self.new.changes(answers),
            Some(name) => vec![ConfigChange::McpUse(McpUseRequest {
                name: name.to_owned(),
                agent: self.agent.clone(),
                server: self.server.clone(),
            })],
            None => Vec::new(),
        }
    }
}
