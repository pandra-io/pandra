//! Questions an operation asks the person at the terminal.
//!
//! An operation asks only when the context's interaction is
//! [`Terminal`](crate::Interaction::Terminal); otherwise it reports what it would have asked as an
//! issue, so that a script or an AI agent learns what to decide.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::sync::Arc;

use pandra_config::HeaderTemplate;
use pandra_harness::managed::release_version;
use pandra_package::{EnvVarName, InputFormat, Untrusted, matches_format};
use pandra_protocol::{SecretName, is_part_name};
use pandra_secrets::SecretValue;
use thiserror::Error;

use crate::config::mcp::allowance::AllowanceView;
use crate::server_block::Row;

pub(crate) mod sequence;

/// Asks the person running Pandra a question and waits for the answer.
pub trait Prompter: Send + Sync + fmt::Debug {
    /// Asks `question`.
    ///
    /// # Errors
    ///
    /// [`PromptError::NotInteractive`] when there is nobody to ask, and [`PromptError::Io`] when
    /// the terminal cannot be read or written.
    fn ask(&self, question: &Question) -> Result<Answer, PromptError>;

    /// Asks for a secret value showing `message`, without echoing what is typed.
    ///
    /// # Errors
    ///
    /// [`PromptError::NotInteractive`] when nobody can be asked without the value being shown,
    /// which is the default; [`PromptError::Io`] when the terminal cannot be read or written.
    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        let _ = message;
        Err(PromptError::NotInteractive)
    }

    /// Asks `question`, which `framing` says what it is about, for a frontend that draws the
    /// part, the item, and the question each in a place of its own; the default asks the
    /// question's message alone.
    ///
    /// # Errors
    ///
    /// As [`Prompter::ask`].
    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        let _ = framing;
        self.ask(question)
    }

    /// Asks for a secret value as [`Prompter::ask_secret`] does, with the framing of
    /// [`Prompter::ask_framed`]; the default shows `message` alone.
    ///
    /// # Errors
    ///
    /// As [`Prompter::ask_secret`].
    fn ask_secret_framed(
        &self,
        message: &str,
        framing: &Framing,
    ) -> Result<SecretAnswer, PromptError> {
        let _ = framing;
        self.ask_secret(message)
    }

    /// Marks the start of questions that the user may go back through, one at a time, until
    /// [`Prompter::end_sequence`]: a prompter that lets the user go back answers
    /// [`Answer::Back`] or [`SecretAnswer::Back`] only between the two.
    fn begin_sequence(&self) {}

    /// Marks the end of the questions [`Prompter::begin_sequence`] started.
    fn end_sequence(&self) {}

    /// Takes back the last answer of a sequence, which the operation refused after it was given,
    /// so that going back skips it and the next question asked starts from it: a prompter that
    /// keeps what each answer left on the screen drops that answer's; outside a sequence it does
    /// nothing.
    fn take_back(&self) {}
}

/// What a question is about, beside the text its message holds: the part, such as an MCP server,
/// the item, such as an input, and the question alone. Every string is escaped as the message
/// escapes it, and none holds a value an input was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Framing {
    /// The part the questions are about, shared by every question about it.
    pub part: Option<Arc<PartFraming>>,
    /// The item the question is about.
    pub item: Option<ItemFraming>,
    /// The question alone, such as `Where is the value?`.
    pub question: String,
    /// What a server would receive, which `Allow it?` asks about; `None` for any other question.
    pub allowance: Option<AllowanceView>,
    /// Why the answer given to this question before was refused, which a frontend shows under
    /// its field, as a check's reason; the message does not hold it.
    pub refused: Option<String>,
    /// What an empty answer to a text field means, which a frontend shows in the empty field,
    /// such as `keep it`; `None` when an empty answer leaves the value unset.
    pub placeholder: Option<String>,
}

/// The part a question is about, such as the MCP server `slack`, and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartFraming {
    /// What the part is, such as `MCP server` or `Login`.
    pub label: String,
    /// The part's name, escaped.
    pub name: String,
    /// The part's place among the parts its sequence asks about, 1-based, and their count;
    /// `None` when the sequence asks about one part.
    pub of: Option<(usize, usize)>,
    /// What a frontend shows after the name, escaped, such as a server's identity and its URL.
    pub details: Vec<String>,
    /// The part's rows, each a label and its items, which the command line's message shows.
    pub rows: Vec<Row>,
    /// The MCP server the part is about, by its exact name, unescaped and uncut, which a frontend
    /// compares and never draws, since the heading's escaped name can be cut; `None` for a part
    /// that is not a server.
    pub server: Option<String>,
}

