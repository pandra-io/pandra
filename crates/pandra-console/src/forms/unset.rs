//! `U` in the main pane: what the selected row's value comes from, taken back as
//! `pandra config unset` takes it back, through the save screen of that command. A shared part's
//! key, changed from an agent's screen, first asks whether to change it for all or to copy it.

use pandra_ops::{ConfigChange, Scope, UnsetRequest};

use super::mcp::{McpEdit, input_key, key_segment};
use super::shared::Sharing;
use super::target::for_all_or_copy;
use super::{Answers, Created, Facts, Field, Form, FormScreen, Kind};
use crate::screen::{Action, KeyHint};
use crate::screens::save::SaveScreen;
use crate::text::{Naming, cell, key_cell};

/// `U`, as the bottom line and the keys pop-up show it.
pub(crate) const U_UNSET: KeyHint = KeyHint::new(
    "U",
    "unset",
    "Unset this setting",
    "Takes the selected row's setting back to its default, then shows what the save would write.",
);

/// What `U` says on a row that holds no key of the file.
pub(crate) const NOTHING_TO_UNSET: &str = "Nothing to unset";

/// What `U` takes back on a row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum RowUnset {
    /// The row holds no key of the file.
    #[default]
    Nothing,
    /// A key of the target `name`'s table, such as `effort` or `env.ANTHROPIC_API_KEY`, each
    /// segment a name gave already a key's segment.
    Target { name: String, key: String },
    /// The input `input` of the MCP configuration `name`.
    McpInput { name: String, input: String },
    /// A key of the agent's own table, such as `target` or `env.SLACK_CHANNEL`.
    Agent(String),
    /// A value `what` that another table sets, by its whole dotted key `key`, such as
    /// `defaults.target`: the agent's pane names it and takes nothing back.
    Elsewhere { what: String, key: String },
}

/// A row's [`RowUnset`] with what its screen knows: who shares the part, and the agent's server
/// an input's unset allows again.
pub(crate) enum Taken {
    Target {
        name: String,
        key: String,
        sharing: Sharing,
    },
    McpInput(McpEdit),
    /// The key `key` of the agent `agent`'s table, the agent as commands name it.
    Agent {
        agent: String,
        key: String,
    },
    /// A key of the root, such as `defaults.backend`.
    Root(String),
}

impl Taken {
    /// The changes that take the key back, on a copy when the answers chose one.
    pub(crate) fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        match self {
            Taken::Target { name, key, sharing } => {
                for_all_or_copy(name, answers, sharing, |name| {
                    ConfigChange::Unset(UnsetRequest {
                        scope: Scope::Root,
                        key: target_key(name, key),
                    })
                })
            }
            Taken::McpInput(edit) => edit.unset(answers),
            Taken::Agent { agent, key } => vec![ConfigChange::Unset(UnsetRequest {
                scope: Scope::Agent(agent.clone()),
                key: key.clone(),
            })],
            Taken::Root(key) => vec![ConfigChange::Unset(UnsetRequest {
                scope: Scope::Root,
                key: key.clone(),
            })],
        }
    }

    /// The words after `pandra` of the command that takes the key back for every agent.
    pub(crate) fn command(&self) -> Vec<String> {
        let mut words = vec!["config".to_owned(), "unset".to_owned()];
        words.extend(match self {
            Taken::Target { name, key, .. } => vec![target_key(name, key)],
            Taken::McpInput(edit) => vec![input_key(&edit.name, &edit.input)],
            Taken::Agent { agent, key } => vec!["--agent".to_owned(), agent.clone(), key.clone()],
            Taken::Root(key) => vec![key.clone()],
        });
        words
    }

    /// Who shares the part whose key it takes back; `None` for the agent's own table and the
    /// root.
    fn sharing(&self) -> Option<&Sharing> {
        match self {
            Taken::Target { sharing, .. } => Some(sharing),
            Taken::McpInput(edit) => Some(&edit.sharing),
            Taken::Agent { .. } | Taken::Root(_) => None,
        }
    }
}

/// The dotted key of `key` in the target `name`'s table.
fn target_key(name: &str, key: &str) -> String {
    format!("targets.{}.{key}", key_segment(name))
}

/// What `U` opens for `taken`, titled `title`: the question of a shared part when it asks, then
/// the save screen; otherwise the save screen at once, with how many agents it reaches.
pub(crate) fn unset(title: impl Into<Naming>, taken: Taken) -> Action {
    let sharing = taken.sharing();
    if sharing.is_some_and(Sharing::asks) {
        return Action::Push(Box::new(FormScreen::new(
            title,
            Form::new(UnsetForm(taken)),
        )));
    }
    let note = sharing.and_then(Sharing::note);
    let screen = SaveScreen::new(title, move || taken.changes(&Answers::default()));
    Action::Push(Box::new(match note {
        Some(note) => screen.reaching(note),
        None => screen,
    }))
}

/// What `U` says at once on a row it cannot act on; `None` on a row it takes back.
pub(crate) fn said(unset: &RowUnset) -> Option<String> {
    match unset {
        RowUnset::Nothing => Some(NOTHING_TO_UNSET.to_owned()),
        // A key of `[defaults]` changes in the Settings panel, which `0` focuses.
        RowUnset::Elsewhere { what, key } if key.split('.').next() == Some("defaults") => Some(
            format!("{} comes from {} (0 settings)", cell(what), key_cell(key)),
        ),
        RowUnset::Elsewhere { what, key } => {
            Some(format!("{} comes from {}", cell(what), key_cell(key)))
        }
        RowUnset::Target { .. } | RowUnset::McpInput { .. } | RowUnset::Agent(_) => None,
    }
}

/// The unset of a shared part's key from an agent's screen, which asks whether to copy it first.
struct UnsetForm(Taken);

impl Kind for UnsetForm {
    fn fields(&self, _answers: &Answers, facts: &Facts, _created: &Created) -> Vec<Field> {
        // Asked only of a shared part, so never of the agent's own table or the root.
        let question = match &self.0 {
            Taken::Target { name, sharing, .. } => sharing.question("target", name, |name| {
                facts.targets.iter().any(|[target, _]| target == name)
            }),
            Taken::McpInput(edit) => {
                edit.sharing
                    .question("MCP configuration", &edit.name, |name| {
                        facts.mcp.iter().any(|mcp| mcp == name)
                    })
            }
            Taken::Agent { .. } | Taken::Root(_) => None,
        };
        question.into_iter().collect()
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        self.0.changes(answers)
    }

    fn note(&self) -> Option<String> {
        self.0.sharing().and_then(Sharing::note)
    }
}
