//! `pandra quest`: the commands' arguments and their requests; `quest run`'s driver, and how a
//! quest's events are shown, each run's lines labeled with its step, or as the quest's event
//! stream with `--json`; and how `quest wait`, `stop`, `logs`, and `remove` show what they found.

use std::cell::Cell;
use std::env;
use std::io::{self, Write as _};
use std::ops::ControlFlow;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use clap::error::ErrorKind;
use clap::{Args, Subcommand};
use pandra_fs::{Dirs, EnvVars};
use pandra_ops::{
    Force, ListOutput, QuestInspectRequest, QuestListRequest, QuestLogForm, QuestLogItem,
    QuestLogLines, QuestLogsRequest, QuestRemoveRequest, QuestRequest, QuestResumeRequest,
    QuestStopRequest, QuestWait, QuestWaitRequest, QuestWaiting, QuestWork, RemoveOnExit,
    relative_time,
};
use pandra_package::{Escaped, ShellCommand, ShownCommand, Untrusted};
use pandra_protocol::{
    ErrorCode, ErrorObject, Event, Outcome, QuestEvent, QuestId, QuestListDocument, QuestListEntry,
    QuestLogLine, QuestLogVersion, QuestNotice, QuestOutcome, QuestRemoveDocument,
    QuestStopDocument, RecordedQuestEvent, RemovedQuest, SCHEMA_VERSION, StoppedQuest, json_line,
};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::context::{self, JsonStream, RunContext, WriteFailure};
use crate::detach::HandOver;
use crate::execute::{execute, execute_with_partial, execute_with_partial_exit};
use crate::guild::GuildArgs;
use crate::output;
use crate::render::{
    self, Format, Shown, Style, done_before, json_or_warnings, labeled, lines, listing, notice,
    titled, warnings,
};
use crate::run::{
    EventsChoice, FieldPlacement, WorkspaceArgs, event_detail, prompt_choice, render_answer,
    render_fields, render_interrupted, render_run_error, workspace_row,
};
use crate::session::detached::{EXIT_TIMEOUT, ended_exit_code, inert};
use crate::signals::SignalMode;

mod human;
mod inspect;
mod resume;

pub(crate) use self::human::{QuestHuman, label, refused_text};
use self::inspect::quest_inspect;
pub(crate) use self::resume::QuestResumeArgs;

/// The `quest` commands.
#[derive(Debug, Subcommand)]
pub(crate) enum QuestCommand {
    /// Carry out a quest: its steps in order, each checked by its checks, in one workspace.
    Run(QuestArgs),
    /// Carry out a quest again, or answer it.
    ///
    /// Carries out an interrupted or failed quest again under its ID, from the step where it
    /// stopped; with --prompt, gives it a message, answers a quest that waits for the user, or
    /// carries a completed quest out again from its first step.
    Resume(QuestResumeArgs),
    /// List the quests carried out.
    ///
    /// Lists the running quests of the repository's guild and those that wait for the user, from
    /// every worktree of the repository, with the step each is on.
    #[command(visible_alias = "ls")]
    List(QuestListArgs),
    /// Show a quest that was carried out.
    ///
    /// Shows its record, its state, and the step it is on; with --json --history, every turn of
    /// every step and check.
    Inspect {
        /// Add every turn of every step and check, with its answer, to the JSON document; requires
        /// --json.
        #[arg(long)]
        history: bool,
        /// A quest ID, or a unique prefix of at least four characters.
        #[arg(value_name = "QUEST")]
        quest: String,
    },
    /// Wait for a quest.
    ///
    /// Waits until the quest has ended or waits for the user, prints its output, and exits with its
    /// exit code.
    Wait {
        /// End the wait after DURATION, such as 90s, 10m, or 2h, and exit 124; the quest goes on.
        #[arg(long, value_name = "DURATION", value_parser = pandra_ops::session::parse_duration)]
        timeout: Option<Duration>,
        /// Add every turn of every step and check, with its answer, to the JSON document; requires
        /// --json.
        #[arg(long)]
        history: bool,
        /// A quest ID, or a unique prefix of at least four characters.
        #[arg(value_name = "QUEST")]
        quest: String,
    },
    /// Stop quests.
    ///
    /// Interrupts each quest and returns once it has ended.
    Stop {
        /// Each a quest ID, or a unique prefix of at least four characters.
        #[arg(required = true, value_name = "QUEST")]
        quests: Vec<String>,
    },
    /// Remove quests.
    ///
    /// Removes each quest with its sessions and the workspace it created, except a quest whose
    /// record is damaged or of an older form, which keeps them.
    #[command(visible_alias = "rm")]
    Remove {
        /// Stop a running quest and the runs that work on its sessions, remove a worktree that may
        /// hold work, and remove quests whose records are damaged or of an older form, each named by
        /// its full ID.
        #[arg(short = 'f', long)]
        force: bool,
        /// Each a quest ID, or a unique prefix of at least four characters.
        #[arg(required = true, value_name = "QUEST")]
        quests: Vec<String>,
    },
    /// Show what a quest printed.
    ///
    /// Prints what the quest printed without a terminal, without the lines its commands wrote,
    /// then its output; with --json, the events of its output.
    Logs {
        /// Print each line as the quest prints it, until the quest ends.
        #[arg(short, long)]
        follow: bool,
        /// Print every line the quest's commands wrote, instead of a failed check's last lines.
        #[arg(long, conflicts_with = "json")]
        full: bool,
        /// A quest ID, or a unique prefix of at least four characters.
        #[arg(value_name = "QUEST")]
        quest: String,
    },
}

