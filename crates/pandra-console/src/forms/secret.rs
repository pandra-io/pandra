//! The form of a new logical secret: its name, then how its value is given, as `config secret set`
//! asks it without a source flag: typed into a hidden field for the OS keychain, or a store and
//! its reference.

use std::path::PathBuf;

use pandra_ops::{
    ConfigChange, Replace, SECRET_SOURCES, SecretInput, SecretNames, SecretSetRequest, StoreChoice,
    TextCheck,
};
use pandra_protocol::SecretName;
use pandra_secrets::SecretValue;

use super::{Answers, Created, Facts, Field, Kind, NewPart, list_field, text_field};
use crate::widgets::question::Asked;

/// The ways the value can be given, by the key its row picks.
const TYPED: &str = "Type or paste the value";
const SOURCE: &str = "Give its source";

/// A new logical secret, or a new source for an existing one.
#[derive(Debug, Clone, Default)]
pub(crate) struct SecretForm {
    /// The secret whose source the form gives anew, which it then does not ask for.
    pub(crate) existing: Option<String>,
    /// Whether the existing secret's value is its keychain item, which a typed value then
    /// replaces; any other item the keychain holds under the name stays, and the check refuses it.
    pub(crate) in_keychain: bool,
    /// The name the form proposes for a new secret, as `config setup` proposes it for the part
    /// that opened it.
    pub(crate) proposed: Option<String>,
}

impl SecretForm {
    /// `question`, under the existing secret's name; a new secret's form asks it alone, since its
    /// title says what it creates.
    fn message(&self, question: &str) -> String {
        match &self.existing {
            Some(name) => format!("Secret {}\n{question}", crate::text::cell(name)),
            None => question.to_owned(),
        }
    }

    /// A list field `id` asking `question`, one row for each of `rows`, each picking itself.
    fn list(&self, id: &str, question: &str, rows: &[&str]) -> Field {
        list_field(id, self.message(question), rows)
    }

    /// A text field `id` asking `question`, checked by `check`, which starts with `default`.
    fn text(&self, id: &str, question: &str, default: Option<String>, check: TextCheck) -> Field {
        text_field(id, self.message(question), default, check)
    }

    /// The secret's name: the existing one, or the one typed.
    fn name<'a>(&'a self, answers: &'a Answers) -> Option<&'a str> {
        self.existing.as_deref().or_else(|| answers.text("name"))
    }
}

impl Kind for SecretForm {
    fn fields(&self, answers: &Answers, facts: &Facts, _created: &Created) -> Vec<Field> {
        // A name the file holds, or that another new secret of the same list takes, is taken.
        let mut names = SecretNames::new(
            facts
                .secrets
                .iter()
                .filter_map(|[name, ..]| SecretName::try_new(name).ok()),
        );
        for name in facts
            .reserved
            .iter()
            .filter_map(|name| SecretName::try_new(name).ok())
        {
            names.hold(name, 1);
        }
        let mut fields = Vec::new();
        if self.existing.is_none() {
            fields.push(self.text(
                "name",
                "Secret name",
                self.proposed.clone(),
                TextCheck::SecretName { names, own: 0 },
            ));
        }
        let ways: Vec<&str> = facts
            .keychain
            .then_some(TYPED)
            .into_iter()
            .chain([SOURCE])
            .collect();
        fields.push(self.list("how", "How do you want to provide it?", &ways));
        match answers.picked("how") {
            Some(TYPED) => fields.push(Field {
                id: "value".to_owned(),
                asked: Asked::Secret(self.message("Value to store in the OS keychain")),
                rows: Vec::new(),
                framing: None,
            }),
            Some(SOURCE) => {
                let kinds: Vec<&str> = SECRET_SOURCES.iter().map(|source| source.row).collect();
                fields.push(self.list("store", "Where is the value?", &kinds));
                if let Some(source) = answers
                    .picked("store")
                    .and_then(|store| SECRET_SOURCES.iter().find(|source| source.row == store))
                {
                    let check = match source.row {
                        "AWS Secrets Manager ARN" => TextCheck::AwsSecretArn,
                        "Command" => TextCheck::NotBlank,
                        "Environment variable" => TextCheck::VariableName,
                        _ => TextCheck::NotEmpty,
                    };
                    fields.push(self.text("reference", source.question, None, check));
                }
            }
            _ => {}
        }
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let Some(name) = self
            .name(answers)
            .and_then(|name| SecretName::try_new(name).ok())
        else {
            return Vec::new();
        };
        let (store, input) = if answers.picked("how") == Some(TYPED) {
            let Some(value) = answers.hidden("value") else {
                return Vec::new();
            };
            (
                StoreChoice::Keychain,
                SecretInput::Given(SecretValue::new(value.to_owned())),
            )
        } else {
            let (Some(store), Some(reference)) =
                (answers.picked("store"), answers.text("reference"))
            else {
                return Vec::new();
            };
            (source(store, reference), SecretInput::Prompt)
        };
        vec![ConfigChange::SecretSet(SecretSetRequest {
            name,
            store: Some(store),
            // A secret given anew replaces only the keychain item it already reads.
            replace: if self.existing.is_some() && self.in_keychain {
                Replace::ItemRead
            } else {
                Replace::No
            },
            input,
        })]
    }

    fn created(&self, answers: &Answers) -> Option<String> {
        self.name(answers).map(str::to_owned)
    }

    fn creates(&self) -> Option<NewPart> {
        Some(NewPart::Secret(None))
    }
}

/// The store the row `store` of [`SECRET_SOURCES`] names, with the reference typed for it.
fn source(store: &str, reference: &str) -> StoreChoice {
    let reference = reference.to_owned();
    match store {
        "1Password reference" => StoreChoice::OnePassword {
            reference,
            account: None,
        },
        "Bitwarden item" => StoreChoice::Bitwarden { item: reference },
        "AWS Secrets Manager ARN" => StoreChoice::AwsSecretsManager {
            reference,
            json_key: None,
            region: None,
            profile: None,
        },
        "Command" => StoreChoice::Command { command: reference },
        "Environment variable" => StoreChoice::Env { var: reference },
        // As typed: the save's job reads it against the context, as the command reads `--file`.
        _ => StoreChoice::File {
            path: PathBuf::from(reference),
        },
    }
}
