//! Detached runs and quests. The command run with `--detach` starts the owner, the same binary
//! with the command's own arguments after [`OWNER_ARG`], and waits for it. The owner runs as a
//! foreground run until the run's `session` event, or a quest's `quest` event, then leaves the
//! command's session and standard streams and tells the command, through the pipe that is its
//! standard output, what has started, which the command prints once the pipe ends, before it
//! exits.

use std::env;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pandra_fs::{Dirs, EnvVars};
use pandra_ops::{DetachError, Detacher, OpError, Started};
use pandra_protocol::{
    DetachedQuestDocument, DetachedRunDocument, ErrorCode, ErrorObject, Event, EventDetail,
    SCHEMA_VERSION, json_line,
};
use rustix::process::Pid;
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout};

use crate::args::Cli;
use crate::context::{self, HumanRun, RunContext, RunOutput, StatusLines, WriteFailure};
use crate::output;
use crate::quest::{QuestArgs, QuestForm, QuestHuman, QuestOutput, QuestResumeArgs};
use crate::render::{self, Coloring, Format};
use crate::run::HarnessArgs;
use crate::signals::{self, SignalMode};

/// The first argument of the owner's command line, before the command's own arguments.
pub(crate) const OWNER_ARG: &str = "__detach-owner";

/// The byte before the line that tells the command the run has started, which no error document
/// and no other output of the owner starts with.
const TAG: u8 = 0x06;

/// The command's own arguments, after the program and, in the owner, after [`OWNER_ARG`].
pub(crate) fn command_args() -> impl Iterator<Item = OsString> {
    let mut args = env::args_os().skip(1).peekable();
    args.next_if(|arg| arg == OWNER_ARG);
    args
}

/// The arguments of a command that can detach.
pub(crate) trait DetachArgs {
    /// Whether `--detach` was given.
    fn detach(&self) -> bool;
    /// Whether `--dry-run` was given.
    fn dry_run(&self) -> bool;
    /// What the command detaches: `run` or `quest`.
    fn noun(&self) -> &'static str;
    /// Whether a nested invocation may detach it: a run, which is linked to its parent run, and
    /// not a quest.
    fn detaches_nested(&self) -> bool;
}

impl DetachArgs for HarnessArgs<'_> {
    fn detach(&self) -> bool {
        self.shared().detach
    }

    fn dry_run(&self) -> bool {
        self.shared().dry_run
    }

    fn noun(&self) -> &'static str {
        "run"
    }

    fn detaches_nested(&self) -> bool {
        true
    }
}

impl DetachArgs for QuestArgs {
    fn detach(&self) -> bool {
        self.detach
    }

    // A quest has no dry run.
    fn dry_run(&self) -> bool {
        false
    }

    fn noun(&self) -> &'static str {
        "quest"
    }

    fn detaches_nested(&self) -> bool {
        false
    }
}

impl DetachArgs for QuestResumeArgs {
    fn detach(&self) -> bool {
        self.detach
    }

    // A quest has no dry run.
    fn dry_run(&self) -> bool {
        false
    }

    fn noun(&self) -> &'static str {
        "quest"
    }

    fn detaches_nested(&self) -> bool {
        false
    }
}

/// Whether the command starts the owner of a detached run or quest and waits for its hand-over:
/// a command with `--detach` that is no dry run, outside the owner.
pub(crate) fn waits_for_hand_over(cli: &Cli, args: &impl DetachArgs) -> bool {
    args.detach() && !args.dry_run() && !cli.detach_owner
}

