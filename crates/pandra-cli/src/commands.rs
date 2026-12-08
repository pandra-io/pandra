//! The dispatcher: runs the command the command line names, through its family's module or
//! through [`execute`](crate::execute), which builds the context, runs the operation, and shows the
//! result or the error.

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use clap::CommandFactory;
use clap::error::ErrorKind;
use pandra_fs::NetworkMode;
use pandra_ops::{InitRequest, McpSearchRequest, pandra_words};
use pandra_protocol::{SCHEMA_VERSION, VersionDocument};
use tokio::runtime::Runtime;

use crate::agent::agent;
use crate::args::{Cli, Command};
use crate::config::config;
use crate::execute::{execute, execute_ending};
use crate::progress::Outcome;
use crate::project::{add_hook_request, add_request, build_request, lock_request, remove_request};
use crate::render;
use crate::run::{resume_agent, run_agent};
use crate::schema::schema;
use crate::serve::ServeCommand;
use crate::session::session_ls;
use crate::signals::SignalMode;
use crate::skill::skill;

/// Runs the command `cli` names on `runtime` and returns the process's exit code. A run takes its
/// cancellation from the signal watcher's `signals`. `raw` is the command line `cli` was parsed
/// from, the program first, whose global options the console hands on to the commands it runs.
///
/// # Errors
///
/// When the result or the error cannot be written.
pub(crate) fn run(
    cli: &Cli,
    raw: &[OsString],
    runtime: &Runtime,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    if let Some(code) = crate::guest::refuse_in_guest(cli) {
        return code;
    }
    match &cli.command {
        _ if cli.version => version(cli),
        Some(Command::Version) => version(cli),
        Some(Command::Schema(args)) => schema(cli, args),
        Some(Command::Skill(args)) => skill(cli, args),
        Some(Command::System(command)) => crate::system::system(cli, runtime, command),
        Some(Command::Completion { shell }) => crate::completion::completion(*shell),
        Some(Command::TuiHook { event, .. }) => Ok(crate::tui_hook::tui_hook(runtime, *event)),
        Some(Command::AnswerTool { schema, answer }) => {
            Ok(crate::answer_tool::answer_tool(schema, answer))
        }
        Some(Command::Init(args)) => execute(
            cli,
            |cx| {
                let request = InitRequest {
                    name: args.name.clone(),
                };
                runtime.block_on(pandra_ops::init(cx, request))
            },
            crate::project::render_init,
        ),
        // The result names the package the last phase built, so that phase's line is erased.
        Some(Command::Build(args)) => execute_ending(
            cli,
            Outcome::Erased,
            |cx| runtime.block_on(pandra_ops::build(cx, build_request(args))),
            |style, document| crate::project::render_build(style, document, args.output.as_deref()),
            |_, _| Ok(()),
        ),
        // The steps the output ends with use the configuration file this command used.
        Some(Command::Add(args)) => execute(
            cli,
            |cx| {
                let document = match add_hook_request(args)? {
                    Some(request) => runtime.block_on(pandra_ops::add_hook(cx, request))?,
                    None => runtime.block_on(pandra_ops::add(cx, add_request(args)?))?,
                };
                // A step keeps the offline mode of this command, so following it fetches nothing.
                let offline = (cx.network() == NetworkMode::Offline).then_some("--offline");
                Ok((pandra_words(cx), offline, document))
            },
            |style, (words, offline, document)| {
                crate::project::render_add(style, words, *offline, document)
            },
        ),
        Some(Command::Remove(args)) => execute(
            cli,
            |cx| {
                let request = remove_request(args);
                runtime.block_on(pandra_ops::remove(cx, request))
            },
            crate::project::render_remove,
        ),
        Some(Command::Search(args)) => execute(
            cli,
            |cx| {
                let request = McpSearchRequest {
                    term: args.term.clone(),
                    limit: usize::from(args.limit),
                };
                runtime.block_on(pandra_ops::search_mcp(cx, request))
            },
            crate::search::render_search,
        ),
        Some(Command::Lock(args)) => execute(
            cli,
            |cx| {
                let request = lock_request(args)?;
                runtime.block_on(pandra_ops::lock(cx, request))
            },
            crate::project::render_lock,
        ),
        Some(Command::Sync(args)) => crate::sync::sync(cli, runtime, args),
        Some(Command::Run(args)) => run_agent(cli, runtime, args, signals),
        Some(Command::Resume(args)) => resume_agent(cli, runtime, args, signals),
        Some(Command::Ps(args)) => session_ls(cli, runtime, args, "pandra ps"),
        Some(Command::Logs(args)) => crate::logs::logs(cli, runtime, args, signals),
        Some(Command::Session(command)) => crate::session::session(cli, runtime, command, signals),
        Some(Command::Agent(command)) => agent(cli, runtime, command),
        Some(Command::Guild(command)) => crate::guild::guild(cli, runtime, command, signals),
        Some(Command::Quest(command)) => crate::quest::quest(cli, runtime, command, signals),
        Some(Command::Serve(ServeCommand::Mcp)) => crate::serve::serve_mcp(cli, runtime, signals),
        Some(Command::Pull(args)) => crate::distribution::pull(cli, runtime, args),
        Some(Command::Push(args)) => crate::distribution::push(cli, runtime, args),
        Some(Command::Auth(command)) => crate::distribution::auth(cli, runtime, command),
        Some(Command::Config(command)) => config(cli, runtime, command),
        Some(Command::Harness(command)) => crate::harness::harness(cli, runtime, command),
        Some(Command::Policy(command)) => crate::policy::policy(cli, runtime, command),
        None => crate::console::open(cli, raw, runtime, signals),
    }
}

/// The usage error of `pandra` without a subcommand.
pub(crate) fn missing_subcommand() -> clap::Error {
    Cli::command().error(ErrorKind::MissingSubcommand, "a subcommand is required")
}

/// Prints the version, which needs no context.
fn version(cli: &Cli) -> io::Result<ExitCode> {
    let document = VersionDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        // build.rs sets the variable only for a non-empty commit.
        commit: option_env!("PANDRA_BUILD_COMMIT").map(str::to_owned),
        target: env!("PANDRA_BUILD_TARGET").to_owned(),
        warnings: Vec::new(),
    };
    render::version(cli.format(), &document).map(|()| ExitCode::SUCCESS)
}
