//! The form of an MCP configuration created from a server's row on an agent's screen: one group
//! per input under the input's name, a value or a secret from a picker for each, and how a secret
//! that is a whole header value is sent. An input that takes a typed value is asked as the setup
//! walk asks it, from what the package declares: one of its choices, `true` or `false`, or a line
//! checked as its format asks, under the input's hint. Its save is the allowance screen.

#[cfg(test)]
mod tests;

use std::fmt::Write as _;

use pandra_ops::{
    Choice, ConfigChange, HeaderTemplate, McpSetRequest, McpUseRequest, PartKind, Question, Scope,
    SetRequest, SetValue, TextCheck, Unset, UnsetRequest, input_hint, literal_question,
    proposed_part_name, proposed_secret_name,
};
use pandra_protocol::{InputSourceKind, PlannedInput, PlannedMcpServer, SecretName};

use super::picker::{picker, secret_rows};
use super::shared::{Sharing, copy};
use super::{
    Answers, Created, DeclaredInput, Facts, Field, Kind, NewPart, Row, input_framing, list_field,
    literal_answer, literal_field, literal_key, secret_taken, text_field,
};
use crate::widgets::question::Asked;

/// The row of an input left without a value.
const UNSET: &str = "Leave it unset";

/// The row of an optional input's first question that asks its value, as the setup walk asks it.
const TYPE_A_VALUE: &str = "Type a value";

/// How a whole-header secret is sent, as `config setup` asks it.
const AS_IT_IS: &str = "Send the value as it is";
const BEARER: &str = "Send it as Bearer <value>";
const TEMPLATE: &str = "Another template";

/// The values of one agent's server, saved as a new MCP configuration and allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpForm {
    /// The new configuration's name.
    name: String,
    /// The agent, as a command names it.
    agent: String,
    /// Its identity, which a new secret's proposed name starts with, as `config setup` names it.
    identity: String,
    /// The agent's server.
    server: String,
    /// The inputs a configuration can give, in the server's order.
    inputs: Vec<PlannedInput>,
}

impl McpForm {
    /// The name the new configuration is saved under.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// A form that saves `server`'s values for `agent`, whose identity is `identity`, as the
    /// configuration `name`.
    pub(crate) fn new(
        name: String,
        agent: String,
        identity: String,
        server: &PlannedMcpServer,
    ) -> Self {
        Self {
            name,
            agent,
            identity,
            server: server.name.clone(),
            // A value the package fixes cannot be given.
            inputs: server
                .inputs
                .iter()
                .filter(|input| input.source.kind != InputSourceKind::Fixed)
                .cloned()
                .collect(),
        }
    }
}

/// `field`, which asks `question` about `input`, a name the package chose, under the input's name,
/// which the framing escapes.
fn about(mut field: Field, input: &str, question: &str) -> Field {
    field.framing = Some(input_framing(input, None, question));
    field
}

/// A list field `id` asking `question` about `input`; a row for each of `rows`.
fn list(id: &str, input: &str, question: &str, rows: &[&str]) -> Field {
    about(list_field(id, question.to_owned(), rows), input, question)
}

/// A text field `id` asking `question` about `input`.
fn text(id: &str, input: &str, question: &str, check: TextCheck) -> Field {
    about(
        text_field(id, question.to_owned(), None, check),
        input,
        question,
    )
}

/// `field`, which asks `question` about `input`, under the input's name and its hint when the
/// package's declaration is known, as the setup walk asks a secret input.
fn framed(mut field: Field, input: &PlannedInput, question: &str) -> Field {
    if let Some(decl) = &input.declared {
        field.framing = Some(input_framing(
            &input.name,
            Some(&input_hint(decl)),
            question,
        ));
    }
    field
}

/// `field`, a list, with a first row that leaves the input unset.
fn unset_first(mut field: Field) -> Field {
    if let Asked::Question(Question::Select { choices, .. }) = &mut field.asked {
        choices.insert(
            0,
            Choice {
                cells: vec![UNSET.to_owned()],
            },
        );
        field.rows.insert(0, Row::Pick(String::new()));
    }
    field
}

