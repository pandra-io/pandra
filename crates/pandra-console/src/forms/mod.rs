//! Forms: the questions that make a change, each field asked in turn in the console's question
//! boxes as `config setup` asks a sequence, then the save screen of the changes the answers make.
//! A field that names another part is a picker whose `+ New` row opens a form of its own, which is
//! saved with the form that opened it, before it, in one list.

pub(crate) mod choice;
pub(crate) mod defaults;
pub(crate) mod mcp;
pub(crate) mod picker;
pub(crate) mod secret;
pub(crate) mod shared;
pub(crate) mod target;
#[cfg(test)]
mod tests;
pub(crate) mod unset;
pub(crate) mod variable;

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use pandra_ops::{
    Answer, Choice, ConfigChange, Context, Framing, ItemFraming, ItemKind, LiteralQuestion,
    ModelListing, NewTargetFor, OpError, Question, SecretAnswer, Selection, TextCheck,
    config_mcp_ls, config_secret_ls, config_target_ls, fitting_mcp_configurations, harness_models,
    keychain_writable,
};
use pandra_protocol::HarnessKind;
use ratatui::Frame;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::Span;
use zeroize::Zeroizing;

use crate::frame::Placement;
use crate::jobs::{Job, JobOutput};
use crate::list::with_lines_above;
use crate::mouse::{Click, Wheel};
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::new_target::NewTargetScreen;
use crate::screens::save::{Checked, Ended, Save, SaveKey, Saved, check_job, save_job};
use crate::style::Styles;
use crate::text::{ErrorView, Naming, error_view};
use crate::widgets::question::{Answered, Asked, Escape, Need, QuestionBox, QuestionView, Reply};
use crate::widgets::typed::Typed;

/// What a field holds once answered.
pub(crate) enum Value {
    /// The key of the row chosen.
    Picked(String),
    /// The keys of every row a list of several choices checked, in the list's order, none
    /// included.
    Checked(Vec<String>),
    /// The text typed.
    Text(String),
    /// A value typed in a hidden field, wiped when it is dropped.
    Hidden(Zeroizing<String>),
}

/// Shows no hidden value.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Picked(key) => f.debug_tuple("Picked").field(key).finish(),
            Self::Checked(keys) => f.debug_tuple("Checked").field(keys).finish(),
            Self::Text(text) => f.debug_tuple("Text").field(text).finish(),
            Self::Hidden(_) => f.write_str("Hidden"),
        }
    }
}

/// The answers of a form's fields, in the order they were given.
#[derive(Debug, Default)]
pub(crate) struct Answers(Vec<(String, Value)>);

impl Answers {
    fn get(&self, id: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(field, _)| *field == id)
            .map(|(_, value)| value)
    }

    /// The key of the row field `id` chose.
    pub(crate) fn picked(&self, id: &str) -> Option<&str> {
        match self.get(id)? {
            Value::Picked(key) => Some(key),
            _ => None,
        }
    }

    /// The keys of the rows the list of several choices `id` checked.
    pub(crate) fn checked(&self, id: &str) -> Option<&[String]> {
        match self.get(id)? {
            Value::Checked(keys) => Some(keys),
            _ => None,
        }
    }

    /// The text typed at field `id`.
    pub(crate) fn text(&self, id: &str) -> Option<&str> {
        match self.get(id)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The value typed in the hidden field `id`.
    pub(crate) fn hidden(&self, id: &str) -> Option<&str> {
        match self.get(id)? {
            Value::Hidden(value) => Some(value),
            _ => None,
        }
    }

    fn set(&mut self, id: &str, value: Value) {
        self.0.retain(|(field, _)| field != id);
        self.0.push((id.to_owned(), value));
    }
}

/// What a row of a list field picks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Row {
    /// The value it stands for.
    Pick(String),
    /// A new part, created in a form of its own.
    New(NewPart),
}

/// A part a picker's `+ New` row creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NewPart {
    /// A target, asked by the new target's own walk; `agent` is the picker's agent, `None` for
    /// `defaults.target`.
    Target { agent: Option<String> },
    /// A logical secret, with the name its form proposes.
    Secret(Option<String>),
    /// An MCP configuration of a server's values, as its form asks them.
    Mcp(Box<mcp::McpForm>),
}

impl NewPart {
    /// An empty form for the part; `None` for a target, which its own walk asks.
    fn form(&self) -> Option<Form> {
        Some(match self {
            NewPart::Target { .. } => return None,
            NewPart::Secret(proposed) => Form::new(secret::SecretForm {
                proposed: proposed.clone(),
                ..secret::SecretForm::default()
            }),
            NewPart::Mcp(form) => Form::new(form.as_ref().clone()),
        })
    }
}

