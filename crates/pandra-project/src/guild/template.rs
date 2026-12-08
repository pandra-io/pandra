//! The templates of a quest's prompts: text in which each `${{ EXPR }}` names the quest's request
//! or a step's output.
//!
//! A template is scanned once, when the guild file is parsed, into literal parts and expressions,
//! so expanding it never scans again: an inserted value that contains `${{` stays as it is.
//! Expressions reach only the values the caller gives for them, the request and the steps'
//! outputs.

use std::fmt::{self, Write as _};
use std::str::FromStr;

use pandra_package::{AgentName, Untrusted};
use serde_json::Value;

/// What opens an expression.
const OPEN: &str = "${{";

/// What closes an expression.
const CLOSE: &str = "}}";

/// The expressions a prompt takes, for the message about one that is not among them.
const EXPRESSIONS: &str =
    "`quest.prompt`, `steps.previous.output`, or `steps.<name>.output`, with optional `.<field>`";

/// A prompt, scanned into literal text and the expressions between it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    /// The parts in text order.
    parts: Vec<Part>,
}

/// One part of a [`Template`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    /// Text sent as it is.
    Literal(String),
    /// An expression replaced by its value.
    Expr(Expr),
}

/// An expression of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// `quest.prompt`: the quest's request.
    QuestPrompt,
    /// `steps.<step>.output`, with the property names of `field` after it.
    Output {
        /// The step whose output it names.
        step: StepRef,
        /// The property names into the output, each into an object; empty for the whole output.
        field: Vec<String>,
    },
}

/// The step an output expression names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepRef {
    /// `steps.previous`: the step that ran before, or the checked step in a check.
    Previous,
    /// `steps.<name>`: the step of that name.
    Named(AgentName),
}

/// A field that an expression or a case of `next` names and the value does not have, or a field of
/// something that is not an object.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{}` names a field that the value does not have", Untrusted(.expression))]
pub struct FieldMissing {
    /// The expression or field path as written, such as `steps.triage.output.size`.
    pub expression: String,
}

impl Template {
    /// Scans `text`, left to right, into literal parts and expressions.
    ///
    /// # Errors
    ///
    /// Returns the reason when a `${{` has no `}}` after it, or when the text between them is not
    /// one of the expressions.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find(OPEN) {
            if open > 0 {
                parts.push(Part::Literal(rest[..open].to_owned()));
            }
            let after = &rest[open + OPEN.len()..];
            let Some(close) = after.find(CLOSE) else {
                return Err(format!("`{OPEN}` has no `{CLOSE}` after it"));
            };
            let written = after[..close].trim_matches(' ');
            let expr = written.parse::<Expr>().map_err(|()| {
                format!(
                    "`{OPEN} {} {CLOSE}` is not an expression; a prompt takes {EXPRESSIONS}",
                    Untrusted(written)
                )
            })?;
            parts.push(Part::Expr(expr));
            rest = &after[close + CLOSE.len()..];
        }
        if !rest.is_empty() {
            parts.push(Part::Literal(rest.to_owned()));
        }
        Ok(Self { parts })
    }

    /// Returns the expressions in text order.
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.parts.iter().filter_map(|part| match part {
            Part::Expr(expr) => Some(expr),
            Part::Literal(_) => None,
        })
    }

    /// The template a step or check without `prompt` has: the previous output as it is.
    #[must_use]
    pub fn previous_output() -> Self {
        Self {
            parts: vec![Part::Expr(Expr::Output {
                step: StepRef::Previous,
                field: Vec::new(),
            })],
        }
    }

    /// Replaces each expression with its value: `value_of` gives the whole value an expression
    /// starts from (the request, or a step's output), and the expression's field is taken from
    /// it. A string is inserted as it is, any other value as one line of compact JSON.
    ///
    /// The text is built up to `max` bytes and no further, so one large value named many times
    /// never takes more than that in memory.
    ///
    /// # Errors
    ///
    /// [`ExpandError::FieldMissing`] naming the first expression whose field the value does not
    /// have, and [`ExpandError::TooLarge`] once the text would pass `max` bytes.
    pub fn expand<'v>(
        &self,
        max: usize,
        value_of: impl Fn(&Expr) -> &'v Value,
    ) -> Result<String, ExpandError> {
        let mut text = Bounded::new(max);
        for part in &self.parts {
            match part {
                Part::Literal(literal) => text.write_str(literal),
                Part::Expr(expr) => {
                    let field = match expr {
                        Expr::QuestPrompt => &[][..],
                        Expr::Output { field, .. } => field,
                    };
                    let value = field_of(value_of(expr), field).map_err(|_| {
                        ExpandError::FieldMissing(FieldMissing {
                            expression: expr.to_string(),
                        })
                    })?;
                    match value {
                        Value::String(string) => text.write_str(string),
                        other => write!(text, "{other}"),
                    }
                }
            }
            .map_err(|fmt::Error| ExpandError::TooLarge)?;
        }
        Ok(text.into_string())
    }
}

