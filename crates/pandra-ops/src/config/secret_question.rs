//! The question of how a secret's value is given (configuration.md, Missing inputs at run time,
//! and Asking for the credential's secret): a saved secret, a typed value, or a source. It asks
//! and returns the choice; the caller reads, stores, and writes what was chosen.

use std::path::Path;
use std::sync::Arc;

use pandra_package::Untrusted;
use pandra_protocol::{ErrorCode, SecretName};
use pandra_secrets::{SecretValue, StoreKind, ValueSource};

use crate::config::absolute_path;
use crate::config::secret::{KEYCHAIN_SERVICE, StoreChoice};
use crate::config::secret_source::source_of;
use crate::prompt::{
    Answer, Choice, Framing, ItemFraming, ItemKind, PartFraming, PromptError, Question,
    SecretAnswer, SecretNames, Selection, TextCheck,
};
use crate::run::secrets::store_word;
use crate::{Context, OpError};

/// The first choice for an optional input, which leaves it out.
pub(crate) const LEAVE_UNSET: &str = "Leave it unset";

/// What the questions of an input are about, which their framing carries for a frontend that
/// draws the part, the item, and the question apart.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct About<'a> {
    /// The part, such as an MCP server.
    pub(crate) part: Option<&'a Arc<PartFraming>>,
    /// What the input is, such as `Slack bot token · required · secret`.
    pub(crate) hint: Option<&'a str>,
    /// What kind of item the input is.
    pub(crate) kind: ItemKind,
}

impl About<'_> {
    /// The framing of `question` about `input`; `None` without a part or an input, for a
    /// question whose message is the question alone.
    pub(crate) fn framing(&self, input: Option<&str>, question: &str) -> Option<Framing> {
        if self.part.is_none() && input.is_none() {
            return None;
        }
        Some(Framing {
            part: self.part.map(Arc::clone),
            item: input.map(|input| ItemFraming {
                kind: self.kind,
                name: Untrusted(input).to_string(),
                key: input.to_owned(),
                hint: self.hint.map(str::to_owned),
            }),
            question: question.to_owned(),
            refused: None,
            allowance: None,
            placeholder: None,
        })
    }

    /// `question` about `input` as it is asked: its message, after `lead`, and its framing.
    pub(crate) fn asked(&self, lead: Option<&str>, input: Option<&str>, question: &str) -> Asking {
        Asking {
            message: question_message(lead, input, question),
            framing: self.framing(input, question),
        }
    }
}

/// A question's message, and its framing when it has one.
#[derive(Debug, Clone)]
pub(crate) struct Asking {
    /// The message the command line shows.
    pub(crate) message: String,
    /// What a frontend draws apart from the message.
    pub(crate) framing: Option<Framing>,
}

impl From<String> for Asking {
    fn from(message: String) -> Self {
        Self {
            message,
            framing: None,
        }
    }
}

impl From<&str> for Asking {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

/// Asks `question`, with `framing` when it has one.
///
/// # Errors
///
/// The prompter's error.
pub(crate) fn ask_question(
    cx: &Context,
    question: &Question,
    framing: Option<&Framing>,
) -> Result<Answer, PromptError> {
    match framing {
        Some(framing) => cx.prompter().ask_framed(question, framing),
        None => cx.prompter().ask(question),
    }
}

/// What the question offers, and how it is worded.
pub(crate) struct SecretQuestion<'a> {
    /// The escaped lines the first question starts with, which the later ones continue under.
    pub(crate) lead: Option<&'a str>,
    /// The input's name, which starts each question.
    pub(crate) input: Option<&'a str>,
    /// What the questions are about.
    pub(crate) about: About<'a>,
    /// The hidden value's question, which says where the value goes.
    pub(crate) value: &'a str,
    /// Whether `Leave it unset` comes first.
    pub(crate) optional: bool,
    /// The logical secrets that `Use a saved secret` offers, with their sources.
    pub(crate) saved: &'a [(SecretName, ValueSource)],
    /// Whether `Type or paste the value` is offered.
    pub(crate) typed: bool,
    /// The secret whose keychain item `pandra/NAME` already holds a value, which a row offers in
    /// place of `Type or paste the value`.
    pub(crate) held: Option<&'a SecretName>,
    /// The name a source is built for.
    pub(crate) proposed: &'a SecretName,
    /// The error of a cancelled question.
    pub(crate) cancelled: fn() -> OpError,
}