/// The names `facts` says a new secret cannot take: the file's, and those the list being built
/// creates already.
pub(crate) fn secret_taken(facts: &Facts) -> impl Fn(&str) -> bool + '_ {
    |name| {
        facts.secrets.iter().any(|[secret, ..]| secret == name)
            || facts.reserved.iter().any(|reserved| reserved == name)
    }
}

/// A field of a form, as the question that asks it.
#[derive(Debug, Clone)]
pub(crate) struct Field {
    pub(crate) id: String,
    pub(crate) asked: Asked,
    /// What each row of a list picks, in the order of its choices; empty for another field.
    pub(crate) rows: Vec<Row>,
    /// What the question is about, such as an input with its hint, drawn as the header's rows
    /// above the one-line question; `None` for a field with no such rows.
    pub(crate) framing: Option<Framing>,
    /// Whether a typed field needs an answer, and what leaving it empty means; `None` leaves it
    /// to what its question says.
    pub(crate) need: Option<Need>,
}

/// A list field `id` asking `message`, a row for each of `rows`, each picking itself.
pub(crate) fn list_field(id: &str, message: String, rows: &[impl AsRef<str>]) -> Field {
    Field {
        need: None,
        id: id.to_owned(),
        asked: Asked::Question(Question::Select {
            message,
            header: Vec::new(),
            choices: rows
                .iter()
                .map(|row| Choice {
                    cells: vec![row.as_ref().to_owned()],
                })
                .collect(),
            selection: Selection::One,
            cuttable: vec![0],
            checked: Vec::new(),
            kept: 0,
        }),
        rows: rows
            .iter()
            .map(|row| Row::Pick(row.as_ref().to_owned()))
            .collect(),
        framing: None,
    }
}

/// A text field `id` asking `message`, which `default` answers when nothing is typed.
pub(crate) fn text_field(
    id: &str,
    message: String,
    default: Option<String>,
    check: TextCheck,
) -> Field {
    Field {
        need: None,
        id: id.to_owned(),
        asked: Asked::Question(Question::Text {
            message,
            default,
            initial: String::new(),
            check,
        }),
        rows: Vec::new(),
        framing: None,
    }
}

/// The framing of `question` about `input`, a name the package chose, with the input's `hint`
/// when the package's declaration is known.
pub(crate) fn input_framing(input: &str, hint: Option<&str>, question: &str) -> Framing {
    item_framing(ItemKind::Input, input, hint, question)
}

/// The framing of `question` about the agent's variable `var`, a name the package chose, with
/// its `hint` when the package's declaration is known.
pub(crate) fn variable_framing(var: &str, hint: Option<&str>, question: &str) -> Framing {
    item_framing(ItemKind::Variable, var, hint, question)
}

fn item_framing(kind: ItemKind, name: &str, hint: Option<&str>, question: &str) -> Framing {
    Framing {
        part: None,
        item: Some(ItemFraming {
            kind,
            name: crate::text::cell(name),
            key: name.to_owned(),
            hint: hint.map(str::to_owned),
        }),
        question: question.to_owned(),
        refused: None,
        allowance: None,
        placeholder: None,
    }
}

/// What a list without a row says, which the setup walk refuses for the same reason.
const NO_CHOICE: &str = "Its format refuses every choice it declares";

/// A field `id` that asks `literal`'s question about `input` under the input's name and its hint:
/// each row of a list picks the key of its raw value ([`literal_key`]), never its escaped label.
/// A list left without a row says why in place of its question, since nothing answers it.
pub(crate) fn literal_field(id: &str, input: &str, literal: LiteralQuestion) -> Field {
    let LiteralQuestion {
        question,
        values,
        hint,
    } = literal;
    let message = match &question {
        Question::Select { .. } if values.is_empty() => NO_CHOICE,
        Question::Confirm { message, .. }
        | Question::Text { message, .. }
        | Question::Select { message, .. } => message,
    };
    Field {
        need: None,
        id: id.to_owned(),
        framing: Some(input_framing(input, Some(&hint), message)),
        asked: Asked::Question(question),
        rows: values
            .iter()
            .map(|value| Row::Pick(literal_key(value.as_deref())))
            .collect(),
    }
}

/// The key of a [`literal_field`]'s row of `value`: empty for `Leave it unset`, and the value after
/// `=` otherwise, so that an empty choice is a value of its own.
pub(crate) fn literal_key(value: Option<&str>) -> String {
    value.map_or_default(|value| format!("={value}"))
}

/// The value the answer to the [`literal_field`] or text field `id` gives: the row's value, or
/// the line typed; `None` for `Leave it unset` and an empty line.
pub(crate) fn literal_answer<'a>(answers: &'a Answers, id: &str) -> Option<&'a str> {
    match answers.text(id) {
        Some(line) => Some(line).filter(|line| !line.is_empty()),
        None => answers.picked(id)?.strip_prefix('='),
    }
}

