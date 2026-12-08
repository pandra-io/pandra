//! `pandra quest resume`: carries out an interrupted or failed quest again, as `quest run` carries
//! one out, under its ID and from where it stopped, and with `--prompt` gives it a message,
//! answers a quest that waits for the user, or carries a completed quest out again.

use std::env;
use std::io;
use std::process::ExitCode;

use clap::Args;
use pandra_fs::EnvVars;
use pandra_ops::QuestResumeRequest;
use tokio::runtime::Runtime;

use super::{Carried, carry_out};
use crate::args::Cli;
use crate::context;
use crate::render;
use crate::run::{EventsChoice, event_detail, prompt_choice};
use crate::signals::SignalMode;

/// The arguments of `pandra quest resume`.
#[derive(Debug, Args)]
pub(crate) struct QuestResumeArgs {
    /// A quest ID, or a unique prefix of at least four characters.
    #[arg(value_name = "QUEST")]
    quest: String,

    /// The answer to a quest that waits for the user, or a message for a quest carried on or
    /// carried out again; "-" reads it from standard input.
    // A value that starts with `-` is the message, as for `pandra run`.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    prompt: Option<String>,

    /// Add activity events to the JSON stream; requires --json.
    #[arg(long, value_name = "EVENTS")]
    events: Option<EventsChoice>,

    /// Carry the quest out in the background: print its ID once it is taken over, and exit.
    #[arg(long, conflicts_with = "events")]
    pub(crate) detach: bool,
}

/// Resumes the quest `args` names, showing its events as `quest run` shows them.
pub(crate) fn resume_quest(
    cli: &Cli,
    runtime: &Runtime,
    args: &QuestResumeArgs,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let detail = match event_detail(cli, args.events, "quest resume") {
        Ok(detail) => detail,
        Err(error) => return render::usage_error(render::Format::Text, &error),
    };
    if let Some(exit) = crate::detach::launch(cli, args) {
        return exit;
    }
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    let prompt = match args
        .prompt
        .as_deref()
        .map(|text| prompt_choice(text, pandra_ops::PROMPT_STDIN_MAX))
        .transpose()
    {
        Ok(prompt) => prompt,
        Err(error) => return render::error(style, &error),
    };
    let run = match crate::detach::build_quest(cli, env_vars, detail, signals) {
        Ok(run) => run,
        Err(error) => return render::error(style, &error),
    };
    let request = QuestResumeRequest {
        quest: args.quest.clone(),
        prompt,
    };
    carry_out(runtime, style, run, Carried::Resume(request))
}