/// The way the user chose. No `Debug`: `Typed` holds a credential.
pub(crate) enum SecretChoice<'a> {
    /// Left unset.
    Unset,
    /// A saved secret, not read.
    Saved {
        name: &'a SecretName,
        source: &'a ValueSource,
    },
    /// A value typed at the hidden prompt, not empty.
    Typed(SecretValue),
    /// The value the keychain item of `held` holds, not read.
    Held,
    /// A source, not read.
    Source(ValueSource),
}

/// The ways a secret's value can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Unset,
    Saved,
    Held,
    Typed,
    Source,
}

/// A kind of source a secret's value can come from, as the question of its source lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretSource {
    /// Its row in the list `Where is the value?`.
    pub row: &'static str,
    /// The question that asks for its reference, which names what it is with an example.
    pub question: &'static str,
}

/// The kinds of source the question of a secret's source lists, with what it asks for each, the
/// same on the command line and in the console.
pub const SECRET_SOURCES: [SecretSource; 6] = [
    SecretSource {
        row: "1Password reference",
        question: "1Password reference (e.g. op://vault/item/field)",
    },
    SecretSource {
        row: "Bitwarden item",
        question: "Bitwarden item (e.g. github-token or github-token/password)",
    },
    SecretSource {
        row: "AWS Secrets Manager ARN",
        question: "AWS Secrets Manager ARN (e.g. arn:aws:secretsmanager:us-east-1:123456789012:secret:api-key)",
    },
    SecretSource {
        row: "Command",
        question: "Command that prints the value (e.g. pass show api-key)",
    },
    SecretSource {
        row: "Environment variable",
        question: "Environment variable (e.g. ANTHROPIC_API_KEY)",
    },
    SecretSource {
        row: "File",
        question: "File that holds the value (e.g. ~/.config/acme/token)",
    },
];

/// The places in [`SECRET_SOURCES`] of the kinds whose line has a check of its own.
const AWS: usize = 2;
const COMMAND: usize = 3;
const VARIABLE: usize = 4;
const FILE: usize = 5;

/// Asks how the secret is given, then which saved secret, the hidden value (again while empty),
/// or the source's kind and its line; the value a keychain item holds needs no further question.
/// It reads nothing.
///
/// # Errors
///
/// The question's `cancelled` error when a question is cancelled, and `usage_error` for a
/// source that is not one.
pub(crate) fn ask_secret<'a>(
    cx: &Context,
    question: &SecretQuestion<'a>,
) -> Result<SecretChoice<'a>, OpError> {
    let SecretQuestion {
        lead,
        input,
        about,
        value,
        optional,
        saved,
        typed,
        held,
        proposed: _,
        cancelled,
    } = *question;
    let mut ways: Vec<(How, &str)> = Vec::new();
    if optional {
        ways.push((How::Unset, LEAVE_UNSET));
    }
    if !saved.is_empty() {
        ways.push((How::Saved, "Use a saved secret"));
    }
    let held_row = held.map(|name| {
        format!(
            "Use the value the OS keychain holds ({KEYCHAIN_SERVICE}/{})",
            name.as_str()
        )
    });
    if let Some(row) = &held_row {
        ways.push((How::Held, row));
    } else if typed {
        ways.push((How::Typed, "Type or paste the value"));
    }
    ways.push((How::Source, "Give its source"));
    let rows: Vec<&str> = ways.iter().map(|(_, row)| *row).collect();
    let ask = |question: &str| about.asked(None, input, question);
    let message = about.asked(lead, input, "How do you want to provide it?");
    let how = ways[select_or(cx, message, &rows, 0, cancelled)?].0;
    match how {
        How::Unset => Ok(SecretChoice::Unset),
        How::Held => Ok(SecretChoice::Held),
        How::Saved => {
            let rows: Vec<String> = saved
                .iter()
                .map(|(name, source)| secret_row(name, source))
                .collect();
            let message = ask("Which saved secret?");
            let (name, source) = &saved[select_or(cx, message, &rows, 0, cancelled)?];
            Ok(SecretChoice::Saved { name, source })
        }
        How::Typed => loop {
            let asked = ask(value);
            let answer = match &asked.framing {
                Some(framing) => cx.prompter().ask_secret_framed(&asked.message, framing),
                None => cx.prompter().ask_secret(&asked.message),
            };
            match answer? {
                SecretAnswer::Value(value) if !value.expose().is_empty() => {
                    return Ok(SecretChoice::Typed(value));
                }
                SecretAnswer::Value(_) => {}
                SecretAnswer::Cancelled | SecretAnswer::Back => return Err(cancelled()),
            }
        },
        How::Source => {
            let rows: Vec<&str> = SECRET_SOURCES.iter().map(|source| source.row).collect();
            let message = ask("Where is the value?");
            let kind = select_or(cx, message, &rows, 0, cancelled)?;
            ask_reference(cx, question, kind, None).map(SecretChoice::Source)
        }
    }
}

