//! The operation context built from the process: the environment snapshot, the current directory,
//! the running binary, the system clock, the global options, and where events go, with the
//! progress drawn on the terminal while the operation runs. A run's events go to a sink of their
//! own, which shows them to people or prints the JSON event stream.
//!
//! This is the only place that reads the process for an operation; libraries get what they need
//! through the context.

use std::env;
use std::fs::File;
use std::io::{self, ErrorKind, IsTerminal, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use pandra_fs::{Clock, Dirs, EnvVars, NetworkMode};
use pandra_ops::{
    Confirmations, Context, ContextOptions, ContextParts, Detacher, EventSink, Interaction,
    OpError, pandra_words,
};
use pandra_protocol::{
    CommandLine, ConversationUpdate, ErrorCode, Event, EventDetail, RemediationStep,
    SCHEMA_VERSION, SessionId, StreamEvent, json_line,
};

use crate::args::{Cli, ColorChoice};
use crate::detach::DetachedRun;
use crate::output::{self, Stream};
use crate::progress::{self, Outcome, Renderer, Ticker};
use crate::quest::{QuestForm, QuestHuman, QuestOutput};
use crate::render::{self, Coloring, Format, Style, command_line, labeled, notice};
use crate::run::FieldPlacement;
use crate::signals::{self, SignalMode};
use crate::terminal::{TerminalPrompter, terminal_columns};

#[cfg(feature = "failpoints")]
mod test_env;

#[cfg(feature = "failpoints")]
use test_env::{failpoints, stand_ins};

/// The variable that turns `--no-interactive` on.
pub(crate) const NO_INTERACTIVE: &str = "PANDRA_NO_INTERACTIVE";

/// The variable that turns `--offline` on.
pub(crate) const OFFLINE: &str = "PANDRA_OFFLINE";

/// The variable that turns `--no-progress` on.
const NO_PROGRESS: &str = "PANDRA_NO_PROGRESS";

/// Builds the context of a command from the global options, the environment snapshot `env_vars`,
/// and the process: its current directory, its binary, the system clock, and its terminals.
///
/// # Errors
///
/// A usage error when `PANDRA_NO_INTERACTIVE`, `PANDRA_NO_PROGRESS`, or `PANDRA_OFFLINE` holds
/// neither a true nor a false value, or when `HOME` is not set, and an I/O error when the current
/// directory or the running binary cannot be found. A build with failure points also refuses a
/// name in `PANDRA_FAILPOINTS` that names none.
pub(crate) fn build(cli: &Cli, env_vars: EnvVars) -> Result<CommandContext, OpError> {
    let Prepared {
        context,
        renderer,
        coloring,
        status,
    } = prepare(cli, env_vars, Questions::Allowed)?;
    let (events, ticker) = if let Some(renderer) = renderer {
        let ticker = Ticker::start(Arc::clone(&renderer));
        (StderrSink::Progress(renderer), Some(ticker))
    } else {
        (StderrSink::Notes { coloring, status }, None)
    };
    Ok(CommandContext {
        context: context.with_events(Arc::new(events)),
        ticker,
    })
}

/// Builds the context of a run as [`build`] does, with the cancellation tokens of the signal
/// watcher's `mode` and a sink that shows the run's events: to people, or with `--json` as the
/// event stream with the activity `detail` asks for.
///
/// # Errors
///
/// As for [`build`].
pub(crate) fn build_run(
    cli: &Cli,
    env_vars: EnvVars,
    detail: EventDetail,
    mode: &SignalMode,
) -> Result<RunContext, OpError> {
    build_output(
        cli,
        env_vars,
        mode,
        |format, renderer, coloring, status| match format {
            Format::Json => RunOutput::Json(JsonStream::new(detail)),
            Format::Text => RunOutput::Human(HumanRun::new(renderer, coloring, status)),
        },
    )
}

/// Builds the context of `pandra quest run` as [`build_run`] builds a run's, with a sink that
/// shows the quest's events: to people, each run's lines labeled with its step; or with `--json`
/// as the quest's event stream with the activity `detail` asks for.
///
/// # Errors
///
/// As for [`build`].
pub(crate) fn build_quest(
    cli: &Cli,
    env_vars: EnvVars,
    detail: EventDetail,
    mode: &SignalMode,
) -> Result<RunContext, OpError> {
    // The directories the context finds, for the quest's lines file.
    let dirs = Dirs::from_env(&env_vars)?;
    build_output(cli, env_vars, mode, |format, renderer, coloring, status| {
        let form = match format {
            Format::Json => QuestForm::Json(JsonStream::new(detail)),
            Format::Text => QuestForm::Human(Box::new(QuestHuman::new(renderer, coloring, status))),
        };
        RunOutput::Quest(Box::new(QuestOutput::new(form, dirs)))
    })
}

/// Builds a run's context with the signal watcher's `mode` and the output `output` makes from
/// the format, the progress renderer, the coloring, and whether status lines are shown.
pub(crate) fn build_output(
    cli: &Cli,
    env_vars: EnvVars,
    mode: &SignalMode,
    output: impl FnOnce(Format, Option<Arc<Renderer>>, Coloring, StatusLines) -> RunOutput,
) -> Result<RunContext, OpError> {
    let Prepared {
        context,
        renderer,
        coloring,
        status,
    } = prepare(cli, env_vars, Questions::Allowed)?;
    let context = crate::signals::with_signals(context, mode);
    let output = output(cli.format(), renderer.clone(), coloring, status);
    let sink = Arc::new(RunSink {
        output,
        failure: WriteFailure::default(),
        downloads: download_steps(&context),
        hand_over: renderer
            .clone()
            .filter(|_| matches!(mode, SignalMode::Tui { .. })),
    });
    let ticker = renderer.map(Ticker::start);
    Ok(RunContext {
        context: context.with_events(Arc::<RunSink>::clone(&sink)),
        sink,
        ticker,
    })
}

/// Builds the context of an ACP endpoint: standard input carries the client's messages, so the
/// context never asks a question; the signal watcher's `mode` gives its cancellation tokens, and
/// its events are side notes on standard error, without progress.
///
/// # Errors
///
/// As for [`build`].
pub(crate) fn build_endpoint(
    cli: &Cli,
    env_vars: EnvVars,
    mode: &SignalMode,
) -> Result<Context, OpError> {
    let Prepared {
        mut context,
        coloring,
        status,
        ..
    } = prepare(cli, env_vars, Questions::Never)?;
    if let SignalMode::Run { cancel, hard } = mode {
        context = context
            .with_cancel(cancel.clone())
            .with_hard_cancel(hard.clone());
    }
    Ok(context.with_events(Arc::new(StderrSink::Notes { coloring, status })))
}

/// The context of `pandra serve mcp`, as [`build_endpoint`]'s, cancelled by the first signal of
/// [`SignalMode::Cancel`].
///
/// # Errors
///
/// As for [`build`].
pub(crate) fn build_server(
    cli: &Cli,
    env_vars: EnvVars,
    mode: &SignalMode,
) -> Result<Context, OpError> {
    let Prepared {
        mut context,
        coloring,
        status,
        ..
    } = prepare(cli, env_vars, Questions::Never)?;
    if let SignalMode::Cancel { cancel } = mode {
        context = context.with_cancel(cancel.clone());
    }
    Ok(context.with_events(Arc::new(StderrSink::Notes { coloring, status })))
}

/// The context of the console, which asks its questions on its own screen, whatever standard
/// error is, and asks every confirmation, since `--yes` answers nothing there. Its events go to
/// the console's own sink.
///
/// # Errors
///
/// As for [`build`].
pub(crate) fn console_context(cli: &Cli, env_vars: EnvVars) -> Result<Context, OpError> {
    Ok(prepare(cli, env_vars, Questions::Console)?.context)
}

/// Whether a command may ask its questions on the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Questions {
    Allowed,
    /// Standard input is not the user's.
    Never,
    /// The console's own screen asks.
    Console,
}