/// The names of the parts a form's pickers created, by the picker's field.
#[derive(Debug, Default)]
pub(crate) struct Created(Vec<(String, String)>);

impl Created {
    /// The part created from field `id`'s picker.
    pub(crate) fn name(&self, id: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(field, _)| *field == id)
            .map(|(_, name)| name.as_str())
    }
}

/// What the parts of the file are, which the fields list and check against.
#[derive(Debug, Clone, Default)]
pub(crate) struct Facts {
    /// Each target's name and harness, as `config target list` shows them.
    pub(crate) targets: Vec<[String; 2]>,
    /// The MCP configurations' names.
    pub(crate) mcp: Vec<String>,
    /// Each secret's name, store, and reference, as `config secret list` shows them.
    pub(crate) secrets: Vec<[String; 3]>,
    /// Whether the OS keychain can take a typed value.
    pub(crate) keychain: bool,
    /// The logical secrets the list being built creates already, which a new one must not take.
    pub(crate) reserved: Vec<String>,
    /// The saved MCP configurations that fit the server the form asks about, read only for a
    /// form that asks for one ([`Kind::fitting`]).
    pub(crate) fitting: Vec<String>,
    /// What the package declares about the input the form asks, read only for a form that asks
    /// for it ([`Kind::declared`]), and only once, with the form's first facts.
    pub(crate) declared: Option<pandra_package::InputDecl>,
    /// The models the harness lists, read only for a form that asks for one ([`Kind::models`]),
    /// once, when the form opens.
    pub(crate) models: Option<ModelListing>,
}

/// An input of an agent's server, by the agent as a command names it, the server, and the input.
#[derive(Debug, Clone)]
pub(crate) struct DeclaredInput {
    pub(crate) agent: String,
    pub(crate) server: String,
    pub(crate) input: String,
}

/// What a kind of form asks and what its answers change.
pub(crate) trait Kind {
    /// Its fields, as the answers so far decide them, since a later field can depend on an
    /// earlier one; `created` names the parts its pickers created.
    fn fields(&self, answers: &Answers, facts: &Facts, created: &Created) -> Vec<Field>;

    /// The changes its answers make, once every field is answered.
    fn changes(&self, answers: &Answers) -> Vec<ConfigChange>;

    /// The name of the part it creates, which the picker that opened it lists.
    fn created(&self, answers: &Answers) -> Option<String> {
        let _ = answers;
        None
    }

    /// The server whose fitting saved configurations its facts read, and the package that
    /// declares it; `None` for a form that lists none.
    fn fitting(&self) -> Option<(picker::FitSource, String)> {
        None
    }

    /// The input whose declaration its facts read, from the agent's package; `None` for a form
    /// that reads none.
    fn declared(&self) -> Option<DeclaredInput> {
        None
    }

    /// The harness whose models its facts list; `None` for a form that asks for no model.
    fn models(&self) -> Option<HarnessKind> {
        None
    }

    /// The kind of part it creates, if it creates one.
    fn creates(&self) -> Option<NewPart> {
        None
    }

    /// What its save screen says above the preview, such as how many agents the change reaches.
    fn note(&self) -> Option<String> {
        None
    }

    /// Its title while a picker's `+ New` row has it open, which names the part it creates;
    /// `None` for a form that keeps the title of the pop-up it is asked in.
    fn title(&self) -> Option<&'static str> {
        None
    }
}

/// `field`, which says nothing of what it asks about, under `lent`, the framing of the picker
/// field whose `+ New` row opened its form, so it keeps the picker's item in sight.
fn lend(mut field: Field, lent: Option<&Framing>) -> Field {
    if field.framing.is_none()
        && let Some(lent) = lent
    {
        field.framing = Some(Framing {
            part: lent.part.clone(),
            item: lent.item.clone(),
            question: field.asked.message().to_owned(),
            refused: None,
            allowance: None,
            placeholder: None,
        });
    }
    field
}

/// What an answer did to a form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// A field is asked.
    Asked,
    /// Every field is answered.
    Done,
    /// The form was left by Escape at its first field.
    Left,
    /// A field was cancelled, with Ctrl-C or Ctrl-D, which leaves every form open.
    Cancelled,
    /// A target picker's `+ New target` row was chosen: the new target's walk is asked for what
    /// it names.
    NewTarget(NewTargetFor),
}

/// A form being filled in.
pub(crate) struct Form {
    kind: Box<dyn Kind>,
    answers: Answers,
    /// What a field held when the form went back from it, offered again when it is asked.
    drafts: Answers,
    /// The forms the pickers' `+ New` rows completed, by the picker's field.
    created: Vec<(String, Form)>,
    /// The form a picker's `+ New` row opened, with the picker's field.
    inner: Option<(String, Box<Form>)>,
}

