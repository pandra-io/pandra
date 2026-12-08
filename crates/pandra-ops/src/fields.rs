//! The text of a result: a short title that names a package, its values below it as aligned
//! `Label:` rows, and the dates, short digests, and heads of a text such text is built of.

use pandra_package::{Digest, Untrusted};
use pandra_protocol::ApprovalDetail;

/// The space between a block's longest label and the values.
const LABEL_GAP: usize = 2;

/// The space before each row of a result's block.
const INDENT: &str = "  ";

/// The rows of one block, each `  Label:  value`, the values aligned at the longest label plus
/// two, joined by newlines with none after the last. The values are written as given, so a
/// caller shows text a package or a server chose through [`Untrusted`] first.
pub fn fields_text(rows: &[(&str, String)]) -> String {
    indented_fields_text(INDENT, rows)
}

/// The rows of [`fields_text`] with `indent` before each instead of two spaces, for fields that
/// stand under no line of their own.
pub fn indented_fields_text(indent: &str, rows: &[(&str, String)]) -> String {
    let width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0)
        + LABEL_GAP;
    fields_in(indent, width, rows)
}

/// The rows of one block with the values starting `width` columns after the two-space indent,
/// for a block that lines up with another one.
pub(crate) fn fields_at(width: usize, rows: &[(&str, String)]) -> String {
    fields_in(INDENT, width, rows)
}

/// The rows of one block, each after `indent`, with the values starting `width` columns after it.
fn fields_in(indent: &str, width: usize, rows: &[(&str, String)]) -> String {
    rows.iter()
        .map(|(label, value)| format!("{indent}{label:<width$}{value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A package as a result's title names it, `name version`, or `name` alone when it has no
/// version, both shown inert.
pub fn package_title(name: &str, version: Option<&str>) -> String {
    match version {
        Some(version) => format!("{} {}", Untrusted(name), Untrusted(version)),
        None => Untrusted(name).to_string(),
    }
}

/// `Reference:` with `reference` shown inert, then `Digest:` with `digest` unless the reference
/// ends with it, since a reference that is the digest names it once.
pub fn reference_rows(reference: &str, digest: &Digest) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Reference:", Untrusted(reference).to_string())];
    if !reference.ends_with(&format!("@{digest}")) {
        rows.push(("Digest:", digest.to_string()));
    }
    rows
}

/// The characters of a timestamp that make its date.
const DATE_LEN: usize = 10;

/// How many lines of a text, such as the instructions or the prompt, `agent inspect` and
/// the console's agent pane show.
const TEXT_HEAD_LINES: usize = 2;

/// How many characters of a line of such a text they show.
const TEXT_LINE_CHARS: usize = 200;

/// The first lines of a text that are not blank, as [`text_head`] cuts them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextHead {
    /// The lines shown, at most two.
    pub lines: Vec<HeadLine>,
    /// How many lines that are not blank follow them.
    pub more_lines: usize,
}

/// A line of a [`TextHead`], trimmed and cut, not escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadLine {
    /// The line, trimmed and cut at 200 characters.
    pub text: String,
    /// How many characters the cut leaves out.
    pub more_chars: usize,
}

/// The first two lines of `text` that are not blank after trimming, each cut at 200 characters,
/// with how many characters and lines are left out: the bound `agent inspect` and the agent
/// pane share, as `ollama show` shows a model's system message. Each escapes what it shows.
pub fn text_head(text: &str) -> TextHead {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let head = lines
        .by_ref()
        .take(TEXT_HEAD_LINES)
        .map(|line| {
            let mut chars = line.chars();
            let text: String = chars.by_ref().take(TEXT_LINE_CHARS).collect();
            HeadLine {
                text,
                more_chars: chars.count(),
            }
        })
        .collect();
    TextHead {
        lines: head,
        more_lines: lines.count(),
    }
}

/// The date `approval` was given, such as `2026-11-02`; empty when it has none.
pub fn approved_date(approval: &ApprovalDetail) -> String {
    approval
        .approved_at
        .map_or_default(|at| at.to_string().chars().take(DATE_LEN).collect())
}

/// The first 12 characters of a commit, as people read them.
pub fn short_commit(revision: &str) -> &str {
    revision.get(..12).unwrap_or(revision)
}