/// A context without its event sink, and how its events are to be shown.
struct Prepared {
    context: Context,
    /// Draws the progress on the terminal, when progress is shown.
    renderer: Option<Arc<Renderer>>,
    /// Whether text on standard error is colored.
    coloring: Coloring,
    status: StatusLines,
}

/// Reads the global options, the environment, and the process into a context with no event sink.
fn prepare(cli: &Cli, env_vars: EnvVars, questions: Questions) -> Result<Prepared, OpError> {
    // Read first, so a value that is neither true nor false is refused for every command.
    let on_terminal = cli.asks_on_terminal(&env_vars)?;
    let asks = match questions {
        Questions::Allowed => on_terminal,
        Questions::Never => false,
        Questions::Console => true,
    };
    let no_progress = cli.no_progress || env_vars.flag(NO_PROGRESS)? == Some(true);
    let network = if cli.offline || env_vars.flag(OFFLINE)? == Some(true) {
        NetworkMode::Offline
    } else {
        NetworkMode::Online
    };
    #[cfg(feature = "failpoints")]
    let failpoints = failpoints(&env_vars)?;
    let stderr = io::stderr().is_terminal();

    let interaction = if asks {
        Interaction::Terminal
    } else {
        Interaction::NonInteractive
    };
    let confirmations = if cli.yes && questions != Questions::Console {
        Confirmations::AssumeYes
    } else {
        Confirmations::Ask
    };
    let coloring = style(cli, &env_vars).stderr;
    let progress =
        (stderr && cli.format() == Format::Text && !cli.quiet && !no_progress).then(|| {
            if dumb_terminal(&env_vars) {
                progress::Style::Plain
            } else {
                progress::Style::Animated { color: coloring }
            }
        });

    let current_dir = env::current_dir().map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot read the current directory: {error}"),
        )
    })?;
    let pandra_bin = env::current_exe().map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot find the running pandra binary: {error}"),
        )
    })?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut options = ContextOptions {
        config_file: cli.config_file.clone(),
        no_config: cli.no_config,
        interaction,
        confirmations,
        verbosity: cli.verbose,
        #[cfg(feature = "failpoints")]
        failpoints,
        ..ContextOptions::default()
    };
    #[cfg(feature = "failpoints")]
    stand_ins(&env_vars, &mut options)?;
    // Set after the literal: without failure points, every field would be listed and the
    // struct update would be needless.
    options.network = network;
    let parts = ContextParts {
        env_vars,
        current_dir,
        pandra_bin,
        clock: Arc::clone(&clock),
        options,
    };
    let mut context = Context::new(parts)?;
    let renderer = progress.map(|style| {
        Arc::new(Renderer::new(
            Box::new(output::StderrWriter),
            style,
            || terminal_columns(io::stderr()),
            clock,
        ))
    });
    // The context's answer, not the terminal's: a nested invocation never asks, so it gets no
    // prompter that could, whatever an operation forgets to check.
    if context.interaction() == Interaction::Terminal {
        // A run asks after its build has started, so the progress pauses for each question.
        context =
            context.with_prompter(Arc::new(TerminalPrompter::new(renderer.clone(), coloring)));
    }
    let status = if cli.format() == Format::Text && !cli.quiet {
        StatusLines::Shown
    } else {
        StatusLines::Hidden
    };
    Ok(Prepared {
        context,
        renderer,
        coloring,
        status,
    })
}

/// The context of one command, with the progress it draws on the terminal while its operation
/// runs.
#[derive(Debug)]
pub(crate) struct CommandContext {
    context: Context,
    /// Animates the progress, when progress is shown.
    ticker: Option<Ticker>,
}

impl CommandContext {
    /// Runs `operation` in the context, then stops the progress and settles its line as the
    /// outcome says, so that the result or the error is printed below it.
    pub(crate) fn run<T>(
        self,
        operation: impl FnOnce(&Context) -> Result<T, OpError>,
    ) -> Result<T, OpError> {
        self.run_ending(Outcome::Done, operation)
    }