/// Runs a `quest` command.
pub(crate) fn quest(
    cli: &Cli,
    runtime: &Runtime,
    command: &QuestCommand,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    match command {
        QuestCommand::Run(args) => run_quest(cli, runtime, args, signals),
        QuestCommand::Resume(args) => resume::resume_quest(cli, runtime, args, signals),
        QuestCommand::List(args) => {
            let request = QuestListRequest {
                all: args.all,
                all_guilds: args.all_guilds,
                output: ListOutput {
                    quiet: cli.quiet,
                    json: cli.json,
                },
            };
            execute(
                cli,
                |cx| pandra_ops::quest_list(cx, request),
                |style, document| render_quest_list(style, document, request, SystemTime::now()),
            )
        }
        QuestCommand::Inspect { history, quest } => {
            let request = QuestInspectRequest {
                quest: quest.clone(),
                history: *history,
            };
            quest_inspect(cli, runtime, request)
        }
        QuestCommand::Wait {
            timeout,
            history,
            quest,
        } => {
            if *history && !cli.json {
                return history_needs_json(cli);
            }
            execute_with_partial_exit(
                cli,
                |cx| {
                    let request = QuestWaitRequest {
                        quest: quest.clone(),
                        timeout: *timeout,
                        history: *history,
                    };
                    runtime.block_on(pandra_ops::quest_wait(cx, request))
                },
                render_quest_wait,
                |_, _| Ok(()),
            )
        }
        QuestCommand::Stop { quests } => execute_with_partial(
            cli,
            |cx| {
                let request = QuestStopRequest {
                    quests: quests.clone(),
                };
                runtime.block_on(pandra_ops::quest_stop(cx, request))
            },
            render_quest_stop,
            |_, error| output::stdout_text(&stopped_quests_text(&done_before(error, "stopped"))),
        ),
        QuestCommand::Remove { force, quests } => {
            let request = QuestRemoveRequest {
                quests: quests.clone(),
                force: if *force { Force::Yes } else { Force::No },
            };
            quest_rm(cli, runtime, &request)
        }
        QuestCommand::Logs {
            follow,
            full,
            quest,
        } => {
            // clap's conflict does not see a `--json` before `quest` or `logs`.
            if *full && cli.json {
                return render::usage_error(
                    cli.format(),
                    &crate::run::usage_error(
                        "quest",
                        ErrorKind::ArgumentConflict,
                        "the argument '--full' cannot be used with '--json'",
                    ),
                );
            }
            let lines = if *full {
                QuestLogLines::Full
            } else {
                QuestLogLines::WithoutCommands
            };
            let request = QuestLogsRequest {
                quest: quest.clone(),
                follow: *follow,
                form: match cli.format() {
                    Format::Text => QuestLogForm::Lines(lines),
                    Format::Json => QuestLogForm::Events,
                },
            };
            quest_logs(cli, runtime, &request)
        }
    }
}

