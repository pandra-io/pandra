//! A key whose value is one word of a fixed set, chosen from a list and saved as
//! `pandra config set` saves it, such as an agent's `backend`.

use pandra_ops::{ConfigChange, Question, Scope, SetRequest, SetValue};

use super::{Answers, Created, Facts, Field, Kind, list_field};
use crate::widgets::question::Asked;

/// The key `key` of the table `scope`, one of `words`, which holds `current` now.
pub(crate) struct ChoiceForm {
    pub(crate) scope: Scope,
    pub(crate) key: String,
    pub(crate) question: String,
    pub(crate) words: Vec<&'static str>,
    pub(crate) current: Option<String>,
    /// Whether the table sets `current` itself, so that choosing it again changes nothing; an
    /// agent's value that another table gives is still set on the agent when chosen.
    pub(crate) set: bool,
}

impl Kind for ChoiceForm {
    fn fields(&self, _answers: &Answers, _facts: &Facts, _created: &Created) -> Vec<Field> {
        let mut field = list_field("choice", self.question.clone(), &self.words);
        // The word it holds now is the one Enter keeps.
        if let Asked::Question(Question::Select { checked, .. }) = &mut field.asked {
            *checked = self
                .words
                .iter()
                .position(|word| Some(*word) == self.current.as_deref())
                .into_iter()
                .collect();
        }
        vec![field]
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        answers
            .picked("choice")
            .filter(|word| !(self.set && Some(*word) == self.current.as_deref()))
            .map(|word| {
                ConfigChange::Set(SetRequest {
                    scope: self.scope.clone(),
                    key: self.key.clone(),
                    value: SetValue::Text(word.to_owned()),
                })
            })
            .into_iter()
            .collect()
    }
}