    /// Runs `operation` as [`Self::run`] does, settling the line as `success` when it succeeds.
    pub(crate) fn run_ending<T>(
        self,
        success: Outcome,
        operation: impl FnOnce(&Context) -> Result<T, OpError>,
    ) -> Result<T, OpError> {
        let result = operation(&self.context);
        if let Some(ticker) = self.ticker {
            ticker.finish(if result.is_ok() {
                success
            } else {
                Outcome::Failed
            });
        }
        result
    }
}

/// The words every step that installs a harness starts with.
const INSTALL_HARNESS: [&str; 2] = ["harness", "install"];

/// What leaves the offline mode `PANDRA_OFFLINE` turned on, for one command.
pub(crate) const ONLINE: [&str; 2] = ["env", "PANDRA_OFFLINE=0"];

/// Whether `PANDRA_OFFLINE` turned offline mode on, which a command copied from a step inherits.
pub(crate) fn offline_from_env() -> bool {
    EnvVars::from_vars(env::vars_os())
        .flag(OFFLINE)
        .ok()
        .flatten()
        == Some(true)
}

/// The commands after `pandra` that download: a harness's install, and `sync`, which prepares
/// a VM run.
pub(crate) const DOWNLOADS: [&[&str]; 2] = [&INSTALL_HARNESS, &["sync"]];

/// How the steps that download start as a run in `cx` shows them (`pandra harness install` and
/// `pandra sync`), with the configuration file it names, each with a space.
pub(crate) fn download_steps(cx: &Context) -> Vec<String> {
    DOWNLOADS
        .iter()
        .map(|command| {
            let mut words = pandra_words(cx);
            words.extend(command.iter().map(|&word| word.to_owned()));
            format!("{} ", CommandLine::new(words).render())
        })
        .collect()
}

/// Each of `steps` that starts with one of `downloads` ([`download_steps`]), leaving the offline
/// mode the variable turned on: the step downloads, and the variable would refuse it again.
pub(crate) fn install_steps_online(steps: &mut [RemediationStep], downloads: &[String]) {
    if offline_from_env() {
        for step in steps {
            if let Some(command) = step.command.as_mut().filter(|command| {
                downloads
                    .iter()
                    .any(|download| command.starts_with(download.as_str()))
            }) {
                *command = format!("{} {command}", ONLINE.join(" "));
            }
        }
    }
}

/// How the command's output is shown, from the global options, the environment, and the terminal.
pub(crate) fn style(cli: &Cli, env_vars: &EnvVars) -> Style {
    Style {
        format: cli.format(),
        quiet: cli.quiet,
        stderr: coloring(cli.color, env_vars, Stream::of(&io::stderr())),
        stdout: coloring(cli.color, env_vars, Stream::of(&io::stdout())),
        stdout_width: terminal_columns(io::stdout()),
    }
}

/// Whether output to `stream` is colored: `choice` wins; without it, a non-empty `NO_COLOR` means
/// never, and otherwise a non-empty `FORCE_COLOR` or a `CLICOLOR_FORCE` other than `0` means
/// always, as uv reads them. `auto` colors a terminal unless `TERM` is `dumb`.
fn coloring(choice: Option<ColorChoice>, env_vars: &EnvVars, stream: Stream) -> Coloring {
    let set = |name: &str| env_vars.get(name).filter(|value| !value.is_empty());
    let choice = choice.unwrap_or_else(|| {
        if set("NO_COLOR").is_some() {
            ColorChoice::Never
        } else if set("FORCE_COLOR").is_some()
            || env_vars
                .get("CLICOLOR_FORCE")
                .is_some_and(|value| value != "0")
        {
            ColorChoice::Always
        } else {
            ColorChoice::Auto
        }
    });
    let on = match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => stream == Stream::Terminal && !dumb_terminal(env_vars),
    };
    if on { Coloring::On } else { Coloring::Off }
}

/// Whether `TERM` names a terminal that can neither move the cursor nor show color.
fn dumb_terminal(env_vars: &EnvVars) -> bool {
    env_vars.get("TERM") == Some("dumb".as_ref())
}

/// The system clock, the only source of the current time outside tests.
#[derive(Debug)]
struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Shows an operation's events on standard error.
#[derive(Debug)]
enum StderrSink {
    /// Progress is shown: the renderer shows every event, warnings included, so that a warning
    /// never breaks its line.
    Progress(Arc<Renderer>),
    /// Progress is not shown: warnings are printed, and lock waits as `status` says.
    Notes {
        coloring: Coloring,
        status: StatusLines,
    },
}

/// Whether lines that tell what a command is doing, such as a wait for a lock or the session a
/// run works on, are shown on standard error. They are shown always except in `--json` and
/// `--quiet`, even without progress, because a command that seems stuck needs the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusLines {
    Shown,
    Hidden,
}

impl EventSink for StderrSink {
    fn emit(&self, event: Event) {
        // A harness's sign-in takes the terminal next: the terminal's Ctrl-C is the harness's
        // until the operation returns, as an editor's is during `config edit`.
        if let Event::HarnessTakesTerminal = &event {
            signals::EDITING.store(true, Ordering::SeqCst);
            if let Self::Progress(renderer) = self {
                renderer.hand_over();
            }
        }
        match self {
            Self::Progress(renderer) => renderer.event(&event),
            Self::Notes { coloring, status } => {
                print_note(&event, *coloring, *status, None, &Target::Stderr);
            }
        }
    }
}