/// The usage error of `--history` without `--json`, refused here since clap does not see a
/// `--json` given before `quest`.
fn history_needs_json(cli: &Cli) -> io::Result<ExitCode> {
    render::usage_error(
        cli.format(),
        &crate::run::usage_error(
            "quest",
            ErrorKind::MissingRequiredArgument,
            "the argument '--history' requires '--json'",
        ),
    )
}

/// `pandra quest logs`: shows each line or event as the operation finds it.
fn quest_logs(cli: &Cli, runtime: &Runtime, request: &QuestLogsRequest) -> io::Result<ExitCode> {
    let form = request.form;
    let mut failure = None;
    // The events start with a `version` line, as `quest run --json` does, once the quest is
    // found, so that a quest that is not is one error document; a quest with no event yet gets
    // it when the command ends.
    let version = || {
        json_line(&QuestLogLine::Version(QuestLogVersion::Version {
            schema_version: SCHEMA_VERSION.to_owned(),
        }))
    };
    let version_due = Cell::new(form == QuestLogForm::Events);
    let mut show = |item| {
        let text = match item {
            // The file is in the data directory, so a line is shown inert.
            QuestLogItem::Line(line) => format!("{}\n", ShellCommand(line)),
            QuestLogItem::Event(event) if form == QuestLogForm::Events => {
                let mut text = if version_due.replace(false) {
                    version()
                } else {
                    String::new()
                };
                text.push_str(&json_line(&QuestLogLine::Recorded(event)));
                text
            }
            QuestLogItem::Event(RecordedQuestEvent {
                event: QuestEvent::Answer(answer),
                ..
            }) => render_answer(&answer.event),
            QuestLogItem::Event(_) => return ControlFlow::Continue(()),
        };
        match output::stdout_stream(&text) {
            Ok(()) => ControlFlow::Continue(()),
            // A closed pipe is the reader's choice, as with `head`.
            Err(error) => {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    failure = Some(error);
                }
                ControlFlow::Break(())
            }
        }
    };
    let exit = execute(
        cli,
        |cx| runtime.block_on(pandra_ops::quest_logs(cx, request, &mut show)),
        |_, ()| {
            if version_due.get() {
                output::stdout_stream(&version())
            } else {
                Ok(())
            }
        },
    )?;
    failure.map_or(Ok(exit), Err)
}

/// The arguments of `pandra quest list`.
#[derive(Debug, Args)]
pub(crate) struct QuestListArgs {
    /// Also list the quests that ended, whose record remains.
    #[arg(short, long)]
    all: bool,

    /// List the quests of every guild on the machine, not only the repository's.
    #[arg(long)]
    all_guilds: bool,
}

/// The arguments of `pandra quest run`.
#[derive(Debug, Args)]
pub(crate) struct QuestArgs {
    /// The quest to carry out.
    #[arg(value_name = "NAME")]
    name: String,

    /// The quest's request; "-" reads it from standard input.
    // A value that starts with `-` is the request, as for `pandra run`.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    prompt: Option<String>,

    #[command(flatten)]
    workspace: WorkspaceArgs,

    /// Remove the sessions the quest created, and a workspace it generated, when it ends.
    #[arg(long)]
    rm: bool,

    /// Add activity events to the JSON stream; requires --json.
    #[arg(long, value_name = "EVENTS")]
    events: Option<EventsChoice>,

    /// Run the quest in the background: print its ID once it has one, and exit.
    #[arg(long, conflicts_with_all = ["rm", "events"])]
    pub(crate) detach: bool,

    #[command(flatten)]
    pub(crate) guild: GuildArgs,
}

