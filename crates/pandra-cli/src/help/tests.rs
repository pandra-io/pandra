use std::collections::BTreeSet;

use clap::error::ErrorKind;
use clap::{Command, CommandFactory, Parser};

use super::examples::{SHORT_FORMS, all_examples};
use super::{GROUPS, command, examples};
use crate::args::Cli;

/// The words a shell makes of `line`: split at spaces, with single and double quotes removed.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (Some(q), _) if c == q => quote = None,
            (None, ' ') => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            _ => {
                word.push(c);
                started = true;
            }
        }
    }
    assert!(quote.is_none(), "unclosed quote in {line}");
    if started {
        words.push(word);
    }
    words
}

/// The path below `pandra` of every acting command: a visible command without subcommands.
fn acting(command: &Command, path: &str, found: &mut Vec<String>) {
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let sub_path = format!("{path} {}", sub.get_name()).trim().to_owned();
        if sub.get_subcommands().next().is_none() {
            found.push(sub_path);
        } else {
            acting(sub, &sub_path, found);
        }
    }
}

/// The help `pandra ARGS` prints, without styles.
fn help(args: &[&str]) -> String {
    let err = command()
        .try_get_matches_from(std::iter::once("pandra").chain(args.iter().copied()))
        .expect_err("help ends the parse");
    assert_eq!(err.kind(), ErrorKind::DisplayHelp, "{err}");
    err.to_string()
}

#[test]
fn every_top_level_command_has_one_heading() {
    let mut cli = Cli::command();
    // Building adds clap's `help` subcommand.
    cli.build();
    let commands: BTreeSet<&str> = cli
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .map(Command::get_name)
        .collect();
    let listed: Vec<&str> = GROUPS
        .iter()
        .flat_map(|(_, names)| names.iter().copied())
        .collect();
    let unique: BTreeSet<&str> = listed.iter().copied().collect();
    assert_eq!(
        unique.len(),
        listed.len(),
        "a command is listed twice: {listed:?}"
    );
    assert_eq!(unique, commands);
}

#[test]
fn every_acting_command_has_examples() {
    let mut paths = Vec::new();
    acting(&Cli::command(), "", &mut paths);
    for path in &paths {
        let count = examples(path).map_or(0, <[_]>::len);
        assert!(
            (1..=5).contains(&count),
            "`pandra {path}` has {count} examples"
        );
    }
    for (long, short) in SHORT_FORMS {
        assert!(
            paths.iter().any(|p| p == long),
            "{long} names no acting command"
        );
        assert!(
            paths.iter().any(|p| p == short),
            "{short} names no acting command"
        );
    }
}

#[test]
fn every_example_parses_as_its_command() {
    for (key, list) in all_examples() {
        for (what, example) in *list {
            assert!(!what.is_empty() && !what.ends_with('.'), "{key}: {what:?}");
            let words = words(example);
            let matches = Cli::command()
                .try_get_matches_from(&words)
                .unwrap_or_else(|err| panic!("{example}: {err}"));
            let mut path = Vec::new();
            let mut current = &matches;
            while let Some((name, sub)) = current.subcommand() {
                path.push(name);
                current = sub;
            }
            assert_eq!(path.join(" "), *key, "{example}");
            Cli::try_parse_from(&words).unwrap_or_else(|err| panic!("{example}: {err}"));
        }
    }
}

#[test]
fn top_level_help_lists_commands_under_headings() {
    let text = help(&["-h"]);
    assert!(!text.contains("Commands:"), "{text}");
    let mut cli = Cli::command();
    let usage = cli.render_usage().to_string();
    assert!(
        text.contains(&format!("\n{usage}\n\nBuild an agent:\n  init ")),
        "{text}"
    );
    let positions: Vec<usize> = GROUPS
        .iter()
        .map(|(heading, _)| text.find(&format!("\n{heading}:\n")).expect(heading))
        .collect();
    assert!(positions.is_sorted(), "{text}");
    assert!(
        text.contains("\nRun agents:\n  run         Run an agent (short for `session run`)\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "\n  guild       Manage and run the members of the repository's guild\n  \
             quest       Carry out the repository's quests and follow them\n  \
             serve       Serve Pandra to other programs\n\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("\n  help        Print this message"),
        "{text}"
    );
    // A visible alias follows the summary, as clap shows it in a noun's list.
    assert!(
        text.contains(
            "\n  remove      Remove a skill, an MCP server, or another component from pandra.toml [alias: rm]\n"
        ),
        "{text}"
    );
    assert!(text.contains("\n\nOptions:\n  -h, --help"), "{text}");
    assert_eq!(text, help(&["--help"]));
    assert_eq!(text, help(&["help"]));
}

#[test]
fn acting_commands_show_examples_after_the_usage() {
    let text = help(&["add", "-h"]);
    let expected = "Usage: pandra add [OPTIONS] [SOURCE]\n\n\
        Examples:\n  \
        # Add a skill from a local directory\n  \
        pandra add ./skills/review\n\n  \
        # Add one skill of a repository, pinned to a tag\n";
    assert!(text.contains(expected), "{text}");
    let examples = text.find("Examples:").expect("examples");
    let arguments = text.find("\nArguments:").expect("arguments");
    assert!(examples < arguments, "{text}");
    assert!(
        text.contains("--base ghcr.io/acme/reviewer:1.2.0\n\nArguments:\n"),
        "{text}"
    );
    assert!(help(&["session", "run", "--help"]).contains("\n  pandra run . --headless --prompt"));
    assert!(
        help(&["config", "target", "set", "-h"])
            .contains("\nExamples:\n  # Create a target for Claude Code\n")
    );
}

#[test]
fn group_commands_show_no_examples() {
    for args in [&["session", "-h"][..], &["config", "target", "-h"]] {
        let text = help(args);
        assert!(!text.contains("Examples:"), "{text}");
        assert!(text.contains("\nCommands:\n"), "{text}");
    }
}

#[test]
fn hidden_commands_still_parse_and_are_suggested() {
    let err = command()
        .try_get_matches_from(["pandra", "bild"])
        .expect_err("no such command");
    assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
    assert!(err.to_string().contains("'build'"), "{err}");
    let matches = command()
        .try_get_matches_from(["pandra", "version"])
        .expect("parses");
    assert_eq!(matches.subcommand_name(), Some("version"));
}