impl Form {
    pub(crate) fn new(kind: impl Kind + 'static) -> Self {
        Self {
            kind: Box::new(kind),
            answers: Answers::default(),
            drafts: Answers::default(),
            created: Vec::new(),
            inner: None,
        }
    }

    /// The changes the form makes: those of the parts its pickers created first, so a secret
    /// created from a target's picker is written before the target that names it.
    pub(crate) fn changes(&self) -> Vec<ConfigChange> {
        let mut changes: Vec<ConfigChange> = self
            .created
            .iter()
            .flat_map(|(_, form)| form.changes())
            .collect();
        changes.extend(self.kind.changes(&self.answers));
        changes
    }

    /// The field being asked, in the innermost form open, with what it held before; `None` once
    /// every field is answered.
    pub(crate) fn current(&self, facts: &Facts) -> Option<Field> {
        self.current_under(facts, None)
    }

    /// [`current`](Self::current) of a form opened from a picker whose framing is `lent`.
    fn current_under(&self, facts: &Facts, lent: Option<&Framing>) -> Option<Field> {
        if let Some((id, inner)) = &self.inner {
            return inner.current_under(facts, self.picker_framing(facts, id, lent).as_ref());
        }
        let mut field = lend(self.own_field(facts)?, lent);
        match (self.drafts.get(&field.id), &mut field.asked) {
            (Some(Value::Picked(key)), Asked::Question(Question::Select { checked, .. })) => {
                if let Some(row) = field
                    .rows
                    .iter()
                    .position(|row| matches!(row, Row::Pick(pick) if pick == key))
                {
                    *checked = vec![row];
                }
            }
            (Some(Value::Checked(keys)), Asked::Question(Question::Select { checked, .. })) => {
                *checked = positions(&field.rows, keys);
            }
            (Some(Value::Text(text)), Asked::Question(Question::Text { initial, .. })) => {
                initial.clone_from(text);
            }
            _ => {}
        }
        Some(field)
    }

    /// The fields answered, each as its line under its heading; only the inner form's while one
    /// is open, since a form opened from a picker starts a trail of its own.
    pub(crate) fn answered(&self, facts: &Facts) -> Vec<Answered> {
        self.answered_under(facts, None)
    }

    /// [`answered`](Self::answered) of a form opened from a picker whose framing is `lent`.
    fn answered_under(&self, facts: &Facts, lent: Option<&Framing>) -> Vec<Answered> {
        if let Some((id, inner)) = &self.inner {
            return inner.answered_under(facts, self.picker_framing(facts, id, lent).as_ref());
        }
        let mut lines = Vec::new();
        for field in self.fields(facts) {
            let field = lend(field, lent);
            if !self.is_answered(&field) {
                break;
            }
            let reply = match self.answers.get(&field.id) {
                Some(Value::Picked(key)) => Reply::Answer(Answer::Selected(
                    field
                        .rows
                        .iter()
                        .position(|row| matches!(row, Row::Pick(pick) if pick == key))
                        .into_iter()
                        .collect(),
                )),
                Some(Value::Checked(keys)) => {
                    Reply::Answer(Answer::Selected(positions(&field.rows, keys)))
                }
                Some(Value::Text(text)) => Reply::Answer(Answer::Text(text.clone())),
                // Shown as a mask; the value stays in the form.
                Some(Value::Hidden(_)) => Reply::Secret(SecretAnswer::Value(
                    pandra_secrets::SecretValue::new(String::new()),
                )),
                None => break,
            };
            let view = QuestionView::new(field.asked, Escape::GoesBack).framed(field.framing);
            if let Some(line) = view.answered(&reply) {
                lines.push(line);
            }
        }
        lines
    }

    /// What the picker field `id`, whose `+ New` row opened the inner form, is about: its own
    /// framing, or `lent` when it has none.
    fn picker_framing(&self, facts: &Facts, id: &str, lent: Option<&Framing>) -> Option<Framing> {
        let picker = self.own_field(facts).filter(|field| field.id == id);
        picker.and_then(|field| lend(field, lent).framing)
    }

    /// The title of the innermost form open, from `own`, the title of the pop-up it is asked in,
    /// and the title of the pop-up whose picker opened it; `None` while no picker's `+ New` row
    /// has a form open.
    pub(crate) fn open_title(&self, own: &Naming) -> (Naming, Option<Naming>) {
        let Some((_, inner)) = &self.inner else {
            return (own.clone(), None);
        };
        let title = inner.kind.title().map_or_else(|| own.clone(), Naming::from);
        let (shown, opener) = inner.open_title(&title);
        (shown, Some(opener.unwrap_or_else(|| own.clone())))
    }

