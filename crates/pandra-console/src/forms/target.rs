//! The form of a new target: its harness, how it logs in, a gateway's base URL, the credential's
//! secret from a picker, its model and effort, and its name, which defaults to the one a run
//! gives a target it saves for the harness.

use pandra_ops::{
    ConfigChange, PartKind, Question, Scope, SetRequest, SetValue, TargetSetRequest,
    TargetUseRequest, TextCheck, UnsetRequest, adapter_names, credential_methods, method_label,
    proposed_part_name,
};
use pandra_protocol::{
    CredentialMethod, Effort, HarnessKind, LoginMethod, SecretName, ShownCredential,
};

use super::mcp::key_segment;
use super::picker::{picker, secret_rows};
use super::shared::{Sharing, copy};
use super::{Answers, Created, Facts, Field, Kind, NewPart, list_field, secret_taken, text_field};
use crate::widgets::question::Asked;

/// The heading of every field of the form.
const HEADING: &str = "New target";

/// The login row of the harness's own login, which needs no secret.
const OWN_LOGIN: &str = "Use the harness's own login";

/// The effort row that sets none.
const NO_EFFORT: &str = "The model's default";

/// A new target.
pub(crate) struct TargetForm;

fn message(question: &str) -> String {
    format!("{HEADING}\n{question}")
}

/// A list field `id` asking `question` with `rows`, each picking itself.
fn list(id: &str, question: &str, rows: &[String]) -> Field {
    list_field(id, message(question), rows)
}

/// A text field `id` asking `question`, empty unless `default` answers an empty line.
fn text(id: &str, question: &str, default: Option<String>, check: TextCheck) -> Field {
    text_field(id, message(question), default, check)
}

/// The harness the answers chose.
fn harness(answers: &Answers) -> Option<HarnessKind> {
    answers.picked("harness")?.parse().ok()
}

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

impl Kind for TargetForm {
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let mut fields = vec![list_field("harness", message("Harness"), &adapter_names())];
        let Some(kind) = harness(answers) else {
            return fields;
        };
        let logins: Vec<String> = std::iter::once(OWN_LOGIN.to_owned())
            .chain(credential_methods(kind).iter().map(method_label))
            .collect();
        fields.push(list("login", "How does it log in?", &logins));
        // The name is asked last, so the credential's new secret is named for the one proposed.
        let proposed = facts
            .target_names
            .iter()
            .find(|(harness, _)| *harness == kind)
            .map(|(_, name)| name.clone());
        if let Some(method) = method(kind, answers) {
            if needs_base_url(method) {
                fields.push(text("base-url", "Base URL", None, TextCheck::NotBlank));
            }
            let target = answers.text("name").or(proposed.as_deref());
            fields.push(picker(
                "secret",
                message("Credential secret"),
                secret_rows(facts),
                created.name("secret"),
                NewPart::Secret(
                    target.map(|target| credential_secret(target, method.method, facts)),
                ),
                None,
            ));
        }
        fields.push(text("model", "Model", None, TextCheck::Any));
        let efforts: Vec<&str> = std::iter::once(NO_EFFORT)
            .chain(Effort::ALL.iter().map(|effort| effort.as_str()))
            .collect();
        fields.push(list_field("effort", message("Effort"), &efforts));
        let taken = facts.targets.iter().map(|[name, _]| name.clone()).collect();
        fields.push(text(
            "name",
            "Target name",
            proposed,
            TextCheck::TargetName {
                taken: std::sync::Arc::new(taken),
            },
        ));
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let (Some(kind), Some(name)) = (harness(answers), answers.text("name")) else {
            return Vec::new();
        };
        let method = method(kind, answers);
        // The provider is named only where the login alone does not tell it.
        let provider = method.and_then(|method| {
            let same_login = credential_methods(kind)
                .iter()
                .filter(|other| other.method == method.method)
                .count();
            (same_login > 1).then(|| method.provider.to_owned())
        });
        vec![ConfigChange::TargetSet(TargetSetRequest {
            name: name.to_owned(),
            harness: Some(kind),
            provider,
            model: answers
                .text("model")
                .filter(|model| !model.is_empty())
                .map(str::to_owned),
            effort: answers
                .picked("effort")
                .and_then(|effort| Effort::ALL.into_iter().find(|e| e.as_str() == effort)),
            login: method.map(|method| method.method),
            base_url: method
                .filter(|method| needs_base_url(method))
                .and_then(|_| answers.text("base-url"))
                .map(str::to_owned),
            secret: method
                .and_then(|_| answers.picked("secret"))
                .and_then(|secret| SecretName::try_new(secret).ok()),
            ..TargetSetRequest::default()
        })]
    }

    fn created(&self, answers: &Answers) -> Option<String> {
        answers.text("name").map(str::to_owned)
    }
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
    /// The field asked, under the target's heading, starting at its value now.
    fn field(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let heading = format!("Target {}", crate::text::cell(&self.name));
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
        let message = |question: &str| format!("{heading}\n{question}");
        match self.field {
            TargetField::Harness => {
                let rows: Vec<String> = adapter_names().into_iter().map(str::to_owned).collect();
                vec![with_cursor(
                    list_field("harness", message("Harness"), &rows),
                    &rows,
                )]
            }
            TargetField::Provider | TargetField::Model => {
                let (id, question) = match self.field {
                    TargetField::Provider => ("provider", "Provider"),
                    _ => ("model", "Model"),
                };
                let mut field = text_field(id, message(question), None, TextCheck::Any);
                if let Asked::Question(Question::Text { initial, .. }) = &mut field.asked {
                    initial.clone_from(&current);
                }
                vec![field]
            }
            TargetField::Effort => {
                let rows: Vec<String> = Effort::ALL
                    .iter()
                    .map(|effort| effort.as_str().to_owned())
                    .collect();
                vec![with_cursor(
                    list_field("effort", message("Effort"), &rows),
                    &rows,
                )]
            }
            TargetField::Credential => {
                let rows: Vec<String> = credential_methods(self.harness)
                    .iter()
                    .map(method_label)
                    .collect();
                let mut fields = vec![list_field("login", message("How does it log in?"), &rows)];
                if let Some(method) = method(self.harness, answers) {
                    if needs_base_url(method) {
                        fields.push(text_field(
                            "base-url",
                            message("Base URL"),
                            None,
                            TextCheck::NotBlank,
                        ));
                    }
                    // The secret it logs in with now is the one Enter keeps.
                    fields.push(picker(
                        "secret",
                        message("Credential secret"),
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

impl Kind for TargetEdit {
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let mut fields = self.field(answers, facts, created);
        fields.extend(self.sharing.question("target", &self.name, |name| {
            facts.targets.iter().any(|[target, _]| target == name)
        }));
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        // An emptied provider or model is unset, on the copy when the answers chose one.
        let emptied = match self.field {
            TargetField::Provider => Some("provider"),
            TargetField::Model => Some("model"),
            _ => None,
        }
        .filter(|id| answers.text(id) == Some(""));
        if let Some(id) = emptied {
            return for_all_or_copy(&self.name, answers, &self.sharing, |name| {
                ConfigChange::Unset(UnsetRequest {
                    scope: Scope::Root,
                    key: format!("targets.{}.{id}", key_segment(name)),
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
                model: answers
                    .text("model")
                    .filter(|model| !model.is_empty())
                    .map(str::to_owned),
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
        let heading = format!("Target {}", crate::text::cell(&self.name));
        let mut fields = vec![picker(
            "secret",
            format!("{heading}\nCredential secret"),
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
