//! What the help adds to clap's: the top-level commands under headings, and each acting
//! command's examples right after its usage line.
//!
//! Clap has neither command groups nor an examples field, so both are rendered from the command
//! definitions into text that clap's help template places. The command `main` parses with hides
//! the top-level subcommands from clap's own `Commands:` list, which clap then leaves out, and
//! puts the grouped list in its place: hidden subcommands still parse and are still suggested for
//! a mistyped name. Completion and the reference read the unmodified definition.

mod examples;

use std::fmt::Write as _;

use clap::builder::{StyledStr, Styles};
use clap::{Command, CommandFactory};

use crate::args::Cli;

pub(crate) use examples::examples;

/// The headings `pandra --help` lists the top-level commands under, each with its commands in the
/// order they are listed.
pub(crate) const GROUPS: &[(&str, &[&str])] = &[
    (
        "Build an agent",
        &["init", "add", "remove", "search", "lock", "build", "push"],
    ),
    (
        "Run agents",
        &[
            "run", "resume", "ps", "logs", "pull", "sync", "guild", "quest", "serve",
        ],
    ),
    (
        "Manage",
        &[
            "session", "policy", "agent", "config", "harness", "auth", "system",
        ],
    ),
    (
        "Other",
        &["schema", "skill", "version", "completion", "help"],
    ),
];

/// The top-level help: clap's own, with the grouped list (`{before-help}`) where clap would list
/// `Commands:`.
const ROOT_TEMPLATE: &str = "\
{about-with-newline}
{usage-heading} {usage}

{before-help}{all-args}";

/// An acting command's help: clap's own, with the examples (`{after-help}`, which starts with a
/// blank line) right after the usage line.
const EXAMPLES_TEMPLATE: &str = "\
{about-with-newline}
{usage-heading} {usage}{after-help}

{all-args}";

/// The width clap puts between a name and its summary.
const GAP: usize = 2;

/// The command line grammar with the help's headings and examples.
pub(crate) fn command() -> Command {
    let mut command = Cli::command();
    // Rendering the usage builds the top level, which adds clap's `help` subcommand to it, and
    // reads the usage while the subcommands are still visible: hidden, clap would leave out
    // `[COMMAND]`.
    let usage = usage(&mut command);
    let list = grouped_list(&command);
    let styles = command.get_styles().clone();
    with_examples(command, "", &styles)
        .mut_subcommands(|sub| sub.hide(true))
        .override_usage(usage)
        .before_help(list)
        .help_template(ROOT_TEMPLATE)
}

/// The usage line of `command`, without its `Usage:` heading.
fn usage(command: &mut Command) -> StyledStr {
    let rendered = command.render_usage().to_string();
    let usage = rendered.strip_prefix("Usage: ").unwrap_or(&rendered);
    StyledStr::from(usage.to_owned())
}

/// The top-level commands under their headings, aligned as clap aligns its own list.
fn grouped_list(command: &Command) -> StyledStr {
    let styles = command.get_styles();
    let (header, literal) = (styles.get_header(), styles.get_literal());
    let width = GROUPS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|name| name.len())
        .max()
        .unwrap_or_default();
    let mut out = StyledStr::new();
    for (i, (heading, names)) in GROUPS.iter().enumerate() {
        let gap = if i == 0 { "" } else { "\n\n" };
        let _ = write!(out, "{gap}{header}{heading}:{header:#}");
        for name in *names {
            let sub = command.find_subcommand(name);
            let about = sub
                .and_then(Command::get_about)
                .map_or_default(ToString::to_string);
            let pad = width - name.len() + GAP;
            let _ = write!(out, "\n  {literal}{name}{literal:#}{:pad$}{about}", "");
            if let Some(sub) = sub {
                aliases(&mut out, styles, sub);
            }
        }
    }
    out
}

/// ` [alias: rm]` after a summary, as clap writes a subcommand's visible aliases in its own list.
fn aliases(out: &mut StyledStr, styles: &Styles, command: &Command) {
    let (context, value) = (styles.get_context(), styles.get_context_value());
    let names: Vec<String> = command
        .get_visible_aliases()
        .map(|alias| format!("{value}{alias}{value:#}"))
        .collect();
    if names.is_empty() {
        return;
    }
    let plural = if names.len() == 1 { "" } else { "es" };
    let names = names.join(&format!("{context}, {context:#}"));
    let _ = write!(
        out,
        " {context}[alias{plural}: {context:#}{names}{context}]{context:#}"
    );
}

/// `command` and its subcommands, each acting one with its examples after its usage line.
/// `path` is the command's path below `pandra`, such as `config target`.
fn with_examples(command: Command, path: &str, styles: &Styles) -> Command {
    let command = match examples(path) {
        Some(list) => command
            .after_help(examples_text(styles, list))
            .help_template(EXAMPLES_TEMPLATE),
        None => command,
    };
    command.mut_subcommands(|sub| {
        let sub_path = if path.is_empty() {
            sub.get_name().to_owned()
        } else {
            format!("{path} {}", sub.get_name())
        };
        with_examples(sub, &sub_path, styles)
    })
}

/// The `Examples:` section: each example a `# ` comment and the command, indented, separated by
/// a blank line.
fn examples_text(styles: &Styles, list: &[(&str, &str)]) -> StyledStr {
    let header = styles.get_header();
    let mut out = StyledStr::new();
    let _ = write!(out, "{header}Examples:{header:#}");
    for (i, (what, example)) in list.iter().enumerate() {
        let gap = if i == 0 { "\n" } else { "\n\n" };
        let _ = write!(out, "{gap}  # {what}\n  {example}");
    }
    out
}

#[cfg(test)]
mod tests;