    /// Takes the reply to the field [`current`](Self::current) asks.
    pub(crate) fn answer(&mut self, facts: &Facts, reply: Reply) -> Step {
        if let Some((id, inner)) = &mut self.inner {
            let id = id.clone();
            match inner.answer(facts, reply) {
                Step::Asked => return Step::Asked,
                Step::Cancelled => return Step::Cancelled,
                Step::NewTarget(used_for) => return Step::NewTarget(used_for),
                // Escape at the inner form's first field goes back to the picker that opened it.
                Step::Left => self.inner = None,
                Step::Done => {
                    if let Some((_, inner)) = self.inner.take() {
                        self.keep_created(id, *inner);
                    }
                }
            }
            return Step::Asked;
        }
        let Some(field) = self.own_field(facts) else {
            return Step::Done;
        };
        let value = match reply {
            Reply::Answer(Answer::Back) | Reply::Secret(SecretAnswer::Back) => {
                return if self.back() { Step::Asked } else { Step::Left };
            }
            Reply::Answer(Answer::Cancelled) | Reply::Secret(SecretAnswer::Cancelled) => {
                return Step::Cancelled;
            }
            // No field of a form is a yes or no question.
            Reply::Answer(Answer::Yes | Answer::No) => return Step::Asked,
            Reply::Answer(Answer::Text(text)) => Value::Text(text),
            Reply::Answer(Answer::Selected(rows)) if many(&field) => Value::Checked(
                rows.iter()
                    .filter_map(|&row| match field.rows.get(row) {
                        Some(Row::Pick(key)) => Some(key.clone()),
                        _ => None,
                    })
                    .collect(),
            ),
            Reply::Answer(Answer::Selected(rows)) => {
                match rows.first().and_then(|&row| field.rows.get(row)) {
                    Some(Row::Pick(key)) => {
                        // A part created here and then not chosen is not saved.
                        self.created.retain(|(id, form)| {
                            *id != field.id
                                || form.kind.created(&form.answers).as_deref() == Some(key)
                        });
                        Value::Picked(key.clone())
                    }
                    Some(Row::New(NewPart::Target { agent })) => {
                        return Step::NewTarget(match agent {
                            Some(agent) => NewTargetFor::Agent(agent.clone()),
                            None => NewTargetFor::Defaults,
                        });
                    }
                    Some(Row::New(part)) => {
                        let Some(form) = part.form() else {
                            return Step::Asked;
                        };
                        // A form with nothing to ask is done at once.
                        if form.complete(facts) {
                            self.keep_created(field.id, form);
                        } else {
                            self.inner = Some((field.id, Box::new(form)));
                        }
                        return Step::Asked;
                    }
                    None => return Step::Asked,
                }
            }
            Reply::Secret(SecretAnswer::Value(value)) => {
                // An empty value is asked again, as the command line asks it.
                if value.expose().is_empty() {
                    return Step::Asked;
                }
                Value::Hidden(Zeroizing::new(value.expose().to_owned()))
            }
        };
        self.answers.set(&field.id, value);
        // A part created from a picker that the answers no longer ask for is not saved.
        let fields: Vec<String> = self
            .fields(facts)
            .into_iter()
            .map(|field| field.id)
            .collect();
        self.created.retain(|(id, _)| fields.contains(id));
        if self.own_field(facts).is_none() {
            Step::Done
        } else {
            Step::Asked
        }
    }

    /// Keeps `form`, done, as the part the `+ New` row of the picker `id` created: the picker
    /// comes back with it selected.
    fn keep_created(&mut self, id: String, form: Form) {
        if let Some(name) = form.kind.created(&form.answers) {
            self.drafts.set(&id, Value::Picked(name));
        }
        self.created.retain(|(field, _)| *field != id);
        self.created.push((id, form));
    }

    /// Takes the last answer back, keeping what it held for when its field is asked again, as
    /// Escape at a field does; returns whether there was one.
    pub(crate) fn back(&mut self) -> bool {
        let Some((id, value)) = self.answers.0.pop() else {
            return false;
        };
        // A hidden value is typed again rather than kept.
        if !matches!(value, Value::Hidden(_)) {
            self.drafts.set(&id, value);
        }
        true
    }

    /// The names of the logical secrets the forms its pickers created define, at every depth,
    /// which a later secret of the same list must not take.
    pub(crate) fn reserved(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (_, form) in &self.created {
            if matches!(form.kind.creates(), Some(NewPart::Secret(_)))
                && let Some(name) = form.kind.created(&form.answers)
            {
                names.push(name);
            }
            names.extend(form.reserved());
        }
        if let Some((_, inner)) = &self.inner {
            names.extend(inner.reserved());
        }
        names
    }