impl Kind for McpForm {
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let mut fields = Vec::new();
        for input in &self.inputs {
            let name = input.name.as_str();
            if !input.secret {
                fields.extend(value_fields(input, answers));
                continue;
            }
            let id = format!("secret:{name}");
            let secret = picker(
                &id,
                "Secret".to_owned(),
                secret_rows(facts),
                created.name(&id),
                NewPart::Secret(Some(proposed_secret_name(
                    &self.identity,
                    &[&self.server, name],
                    secret_taken(facts),
                ))),
                None,
            );
            let field = framed(about(secret, name, "Secret"), input, "Secret");
            fields.push(if input.required {
                field
            } else {
                unset_first(field)
            });
            let chosen = answers.picked(&id).is_some_and(|secret| !secret.is_empty());
            if input.whole_header && chosen {
                let how = format!("how:{name}");
                let question = "How is it sent?";
                let sent = list(&how, name, question, &[AS_IT_IS, BEARER, TEMPLATE]);
                fields.push(framed(sent, input, question));
                if answers.picked(&how) == Some(TEMPLATE) {
                    let question = "Template, with {} for the value";
                    let template = text(
                        &format!("template:{name}"),
                        name,
                        question,
                        TextCheck::HeaderTemplate,
                    );
                    fields.push(framed(template, input, question));
                }
            }
        }
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        let mut secrets = Vec::new();
        let mut formats = Vec::new();
        let mut values = Vec::new();
        for input in &self.inputs {
            let name = &input.name;
            if !input.secret {
                if let Some(value) = literal_answer(answers, &format!("value:{name}")) {
                    values.push((name.clone(), value.to_owned()));
                }
                continue;
            }
            let Some(secret) = answers
                .picked(&format!("secret:{name}"))
                .and_then(|secret| SecretName::try_new(secret).ok())
            else {
                continue;
            };
            secrets.push((name.clone(), secret));
            let template = match answers.picked(&format!("how:{name}")) {
                Some(BEARER) => Some("Bearer {}"),
                Some(TEMPLATE) => answers.text(&format!("template:{name}")),
                _ => None,
            };
            if let Some(template) = template.and_then(|text| HeaderTemplate::try_new(text).ok()) {
                formats.push((name.clone(), template));
            }
        }
        vec![ConfigChange::McpSet(McpSetRequest {
            name: self.name.clone(),
            agent: self.agent.clone(),
            server: self.server.clone(),
            secrets,
            formats,
            values,
            change: None,
        })]
    }

    fn created(&self, _answers: &Answers) -> Option<String> {
        Some(self.name.clone())
    }

    fn title(&self) -> Option<&'static str> {
        Some("New MCP configuration")
    }
}

/// The fields of `input`, which takes a typed value: as the setup walk asks it when the package's
/// declaration is known, `Set it?` first for an optional line; otherwise a line, which an
/// optional input may leave empty.
fn value_fields(input: &PlannedInput, answers: &Answers) -> Vec<Field> {
    let name = input.name.as_str();
    let id = format!("value:{name}");
    let Some(decl) = &input.declared else {
        let check = if input.required {
            TextCheck::NotEmpty
        } else {
            TextCheck::Any
        };
        return vec![text(&id, name, "Value", check)];
    };
    let unset = if input.required {
        Unset::NotOffered
    } else {
        Unset::Offered
    };
    let literal = literal_question(decl, unset);
    if !matches!(literal.question, Question::Text { .. }) || input.required {
        return vec![literal_field(&id, name, literal)];
    }
    let set = format!("set:{name}");
    let mut asked = list_field(&set, "Set it?".to_owned(), &[UNSET, TYPE_A_VALUE]);
    asked.framing = Some(input_framing(name, Some(&literal.hint), "Set it?"));
    let mut fields = vec![asked];
    if answers.picked(&set) == Some(TYPE_A_VALUE) {
        fields.push(literal_field(&id, name, literal));
    }
    fields
}

