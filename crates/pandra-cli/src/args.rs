//! The command line grammar.

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::sync::Arc;

use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use pandra_fs::{CancelToken, EnvVars};
use pandra_ops::OpError;
use pandra_protocol::{HarnessKind, InteractionMode};

use crate::agent::AgentCommand;
use crate::completion::Shell;
use crate::config::ConfigCommand;
use crate::context::NO_INTERACTIVE;
use crate::distribution::{AuthCommand, PullArgs, PushArgs};
use crate::guild::GuildCommand;
use crate::harness::HarnessCommand;
use crate::logs::LogsArgs;
use crate::policy::PolicyCommand;
use crate::project::{AddArgs, BuildArgs, InitArgs, LockArgs, RemoveArgs};
use crate::quest::QuestCommand;
use crate::render::Format;
use crate::run::{self, HarnessArgs, ResumeArgs, RunArgs};
use crate::schema::SchemaArgs;
use crate::search::SearchArgs;
use crate::serve::ServeCommand;
use crate::session::{ListArgs, SessionCommand};
use crate::signals::SignalMode;
use crate::skill::SkillArgs;
use crate::sync::SyncArgs;
use crate::system::SystemCommand;
use crate::tui_hook::HookEvent;

/// The heading `--help` lists the options of every command under, after a command's own, as uv
/// groups them.
const GLOBAL_OPTIONS: &str = "Global options";

/// Pandra builds and runs AI agents.
// `args_override_self` lets a flag be repeated, as in `pandra --json build --json`, which clap
// otherwise refuses.
#[derive(Debug, Parser)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is a command-line flag that clap sets"
)]
#[expect(
    clippy::doc_markdown,
    reason = "doc comments are the help text, which would show backticks as they are"
)]
#[command(
    name = "pandra",
    disable_version_flag = true,
    args_override_self = true
)]
pub(crate) struct Cli {
    /// Print versioned JSON on stdout.
    #[arg(long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) json: bool,

    /// Never prompt, even on a terminal [env: PANDRA_NO_INTERACTIVE].
    #[arg(long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) no_interactive: bool,

    /// Disable Pandra's own network access; anything missing fails early [env: PANDRA_OFFLINE].
    #[arg(long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) offline: bool,

    /// Answer Pandra's own confirmations with yes.
    #[arg(short = 'y', long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) yes: bool,

    /// Color in human output [env: NO_COLOR, FORCE_COLOR, CLICOLOR_FORCE].
    #[arg(long, value_name = "WHEN", global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) color: Option<ColorChoice>,

    /// No progress lines on stderr [env: PANDRA_NO_PROGRESS].
    #[arg(long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) no_progress: bool,

    /// Only essential output: the answer and errors.
    #[arg(short = 'q', long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) quiet: bool,

    /// More diagnostic output on stderr; repeat for more.
    #[arg(short = 'v', long, action = ArgAction::Count, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) verbose: u8,

    /// Print the version, commit, and target triple.
    #[arg(short = 'V', long = "version", global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) version: bool,

    /// Use this configuration file instead of discovery [env: PANDRA_CONFIG_FILE].
    // The variable is read with the rest of the environment snapshot, not by clap, so that the
    // operations see one source for it.
    #[arg(long, value_name = "FILE", global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) config_file: Option<PathBuf>,

    /// Use no configuration file [env: PANDRA_NO_CONFIG].
    // Read with the snapshot too; a conflict with --config-file is the operation's usage error,
    // which names both sources.
    #[arg(long, global = true, help_heading = GLOBAL_OPTIONS)]
    pub(crate) no_config: bool,

    #[command(subcommand)]
    pub(crate) command: Option<Command>,

    /// Whether this process owns a detached run, started by the command that waits for its
    /// hand-over as `pandra __detach-owner` followed by the command's own arguments.
    #[arg(skip)]
    pub(crate) detach_owner: bool,
}

impl Cli {
    /// Whether a command that may ask asks on the terminal: text output, `--no-interactive` and
    /// `PANDRA_NO_INTERACTIVE` off, and standard input and standard error terminals.
    ///
    /// # Errors
    ///
    /// A usage error when `PANDRA_NO_INTERACTIVE` holds neither a true nor a false value.
    pub(crate) fn asks_on_terminal(&self, env_vars: &EnvVars) -> Result<bool, OpError> {
        let no_interactive = self.no_interactive || env_vars.flag(NO_INTERACTIVE)? == Some(true);
        Ok(self.format() == Format::Text
            && !no_interactive
            && io::stdin().is_terminal()
            && io::stderr().is_terminal())
    }