/// Runs the quest `args` names, showing its events as they happen, then says where the work of a
/// quest that did not complete stays, or else names the workspace its runs left files in. The exit
/// code is the quest's.
pub(crate) fn run_quest(
    cli: &Cli,
    runtime: &Runtime,
    args: &QuestArgs,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let detail = match event_detail(cli, args.events, "quest run") {
        Ok(detail) => detail,
        Err(error) => return render::usage_error(Format::Text, &error),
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
    let remove = if args.rm {
        RemoveOnExit::Remove
    } else {
        RemoveOnExit::Keep
    };
    let run = match crate::detach::build_quest(cli, env_vars, detail, signals) {
        Ok(run) => run,
        Err(error) => return render::error(style, &error),
    };
    let request = QuestRequest {
        name: args.name.clone(),
        prompt,
        workspace: args.workspace.choice(),
        remove,
        guild: args.guild.options(),
    };
    carry_out(runtime, style, run, Carried::Run(request))
}

/// What a quest command carries out.
pub(crate) enum Carried {
    /// A new quest.
    Run(QuestRequest),
    /// A quest carried out again.
    Resume(QuestResumeRequest),
}

/// Carries out the quest `carried` asks for with `run`'s context, showing its events as they
/// happen, then says where the work of a quest that did not complete stays, or else names the
/// workspace its runs left files in. The exit code is the quest's.
pub(crate) fn carry_out(
    runtime: &Runtime,
    style: Style,
    run: RunContext,
    carried: Carried,
) -> io::Result<ExitCode> {
    run.begin();
    let dirs = run.context().dirs().clone();
    let mut outcome = match carried {
        Carried::Run(request) => runtime.block_on(pandra_ops::quest_run(run.context(), request)),
        Carried::Resume(request) => {
            runtime.block_on(pandra_ops::quest_resume(run.context(), request))
        }
    };
    // A detached quest's standard error is its lines file, which the work line ends below.
    let detached = run.has_detached();
    let work = outcome
        .work
        .as_ref()
        .map(|work| work_line(work, outcome.result.quest_id));
    let workspace = outcome
        .workspace_notice
        .as_deref()
        // The quest's own field, which ends the quest rather than a run's progress.
        .map(|path| render_fields(&[workspace_row(path)], FieldPlacement::Alone));
    // A quest that waits ends with the line that answers it, after the workspace's.
    let waiting = outcome.waiting.as_ref().map(waiting_line);
    // The quest's lines file ends as the plain lines do; the quest's lock, let go after it, tells
    // a reader that the file is complete.
    let last: String = work.clone().unwrap_or_else(|| {
        [workspace.as_deref(), waiting.as_deref()]
            .into_iter()
            .flatten()
            .collect()
    });
    if let Some(hold) = outcome.hold.take()
        && !last.is_empty()
        && let Ok(mut file) = pandra_ops::open_quest_lines(&dirs, hold.id())
    {
        let _ = file.write_all(last.as_bytes());
    }
    // A failure to write the output ends the command only once the lines file is complete.
    run.finish(None)?;
    if style.format == Format::Text && !detached {
        if let Some(work) = &work {
            output::stderr_text(work)?;
        } else if let (false, Some(workspace)) = (style.quiet, &workspace) {
            output::stderr_text(workspace)?;
        }
        // Also with `-q`: the quest is not done until someone answers it.
        if let Some(waiting) = &waiting {
            output::stderr_text(waiting)?;
        }
    }
    Ok(ExitCode::from(outcome.exit_code()))
}

/// The line that ends a quest that waits for the user: the command that answers it, and outside
/// the quest's guild the directory to run it in.
pub(crate) fn waiting_line(waiting: &QuestWaiting) -> String {
    let resume = ShownCommand(waiting.resume.render());
    let step = Untrusted(&waiting.step);
    match &waiting.resume_in {
        Some(dir) => format!(
            "The quest waits for the user: `{resume}` in {} answers step {step}.\n",
            Escaped(dir.display())
        ),
        None => format!("The quest waits for the user: `{resume}` answers step {step}.\n"),
    }
}

/// The line that ends the quest `id` that did not complete: where its work stays, while its record
/// remains the command that carries it on, and while a session of it remains, how to find its
/// sessions.
pub(crate) fn work_line(work: &QuestWork, id: Option<QuestId>) -> String {
    let path = Escaped(work.path.display());
    let id = id.map_or_else(String::new, |id| id.short());
    let quest = Untrusted(&work.name);
    // Outside the quest's guild, the command runs only in the guild's directory.
    let resume = work.resume.as_ref().map(|resume| match &work.resume_in {
        Some(dir) => format!(
            "`{}` in {}",
            ShownCommand(resume.render()),
            Escaped(dir.display())
        ),
        None => format!("`{}`", ShownCommand(resume.render())),
    });
    match (resume, work.sessions) {
        (Some(resume), true) => format!(
            "The work stays in {path}, and {resume} carries the quest on from where it stopped; `pandra guild ps -a` lists its sessions as {quest} {id}.\n"
        ),
        (Some(resume), false) => format!(
            "The work stays in {path}, and {resume} carries the quest on from where it stopped.\n"
        ),
        (None, true) => format!(
            "The work stays in {path}, and `pandra guild ps -a` lists the quest's sessions as {quest} {id}.\n"
        ),
        (None, false) => format!("The work stays in {path}.\n"),
    }
}

/// Where a quest's events go: to the command's own output, and from the point where the quest has
/// its ID, as the plain lines for people, to the quest's lines file.
#[derive(Debug)]
pub(crate) struct QuestOutput {
    form: QuestForm,
    /// The directories the quest's lines file is in.
    dirs: Dirs,
    /// The plain lines for people, written to the quest's lines file once it has its ID.
    lines: OnceLock<QuestHuman>,
    /// The quest's first line, which the lines file repeats at its head, so it names the profile.
    started: OnceLock<Event>,
    /// In the owner of a detached quest, where it is in its hand-over, after which only the
    /// lines file shows the quest's events.
    hand_over: Option<Arc<HandOver>>,
}

/// How a quest's events are shown on the command's own output.
#[derive(Debug)]
pub(crate) enum QuestForm {
    /// To people: the quest's output on standard output, everything else on standard error.
    Human(Box<QuestHuman>),
    /// The quest's event stream on standard output (`--json`).
    Json(JsonStream),
}

impl QuestOutput {
    /// The output that shows a quest's events in `form`, with its lines file among `dirs`.
    pub(crate) fn new(form: QuestForm, dirs: Dirs) -> Self {
        Self {
            form,
            dirs,
            lines: OnceLock::new(),
            started: OnceLock::new(),
            hand_over: None,
        }
    }

    /// The output of a detached quest's owner, which shows the quest's events in `form` until
    /// the quest has detached.
    pub(crate) fn detaching(form: QuestForm, dirs: Dirs, hand_over: Arc<HandOver>) -> Self {
        Self {
            hand_over: Some(hand_over),
            ..Self::new(form, dirs)
        }
    }

    /// Whether the quest has detached.
    pub(crate) fn has_detached(&self) -> bool {
        self.hand_over
            .as_ref()
            .is_some_and(|hand_over| hand_over.has_detached())
    }

    /// Ends the output once the quest has ended: in a detached quest's owner with `--json`, the
    /// error document of a quest that did not detach.
    pub(crate) fn finish(&self, failure: &WriteFailure) {
        if let Some(hand_over) = &self.hand_over {
            hand_over.finish(failure);
        }
    }

    /// Starts the output: with `--json`, the stream's first event.
    pub(crate) fn begin(&self, failure: &WriteFailure) {
        if let QuestForm::Json(stream) = &self.form {
            let version = QuestEvent::Version {
                schema_version: SCHEMA_VERSION.to_owned(),
            };
            stream.write(&version, failure);
        }
    }

    /// Shows `event`, and keeps its lines in the quest's lines file.
    pub(crate) fn emit(&self, event: Event, failure: &WriteFailure) {
        if let Event::Quest(QuestNotice::Started { .. }) = &event {
            let _ = self.started.set(event.clone());
        }
        if let Event::Quest(QuestNotice::Identified(started)) = &event {
            // The quest goes on without its lines file, which is a record beside it.
            if let Ok(file) = pandra_ops::open_quest_lines(&self.dirs, &started.id) {
                // Without a handle to read it, verdicts get no lines under them.
                let reader = pandra_ops::read_quest_lines(&self.dirs, &started.id).ok();
                let lines = QuestHuman::plain(file, reader);
                // The first line alone, not the members that follow it on stderr.
                if let Some(first) = self.started.get() {
                    lines.emit(first.clone(), &WriteFailure::default());
                }
                let _ = self.lines.set(lines);
            }
        }
        if let Some(lines) = self.lines.get() {
            // A line the file did not take does not fail the quest: the command's own output
            // shows it.
            lines.emit(event.clone(), &WriteFailure::default());
        }
        let event = match &self.hand_over {
            // Once detached, the owner's standard error is the lines file, which has the event.
            Some(hand_over) if hand_over.has_detached() => return,
            Some(hand_over) => hand_over.keep(event),
            None => Some(event),
        };
        let Some(event) = event else {
            return;
        };
        match &self.form {
            QuestForm::Human(human) => human.emit(event, failure),
            // The lines for people, such as what an approval let in, stay beside the stream on
            // stderr; like any note, one that cannot be written does not fail the quest.
            QuestForm::Json(_) if let Event::Notice(lines) = &event => {
                let _ = output::stderr_text(&notice(lines));
            }
            // A run's notice, such as the MCP servers its start allowed, under its label.
            QuestForm::Json(_)
                if let Event::Step { step, event } = &event
                    && let Event::Notice(lines) = &**event =>
            {
                let _ = output::stderr_text(&labeled(Some(step), &notice(lines)));
            }
            QuestForm::Json(stream) => {
                if let Some(line) = QuestEvent::project(&event, stream.detail) {
                    stream.write(&line, failure);
                }
            }
        }
    }
}

/// Shows how the quest `pandra quest wait` waited for ended: its warnings, its output on standard
/// output and its error on standard error as `quest run` prints them, or that it still runs; the
/// exit code is the quest's, 130 for an owner that died, and 124 at the timeout.
fn render_quest_wait(style: Style, wait: &QuestWait) -> io::Result<ExitCode> {
    let document = &wait.document;
    if style.format == Format::Json {
        output::stdout_json(document)?;
    } else {
        warnings(style, &inert(&document.warnings))?;
        if document.running {
            output::stderr_text(&format!(
                "quest {} is still running\n",
                document.quest_id.short()
            ))?;
        }
        if let Some(answer) = &document.answer {
            output::stdout_text(&render_answer(answer))?;
        }
        match &document.error {
            Some(error) => output::stderr_text(&wait_error_text(style, wait, &inert(error)))?,
            None if document.outcome == Some(QuestOutcome::Interrupted) => {
                output::stderr_text(&render_interrupted(None))?;
            }
            None => {}
        }
        if let Some(work) = &wait.work {
            output::stderr_text(&work_line(work, Some(document.quest_id)))?;
        }
        if let Some(waiting) = &wait.waiting {
            output::stderr_text(&waiting_line(waiting))?;
        }
    }
    Ok(ExitCode::from(if document.running {
        EXIT_TIMEOUT
    } else {
        ended_exit_code(
            document.exit_code,
            document
                .outcome
                .and_then(|outcome| Outcome::try_from(outcome).ok()),
        )
    }))
}

/// The quest's `error` as `quest run` prints it: under the label of the run that failed the
/// quest, and with what the checks asked for when they failed it.
fn wait_error_text(style: Style, wait: &QuestWait, error: &ErrorObject) -> String {
    // The names come from the quest's output, which an agent could have written.
    let failed = wait.failed_run.as_ref();
    let label = failed.map(|run| {
        let check_of = run
            .check_of
            .as_ref()
            .map(|step| Untrusted(step).to_string());
        label(check_of.as_deref(), &Untrusted(&run.step).to_string())
    });
    let session = failed.and_then(|run| run.session.as_ref());
    let mut text = labeled(
        label.as_deref(),
        &render_run_error(error, session, style.stderr),
    );
    if error.code == ErrorCode::QuestChecksFailed {
        text.push_str(&refused_text(error.details.as_ref()));
    }
    text
}

/// Shows the quests `pandra quest stop` handled, one line each.
fn render_quest_stop(style: Style, document: &QuestStopDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&stopped_quests_text(&document.stopped))
}