/// Prints `event` to `target` when it is a side note: a warning, a wait for a lock when `status`
/// shows them, what the harness wrote to its standard error, which only `-v` reports, or a line a
/// quest's command wrote; with `[label] ` before each line when there is a label.
fn print_note(
    event: &Event,
    coloring: Coloring,
    status: StatusLines,
    label: Option<&str>,
    target: &Target,
) {
    // A note that cannot be written must not fail the operation, and the result and any error are
    // written later with their own checks.
    let _ = match event {
        Event::Warning(issue) => target.text(&labeled(label, &render::warning(issue, coloring))),
        Event::LockWait { lock } if status == StatusLines::Shown => {
            target.text(&labeled(label, &render::lock_wait(*lock)))
        }
        // Unlabeled, the harness's bytes go out as they are, valid UTF-8 or not.
        Event::HarnessStderr(bytes) if label.is_none() => target.bytes(bytes),
        Event::HarnessStderr(bytes) => {
            target.text(&labeled(label, &String::from_utf8_lossy(bytes)))
        }
        Event::Notice(lines) => target.text(&labeled(label, &notice(lines))),
        // A command's line, with `-q` too.
        Event::Activity(ConversationUpdate::Output { text }) => {
            target.text(&command_line(label, text))
        }
        _ => Ok(()),
    };
}

/// Where a run's output for people writes the lines it prints on standard error.
#[derive(Debug, Clone)]
pub(crate) enum Target {
    /// Standard error, with the answer on standard output.
    Stderr,
    /// A file that keeps the lines, such as a quest's lines file; the answer is not kept.
    File(Arc<Mutex<File>>),
}

impl Target {
    /// Writes `text`.
    pub(crate) fn text(&self, text: &str) -> io::Result<()> {
        self.bytes(text.as_bytes())
    }

    /// Writes `bytes` as they are.
    fn bytes(&self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Stderr => output::stderr_bytes(bytes),
            Self::File(file) => file
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write_all(bytes),
        }
    }
}

/// The context of a run, with the sink that shows its events and the progress it draws.
#[derive(Debug)]
pub(crate) struct RunContext {
    context: Context,
    sink: Arc<RunSink>,
    /// Animates the progress, when progress is shown, until the command ends.
    ticker: Option<Ticker>,
}

impl RunContext {
    /// The context to run in.
    pub(crate) fn context(&self) -> &Context {
        &self.context
    }

    /// Starts the run's output: with `--json`, the stream's first event.
    pub(crate) fn begin(&self) {
        match &self.sink.output {
            RunOutput::Json(stream) => {
                let version = StreamEvent::Version {
                    schema_version: SCHEMA_VERSION.to_owned(),
                };
                stream.write(&version, &self.sink.failure);
            }
            RunOutput::Quest(quest) => quest.begin(&self.sink.failure),
            RunOutput::Human(_) | RunOutput::Detached(_) => {}
        }
    }

    /// Hands the run over to `detacher` at its `session` event.
    pub(crate) fn with_detacher(self, detacher: Arc<dyn Detacher>) -> Self {
        Self {
            context: self.context.with_detacher(detacher),
            ..self
        }
    }

    /// Stops the progress once the run has ended, and shows the fields that end a run for
    /// people: its skills, then `workspace`, where its agent left files.
    ///
    /// # Errors
    ///
    /// The first error that kept the run's answer, messages, or stream from being written, other
    /// than a closed pipe.
    pub(crate) fn finish(self, workspace: Option<&Path>) -> io::Result<()> {
        if let Some(ticker) = self.ticker {
            // The run's last event settled the line already.
            ticker.finish(Outcome::Done);
        }
        match &self.sink.output {
            RunOutput::Human(run) => run.end(workspace, &self.sink.failure),
            RunOutput::Detached(run) => {
                run.end(workspace, &self.sink.failure);
                run.finish(&self.sink.failure);
            }
            RunOutput::Quest(quest) => quest.finish(&self.sink.failure),
            RunOutput::Json(_) => {}
        }
        self.sink.failure.take()
    }

    /// Ends a TUI run, whose progress stopped when its harness took the terminal, with the fields
    /// that end it written best effort:
    /// the command exits with its harness's status, which a stderr that fails only at its end
    /// does not replace.
    ///
    /// # Errors
    ///
    /// The first error that kept the run's messages from being written before its end, other
    /// than a closed pipe.
    pub(crate) fn finish_tui(self, workspace: Option<&Path>) -> io::Result<()> {
        if let Some(ticker) = self.ticker {
            // The hand-over or the run's error settled the line already.
            ticker.finish(Outcome::Done);
        }
        if let RunOutput::Human(run) = &self.sink.output {
            run.end(workspace, &WriteFailure::default());
        }
        self.sink.failure.take()
    }

    /// Whether the owner of a detached run or quest has handed it over.
    pub(crate) fn has_detached(&self) -> bool {
        match &self.sink.output {
            RunOutput::Detached(run) => run.has_detached(),
            RunOutput::Quest(quest) => quest.has_detached(),
            RunOutput::Human(_) | RunOutput::Json(_) => false,
        }
    }
}

/// Shows the events of a run, and keeps the first error writing them.
#[derive(Debug)]
struct RunSink {
    output: RunOutput,
    failure: WriteFailure,
    /// How the steps that download start, as shown, for [`install_steps_online`].
    downloads: Vec<String>,
    /// The progress of a TUI run, which stops when its harness takes the terminal.
    hand_over: Option<Arc<Renderer>>,
}

/// Where a run's events go.
#[derive(Debug)]
pub(crate) enum RunOutput {
    /// To people: the answer on standard output, everything else on standard error.
    Human(HumanRun),
    /// The JSON event stream on standard output (`--json`).
    Json(JsonStream),
    /// A quest's events, for people or as its event stream.
    Quest(Box<QuestOutput>),
    /// The events of a detached run's owner: for people on the command's streams until the run
    /// has detached, then on the run's stderr file.
    Detached(Arc<DetachedRun>),
}