/// An agent's server that a change of its configuration assigns and allows.
#[derive(Debug, Clone)]
pub(crate) struct Assign {
    /// The agent, as a command names it.
    pub(crate) agent: String,
    /// Its identity, which a new secret's proposed name starts with.
    pub(crate) identity: String,
    pub(crate) server: String,
}

/// A change of one input of the MCP configuration `name`, for every agent's server that uses it or
/// as a copy for the agent whose screen opened it.
pub(crate) struct McpEdit {
    pub(crate) name: String,
    pub(crate) input: String,
    /// Whether the input takes a logical secret.
    pub(crate) secret: bool,
    /// The input's value now, or its logical secret's name, which Enter keeps.
    pub(crate) current: Option<String>,
    /// The header template a secret input is sent with, which the change keeps.
    pub(crate) format: Option<String>,
    /// The agent's server whose configuration the change assigns and allows: the opening agent's,
    /// or else the first that uses it; `None` when no agent uses it, which `config set` then
    /// changes in the file alone.
    pub(crate) assign: Option<Assign>,
    pub(crate) sharing: Sharing,
}

impl McpEdit {
    /// The question of a value: as the setup walk asks it, the current value selected, when the
    /// facts hold the package's declaration; otherwise a line. A line starts with the current
    /// value and no default, and an empty line unsets the input, while any other line is checked
    /// as before.
    fn value_field(&self, facts: &Facts) -> Field {
        let input = self.input.as_str();
        let mut field = match &facts.declared {
            None => text("value", input, "Value", TextCheck::NotEmpty),
            Some(decl) => literal_field("value", input, literal_question(decl, Unset::NotOffered)),
        };
        match &mut field.asked {
            Asked::Question(Question::Text { default, check, .. }) => {
                *default = None;
                *check = TextCheck::EmptyOr(Box::new(std::mem::replace(check, TextCheck::Any)));
            }
            Asked::Question(Question::Select { checked, .. }) => {
                let current = self
                    .current
                    .as_deref()
                    .map(|value| literal_key(Some(value)));
                if let Some(at) = field.rows.iter().position(
                    |row| matches!((row, &current), (Row::Pick(key), Some(now)) if key == now),
                ) {
                    *checked = vec![at];
                }
            }
            _ => {}
        }
        field
    }

    /// The changes that unset the input: in the file alone when no agent uses the configuration;
    /// otherwise for the agent's server too, which `config mcp use` allows again when it accepts
    /// the server afterwards, on a copy for the opening agent when the answers chose one.
    pub(crate) fn unset(&self, answers: &Answers) -> Vec<ConfigChange> {
        let unset = |name: &str| {
            ConfigChange::Unset(UnsetRequest {
                scope: Scope::Root,
                key: input_key(name, &self.input),
            })
        };
        let Some(Assign { agent, server, .. }) = &self.assign else {
            return vec![unset(&self.name)];
        };
        let use_it = |name: &str, agent: &str| {
            ConfigChange::McpUseWhenAccepted(McpUseRequest {
                name: name.to_owned(),
                agent: agent.to_owned(),
                server: server.clone(),
            })
        };
        match copy(answers, &self.sharing) {
            Some((to, agent)) => vec![
                ConfigChange::Copy {
                    part: PartKind::Mcp {
                        agent: agent.to_owned(),
                        server: server.clone(),
                    },
                    from: self.name.clone(),
                    to: to.to_owned(),
                },
                unset(to),
                use_it(to, agent),
            ],
            None => vec![unset(&self.name), use_it(&self.name, agent)],
        }
    }
}

/// The dotted key of `input` of the MCP configuration `name`.
pub(crate) fn input_key(name: &str, input: &str) -> String {
    ["mcp", name, "inputs", input]
        .iter()
        .map(|segment| key_segment(segment))
        .collect::<Vec<_>>()
        .join(".")
}