/// One line per handled quest, with its full ID and its name.
fn stopped_quests_text(stopped: &[StoppedQuest]) -> String {
    lines(stopped.iter().map(|quest| {
        let id = titled(quest.quest_id, Some(&quest.name));
        if quest.running {
            format!("Stopped quest {id}")
        } else {
            format!("Quest {id} is not running")
        }
    }))
}

/// The columns of `pandra quest list`.
const QUEST_LIST_COLUMNS: [&str; 6] = ["QUEST", "NAME", "STEP", "STATUS", "STARTED", "GUILD"];

/// The columns of [`QUEST_LIST_COLUMNS`] a terminal too narrow for the rows shortens: the name,
/// the step, and the guild's directory.
const QUEST_LIST_CUTTABLE: [usize; 3] = [1, 2, 5];

/// Runs `pandra quest remove`: the quests it removed, then the error of those that stay.
fn quest_rm(cli: &Cli, runtime: &Runtime, request: &QuestRemoveRequest) -> io::Result<ExitCode> {
    execute_with_partial(
        cli,
        |cx| runtime.block_on(pandra_ops::quest_rm(cx, request.clone())),
        render_quest_rm,
        |_, error| output::stdout_text(&removed_quests_text(&done_before(error, "removed"))),
    )
}

/// What `pandra quest remove` prints.
fn render_quest_rm(style: Style, document: &QuestRemoveDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&removed_quests_text(&document.removed))
}

