//! The command line reference in `docs/reference/cli.md`, generated from the clap definition so
//! that it lists exactly the commands and options the binary has.
//!
//! The test fails when the file differs from what the definition produces. To write the file,
//! run it with `PANDRA_UPDATE_REFERENCE=1`:
//!
//! ```text
//! PANDRA_UPDATE_REFERENCE=1 cargo test -p pandra-cli --bin pandra reference
//! ```

use std::fmt::Write as _;
use std::path::Path;
use std::{env, fs};

use clap::{Arg, Command, CommandFactory};

use crate::args::Cli;
use crate::help::{GROUPS, examples};

/// The variable that makes the test write the file instead of comparing it.
const UPDATE_VAR: &str = "PANDRA_UPDATE_REFERENCE";

/// The generated file, relative to this crate's directory.
const REFERENCE_PATH: &str = "../../docs/reference/cli.md";

/// Renders the reference for the whole command tree.
fn render() -> String {
    let mut root = Cli::command().bin_name("pandra");
    root.build();
    let mut out = String::from(
        "# Command line\n\n\
         <!-- Generated from the command definitions by `PANDRA_UPDATE_REFERENCE=1 cargo test -p pandra-cli --bin pandra reference`. Do not edit. -->\n\n",
    );
    if let Some(about) = root.get_about() {
        let _ = writeln!(out, "{}\n", sentence(&about.to_string()));
    }
    commands_by_heading(&mut out, &root);
    let globals: Vec<&Arg> = root
        .get_arguments()
        .filter(|a| a.is_global_set() && !a.is_hide_set())
        .collect();
    if !globals.is_empty() {
        out.push_str("## Global options\n\nThese options work with every command.\n\n");
        options_table(&mut out, &globals);
    }
    for sub in root.get_subcommands().filter(|c| listed(c)) {
        command(&mut out, sub, &["pandra"], 2);
    }
    out
}

/// The top-level commands under the headings `pandra --help` lists them under, each linked to its
/// section.
fn commands_by_heading(out: &mut String, root: &Command) {
    out.push_str("## Commands\n\n");
    for (heading, names) in GROUPS {
        let _ = writeln!(
            out,
            "### {heading}\n\n| Command | Description |\n| --- | --- |"
        );
        for cmd in names
            .iter()
            .filter_map(|name| root.find_subcommand(name))
            .filter(|c| listed(c))
        {
            let name = cmd.get_name();
            let about = cmd.get_about().map_or_default(|a| sentence(&a.to_string()));
            let _ = writeln!(
                out,
                "| [`pandra {name}`](#pandra-{name}) | {} |",
                about.replace('|', "\\|")
            );
        }
        out.push('\n');
    }
}

/// Renders one command and, below it, its subcommands.
fn command(out: &mut String, cmd: &Command, parents: &[&str], level: usize) {
    let mut path: Vec<&str> = parents.to_vec();
    path.push(cmd.get_name());
    let name = path.join(" ");
    let _ = writeln!(out, "{} `{name}`\n", "#".repeat(level));
    if let Some(about) = cmd.get_long_about().or_else(|| cmd.get_about()) {
        let _ = writeln!(out, "{}\n", sentence(&about.to_string()));
    }
    // The aliases `--help` shows after the command's summary.
    let aliases: Vec<String> = cmd
        .get_visible_aliases()
        .map(|alias| {
            format!(
                "`{}`",
                [&path[..path.len() - 1], &[alias]].concat().join(" ")
            )
        })
        .collect();
    if !aliases.is_empty() {
        let label = if aliases.len() == 1 {
            "Alias"
        } else {
            "Aliases"
        };
        let _ = writeln!(out, "{label}: {}.\n", aliases.join(", "));
    }
    let subs: Vec<&Command> = cmd.get_subcommands().filter(|c| listed(c)).collect();
    let usage = cmd
        .clone()
        .bin_name(&name)
        .render_usage()
        .to_string()
        .trim_start_matches("Usage:")
        .trim()
        .to_owned();
    let _ = writeln!(out, "```text\n{usage}\n```\n");
    let key = path[1..].join(" ");
    if let Some(list) = examples(&key) {
        out.push_str("Examples:\n\n```sh\n");
        let blocks: Vec<String> = list
            .iter()
            .map(|(what, example)| format!("# {what}\n{example}\n"))
            .collect();
        let _ = writeln!(out, "{}```\n", blocks.join("\n"));
    }
    let positionals: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|a| a.is_positional() && !a.is_hide_set())
        .collect();
    if !positionals.is_empty() {
        out.push_str("| Argument | Description |\n| --- | --- |\n");
        for arg in positionals {
            let _ = writeln!(out, "| `{}` | {} |", value_name(arg), description(arg));
        }
        out.push('\n');
    }
    let options: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|a| !a.is_positional() && !a.is_global_set() && !a.is_hide_set())
        .filter(|a| a.get_id() != "help")
        .collect();
    if !options.is_empty() {
        options_table(out, &options);
    }
    for sub in subs {
        command(out, sub, &path, (level + 1).min(4));
    }
}