    /// Wipes every value typed in a hidden field, here and in the forms its pickers created.
    pub(crate) fn forget_hidden(&mut self) {
        self.answers
            .0
            .retain(|(_, value)| !matches!(value, Value::Hidden(_)));
        for (_, form) in &mut self.created {
            form.forget_hidden();
        }
    }

    /// Whether every field is answered.
    fn complete(&self, facts: &Facts) -> bool {
        self.inner.is_none() && self.own_field(facts).is_none()
    }

    fn fields(&self, facts: &Facts) -> Vec<Field> {
        let created = Created(
            self.created
                .iter()
                .filter_map(|(id, form)| Some((id.clone(), form.kind.created(&form.answers)?)))
                .collect(),
        );
        self.kind.fields(&self.answers, facts, &created)
    }

    /// The first of its own fields without an answer, a forgotten hidden value included.
    fn own_field(&self, facts: &Facts) -> Option<Field> {
        self.fields(facts)
            .into_iter()
            .find(|field| !self.is_answered(field))
    }

    /// Whether `field` has an answer, which for a list must be one of its rows.
    fn is_answered(&self, field: &Field) -> bool {
        match self.answers.get(&field.id) {
            None => false,
            Some(Value::Picked(key)) if !field.rows.is_empty() => field
                .rows
                .iter()
                .any(|row| matches!(row, Row::Pick(pick) if pick == key)),
            Some(_) => true,
        }
    }
}

/// Whether `field` is a list of several choices.
fn many(field: &Field) -> bool {
    matches!(
        field.asked,
        Asked::Question(Question::Select {
            selection: Selection::Many,
            ..
        })
    )
}

/// The places among `rows` of the rows that pick one of `keys`.
fn positions(rows: &[Row], keys: &[String]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| matches!(row, Row::Pick(pick) if keys.contains(pick)))
        .map(|(at, _)| at)
        .collect()
}

/// The job that reads [`Facts`]; the keychain is looked at only while `keychain` is unknown, and
/// an input's declaration only when `declared` names one.
fn facts(
    keychain: Option<bool>,
    fitting: Option<(picker::FitSource, String)>,
    declared: Option<DeclaredInput>,
) -> Job {
    Job::new(move |cx| async move { read_facts(&cx, keychain, fitting, declared).await })
}

/// What the package of `input`'s agent declares about it, as `config show` reads the agent;
/// `None` when the agent's server no longer has the input.
async fn read_declared(
    cx: &Context,
    input: DeclaredInput,
) -> Result<Option<pandra_package::InputDecl>, OpError> {
    let shown = pandra_ops::config_show_agent(cx, input.agent).await?;
    Ok(shown
        .servers
        .into_iter()
        .map(|status| status.server)
        .find(|server| server.name == input.server)
        .and_then(|server| {
            server
                .inputs
                .into_iter()
                .find(|each| each.name == input.input)
        })
        .and_then(|each| each.declared))
}

async fn read_facts(
    cx: &Context,
    keychain: Option<bool>,
    fitting: Option<(picker::FitSource, String)>,
    declared: Option<DeclaredInput>,
) -> Result<Facts, OpError> {
    let targets = config_target_ls(cx)
        .await?
        .targets
        .into_iter()
        .map(|listed| [listed.target.name, listed.target.harness.to_string()])
        .collect();
    let mcp = config_mcp_ls(cx)
        .await?
        .mcp_configurations
        .into_iter()
        .map(|shown| shown.name)
        .collect();
    let secrets = config_secret_ls(cx)
        .await?
        .secrets
        .into_iter()
        .map(|listed| {
            [
                listed.secret.name,
                listed.secret.store,
                listed.secret.reference,
            ]
        })
        .collect();
    let keychain = match keychain {
        Some(known) => known,
        None => keychain_writable(cx).await,
    };
    // Read when the form asks for the server's configuration, never with the tree's loads.
    let fitting = match fitting {
        Some((source, server)) => fitting_mcp_configurations(cx, source.shown(), &server)?,
        None => Vec::new(),
    };
    let declared = match declared {
        Some(input) => read_declared(cx, input).await?,
        None => None,
    };
    Ok(Facts {
        targets,
        mcp,
        secrets,
        keychain,
        reserved: Vec::new(),
        fitting,
        declared,
        models: None,
    })
}

/// Where a form screen is.
enum Stage {
    /// Its fields are asked.
    Editing,
    /// Its save screen is shown.
    Saving(Save),
}