    /// JSON with `--json`, otherwise text.
    pub(crate) fn format(&self) -> Format {
        if self.json {
            Format::Json
        } else {
            Format::Text
        }
    }

    /// What the signals do for this command: a command that runs a harness, a resumed
    /// conversation included, stops it, and one on the terminal leaves its keys to it; a followed
    /// log ends at the next wait.
    pub(crate) fn signal_mode(&self) -> SignalMode {
        let args = match &self.command {
            // Without a subcommand, `pandra` may open the console.
            None => {
                return SignalMode::Console {
                    current: Arc::default(),
                };
            }
            Some(Command::Logs(args) | Command::Session(SessionCommand::Logs(args)))
                if args.follows() =>
            {
                return SignalMode::Cancel {
                    cancel: CancelToken::new(),
                };
            }
            // A server stops its commands and returns, and a second signal ends it at once.
            Some(Command::Serve(_)) => {
                return SignalMode::Cancel {
                    cancel: CancelToken::new(),
                };
            }
            Some(Command::Run(args) | Command::Session(SessionCommand::Run(args))) => {
                HarnessArgs::Run(args)
            }
            Some(Command::Guild(GuildCommand::Run(args))) => HarnessArgs::Run(&args.run),
            Some(Command::Quest(QuestCommand::Run(args))) => return quest_signals(self, args),
            Some(Command::Quest(QuestCommand::Resume(args))) => return quest_signals(self, args),
            Some(Command::Resume(args) | Command::Session(SessionCommand::Resume(args))) => {
                HarnessArgs::Resume(args)
            }
            _ => return SignalMode::Exit,
        };
        if crate::detach::waits_for_hand_over(self, &args) {
            return SignalMode::Detach;
        }
        if args.shared().dry_run {
            return SignalMode::Cancel {
                cancel: CancelToken::new(),
            };
        }
        // The same choice the command makes when it dispatches: the terminals, the environment,
        // and the arguments do not change in between.
        match run::chosen(self, &EnvVars::from_vars(env::vars_os()), &args).mode {
            InteractionMode::Tui => SignalMode::Tui {
                cancel: CancelToken::new(),
            },
            InteractionMode::Headless | InteractionMode::Acp => SignalMode::run(),
        }
    }
}

/// What the signals do for a quest's command with `args`: every run of a quest is headless, and a
/// command that waits for a detached owner's hand-over leaves them to it.
fn quest_signals(cli: &Cli, args: &impl crate::detach::DetachArgs) -> SignalMode {
    if crate::detach::waits_for_hand_over(cli, args) {
        return SignalMode::Detach;
    }
    SignalMode::run()
}

/// When human output is colored: `auto` colors each stream that is a terminal, unless `TERM` is
/// `dumb`.
// The variants have no doc comments, which clap would show as a long list in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ColorChoice {
    Auto,
    Always,
    Never,
}

