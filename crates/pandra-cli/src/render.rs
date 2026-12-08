//! What each command shows: JSON documents and error documents on stdout with `--json`, and
//! otherwise each command's result on its stream, warnings and errors on stderr.
//!
//! Messages and issue messages arrive inert, since operations build them with [`Untrusted`]
//! and [`Escaped`](pandra_package::Escaped); every other value from a project goes through one
//! of them here, or through [`ShellCommand`] for a command's script and the lines it writes,
//! whose quotes and backslashes stay as written.

use std::fmt::{Display, Write as _};
use std::iter;
use std::path::Path;
use std::process::ExitCode;
use std::{env, io};

use icu_properties::CodePointMapData;
use icu_properties::props::EastAsianWidth;
use pandra_ops::{OpError, fields_text, package_title};
use pandra_package::{ShellCommand, ShownCommand, Untrusted};
use pandra_protocol::{
    ErrorDocument, ErrorObject, Issue, IssueCode, LockKind, PackageResult, RemediationStep,
    SCHEMA_VERSION, VersionDocument,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::output;

/// Exit code of a usage error.
const EXIT_USAGE: u8 = 2;

/// `path` as people read it: relative to the current directory when it is inside it, and as it is
/// otherwise, since a path that climbs out with `..` is harder to follow than the full one.
pub(crate) fn user_path(path: &Path) -> &Path {
    let Ok(current) = env::current_dir() else {
        return path;
    };
    match path.strip_prefix(&current) {
        // From the root, every path would lose its leading `/` for nothing.
        _ if current.parent().is_none() => path,
        Ok(rest) if rest.as_os_str().is_empty() => Path::new("."),
        Ok(rest) => rest,
        Err(_) => path,
    }
}

/// Number of hex digits of a digest in the agent listing.
pub(crate) const SHORT_DIGEST_LEN: usize = 12;

/// Number of commit characters in the human version line.
const SHORT_COMMIT_LEN: usize = 12;

/// The escape sequence that starts the bold red of `error`.
const RED: &str = "\u{1b}[1;31m";

/// The escape sequence that starts the bold yellow of `warning`.
const YELLOW: &str = "\u{1b}[1;33m";

/// The escape sequence that ends a color.
const RESET: &str = "\u{1b}[0m";

/// Whether a command prints a JSON document or text for people.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// Text for people.
    Text,
    /// One JSON document on stdout (`--json`).
    Json,
}

pub(crate) use pandra_ops::{Coloring, approved_date};

/// The width of a column of `cells`: the most characters any of them has, 0 for none.
pub(crate) fn column_width<'a>(cells: impl Iterator<Item = &'a str>) -> usize {
    cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
}

/// An aligned key-value section: each row's key is left-aligned to at least `min_width` columns
/// (and at least the widest key plus `gap` spaces), after `indent`.
#[derive(Debug, Default)]
pub(crate) struct KvSection {
    indent: &'static str,
    gap: usize,
    min_width: usize,
    rows: Vec<(String, String)>,
}

impl KvSection {
    /// A section with `indent` before each line and `gap` spaces after the widest key.
    pub(crate) fn new(indent: &'static str, gap: usize) -> Self {
        Self {
            indent,
            gap,
            min_width: 0,
            rows: Vec::new(),
        }
    }

    /// Sets the minimum width of the key column, including the gap after it.
    pub(crate) fn min_width(mut self, width: usize) -> Self {
        self.min_width = width;
        self
    }

    /// Appends one `(key, value)` row.
    pub(crate) fn push(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.rows.push((key.into(), value.into()));
    }

    fn width(&self) -> usize {
        (column_width(self.rows.iter().map(|(key, _)| key.as_str())) + self.gap).max(self.min_width)
    }

    /// Renders each row as `{indent}{key:<width$}{value}`, without trailing newlines.
    pub(crate) fn into_lines(self) -> Vec<String> {
        let width = self.width();
        let indent = self.indent;
        self.rows
            .into_iter()
            .map(|(key, value)| format!("{indent}{key:<width$}{value}"))
            .collect()
    }

    /// Appends each rendered line followed by `\n` to `out`.
    pub(crate) fn write_to(self, out: &mut String) {
        let width = self.width();
        let indent = self.indent;
        for (key, value) in self.rows {
            let _ = writeln!(out, "{indent}{key:<width$}{value}");
        }
    }
}