/// Asks the question for the reference of `source`, which [`ask_secret`] gave and which could not
/// be read, again with `reason` under its field: the answer that gave `source` taken back from the
/// sequence, so the field holds it and going back skips it. It reads nothing.
///
/// # Errors
///
/// As [`ask_secret`].
pub(crate) fn ask_source_again(
    cx: &Context,
    question: &SecretQuestion<'_>,
    source: &ValueSource,
    reason: &str,
) -> Result<ValueSource, OpError> {
    let kind = match source.kind() {
        StoreKind::OnePassword => 0,
        StoreKind::Bitwarden => 1,
        StoreKind::AwsSecretsManager => AWS,
        StoreKind::Command => COMMAND,
        StoreKind::Env => VARIABLE,
        StoreKind::File => FILE,
        StoreKind::Keychain => unreachable!("the question for a source offers no keychain item"),
    };
    cx.prompter().take_back();
    ask_reference(cx, question, kind, Some(reason))
}

/// Asks for the reference of the source of the kind at `kind` in [`SECRET_SOURCES`], with
/// `reason` under its field: in its framing, or before the question in a message asked without
/// one.
fn ask_reference(
    cx: &Context,
    question: &SecretQuestion<'_>,
    kind: usize,
    reason: Option<&str>,
) -> Result<ValueSource, OpError> {
    let check = match kind {
        AWS => TextCheck::AwsSecretArn,
        COMMAND => TextCheck::NotBlank,
        VARIABLE => TextCheck::VariableName,
        _ => TextCheck::NotEmpty,
    };
    let mut asked = question
        .about
        .asked(None, question.input, SECRET_SOURCES[kind].question);
    if let Some(reason) = reason {
        match &mut asked.framing {
            Some(framing) => framing.refused = Some(reason.to_owned()),
            None => asked.message = with_reason(&asked.message, reason),
        }
    }
    let given = text_or(cx, asked, &check, question.cancelled)?;
    source_of(&choice(cx, kind, given)?, question.proposed)
}

/// A question's message: `lead`'s lines, then the question, after `input` and a colon when the
/// question is about an input.
pub(crate) fn question_message(lead: Option<&str>, input: Option<&str>, question: &str) -> String {
    let lead = lead.map_or_default(|lead| format!("{lead}\n"));
    let input = input.map_or_default(|input| format!("{}: ", Untrusted(input)));
    format!("{lead}{input}{question}")
}

/// The question for a new secret's name.
pub(crate) struct NameQuestion<'a> {
    /// The escaped lines the question starts with.
    pub(crate) lead: Option<&'a str>,
    /// The input's name, which starts the question.
    pub(crate) input: Option<&'a str>,
    /// What the question is about.
    pub(crate) about: About<'a>,
    /// Why the name is asked again, on a line before the question.
    pub(crate) reason: Option<&'a str>,
    /// The name an empty line takes.
    pub(crate) default: &'a SecretName,
    /// The names the file and the command's inputs hold.
    pub(crate) names: SecretNames,
    /// The input asking, by its number in `names`.
    pub(crate) own: usize,
    /// The error of a cancelled question.
    pub(crate) cancelled: fn() -> OpError,
}