impl EventSink for RunSink {
    fn emit(&self, event: Event) {
        // A TUI's harness starts next and takes the terminal and its interrupt keys.
        if let Event::HarnessTakesTerminal = &event {
            signals::HARNESS_STARTING.store(true, Ordering::SeqCst);
            if let Some(renderer) = &self.hand_over {
                renderer.hand_over();
            }
        }
        let online = |event: Event| match event {
            Event::Error(mut error) => {
                install_steps_online(&mut error.remediation, &self.downloads);
                Event::Error(error)
            }
            event => event,
        };
        let event = match event {
            // A quest's run reports its error inside its step.
            Event::Step { step, event } => Event::Step {
                step,
                event: Box::new(online(*event)),
            },
            event => online(event),
        };
        match &self.output {
            RunOutput::Human(run) => run.emit(event, &self.failure),
            // The lines for people, such as what an approval let in, stay beside the stream on
            // stderr, which the stream leaves to them; like any note, one that cannot be written
            // does not fail the run.
            RunOutput::Json(_) if let Event::Notice(lines) = &event => {
                let _ = output::stderr_text(&notice(lines));
            }
            RunOutput::Json(stream) => {
                if let Some(line) = StreamEvent::project(&event, stream.detail) {
                    stream.write(&line, &self.failure);
                }
            }
            RunOutput::Quest(quest) => quest.emit(event, &self.failure),
            RunOutput::Detached(run) => run.emit(event, &self.failure),
        }
    }
}

/// The first error writing a run's output that is not a closed pipe, which fails the command once
/// the run has ended; the run itself goes on, so that its records say how it ended.
#[derive(Debug, Default)]
pub(crate) struct WriteFailure(Mutex<Option<io::Error>>);

impl WriteFailure {
    /// Keeps the error of `written`, unless an earlier one is kept.
    pub(crate) fn note(&self, written: io::Result<()>) {
        if let Err(error) = written {
            self.lock().get_or_insert(error);
        }
    }

    /// The kept error.
    fn take(&self) -> io::Result<()> {
        self.lock().take().map_or(Ok(()), Err)
    }

    fn lock(&self) -> MutexGuard<'_, Option<io::Error>> {
        self.0
            .lock()
            .expect("nothing panics while it holds the error")
    }
}

/// A run's events for people: the progress, the session field, the answer, warnings, and errors.
#[derive(Debug)]
pub(crate) struct HumanRun {
    /// Draws the progress on the terminal, when progress is shown.
    renderer: Option<Arc<Renderer>>,
    coloring: Coloring,
    status: StatusLines,
    /// The run's session, once it exists, which the line of an interrupted run names.
    session: Mutex<Option<SessionId>>,
    /// What each line the run prints on standard error starts with, such as a quest's step.
    label: Option<String>,
    /// The quest's member that the run runs, which its session field names.
    member: Option<String>,
    /// The skills fields of a run of its own, kept from its `result` event for the block that
    /// ends the run with its workspace, or shown before the next event.
    ending: Mutex<Vec<(&'static str, String)>>,
    /// Where the lines go that a run for people prints on standard error.
    target: Target,
}

impl HumanRun {
    /// The output of a run that draws progress with `renderer`, when progress is shown.
    pub(crate) fn new(
        renderer: Option<Arc<Renderer>>,
        coloring: Coloring,
        status: StatusLines,
    ) -> Self {
        Self {
            renderer,
            coloring,
            status,
            session: Mutex::new(None),
            label: None,
            member: None,
            ending: Mutex::new(Vec::new()),
            target: Target::Stderr,
        }
    }

    /// The plain output of a run, without progress or color, that writes its lines to `target`.
    pub(crate) fn plain(target: Target) -> Self {
        Self {
            target,
            ..Self::new(None, Coloring::Off, StatusLines::Shown)
        }
    }

    /// Where the run's lines go.
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    /// What each line the run prints on standard error starts with, if anything.
    pub(crate) fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// The output of a quest's run of `member`, which shares this one's progress and terminal,
    /// with `[label] ` before each line it prints on standard error.
    pub(crate) fn for_member(&self, label: String, member: String) -> Self {
        Self {
            label: Some(label),
            member: Some(member),
            target: self.target.clone(),
            ..Self::new(self.renderer.clone(), self.coloring, self.status)
        }
    }

    /// The output of a quest's command, which shares this one's progress and terminal, with
    /// `[label] ` before each line it prints on standard error.
    pub(crate) fn for_command(&self, label: String) -> Self {
        Self {
            label: Some(label),
            target: self.target.clone(),
            ..Self::new(self.renderer.clone(), self.coloring, self.status)
        }
    }

    /// Shows `event`: the answer on standard output, everything else on standard error.
    pub(crate) fn emit(&self, event: Event, failure: &WriteFailure) {
        let label = self.label.as_deref();
        // Kept fields wait only for the workspace that ends the run, never past a later line,
        // such as a TUI run's step that resumes its session.
        if !matches!(event, Event::Result(_)) {
            self.end(None, failure);
        }
        match event {
            Event::Session {
                started,
                package_name,
            } => {
                self.settle(Outcome::Done);
                *self.session() = Some(started.session_id);
                // A quest's run names its member, whose agent the quest's list of members gives.
                let name = self.member.as_deref().unwrap_or(&package_name);
                self.fields(&[crate::run::session_row(&started, name)], failure);
            }
            Event::VmStarted {
                image,
                cpus,
                memory,
                network,
            } => {
                let rows = crate::run::vm_fields(&image, (cpus, memory), network);
                self.fields(&rows, failure);
            }
            Event::HooksOff { count, hooks } => {
                self.fields(&crate::run::hooks_fields(count, &hooks), failure);
            }
            Event::Answer(answer) => {
                self.settle(Outcome::Done);
                if let Target::Stderr = self.target {
                    failure.note(output::stdout_text(&crate::run::render_answer(&answer)));
                }
            }
            Event::Error(error) => {
                self.settle(Outcome::Failed);
                let text =
                    crate::run::render_run_error(&error, self.session().as_ref(), self.coloring);
                let text = labeled(label, &text);
                failure.note(match &self.renderer {
                    Some(renderer) => renderer.print(&text),
                    None => self.target.text(&text),
                });
            }
            Event::Result(result) => {
                self.settle(Outcome::Done);
                let skills = result
                    .skills
                    .as_ref()
                    .map_or_else(Vec::new, crate::run::skills_fields);
                // A quest's run, whose lines carry a label, has no workspace of its own.
                if label.is_some() {
                    self.fields(&skills, failure);
                } else {
                    *self.ending() = skills;
                }
            }
            event => match &self.renderer {
                Some(renderer) => renderer.event_labeled(&event, label),
                None => print_note(&event, self.coloring, self.status, label, &self.target),
            },
        }
    }

