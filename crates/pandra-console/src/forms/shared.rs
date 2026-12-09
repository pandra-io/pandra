//! A change to a part that other agents use: opened from an agent's screen, the form asks whether
//! to change it for all of them or to copy it, every key included, under a new name for this
//! agent only; opened from the part's own section, it changes it for all of them and says how many
//! agents that reaches.

#[cfg(test)]
mod tests;

use pandra_ops::{Choice, Question, Selection, proposed_part_name};

use super::{Answers, Field, Row};
use crate::text::cell;
use crate::widgets::question::Asked;

/// The row that changes the part for every agent that uses it.
const ALL: &str = "all";

/// The key of the row that copies the part, before the copy's name.
const COPY: &str = "copy:";

/// Who uses a part, and from where its form was opened.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sharing {
    /// The agent whose screen opened the form: its reference, as commands name it, and its
    /// identity.
    pub(crate) agent: Option<(String, String)>,
    /// The identity of each stored agent the part reaches, once each.
    pub(crate) users: Vec<String>,
}

impl Sharing {
    /// Whether the form asks: it was opened from an agent's screen and another agent uses it.
    pub(crate) fn asks(&self) -> bool {
        self.agent
            .as_ref()
            .is_some_and(|(_, own)| self.users.iter().any(|user| user != own))
    }

    /// What the save screen says of a change for all, made from the part's own section.
    pub(crate) fn note(&self) -> Option<String> {
        match (&self.agent, self.users.len()) {
            (None, 0) | (Some(_), _) => None,
            (None, 1) => Some("This change reaches 1 agent".to_owned()),
            (None, count) => Some(format!("This change reaches {count} agents")),
        }
    }

    /// The question of a change to the part `name`, a `noun` such as `target`, whose copy gets the
    /// first of the part's numbered names that `taken` says is free; `None` when nobody else uses
    /// it or no agent's screen opened the form.
    pub(crate) fn question(
        &self,
        noun: &str,
        name: &str,
        taken: impl Fn(&str) -> bool,
    ) -> Option<Field> {
        if !self.asks() {
            return None;
        }
        let (reference, _) = self.agent.as_ref()?;
        let copy = proposed_part_name(&[name], taken);
        let agent = cell(reference);
        Some(Field {
            need: None,
            id: "shared".to_owned(),
            asked: Asked::Question(Question::Select {
                message: format!(
                    "{} agents use {}. Change it for all of them, or copy it for {agent}?",
                    self.users.len(),
                    cell(name)
                ),
                header: Vec::new(),
                choices: vec![
                    Choice {
                        cells: vec!["Change it for all of them".to_owned()],
                    },
                    Choice {
                        cells: vec![format!("Copy it as a new {noun} for {agent}")],
                    },
                ],
                selection: Selection::One,
                cuttable: vec![0],
                checked: Vec::new(),
                kept: 0,
            }),
            rows: vec![
                Row::Pick(ALL.to_owned()),
                Row::Pick(format!("{COPY}{copy}")),
            ],
            framing: None,
        })
    }
}

/// The name of the copy the answers chose, with the agent's reference; `None` for a change for all.
pub(crate) fn copy<'a>(answers: &'a Answers, sharing: &'a Sharing) -> Option<(&'a str, &'a str)> {
    let to = answers.picked("shared")?.strip_prefix(COPY)?;
    let (reference, _) = sharing.agent.as_ref()?;
    Some((to, reference))
}