/// A screen that asks a form's fields, then shows the save screen of its changes.
pub(crate) struct FormScreen {
    title: Naming,
    form: Form,
    facts: Option<Facts>,
    stage: Stage,
    /// The fields answered and the one asked.
    questions: QuestionBox,
    /// Where the pop-up stands while it asks its fields.
    placement: Placement,
    /// The field the questions ask, as it was when they were drawn.
    asked: Option<Field>,
    /// The last refusal, shown above the fields.
    problem: Option<ErrorView>,
    /// Set once the save ended, with what the bottom line says.
    finished: Option<Vec<ErrorView>>,
    /// Set once a new target's walk this picker opened saved its choice too, which closes it.
    saved: Rc<Cell<bool>>,
    /// The models the harness listed, once read, for a form that asks for one.
    models: Option<ModelListing>,
}

impl FormScreen {
    /// A screen titled `title` that asks `form`.
    pub(crate) fn new(title: impl Into<Naming>, form: Form) -> Self {
        Self {
            title: title.into(),
            form,
            facts: None,
            stage: Stage::Editing,
            questions: QuestionBox::default(),
            placement: Placement::default(),
            asked: None,
            problem: None,
            finished: None,
            saved: Rc::default(),
            models: None,
        }
    }

    /// What the file holds, with the secrets the form's own list creates already counted as
    /// taken and the harness's models; `None` until both are read.
    fn facts(&self) -> Option<Facts> {
        let mut facts = self.facts.clone()?;
        facts.reserved = self.form.reserved();
        if self.form.kind.models().is_some() {
            facts.models = Some(self.models.clone()?);
        }
        Some(facts)
    }

    /// Shows the form's answers and the field it asks.
    fn show(&mut self) {
        let Some(facts) = &self.facts() else {
            return;
        };
        let field = self.form.current(facts);
        self.questions = QuestionBox::after(self.form.answered(facts));
        let (_, opener) = self.form.open_title(&self.title);
        self.questions
            .set_opener(opener.map(|opener| opener.as_str().to_owned()));
        if let Some(field) = &field {
            self.questions.ask(
                QuestionView::new(field.asked.clone(), Escape::GoesBack)
                    .framed(field.framing.clone())
                    .with_need(field.need.clone()),
            );
        }
        self.asked = field;
    }

    /// Shows the field the form asks once the file's parts changed what it asks, keeping what was
    /// typed while it asks the same.
    fn refresh(&mut self) {
        let Some(facts) = &self.facts() else {
            return;
        };
        let field = self.form.current(facts);
        let same = matches!(
            (&field, &self.asked),
            (Some(field), Some(asked)) if field.id == asked.id && field.rows == asked.rows
        );
        if !same {
            self.show();
        }
    }

    /// Goes back from the save screen to the last field, which keeps its answer.
    fn edit(&mut self, problem: Option<ErrorView>) {
        self.stage = Stage::Editing;
        self.problem = problem;
        if self.facts().is_some_and(|facts| self.form.complete(&facts)) {
            self.form.back();
        }
        self.show();
    }
}

impl Screen for FormScreen {
    fn title(&self) -> Naming {
        self.form.open_title(&self.title).0
    }

    fn start(&mut self) -> Option<Job> {
        // Run as a change, so its progress starts the bottom line while the field waits for it.
        let kind = self.form.kind.models()?;
        Some(Job::new(move |cx| async move {
            harness_models(&cx, kind).await
        }))
    }