    /// Shows the fields that end a run of its own: its skills, then `workspace`, when its agent
    /// left files there.
    pub(crate) fn end(&self, workspace: Option<&Path>, failure: &WriteFailure) {
        let mut rows = std::mem::take(&mut *self.ending());
        rows.extend(workspace.map(crate::run::workspace_row));
        self.fields(&rows, failure);
    }

    /// Shows `rows` as fields, under the phase line before them when progress is shown, as
    /// [`Renderer::fields`] places them, and at the start of their lines without progress; nothing
    /// with `-q` or `--json`.
    fn fields(&self, rows: &[(&str, String)], failure: &WriteFailure) {
        if self.status != StatusLines::Shown || rows.is_empty() {
            return;
        }
        let text = |placement| {
            labeled(
                self.label.as_deref(),
                &crate::run::render_fields(rows, placement),
            )
        };
        failure.note(match &self.renderer {
            Some(renderer) => renderer.fields(self.label.as_deref(), text),
            None => self.target.text(&text(FieldPlacement::Alone)),
        });
    }

    fn ending(&self) -> MutexGuard<'_, Vec<(&'static str, String)>> {
        self.ending
            .lock()
            .expect("nothing panics while it holds the ending")
    }

    /// Ends the animated line as `outcome` says, so that what follows is printed below it; the
    /// next phase starts a new line. A run with a label, which shares the terminal with the other
    /// runs of its quest, ends only its own phase's line.
    pub(crate) fn settle(&self, outcome: Outcome) {
        match (&self.renderer, &self.label) {
            (Some(renderer), Some(label)) => renderer.finish_labeled(outcome, label),
            (Some(renderer), None) => renderer.finish(outcome),
            (None, _) => {}
        }
    }

    /// Sets the session `id`, which the line of an interrupted run names, without showing the
    /// session field.
    pub(crate) fn note_session(&self, id: SessionId) {
        *self.session() = Some(id);
    }

    fn session(&self) -> MutexGuard<'_, Option<SessionId>> {
        self.session
            .lock()
            .expect("nothing panics while it holds the session")
    }
}

/// The JSON event stream of a run, which stops quietly once standard output is closed while the
/// run goes on to its end.
#[derive(Debug)]
pub(crate) struct JsonStream {
    /// Whether activity events are in the stream.
    pub(crate) detail: EventDetail,
    /// Whether a write failed, after which nothing more is written.
    closed: AtomicBool,
}

impl JsonStream {
    /// A stream with the activity `detail` asks for.
    fn new(detail: EventDetail) -> Self {
        Self {
            detail,
            closed: AtomicBool::new(false),
        }
    }

