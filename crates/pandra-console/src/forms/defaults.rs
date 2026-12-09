//! The forms of the `Defaults` tab's rows that no other part shares: a new variable of
//! `[defaults.env]`, a key's text, and a list of sources that checks several, each saved as
//! `pandra config set` and `pandra config unset` save the key.

#[cfg(test)]
mod tests;

use pandra_ops::{
    ConfigChange, Question, Scope, Selection, SetRequest, SetValue, TextCheck, UnsetRequest,
};
use pandra_protocol::AddedSource;

use super::mcp::{basic_string, key_segment};
use super::{Answers, Created, Facts, Field, Kind, list_field, text_field};
use crate::widgets::question::{Asked, Need};

/// `items` as the TOML list `config set` takes, `["a", "b"]`, each item a basic string, so that
/// the list reads back as the same items.
pub(crate) fn toml_list(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|item| basic_string(item)).collect();
    format!("[{}]", items.join(", "))
}

/// A new variable of `[defaults.env]`: its name, then its value, which can be empty.
pub(crate) struct NewVariable;

impl Kind for NewVariable {
    fn fields(&self, _answers: &Answers, _facts: &Facts, _created: &Created) -> Vec<Field> {
        vec![
            text_field("name", "Name".to_owned(), None, TextCheck::VariableName),
            Field {
                // An empty answer keeps the variable, with an empty value.
                need: Some(Need::Optional {
                    placeholder: "empty value".to_owned(),
                }),
                ..text_field("value", "Value".to_owned(), None, TextCheck::Any)
            },
        ]
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let (Some(name), Some(value)) = (answers.text("name"), answers.text("value")) else {
            return Vec::new();
        };
        vec![set(
            format!("defaults.env.{}", key_segment(name)),
            value.to_owned(),
        )]
    }
}

/// A key of the root typed as text, starting with `current`, the value as the file holds it.
pub(crate) struct KeyText {
    pub(crate) key: String,
    pub(crate) question: String,
    pub(crate) current: String,
    /// Whether the file sets `current` itself, so that an emptied field has a key to take back.
    pub(crate) set: bool,
}

impl Kind for KeyText {
    fn fields(&self, _answers: &Answers, _facts: &Facts, _created: &Created) -> Vec<Field> {
        let mut field = text_field("value", self.question.clone(), None, TextCheck::Any);
        if let Asked::Question(Question::Text { initial, .. }) = &mut field.asked {
            initial.clone_from(&self.current);
        }
        vec![field]
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        match answers.text("value") {
            None => Vec::new(),
            Some(value) if value == self.current => Vec::new(),
            // A field that held a value and is emptied takes the key back; a built-in value has no
            // key to take back.
            Some("") if !self.set => Vec::new(),
            Some("") => vec![ConfigChange::Unset(UnsetRequest {
                scope: Scope::Root,
                key: self.key.clone(),
            })],
            Some(value) => vec![set(self.key.clone(), value.to_owned())],
        }
    }
}

/// A list key of the root whose items are chosen among `offered`, those of `current` checked.
pub(crate) struct Sources {
    pub(crate) key: String,
    pub(crate) question: String,
    pub(crate) offered: &'static [AddedSource],
    pub(crate) current: Vec<String>,
    /// Whether the file sets `current` itself, so that answering it as it is changes nothing,
    /// while a built-in value answered as it is still sets the key.
    pub(crate) set: bool,
}

impl Kind for Sources {
    fn fields(&self, _answers: &Answers, _facts: &Facts, _created: &Created) -> Vec<Field> {
        let words: Vec<&str> = self.offered.iter().map(|source| source.as_str()).collect();
        let mut field = list_field("sources", self.question.clone(), &words);
        if let Asked::Question(Question::Select {
            selection, checked, ..
        }) = &mut field.asked
        {
            *selection = Selection::Many;
            *checked = words
                .iter()
                .enumerate()
                .filter(|(_, word)| self.current.iter().any(|item| item == *word))
                .map(|(row, _)| row)
                .collect();
        }
        vec![field]
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let Some(checked) = answers.checked("sources") else {
            return Vec::new();
        };
        // In the sources' order, whatever order they were checked in.
        let items: Vec<String> = self
            .offered
            .iter()
            .map(|source| source.as_str().to_owned())
            .filter(|word| checked.contains(word))
            .collect();
        // Compared as sets, since the file can hold the sources in another order, and the reader
        // refuses a source listed twice.
        let same = items.len() == self.current.len()
            && items.iter().all(|item| self.current.contains(item));
        if self.set && same {
            return Vec::new();
        }
        vec![set(self.key.clone(), toml_list(&items))]
    }
}

/// The change that sets the root's `key` to `value`, read by the key's kind.
fn set(key: String, value: String) -> ConfigChange {
    ConfigChange::Set(SetRequest {
        scope: Scope::Root,
        key,
        value: SetValue::Text(value),
    })
}