/// Starts the owner of the run or quest of `args` and waits until it has handed it over or
/// ended; `None` when the command does not wait for a hand-over ([`waits_for_hand_over`]) and
/// goes on with the run or quest itself.
pub(crate) fn launch(cli: &Cli, args: &impl DetachArgs) -> Option<io::Result<ExitCode>> {
    if !waits_for_hand_over(cli, args) {
        return None;
    }
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    // A quest that a nested invocation detached would outlive the run that started it; a run is
    // linked to that run instead.
    if !args.detaches_nested() && pandra_ops::is_nested_env(&env_vars) {
        let error = OpError::new(
            ErrorCode::NestedModeUnsupported,
            "a nested run cannot detach a quest; run it without --detach",
        )
        .with_exit_code(2);
        return Some(render::error(style, &error));
    }
    // Held until the owner's PID is stored: the owner shares the command's streams and can ask
    // for its prompt before that, and a signal that came then would end the command alone.
    let mut owner_pid = signals::detach_owner();
    // Standard input and standard error are the command's, in the command's process group.
    let started = env::current_exe().and_then(|program| {
        Command::new(program)
            .arg(OWNER_ARG)
            .args(command_args())
            .stdout(Stdio::piped())
            .spawn()
    });
    if let Ok(owner) = &started {
        *owner_pid = Some(Pid::from_child(owner));
    }
    drop(owner_pid);
    Some(match started {
        Ok(owner) => wait_for_hand_over(owner),
        Err(error) => render::error(
            style,
            &OpError::new(
                ErrorCode::DetachFailed,
                format!("cannot start the detached {}'s owner: {error}", args.noun()),
            ),
        ),
    })
}

/// Shows what `owner` tells the command: after a first line that starts with the tag, the rest of
/// that line once the pipe ends, and the command exits 0 while the run goes on; otherwise all
/// that the owner writes, and the command exits as the owner does.
fn wait_for_hand_over(mut owner: Child) -> io::Result<ExitCode> {
    let mut pipe = BufReader::new(owner.stdout.take().expect("the owner's output is a pipe"));
    let mut line = Vec::new();
    pipe.read_until(b'\n', &mut line)?;
    if let Some(told) = line.strip_prefix(&[TAG]) {
        // The owner closes the command's standard error before the pipe, so once the pipe ends
        // it keeps none of the command's streams.
        io::copy(&mut pipe, &mut io::sink())?;
        output::stdout_bytes(told)?;
        return Ok(ExitCode::SUCCESS);
    }
    pipe.read_to_end(&mut line)?;
    // The owner is exiting; once reaped, its PID may name another process.
    *signals::detach_owner() = None;
    output::stdout_bytes(&line)?;
    let status = owner.wait()?;
    Ok(exit_code(status))
}