/// `items` shown one after another with `separator` between them.
pub(crate) fn comma_list(items: impl IntoIterator<Item = impl Display>, separator: &str) -> String {
    let mut text = String::new();
    for (index, item) in items.into_iter().enumerate() {
        if index > 0 {
            text.push_str(separator);
        }
        let _ = write!(text, "{item}");
    }
    text
}

/// `items` with a newline after each.
pub(crate) fn lines(items: impl IntoIterator<Item = String>) -> String {
    let mut text = String::new();
    for item in items {
        text.push_str(&item);
        text.push('\n');
    }
    text
}

/// How a command's output is shown.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Style {
    /// JSON or text.
    pub(crate) format: Format,
    /// Whether only essential output is shown (`--quiet`).
    pub(crate) quiet: bool,
    /// Whether standard error is colored.
    pub(crate) stderr: Coloring,
    /// Whether standard output is colored.
    pub(crate) stdout: Coloring,
    /// The width of standard output in columns when it is a terminal, which tables fit.
    pub(crate) stdout_width: Option<usize>,
}

/// The lines that tell a package was stored under a local name: the name and version, then its
/// digest, the digest the name pointed at before, and the configuration keys and the secret names
/// that now apply to it.
pub(crate) fn stored_text(verb: &str, package: &PackageResult) -> String {
    let name = package
        .local_name
        .as_deref()
        .unwrap_or(package.name.as_str());
    let unchanged = if package.unchanged {
        " (unchanged)"
    } else {
        ""
    };
    let mut rows = vec![("Digest:", package.package_digest.to_string())];
    if let Some(previous) = package.previous_digest {
        let deleted = if package.previous_deleted {
            " (package deleted)"
        } else {
            ""
        };
        rows.push(("Previous:", format!("{previous}{deleted}")));
    }
    if let (Some(previous), Some(local)) = (&package.previous_name, &package.local_name) {
        rows.push((
            "Renamed:",
            format!("{} -> {}", Untrusted(previous), Untrusted(local)),
        ));
    }
    for (label, items) in [
        ("Settings:", &package.settings),
        ("Secrets:", &package.secrets),
    ] {
        if !items.is_empty() {
            rows.push((label, comma_list(items.iter().map(Untrusted), ", ")));
        }
    }
    format!(
        "{verb} {}{unchanged}\n{}\n",
        package_title(name, package.version.as_deref()),
        fields_text(&rows)
    )
}

/// The space between a table's columns.
pub(crate) const COLUMN_GAP: &str = "  ";

/// What a cut cell ends with.
const CUT_MARK: &str = "...";

/// `rows` as left-aligned columns separated by [`COLUMN_GAP`], the last column unpadded, aligned
/// by the width a terminal shows.
pub(crate) fn table<const N: usize>(rows: &[[String; N]]) -> String {
    let widths: [usize; N] = std::array::from_fn(|i| {
        rows.iter()
            .map(|row| display_width(&row[i]))
            .max()
            .unwrap_or(0)
    });
    lines(rows.iter().map(|row| {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                line.push_str(COLUMN_GAP);
            }
            line.push_str(cell);
            if i + 1 < N {
                let pad = widths[i] - display_width(cell);
                let _ = write!(line, "{:pad$}", "");
            }
        }
        line
    }))
}

/// `rows` as a [`table`], fitted to standard output's width first when it is a terminal, with
/// the `cuttable` columns shortened as [`fit_columns`] does; whole on a pipe or in a file, so
/// its cells are escaped with `Escaped`, which never cuts, rather than `Untrusted`.
pub(crate) fn terminal_table<const N: usize>(
    style: Style,
    mut rows: Vec<[String; N]>,
    cuttable: &[usize],
) -> String {
    if let Some(width) = style.stdout_width {
        fit_columns(&mut rows, width, cuttable);
    }
    table(&rows)
}