    /// Writes `event` as one line, unless an earlier write failed; keeps a failure in `failure`
    /// unless it is a closed pipe, which is the reader's choice.
    pub(crate) fn write(&self, event: &impl serde::Serialize, failure: &WriteFailure) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = output::stdout_stream(&json_line(event)) {
            self.closed.store(true, Ordering::SeqCst);
            if error.kind() != ErrorKind::BrokenPipe {
                failure.note(Err(error));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{
        ErrorObject, HarnessKind, Outcome as RunEnd, RunResult, RunSkills, SessionStarted, Usage,
    };

    use super::*;

    /// The lines a run for people shows of its session and its VM, with the status lines `status`.
    fn session_and_vm(status: StatusLines, (cpus, destinations): (u32, u32)) -> String {
        let dir = pandra_test_support::TempDir::new();
        let path = dir.path().join("lines");
        let file = File::create(&path).expect("create the lines file");
        let run = HumanRun {
            status,
            ..HumanRun::plain(Target::File(Arc::new(Mutex::new(file))))
        };
        let failure = WriteFailure::default();
        let started = SessionStarted {
            session_id: "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6".parse().expect("an ID"),
            run_id: Some("4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b".parse().expect("an ID")),
            name: None,
            agent: "ghcr.io/acme/reviewer".to_owned(),
            package_digest: format!("sha256:{}", "ab".repeat(32))
                .parse()
                .expect("a digest"),
            harness: HarnessKind::ClaudeCode,
            workspace: "/w".to_owned(),
            backend: pandra_protocol::Backend::Vm,
            network: None,
        };
        run.emit(
            Event::Session {
                started,
                package_name: "reviewer".to_owned(),
            },
            &failure,
        );
        run.emit(
            Event::VmStarted {
                image: "ghcr.io/pandra-io/vm-base".to_owned(),
                cpus,
                memory: "4GiB".parse().expect("a size"),
                network: pandra_protocol::SessionNetwork {
                    preset: pandra_protocol::NetworkPreset::Minimal,
                    destinations,
                },
            },
            &failure,
        );
        failure.take().expect("written");
        std::fs::read_to_string(&path).expect("read the lines")
    }

    #[test]
    fn the_vm_fields_follow_the_session_field() {
        assert_eq!(
            session_and_vm(StatusLines::Shown, (4, 5)),
            "Session:  9f2c4e1a7b3d (reviewer)\n\
             VM:       ghcr.io/pandra-io/vm-base, 4 CPUs, 4GiB memory\n\
             Network:  minimal (5 destinations)\n"
        );
        let one = session_and_vm(StatusLines::Shown, (1, 1));
        assert!(
            one.contains(", 1 CPU, 4GiB memory\n") && one.ends_with("(1 destination)\n"),
            "one CPU and one destination: {one}"
        );
        assert_eq!(session_and_vm(StatusLines::Hidden, (4, 5)), "");
    }

    /// A clock that stays at the epoch, so every phase takes no time.
    #[derive(Debug)]
    struct Epoch;

    impl Clock for Epoch {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }
    }

    /// A run's fields go two spaces in under its progress lines when progress is drawn, as with
    /// `TERM=dumb`, and start their lines when it is not, or when a line other than a phase's,
    /// such as the run's error, follows the last phase line; the session names the agent by its
    /// package's name, and the skills and the workspace end the run as one aligned block.
    #[test]
    fn a_run_s_fields_go_under_its_progress_lines() {
        let interrupted = ErrorObject {
            code: ErrorCode::Interrupted,
            origin: pandra_protocol::Origin::Pandra,
            message: "cancelled".to_owned(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        };
        let rows = [
            (
                "progress drawn",
                Some(progress::Style::Plain),
                None,
                "Preparing...\n\
                 Prepared (0.0s)\n\
                 \x20 Session:  9f2c4e1a7b3d (reviewer)\n\
                 Running reviewer...\n\
                 Ran reviewer (0.0s)\n\
                 \x20 Skills loaded:      review\n\
                 \x20 Skills not loaded:  simplify\n\
                 \x20 Workspace:          /w/9f2c4e1a7b3d\n",
            ),
            (
                "no progress",
                None,
                None,
                "Session:  9f2c4e1a7b3d (reviewer)\n\
                 Skills loaded:      review\n\
                 Skills not loaded:  simplify\n\
                 Workspace:          /w/9f2c4e1a7b3d\n",
            ),
            (
                "after an interruption",
                Some(progress::Style::Plain),
                Some(interrupted),
                "Preparing...\n\
                 Prepared (0.0s)\n\
                 \x20 Session:  9f2c4e1a7b3d (reviewer)\n\
                 Running reviewer...\n\
                 interrupted, session 9f2c4e1a7b3d\n\
                 Skills loaded:      review\n\
                 Skills not loaded:  simplify\n\
                 Workspace:          /w/9f2c4e1a7b3d\n",
            ),
        ];
        for (name, progress, error, expected) in rows {
            let temp = pandra_test_support::TempDir::new();
            let path = temp.path().join("stderr");
            let file = File::create(&path).expect("the file");
            let screen = Written::default();
            let renderer = progress.map(|style| {
                Arc::new(Renderer::new(
                    Box::new(screen.clone()),
                    style,
                    || None,
                    Arc::new(Epoch),
                ))
            });
            // Without progress the lines go to the run's target; with it, the renderer writes
            // them on the terminal.
            let run = HumanRun {
                target: Target::File(Arc::new(Mutex::new(file))),
                ..HumanRun::new(renderer, Coloring::Off, StatusLines::Shown)
            };
            let failure = WriteFailure::default();
            let session_id: SessionId = "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6".parse().expect("an ID");

            run.emit(
                Event::Progress {
                    phase: pandra_protocol::Phase::Preparing,
                    subject: None,
                },
                &failure,
            );
            run.emit(session(session_id), &failure);
            run.emit(
                Event::Progress {
                    phase: pandra_protocol::Phase::Running,
                    subject: Some("reviewer".to_owned()),
                },
                &failure,
            );
            if let Some(error) = error {
                run.emit(Event::Error(error), &failure);
            }
            run.emit(result(Some(session_id)), &failure);
            run.end(Some(Path::new("/w/9f2c4e1a7b3d")), &failure);

            failure.take().expect("the fields are written");
            let file = std::fs::read_to_string(&path).expect("the fields");
            assert_eq!(format!("{}{file}", screen.take()), expected, "{name}");
        }
    }

    /// The `session` event of `session_id`, a run of the package `reviewer`.
    fn session(session_id: SessionId) -> Event {
        Event::Session {
            started: SessionStarted {
                session_id,
                run_id: Some("4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b".parse().expect("an ID")),
                name: None,
                agent: "/home/me/agents/review-agent".to_owned(),
                package_digest: format!("sha256:{}", "4f".repeat(32))
                    .parse()
                    .expect("a digest"),
                harness: HarnessKind::ClaudeCode,
                workspace: "/w/9f2c4e1a7b3d".to_owned(),
                backend: pandra_protocol::Backend::Host,
                network: None,
            },
            package_name: "reviewer".to_owned(),
        }
    }

    /// A line after the `result` event, such as a TUI run's step that resumes its session, comes
    /// after the skills fields, which then wait for no workspace.
    #[test]
    fn a_later_line_follows_the_skills_fields() {
        let temp = pandra_test_support::TempDir::new();
        let path = temp.path().join("stderr");
        let file = File::create(&path).expect("the file");
        let run = HumanRun::plain(Target::File(Arc::new(Mutex::new(file))));
        let failure = WriteFailure::default();

        run.emit(result(None), &failure);
        run.emit(
            Event::Notice(vec!["To resume this session:".to_owned()]),
            &failure,
        );
        run.end(None, &failure);

        failure.take().expect("the lines are written");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the lines"),
            "Skills loaded:      review\nSkills not loaded:  simplify\nTo resume this session:\n"
        );
    }

    /// A quest's run, which has no workspace of its own, shows its skills fields with its label
    /// at its `result` event.
    #[test]
    fn a_quest_s_run_shows_its_skills_fields_at_its_result() {
        let temp = pandra_test_support::TempDir::new();
        let path = temp.path().join("lines");
        let file = File::create(&path).expect("the file");
        let quest = HumanRun::plain(Target::File(Arc::new(Mutex::new(file))));
        let run = quest.for_member("implement / code".to_owned(), "checker".to_owned());
        let failure = WriteFailure::default();

        run.emit(result(None), &failure);

        failure.take().expect("the lines are written");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the lines"),
            "[implement / code] Skills loaded:      review\n\
             [implement / code] Skills not loaded:  simplify\n"
        );
    }