/// The command's exit code for an owner that ended with `status`: the owner's, or 128 plus the
/// number of the signal that ended it, as a shell reports.
fn exit_code(status: ExitStatus) -> ExitCode {
    let code = status
        .code()
        .or_else(|| Some(signals::SIGNAL_EXIT_BASE + status.signal()?));
    code.and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

/// Builds the context of a run: in the owner of a detached run, with the owner's output and its
/// detacher; otherwise as [`context::build_run`] does.
///
/// # Errors
///
/// As for [`context::build_run`].
pub(crate) fn build_run(
    cli: &Cli,
    env_vars: EnvVars,
    detail: EventDetail,
    mode: &SignalMode,
) -> Result<RunContext, OpError> {
    if !cli.detach_owner {
        return context::build_run(cli, env_vars, detail, mode);
    }
    let mut output = None;
    let run = context::build_output(cli, env_vars, mode, |format, renderer, coloring, status| {
        let detached = Arc::new(DetachedRun::new(
            HumanRun::new(renderer, coloring, status),
            HandOver::new(format),
        ));
        output = Some(Arc::clone(&detached));
        RunOutput::Detached(detached)
    })?;
    let detacher = OwnerDetacher::Run(output.expect("build_output makes the output"));
    Ok(run.with_detacher(Arc::new(detacher)))
}

/// Builds the context of a quest: in the owner of a detached quest, with the owner's output and
/// its detacher; otherwise as [`context::build_quest`] does.
///
/// # Errors
///
/// As for [`context::build_quest`].
pub(crate) fn build_quest(
    cli: &Cli,
    env_vars: EnvVars,
    detail: EventDetail,
    mode: &SignalMode,
) -> Result<RunContext, OpError> {
    if !cli.detach_owner {
        return context::build_quest(cli, env_vars, detail, mode);
    }
    let dirs = Dirs::from_env(&env_vars)?;
    let hand_over = Arc::new(HandOver::new(cli.format()));
    // Until the hand-over, the form a quest without `--detach` shows people, whatever the
    // format: with `--json` that is no progress and no status lines, so stderr gets the warnings.
    let run = context::build_output(cli, env_vars, mode, |_, renderer, coloring, status| {
        RunOutput::Quest(Box::new(QuestOutput::detaching(
            QuestForm::Human(Box::new(QuestHuman::new(renderer, coloring, status))),
            dirs,
            Arc::clone(&hand_over),
        )))
    })?;
    Ok(run.with_detacher(Arc::new(OwnerDetacher::Quest(hand_over))))
}

/// Where a detached owner is in its hand-over: whether it has detached, and with `--json` the
/// error of a run or quest that has not, which the owner prints as the error document once it
/// has ended.
#[derive(Debug)]
pub(crate) struct HandOver {
    has_detached: AtomicBool,
    /// Whether the command asked for JSON, which tells the command what has started with a
    /// document, and shows a failure before then as the error document.
    json: bool,
    error: Mutex<Option<ErrorObject>>,
}

impl HandOver {
    fn new(format: Format) -> Self {
        Self {
            has_detached: AtomicBool::new(false),
            json: format == Format::Json,
            error: Mutex::new(None),
        }
    }

    /// Whether the owner has detached.
    pub(crate) fn has_detached(&self) -> bool {
        self.has_detached.load(Ordering::SeqCst)
    }

    /// `event`, unless it is an error that the owner keeps with `--json` until it has ended.
    pub(crate) fn keep(&self, event: Event) -> Option<Event> {
        match event {
            Event::Error(error) if self.json => {
                self.kept_error().get_or_insert(error);
                None
            }
            event => Some(event),
        }
    }

    /// Prints the error kept with `--json` as the error document, once the owner's work has
    /// ended.
    pub(crate) fn finish(&self, failure: &WriteFailure) {
        if let Some(error) = self.kept_error().take() {
            failure.note(output::stdout_json(&render::error_document(error)));
        }
    }

    fn kept_error(&self) -> MutexGuard<'_, Option<ErrorObject>> {
        self.error
            .lock()
            .expect("nothing panics while it holds the error")
    }
}

/// The output of a detached run's owner: until the run has detached, the form a run without
/// `--detach` shows on the command's streams; from then on, the plain form a run without a
/// terminal writes, on the run's stderr file.
#[derive(Debug)]
pub(crate) struct DetachedRun {
    /// The form for the command's streams.
    attached: HumanRun,
    /// The form for the run's stderr file.
    detached: HumanRun,
    /// Whether the run has detached, after which the plain form shows its events.
    hand_over: HandOver,
}

impl DetachedRun {
    fn new(attached: HumanRun, hand_over: HandOver) -> Self {
        Self {
            attached,
            detached: HumanRun::new(None, Coloring::Off, StatusLines::Shown),
            hand_over,
        }
    }

    /// Shows `event` in the form of the moment, keeping an error with `--json` until the run ends.
    pub(crate) fn emit(&self, event: Event, failure: &WriteFailure) {
        if self.hand_over.has_detached() {
            self.detached.emit(event, failure);
        } else if let Some(event) = self.hand_over.keep(event) {
            self.attached.emit(event, failure);
        }
    }

    /// Prints the error kept with `--json` as the error document, once the run has ended.
    pub(crate) fn finish(&self, failure: &WriteFailure) {
        self.hand_over.finish(failure);
    }