/// Shortens the `cuttable` columns of `rows`, whose first row holds the headings, until the
/// widest row fits in `room` columns: one column of width at a time from the widest of them,
/// never below its heading, each cut cell ending in [`CUT_MARK`]. Rows that still do not fit once
/// every cuttable column is at its heading's width are left to wrap. Returns the width of each
/// column after the cut.
pub(crate) fn fit_columns<R: AsMut<[String]>>(
    rows: &mut [R],
    room: usize,
    cuttable: &[usize],
) -> Vec<usize> {
    let columns = rows
        .iter_mut()
        .map(|row| row.as_mut().len())
        .max()
        .unwrap_or(0);
    let mut widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter_mut()
                .filter_map(|row| row.as_mut().get(column).map(|cell| display_width(cell)))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let floors: Vec<usize> = (0..columns)
        .map(|column| {
            let heading = rows
                .first_mut()
                .and_then(|row| row.as_mut().get(column).map(|cell| display_width(cell)));
            heading.unwrap_or(0).max(display_width(CUT_MARK))
        })
        .collect();
    let gaps = display_width(COLUMN_GAP) * columns.saturating_sub(1);
    let mut needed = widths.iter().sum::<usize>() + gaps;
    while needed > room {
        let widest = cuttable
            .iter()
            .copied()
            .filter(|&column| column < columns && widths[column] > floors[column])
            .max_by_key(|&column| widths[column]);
        let Some(column) = widest else {
            break;
        };
        widths[column] -= 1;
        needed -= 1;
    }
    for row in rows.iter_mut() {
        for (column, cell) in row.as_mut().iter_mut().enumerate() {
            if display_width(cell) > widths[column] {
                let kept = truncate_to_width(cell, widths[column] - display_width(CUT_MARK));
                *cell = format!("{kept}{CUT_MARK}");
            }
        }
    }
    widths
}

/// A listing's text: with `--quiet` the `ids` on standard output, one per line; with no rows the
/// `empty` line on standard error; otherwise the `headings` over the `rows` as a
/// [`terminal_table`] that shortens the `cuttable` columns. `ids` and `rows` describe the same
/// entries, so the rows are built only for the table.
pub(crate) fn listing<const N: usize>(
    style: Style,
    ids: impl ExactSizeIterator<Item = String>,
    empty: &str,
    headings: [&str; N],
    rows: impl Iterator<Item = [String; N]>,
    cuttable: &[usize],
) -> io::Result<()> {
    if style.quiet {
        return output::stdout_text(&lines(ids));
    }
    if ids.len() == 0 {
        return output::stderr_text(empty);
    }
    let mut table = vec![headings.map(str::to_owned)];
    table.extend(rows);
    output::stdout_text(&terminal_table(style, table, cuttable))
}

/// `count` and `noun`, with an `s` unless the count is one: `1 step`, `2 steps`.
pub(crate) fn plural<N: Copy + Display + PartialEq + From<u8>>(count: N, noun: &str) -> String {
    if count == N::from(1) {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// The lines of `text`, a child's output or the script it ran, each escaped through
/// [`ShellCommand`] so that it cannot act on the terminal but keeps its quotes and backslashes.
pub(crate) fn shell_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| ShellCommand(line).to_string())
        .collect()
}

/// The number of columns `text` takes on a terminal: two for each East Asian wide or fullwidth
/// character and one for every other. Characters that take no column, such as combining marks,
/// count one, so a line is at worst a little shorter than the terminal.
pub(crate) fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// The rows `text` takes on a terminal `width` columns wide that wraps it, at least one: a wide
/// character that does not fit at the end of a row starts the next, as a terminal places it.
pub(crate) fn terminal_rows(text: &str, width: usize) -> usize {
    let mut rows = 1;
    let mut used = 0;
    for c in text.chars() {
        let columns = char_width(c);
        if used + columns > width && used > 0 {
            rows += 1;
            used = 0;
        }
        used += columns;
    }
    rows
}

/// The longest start of `text` that fits in `columns`, cut between characters, so that a wide
/// character is never split.
pub(crate) fn truncate_to_width(text: &str, columns: usize) -> &str {
    let mut used = 0;
    for (index, c) in text.char_indices() {
        used += char_width(c);
        if used > columns {
            return &text[..index];
        }
    }
    text
}

/// The columns `c` takes, as [`display_width`] counts them.
fn char_width(c: char) -> usize {
    match CodePointMapData::<EastAsianWidth>::new().get(c) {
        EastAsianWidth::Wide | EastAsianWidth::Fullwidth => 2,
        _ => 1,
    }
}

/// The value under `key` in `error`'s details, when it is there and reads as a `T`.
pub(crate) fn detail<T: DeserializeOwned>(error: &OpError, key: &str) -> Option<T> {
    error
        .to_error_object()
        .details
        .and_then(|details| details.get(key).cloned())
        .and_then(|value| serde_json::from_value(value).ok())
}