/// The commands implemented so far.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Create pandra.toml in the current directory.
    Init(InitArgs),
    /// Build the project in PATH or the current directory into the store or a package file.
    Build(BuildArgs),
    /// Add a skill, an MCP server, or another component to pandra.toml.
    ///
    /// A component is a skill, instructions, the prompt, an MCP server, a plugin, or the
    /// base.
    Add(AddArgs),
    /// Remove a skill, an MCP server, or another component from pandra.toml.
    ///
    /// A component is a skill, instructions, the prompt, an MCP server, a plugin, or the
    /// base.
    #[command(visible_alias = "rm")]
    Remove(RemoveArgs),
    /// List MCP Registry servers whose name contains TERM.
    Search(SearchArgs),
    /// Create or update pandra.lock.
    Lock(LockArgs),
    /// Prepare an agent to run, without running it.
    ///
    /// Fetches its sources and installs the harness and its environment.
    Sync(SyncArgs),
    /// Run an agent (short for `session run`).
    ///
    /// A remote reference other than the installed one is installed first, as `pandra pull` does;
    /// the installed one runs as it is until `pandra pull` fetches it again.
    Run(RunArgs),
    /// Continue a session (short for `session resume`).
    Resume(ResumeArgs),
    /// List sessions (short for `session list`).
    Ps(ListArgs),
    /// Show what a session's agent did (short for `session logs`).
    Logs(LogsArgs),
    /// Manage sessions.
    #[command(subcommand)]
    Session(SessionCommand),
    /// Manage the agents in the store.
    #[command(subcommand)]
    Agent(AgentCommand),
    /// Manage and run the members of the repository's guild.
    #[command(subcommand)]
    Guild(GuildCommand),
    /// Carry out the repository's quests and follow them.
    #[command(subcommand)]
    Quest(QuestCommand),
    /// Serve Pandra to other programs.
    #[command(subcommand)]
    Serve(ServeCommand),
    /// Show and change your own configuration file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Manage harness installations.
    #[command(subcommand)]
    Harness(HarnessCommand),
    /// Show and allow what a session's VM may reach.
    #[command(subcommand)]
    Policy(PolicyCommand),
    /// Fetch a remote agent into the store (short for `agent pull`).
    Pull(PullArgs),
    /// Publish an agent to an OCI registry (short for `agent push`).
    ///
    /// Publishes the project in the current directory, or with --from a package in the store.
    Push(PushArgs),
    /// Manage registry logins.
    #[command(subcommand)]
    Auth(AuthCommand),
    /// Manage Pandra's own data and caches.
    #[command(subcommand)]
    System(SystemCommand),
    /// Print Pandra's JSON Schemas.
    ///
    /// Prints the schema NAME, lists the names without it, or writes every schema into a directory
    /// with --dir.
    Schema(SchemaArgs),
    /// Print Pandra's own skill, or install it for a harness.
    ///
    /// Prints its SKILL.md; with --harness, installs the skill where that harness reads your skills;
    /// with --dir, writes the skill's files into DIR/pandra/.
    Skill(SkillArgs),
    /// Print the version, commit, and target triple.
    Version,
    /// Print a shell completion script.
    Completion {
        /// The shell: bash, zsh, fish, or powershell.
        shell: Shell,
    },
    /// The hook a TUI run's harness runs: reports a conversation to the run's owner, or asks
    /// whether a turn may reach the model.
    #[command(name = "__tui-hook", hide = true)]
    TuiHook {
        /// The harness that runs the hook.
        harness: HarnessKind,
        /// What the harness reports.
        #[arg(value_enum)]
        event: HookEvent,
    },
    /// The answer tool's MCP server, which a run starts for a harness without structured answers
    /// of its own.
    #[command(name = "__answer-tool", hide = true)]
    AnswerTool {
        /// The run's output schema.
        #[arg(long)]
        schema: PathBuf,
        /// The answer file, which each call of the tool replaces.
        #[arg(long)]
        answer: PathBuf,
    },
}

/// Takes the value of `-o` as a file path, refusing `-`: standard output carries results and JSON
/// documents, and a package there would corrupt a terminal or a caller's context.
pub(crate) fn output_file(value: OsString) -> Result<PathBuf, &'static str> {
    if value == "-" {
        Err("standard output is not supported; name a file")
    } else {
        Ok(value.into())
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Cli;

    /// The path of each subcommand under `command` named `name` or `alias`, with whether its help
    /// shows `alias` as an alias, which it then answers to.
    fn named(
        command: &clap::Command,
        path: &str,
        [name, alias]: [&str; 2],
        found: &mut Vec<(String, bool)>,
    ) {
        for sub in command.get_subcommands() {
            let sub_path = format!("{path} {}", sub.get_name());
            if [name, alias].contains(&sub.get_name()) {
                found.push((
                    sub_path.clone(),
                    sub.get_visible_aliases().any(|a| a == alias),
                ));
            }
            named(sub, &sub_path, [name, alias], found);
        }
    }

    #[test]
    fn every_list_answers_to_ls() {
        let mut found = Vec::new();
        named(&Cli::command(), "pandra", ["list", "ls"], &mut found);
        found.sort();

        // Exactly these, each named `list` with the alias: a listing left as `ls` shows here.
        assert_eq!(
            found,
            [
                ("pandra agent list", true),
                ("pandra config mcp list", true),
                ("pandra config secret list", true),
                ("pandra config target list", true),
                ("pandra guild list", true),
                ("pandra harness list", true),
                ("pandra policy list", true),
                ("pandra quest list", true),
                ("pandra session list", true),
            ]
            .map(|(path, alias)| (path.to_owned(), alias))
        );
    }

    #[test]
    fn every_remove_answers_to_rm() {
        let mut found = Vec::new();
        named(&Cli::command(), "pandra", ["remove", "rm"], &mut found);
        found.sort();

        // Exactly these, each named `remove` with the alias: a removal left as `rm` shows here.
        assert_eq!(
            found,
            [
                ("pandra agent remove", true),
                ("pandra config mcp remove", true),
                ("pandra config remove", true),
                ("pandra config secret remove", true),
                ("pandra config target remove", true),
                ("pandra guild remove", true),
                ("pandra harness remove", true),
                ("pandra policy remove", true),
                ("pandra quest remove", true),
                ("pandra remove", true),
                ("pandra session remove", true),
            ]
            .map(|(path, alias)| (path.to_owned(), alias))
        );
    }
}