    /// Shows the fields that end the run, with `workspace`, in the form of the moment.
    pub(crate) fn end(&self, workspace: Option<&Path>, failure: &WriteFailure) {
        if self.hand_over.has_detached() {
            self.detached.end(workspace, failure);
        } else {
            self.attached.end(workspace, failure);
        }
    }

    /// Whether the run has detached.
    pub(crate) fn has_detached(&self) -> bool {
        self.hand_over.has_detached()
    }
}

/// Hands a run or a quest over by leaving the command's session and standard streams, and
/// tells the command what has started.
#[derive(Debug)]
enum OwnerDetacher {
    /// The output of a run, whose plain form names the run's session once it has detached.
    Run(Arc<DetachedRun>),
    Quest(Arc<HandOver>),
}

impl OwnerDetacher {
    fn hand_over(&self) -> &HandOver {
        match self {
            OwnerDetacher::Run(run) => &run.hand_over,
            OwnerDetacher::Quest(hand_over) => hand_over,
        }
    }
}

impl Detacher for OwnerDetacher {
    fn detach(&self, started: Started<'_>, stderr: File) -> Result<(), DetachError> {
        // The event before the hand-over ended the progress on the command's terminal, so
        // nothing is drawn while the streams move.
        let json = self.hand_over().json;
        let line = match started {
            Started::Run(session) if json => json_line(&DetachedRunDocument {
                schema_version: SCHEMA_VERSION.to_owned(),
                session: session.clone(),
            }),
            Started::Run(session) => format!("{}\n", session.session_id),
            Started::Quest(quest) if json => json_line(&DetachedQuestDocument {
                schema_version: SCHEMA_VERSION.to_owned(),
                quest: quest.clone(),
            }),
            Started::Quest(quest) => format!("{}\n", quest.id),
        };
        let mut tagged = vec![TAG];
        tagged.extend_from_slice(line.as_bytes());
        let left = leave_command(&tagged, &stderr);
        // After a failed hand-over, whose streams are back, the command's form shows the error.
        if !matches!(left, Err(DetachError::Failed(_))) {
            if let (Started::Run(session), OwnerDetacher::Run(run)) = (started, self) {
                run.detached.note_session(session.session_id);
            }
            self.hand_over().has_detached.store(true, Ordering::SeqCst);
        }
        left
    }
}

/// Leaves the command's session, moves standard input and output to `/dev/null` and standard
/// error to `stderr`, then writes `line` to the command's pipe and closes the command's standard
/// error and then the pipe, whose end tells the command that the owner keeps none of its streams.
///
/// # Errors
///
/// [`DetachError::CommandGone`] when the pipe has no reader, and [`DetachError::Failed`] when a
/// step fails otherwise, with standard output and standard error moved back when they had moved.
fn leave_command(line: &[u8], stderr: &File) -> Result<(), DetachError> {
    rustix::process::setsid().map_err(io::Error::from)?;
    let pipe = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let kept = io::stderr().as_fd().try_clone_to_owned()?;
    let null = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    let moved = dup2_stdin(&null)
        .and_then(|()| dup2_stdout(&null))
        .and_then(|()| dup2_stderr(stderr));
    if let Err(error) = moved {
        move_back(&pipe, &kept);
        return Err(io::Error::from(error).into());
    }
    if let Err(error) = (&pipe).write_all(line) {
        if error.kind() == ErrorKind::BrokenPipe {
            return Err(DetachError::CommandGone);
        }
        move_back(&pipe, &kept);
        return Err(error.into());
    }
    drop(kept);
    drop(pipe);
    Ok(())
}

/// Moves standard output back to `pipe` and standard error back to `kept`, so a failed hand-over
/// shows its error to the command; a step that fails leaves that stream where it is.
fn move_back(pipe: &File, kept: &OwnedFd) {
    let _ = dup2_stdout(pipe);
    let _ = dup2_stderr(kept);
}