/// Why a template could not be expanded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExpandError {
    /// An expression names a field its value does not have.
    #[error(transparent)]
    FieldMissing(#[from] FieldMissing),
    /// The text would pass the most bytes it may have.
    #[error("the message would be larger than allowed")]
    TooLarge,
}

/// A string that refuses to grow past `max` bytes: a write that would pass them fails and adds
/// nothing.
#[derive(Debug)]
pub struct Bounded {
    text: String,
    max: usize,
}

impl Bounded {
    /// An empty string that takes at most `max` bytes.
    pub fn new(max: usize) -> Self {
        Self {
            text: String::new(),
            max,
        }
    }

    /// The text written so far.
    pub fn into_string(self) -> String {
        self.text
    }
}

impl fmt::Write for Bounded {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > self.max - self.text.len() {
            return Err(fmt::Error);
        }
        self.text.push_str(s);
        Ok(())
    }
}

/// Returns the value at `field` inside `value`, each name a property of an object.
///
/// # Errors
///
/// Returns [`FieldMissing`] naming the dotted `field` when a property is missing or a value on
/// the way is not an object.
pub fn field_of<'v>(value: &'v Value, field: &[String]) -> Result<&'v Value, FieldMissing> {
    field.iter().try_fold(value, |value, name| {
        value
            .as_object()
            .and_then(|object| object.get(name))
            .ok_or_else(|| FieldMissing {
                expression: field.join("."),
            })
    })
}

impl FromStr for Expr {
    type Err = ();

    /// Parses an expression exactly as written, without the spaces around it.
    fn from_str(written: &str) -> Result<Self, ()> {
        let mut segments = written.split('.');
        match (segments.next(), segments.next()) {
            (Some("quest"), Some("prompt")) if segments.next().is_none() => Ok(Self::QuestPrompt),
            (Some("steps"), Some(step)) => {
                let step = match step {
                    "previous" => StepRef::Previous,
                    name => StepRef::Named(name.parse().map_err(|_| ())?),
                };
                if segments.next() != Some("output") {
                    return Err(());
                }
                let field = segments
                    .map(|name| is_property(name).then(|| name.to_owned()).ok_or(()))
                    .collect::<Result<_, ()>>()?;
                Ok(Self::Output { step, field })
            }
            _ => Err(()),
        }
    }
}

/// Reports whether `name` is a property name of an expression, `[A-Za-z_][A-Za-z0-9_-]*` as
/// GitHub Actions expressions name properties.
fn is_property(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl fmt::Display for Expr {
    /// Writes the expression as a prompt writes it, without the braces.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QuestPrompt => f.write_str("quest.prompt"),
            Self::Output { step, field } => {
                f.write_str("steps.")?;
                match step {
                    StepRef::Previous => f.write_str("previous")?,
                    StepRef::Named(name) => f.write_str(name.as_str())?,
                }
                f.write_str(".output")?;
                for name in field {
                    write!(f, ".{name}")?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests;