/// Asks a new secret's name, the default on an empty line, again with the reason before the
/// question while the name is not a secret name or something else holds it, for a prompter that
/// does not check.
///
/// # Errors
///
/// The question's `cancelled` error when it is cancelled.
pub(crate) fn ask_name(cx: &Context, question: &NameQuestion<'_>) -> Result<SecretName, OpError> {
    let lead = match (question.lead, question.reason) {
        (Some(lead), Some(reason)) => Some(format!("{lead}\n{reason}")),
        (lead, reason) => lead.or(reason).map(str::to_owned),
    };
    let asked = question_message(lead.as_deref(), question.input, "Secret name");
    let framing = question.about.framing(question.input, "Secret name");
    let check = TextCheck::SecretName {
        names: question.names.clone(),
        own: question.own,
    };
    let mut message = asked.clone();
    loop {
        let text = Question::Text {
            message,
            default: Some(question.default.as_str().to_owned()),
            initial: String::new(),
            check: check.clone(),
        };
        let answer = ask_question(cx, &text, framing.as_ref())?;
        let Answer::Text(text) = answer else {
            return Err((question.cancelled)());
        };
        let text = if text.is_empty() {
            question.default.as_str()
        } else {
            &text
        };
        match check.check(text) {
            Ok(()) => return Ok(SecretName::try_new(text).expect("the check took a secret name")),
            Err(reason) => message = with_reason(&asked, &reason),
        }
    }
}

/// A saved secret as a row names it: `name (store reference)`, the reference escaped.
pub(crate) fn secret_row(name: &SecretName, source: &ValueSource) -> String {
    format!(
        "{} ({} {})",
        name.as_str(),
        store_word(source.kind()),
        Untrusted(source.reference())
    )
}

/// Asks to choose one of `rows`, each a single cell, with the cursor starting on row `start`;
/// a cancelled question gives `cancelled()`.
pub(crate) fn select_or(
    cx: &Context,
    asked: impl Into<Asking>,
    rows: &[impl AsRef<str>],
    start: usize,
    cancelled: fn() -> OpError,
) -> Result<usize, OpError> {
    select_kept_or(cx, asked, rows, start, 0, cancelled)
}

/// Asks as [`select_or`] does, with the last `kept` rows marked as leading to another question,
/// so a narrowed or filtered list keeps them.
pub(crate) fn select_kept_or(
    cx: &Context,
    asked: impl Into<Asking>,
    rows: &[impl AsRef<str>],
    start: usize,
    kept: usize,
    cancelled: fn() -> OpError,
) -> Result<usize, OpError> {
    let Asking { message, framing } = asked.into();
    let list = Question::Select {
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
        checked: vec![start],
        kept,
    };
    match ask_question(cx, &list, framing.as_ref())? {
        Answer::Selected(indices) => indices
            .first()
            .copied()
            .filter(|index| *index < rows.len())
            .ok_or_else(cancelled),
        _ => Err(cancelled()),
    }
}

/// A line of text that `check` takes, asked again with the reason before its last line while
/// `check` refuses it, for a prompter that does not check; a cancelled question gives
/// `cancelled()`.
pub(crate) fn text_or(
    cx: &Context,
    asked: impl Into<Asking>,
    check: &TextCheck,
    cancelled: fn() -> OpError,
) -> Result<String, OpError> {
    let Asking { message, framing } = asked.into();
    let mut shown = message.clone();
    loop {
        let line = Question::Text {
            message: shown,
            default: None,
            initial: String::new(),
            check: check.clone(),
        };
        let Answer::Text(text) = ask_question(cx, &line, framing.as_ref())? else {
            return Err(cancelled());
        };
        match check.check(&text) {
            Ok(()) => return Ok(text),
            Err(reason) => shown = with_reason(&message, &reason),
        }
    }
}

/// `message` with `reason` on a line of its own before its last line.
pub(crate) fn with_reason(message: &str, reason: &str) -> String {
    match message.rsplit_once('\n') {
        Some((context, question)) => format!("{context}\n{reason}\n{question}"),
        None => format!("{reason}\n{message}"),
    }
}

/// The store choice of the source kind at `kind` in [`SECRET_SOURCES`] for the text `given`.
fn choice(cx: &Context, kind: usize, given: String) -> Result<StoreChoice, OpError> {
    Ok(match kind {
        0 => StoreChoice::OnePassword {
            reference: given,
            account: None,
        },
        1 => StoreChoice::Bitwarden { item: given },
        AWS => {
            TextCheck::AwsSecretArn
                .check(&given)
                .map_err(|reason| OpError::new(ErrorCode::UsageError, reason))?;
            StoreChoice::AwsSecretsManager {
                reference: given,
                json_key: None,
                region: None,
                profile: None,
            }
        }
        COMMAND => StoreChoice::Command { command: given },
        VARIABLE => StoreChoice::Env { var: given },
        _ => StoreChoice::File {
            path: absolute_path(cx, Path::new(&given)),
        },
    })
}