/// Whether a subcommand belongs in the reference: not hidden, and not the `help` subcommand clap
/// adds, which `--help` already covers.
fn listed(cmd: &Command) -> bool {
    !cmd.is_hide_set() && cmd.get_name() != "help"
}

/// A table of options: how each is written, and what it does.
fn options_table(out: &mut String, args: &[&Arg]) {
    out.push_str("| Option | Description |\n| --- | --- |\n");
    for arg in args {
        let _ = writeln!(out, "| {} | {} |", spelling(arg), description(arg));
    }
    out.push('\n');
}

/// How an option is written: `-y`, `--yes`, `--harness NAME`.
fn spelling(arg: &Arg) -> String {
    let mut forms = Vec::new();
    if let Some(short) = arg.get_short() {
        forms.push(format!("-{short}"));
    }
    if let Some(long) = arg.get_long() {
        forms.push(format!("--{long}"));
    }
    let mut text = forms.join(", ");
    if arg.get_action().takes_values() {
        let _ = write!(text, " {}", value_name(arg));
    }
    format!("`{}`", text.replace('|', "\\|"))
}

/// The placeholder of an argument's value, such as `NAME`.
fn value_name(arg: &Arg) -> String {
    arg.get_value_names().map_or_else(
        || arg.get_id().as_str().to_uppercase(),
        |names| {
            names
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        },
    )
}

/// An argument's help, with its possible and default values, ready for a table cell.
fn description(arg: &Arg) -> String {
    let mut text = arg
        .get_long_help()
        .or_else(|| arg.get_help())
        .map_or_default(|h| with_env(&h.to_string()));
    let values: Vec<String> = arg
        .get_possible_values()
        .iter()
        .filter(|v| !v.is_hide_set())
        .map(|v| format!("`{}`", v.get_name()))
        .collect();
    if !values.is_empty() && arg.get_action().takes_values() {
        let _ = write!(text, " One of {}.", values.join(", "));
    }
    let defaults: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|d| format!("`{}`", d.to_string_lossy()))
        .collect();
    if !defaults.is_empty() && arg.get_action().takes_values() {
        let _ = write!(text, " Default: {}.", defaults.join(", "));
    }
    text.trim().replace('|', "\\|").replace('\n', " ")
}

/// Help text whose trailing `[env: A, B]` note becomes a sentence naming the variables.
fn with_env(help: &str) -> String {
    let help = help.trim();
    let Some(start) = help.rfind(" [env: ").filter(|_| help.ends_with(']')) else {
        return sentence(help);
    };
    let vars: Vec<String> = help[start + " [env: ".len()..help.len() - 1]
        .split(", ")
        .map(|v| format!("`{v}`"))
        .collect();
    let noun = if vars.len() == 1 {
        "Environment variable"
    } else {
        "Environment variables"
    };
    format!("{} {noun}: {}.", sentence(&help[..start]), vars.join(", "))
}

/// Help text as a sentence: trimmed, with one final period.
fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() || text.ends_with(['.', ':', ')', ']']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

#[test]
fn reference_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(REFERENCE_PATH);
    let rendered = render();
    if env::var_os(UPDATE_VAR).is_some() {
        fs::write(&path, &rendered).expect("the reference file is writable");
        return;
    }
    let current = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        current == rendered,
        "{} is out of date; run `{UPDATE_VAR}=1 cargo test -p pandra-cli --bin pandra reference`",
        path.display()
    );
}
