//! The forms of a target's fields, each changed on its own from the target's `Details`, and of
//! its credential's secret; a new target is asked by `screens/new_target.rs`.

use pandra_ops::{
    ConfigChange, ModelListing, PartKind, Question, Scope, SetRequest, SetValue, TargetSetRequest,
    TargetUseRequest, TextCheck, UnsetRequest, adapter_names, credential_methods, method_label,
    model_question, proposed_part_name,
};
use pandra_protocol::{
    CredentialMethod, Effort, HarnessKind, LoginMethod, SecretName, ShownCredential,
};

use super::mcp::key_segment;
use super::picker::{picker, secret_rows};
use super::shared::{Sharing, copy};
use super::{
    Answers, Created, Facts, Field, Kind, NewPart, Row, list_field, literal_key, secret_taken,
    text_field,
};
use crate::widgets::question::{Asked, Need};

/// The credential method the login row chose; `None` for the harness's own login.
fn method(kind: HarnessKind, answers: &Answers) -> Option<&'static CredentialMethod> {
    let login = answers.picked("login")?;
    credential_methods(kind)
        .iter()
        .find(|method| method_label(method) == login)
}

/// The name `config target set` proposes for the secret the target `target` logs in with by
/// `login`: `<target>-<login>`.
fn credential_secret(target: &str, login: LoginMethod, facts: &Facts) -> String {
    proposed_part_name(&[target, login.as_str()], secret_taken(facts))
}

/// Whether `method` needs the gateway's base URL.
fn needs_base_url(method: &CredentialMethod) -> bool {
    method.method == LoginMethod::Gateway && method.base_url_variable.is_some()
}

/// A field of a target that its screen changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetField {
    Harness,
    Provider,
    Model,
    Effort,
    /// How it logs in and the secret it logs in with.
    Credential,
}

/// A change of one field of the target `name`, for every agent that uses it or as a copy for the
/// agent whose screen opened it.
pub(crate) struct TargetEdit {
    pub(crate) name: String,
    /// The target's harness, whose credentials the login lists.
    pub(crate) harness: HarnessKind,
    pub(crate) field: TargetField,
    /// The field's value now, which Enter keeps.
    pub(crate) current: Option<String>,
    pub(crate) sharing: Sharing,
}

impl TargetEdit {
    /// The field asked, starting at its value now; the pop-up's title names the target.
    fn field(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let current = self.current.clone().unwrap_or_default();
        let at = |rows: &[String]| {
            rows.iter()
                .position(|row| *row == current)
                .into_iter()
                .collect::<Vec<_>>()
        };
        let with_cursor = |mut field: Field, rows: &[String]| {
            if let Asked::Question(Question::Select { checked, .. }) = &mut field.asked {
                *checked = at(rows);
            }
            field
        };
        match self.field {
            TargetField::Harness => {
                let rows: Vec<String> = adapter_names().into_iter().map(str::to_owned).collect();
                vec![with_cursor(
                    list_field("harness", "Harness".to_owned(), &rows),
                    &rows,
                )]
            }
            TargetField::Provider => {
                let mut field = text_field("provider", "Provider".to_owned(), None, TextCheck::Any);
                if let Asked::Question(Question::Text { initial, .. }) = &mut field.asked {
                    initial.clone_from(&current);
                }
                // An empty provider is the harness's own choice, which the field says by name.
                field.need = Some(Need::Optional {
                    placeholder: format!("{}'s default", self.harness),
                });
                vec![field]
            }
            TargetField::Model => self.model(answers, facts),
            TargetField::Effort => {
                let rows: Vec<String> = Effort::ALL
                    .iter()
                    .map(|effort| effort.as_str().to_owned())
                    .collect();
                vec![with_cursor(
                    list_field("effort", "Effort".to_owned(), &rows),
                    &rows,
                )]
            }
            TargetField::Credential => {
                let rows: Vec<String> = credential_methods(self.harness)
                    .iter()
                    .map(method_label)
                    .collect();
                let mut fields = vec![list_field("login", "How does it log in?".to_owned(), &rows)];
                if let Some(method) = method(self.harness, answers) {
                    if needs_base_url(method) {
                        fields.push(text_field(
                            "base-url",
                            "Base URL".to_owned(),
                            None,
                            TextCheck::NotBlank,
                        ));
                    }
                    // The secret it logs in with now is the one Enter keeps.
                    fields.push(picker(
                        "secret",
                        "Credential secret".to_owned(),
                        secret_rows(facts),
                        created.name("secret"),
                        NewPart::Secret(Some(credential_secret(&self.name, method.method, facts))),
                        Some(&current),
                    ));
                }
                fields
            }
        }
    }
}

/// The key of the `Model` field's type row, which no listed model's key (`=NAME`, as
/// [`literal_key`] gives it) can be.
const TYPED_MODEL: &str = "";

