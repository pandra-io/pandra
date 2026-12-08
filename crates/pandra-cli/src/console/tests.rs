use std::ffi::OsString;
use std::path::PathBuf;

use pandra_console::HandoffCommand;

use super::{handed_cli, handed_words};

#[test]
fn handed_commands_never_get_yes() {
    let run = HandoffCommand::Run {
        reference: "loaded".to_owned(),
    };
    // A handed run whose package changed after the console's check asks its own approval on the
    // terminal, which `--yes` would answer.
    let rows: [(&str, &[&str], &HandoffCommand); 4] = [
        (
            "--yes",
            &["--yes", "--offline", "--config-file", "F"],
            &HandoffCommand::Edit,
        ),
        (
            "-y",
            &["-y", "--offline", "--config-file", "F"],
            &HandoffCommand::Edit,
        ),
        (
            "-y among short options",
            &["-qy", "--offline", "--config-file", "F"],
            &HandoffCommand::Edit,
        ),
        ("a run", &["-y", "--offline", "--config-file", "F"], &run),
    ];
    for (row, globals, command) in rows {
        let globals: Vec<OsString> = globals.iter().map(OsString::from).collect();
        let (cli, words) = handed_cli(&globals, command).expect("parsed");
        assert!(!cli.yes && !cli.no_interactive, "{row}");
        assert!(cli.offline, "{row}");
        assert_eq!(cli.config_file, Some(PathBuf::from("F")), "{row}");
        assert!(
            words
                .iter()
                .all(|word| word != "-y" && word != "--yes" && word != "-qy"),
            "{row}: {words:?}"
        );
    }
    // An option's value stays as given, even one that looks like a group of short options.
    let globals = ["--config-file", "-", "-y"].map(OsString::from);
    let (cli, words) = handed_cli(&globals, &HandoffCommand::Edit).expect("parsed");
    assert_eq!(cli.config_file, Some(PathBuf::from("-")));
    assert_eq!(words, ["pandra", "--config-file", "-", "config", "edit"]);
    // The group keeps its other flags.
    let (cli, words) = handed_cli(&[OsString::from("-qy")], &HandoffCommand::Edit).expect("parsed");
    assert!(cli.quiet && !cli.yes);
    assert_eq!(words, ["pandra", "-q", "config", "edit"]);
}

#[test]
fn the_console_context_asks_whatever_yes_says() {
    use clap::FromArgMatches as _;
    use pandra_fs::EnvVars;
    use pandra_ops::{Confirmations, Interaction};
    use pandra_test_support::TempDir;

    use crate::args::Cli;

    let home = TempDir::new();
    let matches = crate::help::command()
        .try_get_matches_from(["pandra", "--yes"])
        .expect("parsed");
    let cli = Cli::from_arg_matches(&matches).expect("the command line");
    let env_vars = EnvVars::from_vars([(
        std::ffi::OsString::from("HOME"),
        home.path().as_os_str().to_owned(),
    )]);
    let cx = crate::context::console_context(&cli, env_vars).expect("a context");
    assert_eq!(cx.confirmations(), Confirmations::Ask);
    assert_eq!(cx.interaction(), Interaction::Terminal);
}

#[test]
fn the_shown_words_parse_to_the_consoles_file() {
    use clap::FromArgMatches as _;

    use crate::args::Cli;

    let globals = ["--config-file", "F", "--yes"].map(OsString::from);
    let args = ["config", "setup", "."].map(str::to_owned);
    let words = handed_words(&globals, &args);
    let matches = crate::help::command()
        .try_get_matches_from(&words)
        .expect("the words parse");
    let cli = Cli::from_arg_matches(&matches).expect("the command line");
    assert_eq!(cli.config_file, Some(PathBuf::from("F")));
    assert!(!cli.yes);
    assert_eq!(
        words[words.len() - 3..],
        ["config", "setup", "."].map(OsString::from)
    );
}