impl Kind for McpEdit {
    fn fields(&self, _answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field> {
        let input = self.input.as_str();
        let current = self.current.clone().unwrap_or_default();
        // The secret the input names now is the one Enter keeps.
        let mut field = if self.secret {
            // The setup's name for the input of the agent's server, or the configuration's own.
            let proposed = match &self.assign {
                Some(assign) => proposed_secret_name(
                    &assign.identity,
                    &[&assign.server, input],
                    secret_taken(facts),
                ),
                None => proposed_part_name(&[&self.name, input], secret_taken(facts)),
            };
            let mut field = picker(
                "secret",
                "Secret".to_owned(),
                secret_rows(facts),
                created.name("secret"),
                NewPart::Secret(Some(proposed)),
                Some(&current),
            );
            let hint = facts.declared.as_ref().map(input_hint);
            field.framing = Some(input_framing(input, hint.as_deref(), "Secret"));
            field
        } else {
            self.value_field(facts)
        };
        if let Asked::Question(Question::Text { initial, .. }) = &mut field.asked {
            initial.clone_from(&current);
        }
        let mut fields = vec![field];
        fields.extend(
            self.sharing
                .question("MCP configuration", &self.name, |name| {
                    facts.mcp.iter().any(|mcp| mcp == name)
                }),
        );
        fields
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        if answers.text("value") == Some("") {
            return self.unset(answers);
        }
        let Some(Assign { agent, server, .. }) = &self.assign else {
            // No agent uses it, so `config set` changes it in the file alone: a secret through its
            // `secret` key, which keeps the input's other keys, such as its header template.
            let (key, value) = match (literal_answer(answers, "value"), answers.picked("secret")) {
                (Some(value), _) => (input_key(&self.name, &self.input), value.to_owned()),
                (None, Some(secret)) => (
                    format!("{}.secret", input_key(&self.name, &self.input)),
                    secret.to_owned(),
                ),
                (None, None) => return Vec::new(),
            };
            return vec![ConfigChange::Set(SetRequest {
                scope: Scope::Root,
                key,
                value: SetValue::Text(value),
            })];
        };
        let set = |name: &str| {
            let mut request = McpSetRequest {
                name: name.to_owned(),
                agent: agent.clone(),
                server: server.clone(),
                secrets: Vec::new(),
                formats: Vec::new(),
                values: Vec::new(),
                change: None,
            };
            if let Some(secret) = answers
                .picked("secret")
                .and_then(|secret| SecretName::try_new(secret).ok())
            {
                request.secrets.push((self.input.clone(), secret));
                if let Some(format) = self
                    .format
                    .as_deref()
                    .and_then(|format| HeaderTemplate::try_new(format).ok())
                {
                    request.formats.push((self.input.clone(), format));
                }
            }
            if let Some(value) = literal_answer(answers, "value") {
                request.values.push((self.input.clone(), value.to_owned()));
            }
            ConfigChange::McpSet(request)
        };
        match copy(answers, &self.sharing) {
            Some((to, agent)) => vec![
                ConfigChange::Copy {
                    part: PartKind::Mcp {
                        agent: agent.to_owned(),
                        server: server.clone(),
                    },
                    from: self.name.clone(),
                    to: to.to_owned(),
                },
                set(to),
            ],
            None => vec![set(&self.name)],
        }
    }

    fn note(&self) -> Option<String> {
        self.sharing.note()
    }

    fn declared(&self) -> Option<DeclaredInput> {
        // An MCP configuration no agent uses has no declaration to read.
        let Assign { agent, server, .. } = self.assign.clone()?;
        Some(DeclaredInput {
            agent,
            server,
            input: self.input.clone(),
        })
    }
}

/// `segment` as a key of a dotted TOML key: bare when it is only letters, digits, `-`, and `_`,
/// quoted otherwise, so a name holding a dot or a control character stays one segment.
pub(crate) fn key_segment(segment: &str) -> String {
    let bare = !segment.is_empty()
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if bare {
        segment.to_owned()
    } else {
        basic_string(segment)
    }
}

/// `text` as a TOML basic string: the quote and the backslash escaped, and each control character
/// too, as the file itself writes such a string, so that it reads back as `text`.
pub(crate) fn basic_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 2);
    escaped.push('"');
    for c in text.chars() {
        match c {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(escaped, "\\u{:04X}", u32::from(c));
            }
            c => escaped.push(c),
        }
    }
    escaped.push('"');
    escaped
}