/// One line per removed quest, with its full ID and its name when it has one.
fn removed_quests_text(removed: &[RemovedQuest]) -> String {
    lines(removed.iter().map(|quest| {
        format!(
            "Removed quest {}",
            titled(quest.quest_id, quest.name.as_deref())
        )
    }))
}

/// Shows the quests `request` lists as `guild ps` shows sessions, or with `--quiet` one short ID
/// per line.
fn render_quest_list(
    style: Style,
    document: &QuestListDocument,
    request: QuestListRequest,
    now: SystemTime,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let quests = &document.quests;
    listing(
        style,
        quests.iter().map(|quest| quest.quest_id.short()),
        match (request.all, request.all_guilds) {
            (true, _) => "No quests.\n",
            (false, false) => "No running quests; `pandra quest list -a` lists every quest.\n",
            (false, true) => {
                "No running quests; `pandra quest list -a --all-guilds` lists every quest.\n"
            }
        },
        QUEST_LIST_COLUMNS,
        quests
            .iter()
            .map(|quest| quest_list_cells(quest, now).map(|cell| Escaped(cell).to_string())),
        &QUEST_LIST_CUTTABLE,
    )
}

/// The cells of `quest`'s row under [`QUEST_LIST_COLUMNS`], unescaped: the step or `-`, `running`
/// or the outcome, and the directory of the guild file, as people read a path.
fn quest_list_cells(quest: &QuestListEntry, now: SystemTime) -> [String; 6] {
    let guild = Path::new(&quest.guild);
    let dir = guild.parent().unwrap_or(guild);
    [
        quest.quest_id.short(),
        quest.name.clone(),
        quest.step.clone().unwrap_or_else(|| "-".to_owned()),
        status_text(quest).to_owned(),
        relative_time(&quest.started_at, now),
        render::user_path(dir).display().to_string(),
    ]
}

/// A quest's status as `quest list` shows it: `running` while it runs, else its outcome, else `-`.
pub(crate) fn status_text(quest: &QuestListEntry) -> &'static str {
    match quest.outcome {
        _ if quest.running => "running",
        Some(outcome) => outcome.as_str(),
        None => "-",
    }
}