    fn keys(&self) -> Vec<KeyHint> {
        match &self.stage {
            Stage::Saving(save) => save.keys(),
            Stage::Editing => self
                .questions
                .current()
                .map_or_else(Vec::new, QuestionView::keys),
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        if let Stage::Saving(save) = &self.stage {
            save.draw(frame, area, styles);
            return;
        }
        // A file the facts cannot be read from shows its problems instead.
        if self.facts().is_none() && self.problem.is_none() {
            frame.render_widget(Span::styled("Loading...", styles.secondary), area);
            return;
        }
        with_lines_above(frame, area, self.problem.as_ref(), styles, |frame, rest| {
            self.questions.draw(frame, rest, styles);
        });
    }

    fn placement(&self) -> Option<&Placement> {
        // The place is held from the first field shown, not from the loading message before it.
        (matches!(self.stage, Stage::Editing) && self.questions.current().is_some())
            .then_some(&self.placement)
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        match &self.stage {
            Stage::Saving(save) => save.height(width, styles),
            Stage::Editing if self.facts().is_none() && self.problem.is_none() => 1,
            Stage::Editing => {
                crate::list::lines_above_height(self.problem.as_ref(), width, styles)
                    + self.questions.height(width, styles)
            }
        }
    }

    fn wheel(&mut self, wheel: Wheel) {
        if let Stage::Saving(save) = &mut self.stage {
            save.wheel(wheel);
            return;
        }
        // An arrow only moves a list's cursor.
        let _ = self.handle(wheel.key());
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        if matches!(self.stage, Stage::Saving(_)) {
            return Click::Missed;
        }
        self.questions
            .click(ratatui::layout::Position::new(column, row))
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if let Stage::Saving(save) = &mut self.stage {
            return match save.handle(key) {
                SaveKey::None => Action::None,
                SaveKey::Back => {
                    self.edit(None);
                    Action::None
                }
                SaveKey::Save(reviewed) => Action::Run(save_job(self.form.changes(), reviewed)),
            };
        }
        let Some(facts) = &self.facts() else {
            return if key.code == ratatui::crossterm::event::KeyCode::Esc {
                Action::Pop
            } else {
                Action::None
            };
        };
        let Some(reply) = self.questions.handle(key) else {
            return Action::None;
        };
        match self.form.answer(facts, reply) {
            Step::Asked => {
                self.show();
                Action::None
            }
            Step::Left | Step::Cancelled => Action::Pop,
            Step::NewTarget(used_for) => {
                // The picker is asked afresh when the walk is left.
                self.show();
                Action::Push(Box::new(NewTargetScreen::from_picker(
                    used_for,
                    self.title().as_str().to_owned(),
                    Rc::clone(&self.saved),
                )))
            }
            // Answers that change nothing have nothing to save, which would still write the file.
            Step::Done if self.form.changes().is_empty() => Action::Pop,
            Step::Done => {
                self.problem = None;
                let save = Save::new();
                self.placement.release();
                self.stage = Stage::Saving(match self.form.kind.note() {
                    Some(note) => save.reaching(note),
                    None => save,
                });
                // The check starts at once.
                Action::Reload
            }
        }
    }

    fn paste(&mut self, text: &str) {
        if matches!(self.stage, Stage::Editing) {
            self.questions.paste(text);
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let value = match output {
            Ok(value) => value,
            Err(error) => {
                // The facts' read: the file cannot be used, and nothing can be asked.
                self.problem = Some(error_view(&error));
                return;
            }
        };
        let value = match value.downcast::<Facts>() {
            // The walk it opened saved its choice: it ends with nothing more to say.
            Ok(_) if self.saved.get() => {
                self.finished = Some(Vec::new());
                return;
            }
            Ok(facts) => {
                if self.problem.is_some() && self.facts.is_none() {
                    self.problem = None;
                }
                let mut facts = *facts;
                if let Some(held) = self.facts.take() {
                    facts.declared = held.declared;
                }
                self.facts = Some(facts);
                self.refresh();
                return;
            }
            Err(value) => value,
        };
        let value = match value.downcast::<ModelListing>() {
            Ok(listing) => {
                self.models = Some(*listing);
                self.refresh();
                return;
            }
            Err(value) => value,
        };
        let value = match value.downcast::<Checked>() {
            Ok(checked) => {
                if let Stage::Saving(save) = &mut self.stage
                    && let Err(lines) = save.checked(*checked)
                {
                    self.edit(Some(lines));
                }
                return;
            }
            Err(value) => value,
        };
        if let Ok(saved) = value.downcast::<Saved>() {
            let Stage::Saving(save) = &mut self.stage else {
                return;
            };
            match save.saved(*saved) {
                Ended::Again => {}
                Ended::Saved(notice) => {
                    self.form.forget_hidden();
                    self.finished = Some(notice);
                }
                Ended::Refused(lines) => {
                    // A typed value is dropped once its save ends, whatever the result.
                    self.form.forget_hidden();
                    self.edit(Some(lines));
                }
            }
        }
    }

    fn reload(&self) -> Option<Job> {
        match &self.stage {
            Stage::Saving(save) if save.checking() => Some(check_job(self.form.changes())),
            Stage::Saving(_) => None,
            Stage::Editing => Some(facts(
                self.facts.as_ref().map(|facts| facts.keychain),
                self.form.kind.fitting(),
                // Read with the first facts only, since reading it builds the agent's package.
                self.form.kind.declared().filter(|_| self.facts.is_none()),
            )),
        }
    }

    fn asking(&self) -> bool {
        matches!(self.stage, Stage::Editing) && self.questions.current().is_some()
    }

    fn not_started(&mut self) {
        if let Stage::Saving(save) = &mut self.stage {
            save.not_started();
        }
    }

    fn typing(&self) -> bool {
        // Every key, Escape included, is the form's or its save screen's.
        true
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.clone()
    }

    fn filter(&self) -> Option<&Typed> {
        match self.stage {
            Stage::Editing => self.questions.current().and_then(QuestionView::filter),
            Stage::Saving(_) => None,
        }
    }

    fn kept(&self) -> Option<&str> {
        match self.stage {
            Stage::Editing => self.questions.current().and_then(QuestionView::kept_filter),
            Stage::Saving(_) => None,
        }
    }
}