/// What kind of item a question is about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ItemKind {
    /// An MCP server's input.
    #[default]
    Input,
    /// An agent's variable.
    Variable,
}

impl ItemKind {
    /// The word a frontend labels the item with.
    pub fn label(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::Variable => "Variable",
        }
    }
}

/// The item a question is about, such as an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemFraming {
    /// What kind of item it is.
    pub kind: ItemKind,
    /// The item's name, escaped.
    pub name: String,
    /// The item's exact name, unescaped and uncut, which a frontend compares and never draws.
    pub key: String,
    /// What the item is, such as `Slack bot token · required · secret`.
    pub hint: Option<String>,
}

/// The answer to [`Prompter::ask_secret`].
#[derive(Debug)]
pub enum SecretAnswer {
    /// The value typed.
    Value(SecretValue),
    /// The person cancelled the question.
    Cancelled,
    /// The person went back from this question to the one before it.
    Back,
}

/// A question for the person running Pandra.
///
/// Messages and cells can hold names from projects and packages, so a prompter shows them through
/// [`Untrusted`](pandra_package::Untrusted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// A yes or no question.
    Confirm {
        /// The question, which may have several lines.
        message: String,
        /// The answer an empty line gives.
        default: ConfirmDefault,
    },
    /// A line of text, shown as it is typed.
    Text {
        /// What to type, which may have several lines.
        message: String,
        /// What an empty line answers.
        default: Option<String>,
        /// The text the line starts with.
        initial: String,
        /// What the answer must be; a prompter that checks refuses another answer in place.
        check: TextCheck,
    },
    /// A choice from a table of rows.
    Select {
        /// What to choose.
        message: String,
        /// The column headings.
        header: Vec<String>,
        /// The rows to choose from, in the order shown.
        choices: Vec<Choice>,
        /// How many rows may be chosen.
        selection: Selection,
        /// The columns of free text, such as a name or a path, that a terminal too narrow for
        /// the rows shortens, by their index.
        cuttable: Vec<usize>,
        /// The rows a [`Selection::Many`] list starts with checked, by their index; for
        /// [`Selection::One`], the first is the row the cursor starts on.
        checked: Vec<usize>,
        /// How many of the last choices lead to another question, such as `+ New target`; a
        /// narrowed or filtered list keeps them whatever is typed.
        kept: usize,
    },
}

/// The answer an empty line gives to a [`Question::Confirm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmDefault {
    /// No: for a question whose yes changes what a run sends or allows.
    No,
    /// Yes: for a question that confirms what the command itself names.
    Yes,
}

/// One row of a [`Question::Select`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The row's cells, one for each heading.
    pub cells: Vec<String>,
}

/// How many rows a [`Question::Select`] takes, and how they are found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// Exactly one.
    One,
    /// Exactly one, from rows that typing narrows to those holding every word typed: for a long
    /// list of search matches.
    Narrowed,
    /// Any number, none included.
    Many,
}

/// The answer to a [`Question`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Yes to a [`Question::Confirm`].
    Yes,
    /// No to a [`Question::Confirm`].
    No,
    /// The indices into [`Question::Select`]'s choices that were chosen, in order.
    Selected(Vec<usize>),
    /// The line typed for a [`Question::Text`], without its line ending.
    Text(String),
    /// The person cancelled the question.
    Cancelled,
    /// The person went back from this question to the one before it.
    Back,
}

/// What the answer to a [`Question::Text`] must be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextCheck {
    /// Any text, an empty line included.
    Any,
    /// Any text but an empty line.
    NotEmpty,
    /// Text with something other than spaces, such as a command to run.
    NotBlank,
    /// A header template, with one `{}` for the value.
    HeaderTemplate,
    /// The ARN of an AWS Secrets Manager secret.
    AwsSecretArn,
    /// An environment variable's name.
    VariableName,
    /// A number as JSON writes it, the value of a `number` input.
    Number,
    /// An exact version of a harness release, such as `2.1.317`.
    ReleaseVersion,
    /// The name of a new target: a part name the file does not define.
    TargetName {
        /// The targets the file defines.
        taken: Arc<BTreeSet<String>>,
    },
    /// An empty line, which unsets the value, or text the check it wraps accepts.
    EmptyOr(Box<TextCheck>),
    /// The name of a new logical secret: a secret name that neither the file nor another input
    /// of the command holds.
    SecretName {
        /// The names the file and the command's inputs hold.
        names: SecretNames,
        /// The input asking, whose own names are free to it.
        own: usize,
    },
}