/// What a command did before it failed with `error`: the list under `key` in the error's details.
pub(crate) fn done_before<T: DeserializeOwned>(error: &OpError, key: &str) -> Vec<T> {
    detail(error, key).unwrap_or_default()
}

/// `id` followed by `name` in parentheses, or `id` alone without a name, as a session's or a
/// quest's line names it.
pub(crate) fn titled(id: impl Display, name: Option<impl Display>) -> String {
    match name {
        Some(name) => format!("{id} ({})", Untrusted(name)),
        None => id.to_string(),
    }
}

/// Shows the version.
pub(crate) fn version(format: Format, document: &VersionDocument) -> io::Result<()> {
    match format {
        Format::Json => output::stdout_json(document),
        Format::Text => output::stdout_text(&version_text(document)),
    }
}

/// Shows why a command failed and returns its exit code: with `--json` the error document on
/// stdout, otherwise the error's text on stderr.
pub(crate) fn error(style: Style, error: &OpError) -> io::Result<ExitCode> {
    let object = error.to_error_object();
    match style.format {
        Format::Json => output::stdout_json(&error_document(object))?,
        Format::Text => output::stderr_text(&error_text(&object, style.stderr))?,
    }
    Ok(ExitCode::from(error.exit_code()))
}

/// The error document that shows `error` with `--json`.
pub(crate) fn error_document(error: ErrorObject) -> ErrorDocument {
    ErrorDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        error,
    }
}

/// The paragraphs that follow the issues of an error about a name used twice: why a name is used
/// once, and for a skill, the table that leaves it out.
pub(crate) fn names_text(error: &ErrorObject) -> String {
    let has = |code: IssueCode| error.issues.iter().any(|issue| issue.code == code);
    let mut text = String::new();
    if has(IssueCode::SkillDuplicate) {
        text.push_str(
            "\nAn agent's skill names must be unique, so that the agent runs on harnesses without skill namespaces.\n",
        );
        if let Some(exclude) = error
            .details
            .as_ref()
            .and_then(|details| details.get("exclude"))
        {
            exclusion_text(&mut text, exclude);
        }
    }
    if has(IssueCode::NamespaceDuplicate) {
        text.push_str(
            "\nA namespace belongs to one table, and namespaces that differ only in letter case count as one, because a harness writes a namespace as a directory name.\n",
        );
    }
    text
}

/// The table that leaves the skill out, and the other table that could instead.
fn exclusion_text(text: &mut String, exclude: &serde_json::Value) {
    let field = |value: &'_ serde_json::Value, key: &str| -> Option<String> {
        value.get(key)?.as_str().map(str::to_owned)
    };
    let (Some(owner), Some(table)) = (field(exclude, "owner"), field(exclude, "table")) else {
        return;
    };
    let _ = writeln!(
        text,
        "\nTo leave it out of {}, change that table in pandra.toml to:",
        Untrusted(&owner)
    );
    // The values were escaped for TOML when the table was written; `ShellCommand` keeps that
    // escaping while it escapes what a terminal would act on.
    for line in table.lines() {
        let _ = writeln!(text, "  {}", ShellCommand(line));
    }
    if let Some(other) = exclude.get("other")
        && let (Some(owner), Some(header)) = (field(other, "owner"), field(other, "header"))
    {
        let _ = writeln!(
            text,
            "\nTo leave it out of {} instead, add the same line to {}.",
            Untrusted(&owner),
            ShellCommand(&header)
        );
    }
}

/// A line a command wrote, under its run's label, with its quotes and backslashes as written.
pub(crate) fn command_line(label: Option<&str>, text: &str) -> String {
    labeled(label, &format!("{}\n", ShellCommand(text)))
}