impl TargetEdit {
    /// The model, chosen from the list a new target's `Model` asks from, without the harness's
    /// default; its cursor is on the target's model, or on the type row, whose field starts with
    /// it, when the list does not hold it.
    fn model(&self, answers: &Answers, facts: &Facts) -> Vec<Field> {
        let listing = facts.models.clone().unwrap_or(ModelListing {
            harness: self.harness,
            models: Vec::new(),
            problem: None,
        });
        let mut question = model_question(None, &listing);
        let typed = listing.models.len();
        if let Question::Select { checked, .. } = &mut question {
            *checked = match &self.current {
                Some(current) => vec![
                    listing
                        .models
                        .iter()
                        .position(|model| model.name == *current)
                        .unwrap_or(typed),
                ],
                None => vec![0],
            };
        }
        let mut fields = vec![Field {
            id: "model".to_owned(),
            asked: Asked::Question(question),
            rows: listing
                .models
                .iter()
                .map(|model| Row::Pick(literal_key(Some(&model.name))))
                .chain(std::iter::once(Row::Pick(TYPED_MODEL.to_owned())))
                .collect(),
            framing: None,
            need: None,
        }];
        if answers.picked("model") == Some(TYPED_MODEL) {
            let mut name = text_field(
                "model-name",
                "Model name".to_owned(),
                None,
                TextCheck::NotBlank,
            );
            if let Asked::Question(Question::Text { initial, .. }) = &mut name.asked {
                initial.clone_from(&self.current.clone().unwrap_or_default());
            }
            fields.push(name);
        }
        fields
    }
}

impl Kind for TargetEdit {
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let mut fields = self.field(answers, facts, created);
        fields.extend(self.sharing.question("target", &self.name, |name| {
            facts.targets.iter().any(|[target, _]| target == name)
        }));
        fields
    }

    fn models(&self) -> Option<HarnessKind> {
        (self.field == TargetField::Model).then_some(self.harness)
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        // An emptied provider is unset, on the copy when the answers chose one.
        if self.field == TargetField::Provider && answers.text("provider") == Some("") {
            return for_all_or_copy(&self.name, answers, &self.sharing, |name| {
                ConfigChange::Unset(UnsetRequest {
                    scope: Scope::Root,
                    key: format!("targets.{}.provider", key_segment(name)),
                })
            });
        }
        let method = method(self.harness, answers);
        let set = |name: &str| {
            ConfigChange::TargetSet(TargetSetRequest {
                name: name.to_owned(),
                harness: answers
                    .picked("harness")
                    .and_then(|harness| harness.parse().ok()),
                // A credential names the provider of the method chosen, since several share a
                // login and the target's own provider may be another.
                provider: method.map(|method| method.provider.to_owned()).or_else(|| {
                    answers
                        .text("provider")
                        .filter(|provider| !provider.is_empty())
                        .map(str::to_owned)
                }),
                model: match answers.picked("model") {
                    Some(TYPED_MODEL) => answers.text("model-name").map(str::to_owned),
                    picked => picked
                        .and_then(|key| key.strip_prefix('='))
                        .map(str::to_owned),
                },
                effort: answers
                    .picked("effort")
                    .and_then(|effort| Effort::ALL.into_iter().find(|e| e.as_str() == effort)),
                login: method.map(|method| method.method),
                base_url: answers.text("base-url").map(str::to_owned),
                secret: answers
                    .picked("secret")
                    .and_then(|secret| SecretName::try_new(secret).ok()),
                ..TargetSetRequest::default()
            })
        };
        for_all_or_copy(&self.name, answers, &self.sharing, set)
    }

    fn note(&self) -> Option<String> {
        self.sharing.note()
    }
}

/// The changes that make `set` on the target `name`: on it, for every agent that uses it, or on
/// a copy the answers named, which the agent whose screen opened the form then uses.
pub(crate) fn for_all_or_copy(
    name: &str,
    answers: &Answers,
    sharing: &Sharing,
    set: impl Fn(&str) -> ConfigChange,
) -> Vec<ConfigChange> {
    match copy(answers, sharing) {
        Some((to, agent)) => vec![
            ConfigChange::Copy {
                part: PartKind::Target,
                from: name.to_owned(),
                to: to.to_owned(),
            },
            set(to),
            ConfigChange::TargetUse(TargetUseRequest {
                name: to.to_owned(),
                agent: Some(agent.to_owned()),
            }),
        ],
        None => vec![set(name)],
    }
}

/// The secret a target's set credential logs in with, chosen from the secrets: only the
/// credential's variable changes, as `config set --target NAME env.VARIABLE --secret SECRET`
/// changes it, so its provider, its login, and a gateway's base URL stay as they are.
pub(crate) struct CredentialSecret {
    pub(crate) name: String,
    pub(crate) credential: ShownCredential,
    pub(crate) sharing: Sharing,
}

impl Kind for CredentialSecret {
    fn fields(&self, _answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let mut fields = vec![picker(
            "secret",
            "Credential secret".to_owned(),
            secret_rows(facts),
            created.name("secret"),
            NewPart::Secret(Some(credential_secret(
                &self.name,
                self.credential.login,
                facts,
            ))),
            Some(&self.credential.secret),
        )];
        fields.extend(self.sharing.question("target", &self.name, |name| {
            facts.targets.iter().any(|[target, _]| target == name)
        }));
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let Some(secret) = answers
            .picked("secret")
            .and_then(|secret| SecretName::try_new(secret).ok())
        else {
            return Vec::new();
        };
        for_all_or_copy(&self.name, answers, &self.sharing, |name| {
            ConfigChange::Set(SetRequest {
                scope: Scope::Target(name.to_owned()),
                key: format!("env.{}", self.credential.variable),
                value: SetValue::Secret(secret.clone()),
            })
        })
    }

    fn note(&self) -> Option<String> {
        self.sharing.note()
    }
}