impl TextCheck {
    /// Checks `text`.
    ///
    /// # Errors
    ///
    /// Why `text` is refused, as a sentence for the person who typed it.
    pub fn check(&self, text: &str) -> Result<(), String> {
        match self {
            Self::NotEmpty if text.is_empty() => Err("a value is needed".to_owned()),
            Self::NotBlank if text.trim().is_empty() => Err("a value is needed".to_owned()),
            Self::Any | Self::NotEmpty | Self::NotBlank => Ok(()),
            Self::EmptyOr(_) if text.is_empty() => Ok(()),
            Self::EmptyOr(check) => check.check(text),
            Self::HeaderTemplate => HeaderTemplate::try_new(text)
                .map(drop)
                .map_err(str::to_owned),
            Self::AwsSecretArn if text.starts_with("arn:aws:secretsmanager:") => Ok(()),
            Self::AwsSecretArn => Err(format!(
                "\"{}\" is not an AWS Secrets Manager ARN (arn:aws:secretsmanager:...)",
                Untrusted(text)
            )),
            Self::VariableName if text.parse::<EnvVarName>().is_ok() => Ok(()),
            Self::VariableName => Err(format!(
                "\"{}\" is not a variable name: use letters, digits, and _, not starting with a digit",
                Untrusted(text)
            )),
            Self::Number if matches_format(InputFormat::Number, text) => Ok(()),
            Self::Number => Err("a number".to_owned()),
            Self::ReleaseVersion => release_version(text)
                .map(drop)
                .map_err(|error| error.to_string()),
            Self::TargetName { taken } => {
                if !is_part_name(text) {
                    Err(format!(
                        "\"{}\" is not a target name: use 1 to 64 characters a-z, 0-9, and -, starting with a letter or digit",
                        Untrusted(text)
                    ))
                } else if taken.contains(text) {
                    Err(format!("the file already defines target {text}"))
                } else {
                    Ok(())
                }
            }
            Self::SecretName { names, own } => {
                let name = SecretName::try_new(text).map_err(|error| error.to_string())?;
                match names.holder(&name) {
                    Some(NameHolder::File) => {
                        Err(format!("the file already defines secret {}", name.as_str()))
                    }
                    Some(NameHolder::Input(input)) if input != own => Err(format!(
                        "another input of this command uses secret {}",
                        name.as_str()
                    )),
                    _ => Ok(()),
                }
            }
        }
    }
}

/// The names of logical secrets a command's name questions check: those the file defines and
/// those the command's inputs propose or were given. A question holds a clone, which shares the
/// names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretNames(Arc<BTreeMap<SecretName, NameHolder>>);

/// What holds a name of [`SecretNames`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameHolder {
    /// The file defines it.
    File,
    /// The input numbered so in the command holds it.
    Input(usize),
}

impl SecretNames {
    /// The names `file` defines.
    pub fn new(file: impl IntoIterator<Item = SecretName>) -> Self {
        Self(Arc::new(
            file.into_iter()
                .map(|name| (name, NameHolder::File))
                .collect(),
        ))
    }

    /// Adds `name` for `input`, unless something holds it already. It copies the names only while
    /// a question still shares them.
    pub fn hold(&mut self, name: SecretName, input: usize) {
        Arc::make_mut(&mut self.0)
            .entry(name)
            .or_insert(NameHolder::Input(input));
    }

    /// What holds `name`, if anything does.
    #[must_use]
    pub fn holder(&self, name: &SecretName) -> Option<&NameHolder> {
        self.0.get(name)
    }
}

/// A question could not be asked.
#[derive(Debug, Error)]
pub enum PromptError {
    /// There is no terminal to ask on.
    #[error("cannot ask a question without an interactive terminal")]
    NotInteractive,
    /// The terminal could not be read, written, or put in the mode the question needs.
    #[error("cannot ask a question on the terminal")]
    Io {
        /// What failed.
        #[from]
        source: io::Error,
    },
}

/// The prompter of a context that was given none: nobody is there to answer.
#[derive(Debug)]
pub(crate) struct NoPrompter;

impl Prompter for NoPrompter {
    fn ask(&self, _question: &Question) -> Result<Answer, PromptError> {
        Err(PromptError::NotInteractive)
    }
}

#[cfg(test)]
mod tests;