/// `text` with `[label] ` before each of its lines, ending with a newline; `text` itself without
/// a label.
pub(crate) fn labeled(label: Option<&str>, text: &str) -> String {
    let Some(label) = label else {
        return text.to_owned();
    };
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push('[');
        out.push_str(label);
        out.push_str("] ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The lines of a notice, each ended by a line feed.
pub(crate) fn notice(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The text that shows `error` on standard error: the message, each issue on its own line, and
/// the steps that fix it.
pub(crate) fn error_text(error: &ErrorObject, coloring: Coloring) -> String {
    let message = format!("{}: {}\n", paint("error", RED, coloring), error.message);
    // A key that is not its skill's or plugin's name says only the table to write instead, after
    // the issues.
    let renames = error
        .issues
        .iter()
        .filter(|issue| {
            matches!(
                issue.code,
                IssueCode::SkillNameMismatch | IssueCode::PluginNameMismatch
            )
        })
        .filter_map(|issue| issue.details.as_ref()?.get("rename_to")?.as_str())
        // A plugin's header quotes a dotted name for TOML; `ShellCommand` keeps that quoting while it
        // escapes what a terminal would act on.
        .map(|rename_to| format!("\nRename the table to:\n  {}\n", ShellCommand(rename_to)));
    // An issue the message already says, as a single problem's is (after its location), is not
    // repeated. A warning passed on keeps its steps under it, as it shows them on its own.
    let issues = error.issues.iter().map(|issue| {
        if error.message.ends_with(issue.message.as_str()) {
            format!(
                "{}{}",
                identity_lines(issue, "  "),
                warning_steps(issue, "  ")
            )
        } else {
            // Its later lines, such as a command's own output, stay under it.
            format!(
                "  {}\n{}{}",
                issue.message.replace('\n', "\n  "),
                identity_lines(issue, "    "),
                warning_steps(issue, "    ")
            )
        }
    });
    let steps = error.remediation.iter().map(|step| step_text(step, "  "));
    iter::once(message)
        .chain(issues)
        .chain(renames)
        .chain(iter::once(names_text(error)))
        .chain(steps)
        .collect()
}

/// The lines that show the remediation `step` at `indent`: what it does, then the command on its
/// own line below, so it copies as it is. A description that starts with a capital states its own
/// purpose (`To sign in again`); a step with no command is its description alone.
pub(crate) fn step_text(step: &RemediationStep, indent: &str) -> String {
    let Some(command) = &step.command else {
        return format!("{indent}{}\n", step.description);
    };
    let to = if step
        .description
        .starts_with(|c: char| c.is_ascii_uppercase())
    {
        ""
    } else {
        "To "
    };
    format!(
        "{indent}{to}{}:\n{indent}  {}\n",
        step.description,
        ShownCommand(command)
    )
}

/// Shows a usage error found while parsing the command line and returns its exit code: as JSON an
/// error document with clap's first paragraph, otherwise clap's whole text on stderr.
pub(crate) fn usage_error(format: Format, error: &clap::Error) -> io::Result<ExitCode> {
    let rendered = error.to_string();
    match format {
        Format::Json => output::stdout_json(&ErrorDocument::usage(summary(&rendered)))?,
        Format::Text => output::stderr_text(&rendered)?,
    }
    Ok(ExitCode::from(EXIT_USAGE))
}

/// The lines that show a warning on standard error: its message, then its identity lines, then
/// each step of its `details.remediation` on its own lines.
pub(crate) fn warning(issue: &Issue, coloring: Coloring) -> String {
    format!(
        "{}{}{}",
        warning_line(&issue.message, coloring),
        identity_lines(issue, "  "),
        warning_steps(issue, "  ")
    )
}

/// `warning: MESSAGE` and a line feed, `warning` in yellow when coloring is on.
pub(crate) fn warning_line(message: &str, coloring: Coloring) -> String {
    format!("{}: {message}\n", paint("warning", YELLOW, coloring))
}

/// The lines of the steps an issue's `details.remediation` carries, each at `indent`.
fn warning_steps(issue: &Issue, indent: &str) -> String {
    let steps: Vec<RemediationStep> = issue
        .details
        .as_ref()
        .and_then(|details| details.get("remediation"))
        .and_then(|steps| serde_json::from_value(steps.clone()).ok())
        .unwrap_or_default();
    steps.iter().map(|step| step_text(step, indent)).collect()
}

/// The lines an issue's `details.identity` carries, such as an MCP server's rows, each after
/// `indent` and already escaped by the operation.
fn identity_lines(issue: &Issue, indent: &str) -> String {
    issue
        .details
        .as_ref()
        .and_then(|details| details.get("identity"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .fold(String::new(), |mut text, line| {
            let _ = writeln!(text, "{indent}{line}");
            text
        })
}

/// The line that tells that the operation waits for a lock another Pandra holds.
pub(crate) fn lock_wait(lock: LockKind) -> String {
    let what = match lock {
        LockKind::Configuration => "the configuration lock",
        LockKind::Store => "the store lock",
        LockKind::HarnessInstall => "the harness install lock",
        LockKind::VmAssets => "the VM assets lock",
        // A lock the protocol gains before it has words here.
        _ => "a lock",
    };
    format!("waiting for {what} held by another pandra process\n")
}

/// What [`json_or_warnings`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// The JSON document, on standard output: the renderer is done.
    Json,
    /// The warnings, on standard error: the renderer writes its text next.
    Text,
}

/// The opening of a renderer: with `--json` the `document` on standard output, otherwise the
/// `issues` on standard error before the text.
pub(crate) fn json_or_warnings<T: Serialize>(
    style: Style,
    document: &T,
    issues: &[Issue],
) -> io::Result<Shown> {
    if style.format == Format::Json {
        output::stdout_json(document)?;
        return Ok(Shown::Json);
    }
    warnings(style, issues)?;
    Ok(Shown::Text)
}

/// Writes each warning of a document on standard error.
pub(crate) fn warnings(style: Style, issues: &[Issue]) -> io::Result<()> {
    let text: String = issues
        .iter()
        .map(|issue| warning(issue, style.stderr))
        .collect();
    if text.is_empty() {
        Ok(())
    } else {
        output::stderr_text(&text)
    }
}

/// `word` in `color` when coloring is on.
pub(crate) fn paint(word: &str, color: &str, coloring: Coloring) -> String {
    match coloring {
        Coloring::On => format!("{color}{word}{RESET}"),
        Coloring::Off => word.to_owned(),
    }
}

/// The first paragraph of clap's rendered error on one line, without the `error: ` prefix, so that
/// a message such as the list of missing arguments keeps its continuation lines.
fn summary(rendered: &str) -> String {
    let paragraph: Vec<&str> = rendered
        .lines()
        .take_while(|line| !line.trim().is_empty())
        .map(str::trim)
        .collect();
    let line = paragraph.join(" ");
    line.trim_prefix("error: ").to_owned()
}

/// The human form of the version, `pandra 1.2.3 (commit target)`, without the commit when unknown.
fn version_text(document: &VersionDocument) -> String {
    let target = &document.target;
    match &document.commit {
        Some(commit) => {
            let short: String = commit.chars().take(SHORT_COMMIT_LEN).collect();
            format!("pandra {} ({short} {target})\n", document.version)
        }
        None => format!("pandra {} ({target})\n", document.version),
    }
}

#[cfg(test)]
mod tests {

    use pandra_protocol::{ErrorCode, Origin};

    use super::*;

    fn document(commit: Option<&str>) -> VersionDocument {
        VersionDocument {
            schema_version: "1.0".to_owned(),
            version: "1.2.3".to_owned(),
            commit: commit.map(str::to_owned),
            target: "x86_64-unknown-linux-musl".to_owned(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn version_text_shortens_the_commit_to_12_characters() {
        let line = version_text(&document(Some("4b1d0c9e7a2f5b6c8d3e1f0a9b8c7d6e5f4a3b2c")));
        assert_eq!(
            line,
            "pandra 1.2.3 (4b1d0c9e7a2f x86_64-unknown-linux-musl)\n"
        );
    }

    #[test]
    fn version_text_omits_an_unknown_commit() {
        assert_eq!(
            version_text(&document(None)),
            "pandra 1.2.3 (x86_64-unknown-linux-musl)\n"
        );
    }

    #[test]
    fn an_issue_s_later_lines_stay_under_it() {
        let issue = |message: &str| Issue {
            code: IssueCode::SecretUnreadable,
            message: message.to_owned(),
            details: None,
        };
        let error = ErrorObject {
            code: ErrorCode::SecretUnreadable,
            origin: Origin::Pandra,
            message: "2 secrets could not be read".to_owned(),
            issues: vec![
                issue("`cmd` failed (exit 1), so secret \"gh\" could not be read\n  oops"),
                issue("secret \"k\" (file /k): no value there"),
            ],
            details: None,
            remediation: Vec::new(),
        };

        assert_eq!(
            error_text(&error, Coloring::Off),
            "error: 2 secrets could not be read\n  `cmd` failed (exit 1), so secret \"gh\" could not be read\n    oops\n  secret \"k\" (file /k): no value there\n"
        );
    }

    #[test]
    fn a_duplicate_s_tables_reach_the_terminal_escaped() {
        let error = ErrorObject {
            code: ErrorCode::SourceInvalid,
            origin: Origin::Pandra,
            message: "the agent's skills are invalid".to_owned(),
            issues: vec![Issue {
                code: IssueCode::SkillDuplicate,
                message: "skill \"review\" is defined twice".to_owned(),
                details: None,
            }],
            details: Some(serde_json::json!({
                "exclude": {
                    "owner": "c\u{1b}[2J",
                    "table": "[plugins.c]\npath = \"\u{1b}[2J\"",
                    "other": { "owner": "a\u{1b}[2J", "header": "[plugins.a]\u{1b}[2J" },
                }
            })),
            remediation: Vec::new(),
        };

        let text = error_text(&error, Coloring::Off);

        assert!(!text.contains('\u{1b}'), "{text:?}");
        let lines: Vec<&str> = text.lines().collect();
        for expected in [
            r"To leave it out of c\u{1b}[2J, change that table in pandra.toml to:",
            r#"  path = "\u{1b}[2J""#,
            r"To leave it out of a\u{1b}[2J instead, add the same line to [plugins.a]\u{1b}[2J.",
        ] {
            assert!(lines.contains(&expected), "{expected:?} in {text:?}");
        }
    }

    /// Rows under the headings AGENT, REF, DESCRIPTION, READY with one row of the given cells.
    fn listing(agent: &str, description: &str) -> Vec<[String; 4]> {
        vec![
            ["AGENT", "REF", "DESCRIPTION", "READY"].map(str::to_owned),
            [agent, "1.2.0", description, "yes"].map(str::to_owned),
        ]
    }

    /// The display width of each cell of `row`.
    fn cell_widths(row: &[String; 4]) -> [usize; 4] {
        row.each_ref().map(|cell| display_width(cell))
    }

    #[test]
    fn a_table_fits_its_width() {
        let (long, short) = ("d".repeat(70), "a".repeat(40));
        // AGENT and DESCRIPTION may be cut; REF and READY may not.
        let cuttable = [0, 2];

        // The widest cuttable column gives up the columns first: DESCRIPTION here.
        let mut rows = listing(&short, &long);
        fit_columns(&mut rows, 100, &cuttable);
        assert_eq!(cell_widths(&rows[1]), [40, 5, 44, 3], "{:?}", rows[1]);
        assert!(rows[1][2].ends_with(CUT_MARK), "{:?}", rows[1]);
        assert_eq!(rows[1][0], short, "AGENT is whole");

        // ... and AGENT when it is the widest: no fixed order.
        let mut rows = listing(&long, &short);
        fit_columns(&mut rows, 100, &cuttable);
        assert_eq!(cell_widths(&rows[1]), [44, 5, 40, 3], "{:?}", rows[1]);

        // Once they are level, both shrink until the row fits.
        let mut rows = listing(&short, &long);
        fit_columns(&mut rows, 80, &cuttable);
        for line in table(&rows).lines() {
            assert!(display_width(line) <= 80, "{line:?}");
        }
        assert_eq!(cell_widths(&rows[1]), [32, 5, 32, 3], "{:?}", rows[1]);

        // Narrower than the fixed columns: down to the headings, never below, and no panic.
        let mut rows = listing(&short, &long);
        fit_columns(&mut rows, 20, &cuttable);
        assert_eq!(
            cell_widths(&rows[0]),
            [5, 3, 11, 5],
            "the headings are whole"
        );
        assert_eq!(cell_widths(&rows[1]), [5, 5, 11, 3], "{:?}", rows[1]);

        // Rows that fit are left as they are.
        let mut rows = listing(&short, &long);
        fit_columns(&mut rows, 200, &cuttable);
        assert_eq!(rows, listing(&short, &long));
    }

    #[test]
    fn a_wide_character_counts_twice() {
        let rows = vec![
            ["AGENT", "DESCRIPTION", "READY"].map(str::to_owned),
            ["a", "日本語の説明", "yes"].map(str::to_owned),
            ["b", "ascii", "no"].map(str::to_owned),
        ];

        assert_eq!(
            table(&rows),
            "AGENT  DESCRIPTION   READY\na      日本語の説明  yes\nb      ascii         no\n"
        );
    }
}
