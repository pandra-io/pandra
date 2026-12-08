//! The form of a variable an agent declares: a value, or a logical secret from a picker, written
//! to the agent's `env.VAR`.

use pandra_ops::{
    Choice, ConfigChange, Question, Scope, Selection, SetRequest, SetValue, TextCheck,
    proposed_secret_name,
};
use pandra_protocol::SecretName;

use super::picker::{picker, secret_rows};
use super::{Answers, Created, Facts, Field, Kind, NewPart, Row, secret_taken};
use crate::text::cell;
use crate::widgets::question::Asked;

/// How the variable is set.
const VALUE: &str = "Type a value";
const SECRET: &str = "Use a secret";

/// A variable of an agent.
pub(crate) struct VariableForm {
    /// The agent, as a command names it.
    pub(crate) agent: String,
    /// Its identity, which a new secret's proposed name starts with.
    pub(crate) identity: String,
    /// The variable.
    pub(crate) var: String,
    /// Whether the agent declares its value a secret, which only a secret may then give.
    pub(crate) secret: bool,
}

impl VariableForm {
    /// Whether a secret gives the value: always for a secret variable, else when chosen.
    fn takes_secret(&self, answers: &Answers) -> bool {
        self.secret || answers.picked("how") == Some(SECRET)
    }
}

impl Kind for VariableForm {
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        // The package chose the name; the questions' messages arrive escaped.
        let var = cell(&self.var);
        let mut fields = Vec::new();
        if !self.secret {
            fields.push(Field {
                id: "how".to_owned(),
                asked: Asked::Question(Question::Select {
                    message: format!("{var}\nHow is it set?"),
                    header: Vec::new(),
                    choices: [VALUE, SECRET]
                        .iter()
                        .map(|row| Choice {
                            cells: vec![(*row).to_owned()],
                        })
                        .collect(),
                    selection: Selection::One,
                    cuttable: vec![0],
                    checked: Vec::new(),
                }),
                rows: vec![Row::Pick(VALUE.to_owned()), Row::Pick(SECRET.to_owned())],
                framing: None,
            });
        }
        if self.takes_secret(answers) {
            fields.push(picker(
                "secret",
                format!("{var}\nSecret"),
                secret_rows(facts),
                created.name("secret"),
                NewPart::Secret(Some(proposed_secret_name(
                    &self.identity,
                    &[&self.var],
                    secret_taken(facts),
                ))),
                None,
            ));
        } else if answers.picked("how") == Some(VALUE) {
            fields.push(Field {
                id: "value".to_owned(),
                asked: Asked::Question(Question::Text {
                    message: format!("{var}\nValue"),
                    default: None,
                    initial: String::new(),
                    check: TextCheck::NotEmpty,
                }),
                rows: Vec::new(),
                framing: None,
            });
        }
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let value = if self.takes_secret(answers) {
            match answers
                .picked("secret")
                .and_then(|secret| SecretName::try_new(secret).ok())
            {
                Some(secret) => SetValue::Secret(secret),
                None => return Vec::new(),
            }
        } else {
            match answers.text("value") {
                Some(value) => SetValue::Text(value.to_owned()),
                None => return Vec::new(),
            }
        };
        vec![ConfigChange::Set(SetRequest {
            scope: Scope::Agent(self.agent.clone()),
            key: format!("env.{}", self.var),
            value,
        })]
    }
}