    /// Two runs of a quest that share the terminal: the one that ends first leaves the other's
    /// running phase as it is, and its fields start their lines, since the line before them is
    /// the other run's; the other's fields then go under its own `Ran` line.
    #[test]
    fn a_quest_s_run_settles_and_indents_under_only_its_own_phase() {
        let screen = Written::default();
        let renderer = Arc::new(Renderer::new(
            Box::new(screen.clone()),
            progress::Style::Plain,
            || None,
            Arc::new(Epoch),
        ));
        let quest = HumanRun::new(Some(renderer), Coloring::Off, StatusLines::Shown);
        let first = quest.for_member("review / lint".to_owned(), "linter".to_owned());
        let second = quest.for_member("review / test".to_owned(), "tester".to_owned());
        let failure = WriteFailure::default();
        let running = |subject: &str| Event::Progress {
            phase: pandra_protocol::Phase::Running,
            subject: Some(subject.to_owned()),
        };

        first.emit(running("linter"), &failure);
        second.emit(running("tester"), &failure);
        first.emit(result(None), &failure);
        second.emit(result(None), &failure);

        failure.take().expect("the lines are written");
        assert_eq!(
            screen.take(),
            "[review / lint] Running linter...\n\
             [review / lint] Ran linter (0.0s)\n\
             [review / test] Running tester...\n\
             [review / lint] Skills loaded:      review\n\
             [review / lint] Skills not loaded:  simplify\n\
             [review / test] Ran tester (0.0s)\n\
             [review / test]   Skills loaded:      review\n\
             [review / test]   Skills not loaded:  simplify\n"
        );
    }

    /// The `result` event of a completed run of `session_id` that loaded `review` and not
    /// `simplify`.
    fn result(session_id: Option<SessionId>) -> Event {
        Event::Result(RunResult {
            session_id,
            outcome: RunEnd::Completed,
            exit_code: 0,
            usage: Usage {
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
            },
            skills: Some(RunSkills {
                preloaded: Vec::new(),
                loaded: vec!["review".to_owned()],
                loaded_in_run: vec!["review".to_owned()],
                not_loaded: vec!["simplify".to_owned()],
            }),
            refused_beyond_limit: 0,
        })
    }

    /// What a renderer wrote, shared with the test.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Written {
        fn take(&self) -> String {
            let bytes = std::mem::take(&mut *self.0.lock().expect("not poisoned"));
            String::from_utf8(bytes).expect("UTF-8")
        }
    }

    impl io::Write for Written {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("not poisoned").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_tui_run_draws_its_download_until_the_harness_takes_the_terminal() {
        let written = Written::default();
        let renderer = Arc::new(Renderer::new(
            Box::new(written.clone()),
            progress::Style::Animated {
                color: Coloring::Off,
            },
            || Some(120),
            Arc::new(SystemClock),
        ));
        let sink = RunSink {
            output: RunOutput::Human(HumanRun::new(
                Some(Arc::clone(&renderer)),
                Coloring::Off,
                StatusLines::Shown,
            )),
            failure: WriteFailure::default(),
            downloads: Vec::new(),
            hand_over: Some(Arc::clone(&renderer)),
        };
        sink.emit(Event::Progress {
            phase: pandra_protocol::Phase::Fetching,
            subject: Some("image vm-base".to_owned()),
        });
        sink.emit(Event::Transfer {
            received: 1536,
            total: Some(3072),
        });
        renderer.tick();
        let before = written.take();
        assert!(
            before.contains("Fetching image vm-base") && before.contains("1.5 KiB / 3.0 KiB"),
            "{before:?}"
        );

        sink.emit(Event::Progress {
            phase: pandra_protocol::Phase::Starting,
            subject: Some("claude-code 2.1.285".to_owned()),
        });
        sink.emit(Event::HarnessTakesTerminal);
        let settled = written.take();
        assert!(
            settled.contains("✓ Started claude-code 2.1.285"),
            "{settled:?}"
        );

        sink.emit(Event::Progress {
            phase: pandra_protocol::Phase::Running,
            subject: Some("reviewer".to_owned()),
        });
        renderer.tick();
        assert_eq!(written.take(), "", "nothing after the hand-over");
    }

    #[test]
    fn color_follows_the_option_then_the_variables() {
        use ColorChoice::{Always, Auto, Never};
        use Coloring::{Off, On};
        use Stream::{Redirected, Terminal};

        type Row = (
            Option<ColorChoice>,
            &'static [(&'static str, &'static str)],
            Stream,
            Coloring,
        );
        let rows: [Row; 9] = [
            (Some(Never), &[("FORCE_COLOR", "1")], Terminal, Off),
            (Some(Always), &[("NO_COLOR", "1")], Redirected, On),
            // An explicit `auto` also wins over the variables.
            (Some(Auto), &[("NO_COLOR", "1")], Terminal, On),
            (
                None,
                &[("NO_COLOR", "1"), ("FORCE_COLOR", "1")],
                Terminal,
                Off,
            ),
            (None, &[("FORCE_COLOR", "1")], Redirected, On),
            (None, &[("CLICOLOR_FORCE", "1")], Redirected, On),
            (None, &[("CLICOLOR_FORCE", "0")], Redirected, Off),
            (None, &[("NO_COLOR", "")], Terminal, On),
            (Some(Auto), &[("TERM", "dumb")], Terminal, Off),
        ];
        for (choice, vars, stream, want) in rows {
            let env_vars = EnvVars::from_vars(
                vars.iter()
                    .map(|(name, value)| ((*name).into(), (*value).into())),
            );
            assert_eq!(
                coloring(choice, &env_vars, stream),
                want,
                "{choice:?} {vars:?} {stream:?}"
            );
        }
    }
}
