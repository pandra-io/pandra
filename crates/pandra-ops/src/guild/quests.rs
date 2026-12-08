//! `pandra quest wait`, `quest stop`, and `quest logs`: waiting for a quest, stopping it, and
//! showing its output, from the quest's record, lock, and files.
//!
//! The quest's lock tells whether its owner still runs it, as a session's lock tells for a run.
//! The record and the files are input an agent could have written: the record's control socket
//! is connected to only where owners put theirs, and its PID is never signaled.

use std::fs::File;
use std::io::Read as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_fs::{OpenMode, Opened};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    ErrorCode, ErrorObject, QuestEvent, QuestId, QuestOutcome, QuestStopDocument,
    QuestWaitDocument, RecordedQuestEvent, SCHEMA_VERSION, SessionId, StoppedQuest, Tagged,
};
use pandra_state::{
    ListedQuest, LockAttempt, MAX_KEPT_BYTES, QuestRecord, RecordProblem, SOCKET_FALLBACK_ROOT,
    SessionError, Sessions, is_socket_path,
};
use serde_json::json;
use tokio::time::Instant;

use super::QuestWork;
use super::quest::ask::{QuestWaiting, quest_waiting};
use super::quest::{Details, History, LatestAttempt, QuestLineMark, quest_work};
use crate::remedy::pandra_command;
use crate::run::ControlError;
use crate::session::{Deadline, STOP_WAIT, count, pause, stop_through};
use crate::{Context, OpError, Remediation};

/// How often a quest's lock and files are read while it runs.
const POLL: Duration = Duration::from_millis(200);

/// The fewest characters of a quest ID that select it.
const MIN_PREFIX: usize = 4;

/// The most matches an ambiguous prefix lists.
const MAX_LISTED_MATCHES: usize = 10;

/// The most bytes of a quest's lines read at once, and the longest line shown whole: the file is
/// the quest's, so a large one or a line without end cannot take the reader's memory. A longer
/// line is cut where a script's line is, so a character stays whole.
const MAX_LINE_BYTES: usize = pandra_backend::MAX_LINE_BYTES;

/// What `pandra quest wait` waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestWaitRequest {
    /// The quest's full ID or a prefix of it.
    pub quest: String,
    /// How long to wait at most; `None` waits as long as the quest takes.
    pub timeout: Option<Duration>,
    /// Whether the document holds every turn of the quest.
    pub history: bool,
}

/// The quests `pandra quest stop` stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestStopRequest {
    /// Each a full ID or a prefix of one.
    pub quests: Vec<String>,
}

/// What `pandra quest logs` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestLogsRequest {
    /// The quest's full ID or a prefix of it.
    pub quest: String,
    /// Whether to go on showing what the quest writes until it ends.
    pub follow: bool,
    /// Its lines or its events.
    pub form: QuestLogForm,
}

/// The form of what `pandra quest logs` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestLogForm {
    /// The lines `quest run` printed, those of commands as the form says, then the quest's
    /// output.
    Lines(QuestLogLines),
    /// The events of the quest's output, as `quest run --json` printed them.
    Events,
}

/// Which of the lines of the quest's commands `pandra quest logs` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestLogLines {
    /// Without the lines a command's script wrote, and with the last of them under the verdict
    /// of a command check that asked for changes.
    WithoutCommands,
    /// Every line as `quest run` printed it, without the last lines under a verdict.
    Full,
}

/// One thing `pandra quest logs` shows.
#[derive(Debug, Clone, PartialEq)]
pub enum QuestLogItem {
    /// A line the quest printed, without its newline.
    Line(String),
    /// An event of the quest's output, with the time the quest kept it.
    Event(RecordedQuestEvent),
}

/// What `pandra quest wait` found: the document `--json` prints, and what the lines for people
/// add to it, as `quest run` prints them.
#[derive(Debug, Clone, PartialEq)]
pub struct QuestWait {
    /// The document.
    pub document: QuestWaitDocument,
    /// The step or check whose error the document holds, when a run failed the quest.
    pub failed_run: Option<FailedRun>,
    /// Where the work of a quest that failed or was interrupted stays, as `quest run` says.
    pub work: Option<QuestWork>,
    /// The step a quest that waits for the user asked in, and the command that answers it, when
    /// its output names the step.
    pub waiting: Option<QuestWaiting>,
}

/// The run of a step or check whose error failed a quest, from the quest's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRun {
    /// The name of the step or check.
    pub step: String,
    /// The step a check checks, or `None` for a step.
    pub check_of: Option<String>,
    /// The run's session, once it had one, which the line of an interrupted run names.
    pub session: Option<SessionId>,
}

/// Waits until the quest `request` names has ended, or until the timeout, and reports it from
/// its output.
///
/// # Errors
///
/// `quest_id_not_found` and `quest_ambiguous` for a QUEST that selects no one quest of those on
/// the machine, `record_invalid` for a full ID whose record cannot be used, `quest_id_not_found`
/// when the quest is removed during the wait, `interrupted` when the wait is cancelled, and the
/// errors of reading its lock and its output.
pub async fn quest_wait(cx: &Context, request: QuestWaitRequest) -> Result<QuestWait, OpError> {
    let (sessions, record) = select(cx, &request.quest)?;
    let deadline = Deadline::after(request.timeout);
    loop {
        match sessions.try_lock_quest(&record.id)? {
            LockAttempt::Acquired(_) => {
                return ended(
                    cx,
                    &sessions,
                    &record,
                    request.history.then(History::default),
                );
            }
            LockAttempt::Gone => {
                return Err(OpError::new(
                    ErrorCode::QuestIdNotFound,
                    format!("quest {} was removed while it was waited for", record.id),
                ));
            }
            LockAttempt::Busy => {}
        }
        if !deadline.pause(cx).await? {
            let mut document = running_document(&record);
            if request.history {
                let (_, history) = read_output(&sessions, &record.id, Some(History::default()))?;
                document.history = history.map(History::into_turns);
            }
            return Ok(QuestWait {
                document,
                failed_run: None,
                work: None,
                waiting: None,
            });
        }
    }
}

/// The document of the quest `record` while it runs.
pub(super) fn running_document(record: &QuestRecord) -> QuestWaitDocument {
    QuestWaitDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        quest_id: record.id,
        name: record.name.to_string(),
        profile: record.profile.as_ref().map(ToString::to_string),
        running: true,
        outcome: None,
        exit_code: None,
        usage: None,
        answer: None,
        error: None,
        history: None,
        warnings: Vec::new(),
    }
}

/// How the quest `record` ended, from its output, with every turn of the quest when there is a
/// `history` to read them into.
fn ended(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
    history: Option<History>,
) -> Result<QuestWait, OpError> {
    let (attempt, history) = read_output(sessions, &record.id, history)?;
    let mut wait = ended_wait(cx, sessions, record, attempt);
    wait.document.history = history.map(History::into_turns);
    Ok(wait)
}

/// Reads the output of the quest `id` once, giving each event to `history` when there is one,
/// then to the reader of its latest attempt; nothing collects the events.
///
/// # Errors
///
/// The errors of reading the output, as [`Sessions::quest_events`] gives them. An output that
/// cannot be read fails the caller: without its `result` event the quest would read as
/// interrupted.
pub(super) fn read_output(
    sessions: &Sessions,
    id: &QuestId,
    mut history: Option<History>,
) -> Result<(LatestAttempt, Option<History>), OpError> {
    let mut attempt = LatestAttempt::with_details();
    // Never short of budget: a file over the cap is refused before the budget is looked at.
    let mut budget = MAX_KEPT_BYTES;
    sessions.visit_quest_events(id, &mut budget, |kept| {
        if let Some(history) = &mut history {
            history.visit(&kept);
        }
        attempt.visit(kept.event);
    })?;
    Ok((attempt, history))
}

/// How the quest `record` ended, from the reader of its latest `attempt`, with where its work
/// stays and the step it waits for, as the lines for people say them.
pub(super) fn ended_wait(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
    attempt: LatestAttempt,
) -> QuestWait {
    let (document, told) = ended_document(record, attempt);
    // The record names the workspace even when the owner died before its `quest` event. A
    // session its run removed, having never had a conversation, is gone; one whose record cannot
    // be read stays.
    let work = quest_work(
        cx,
        &record.name,
        record.id,
        &record.workspace,
        Some(sessions),
        &told.sessions,
    );
    let work = match told.outcome {
        Some(QuestOutcome::Completed | QuestOutcome::InputRequired) => None,
        Some(QuestOutcome::Failed | QuestOutcome::Interrupted) | None => work,
    };
    // The details name a step only while the quest waits.
    let waiting = told.asked.map(|step| quest_waiting(cx, record, &step));
    QuestWait {
        document,
        failed_run: told.failed_run,
        work,
        waiting,
    }
}

/// What the lines for people take from an ended quest's latest attempt besides its document.
pub(super) struct Told {
    /// The run whose error failed the quest.
    failed_run: Option<FailedRun>,
    /// Every session the quest's runs had.
    sessions: Vec<SessionId>,
    /// The step the quest waits for, while it waits and its events name it.
    asked: Option<String>,
    /// The outcome of the attempt's `result`, once it wrote one.
    outcome: Option<QuestOutcome>,
}

/// The document of the quest `record`, which has ended, from the reader of its latest `attempt`,
/// and what the lines for people take from it besides; it reads nothing.
pub(super) fn ended_document(
    record: &QuestRecord,
    attempt: LatestAttempt,
) -> (QuestWaitDocument, Told) {
    let mut document = QuestWaitDocument {
        running: false,
        ..running_document(record)
    };
    let (outcome, exit_code) = attempt.concluded();
    let result = attempt.attempt.result;
    let Details {
        answer,
        errors,
        mut turns,
        sessions,
        asked,
    } = attempt
        .details
        .expect("a reader made with details keeps them");
    document.answer = answer;
    document.outcome = Some(outcome);
    document.exit_code = exit_code;
    let mut told = Told {
        failed_run: None,
        sessions,
        asked: asked.map(|asked| asked.step),
        outcome: result.as_ref().map(|result| result.outcome),
    };
    let Some(result) = result else {
        return (document, told);
    };
    document.usage = Some(result.usage);
    let error = failing_error(errors, result.outcome);
    told.failed_run = error.as_ref().and_then(|error| {
        let step = error.step.clone()?;
        let turn = turns.remove(&step).unwrap_or_default();
        Some(FailedRun {
            step,
            check_of: turn.check_of,
            session: turn.session,
        })
    });
    document.error = error.map(|error| error.event);
    (document, told)
}

/// The error that ended a quest whose result is `outcome`, of its `errors` in the order they came:
/// the last, except that a failed quest's is the last that is not an interruption, since the
/// checks that ran beside a failing one are interrupted after it failed the quest.
fn failing_error(
    mut errors: Vec<Tagged<ErrorObject>>,
    outcome: QuestOutcome,
) -> Option<Tagged<ErrorObject>> {
    if outcome == QuestOutcome::Failed
        && let Some(index) = errors
            .iter()
            .rposition(|error| error.event.code != ErrorCode::Interrupted)
    {
        return Some(errors.swap_remove(index));
    }
    errors.pop()
}

/// Stops each quest `request` names, as SIGINT stops `quest run`, and returns once each has
/// ended.
///
/// # Errors
///
/// As for [`quest_stop_in`].
pub async fn quest_stop(
    cx: &Context,
    request: QuestStopRequest,
) -> Result<QuestStopDocument, OpError> {
    quest_stop_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Stops the quests as [`quest_stop`] does, reaching the owners whose control sockets fell back
/// to a directory under `fallback_root`.
///
/// # Errors
///
/// `quest_id_not_found` or `quest_ambiguous` for a QUEST that selects no one quest, and
/// `record_invalid` for a full ID whose record cannot be used, before anything is stopped. When
/// some quest was not stopped, the code of the first failure (`stop_timeout`, `path_invalid`,
/// ...), with `details.stopped` the quests that were handled.
pub async fn quest_stop_in(
    cx: &Context,
    request: QuestStopRequest,
    fallback_root: &Path,
) -> Result<QuestStopDocument, OpError> {
    let sessions = cx.sessions()?;
    let records = request
        .quests
        .iter()
        .map(|quest| select_in(cx, &sessions, quest))
        .collect::<Result<Vec<_>, _>>()?;
    let mut stopped = Vec::new();
    let mut failures = Vec::new();
    for record in records {
        match stop_quest(cx, &sessions, &record, fallback_root).await {
            Ok(running) => stopped.push(StoppedQuest {
                quest_id: record.id,
                name: record.name.to_string(),
                running,
            }),
            Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
            Err(error) => failures.push((record.id, error)),
        }
    }
    let Some((_, first)) = failures.first() else {
        return Ok(QuestStopDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            stopped,
            warnings: Vec::new(),
        });
    };
    let code = first.code();
    let left: Vec<String> = failures
        .iter()
        .map(|(id, error)| format!("{id}: {}", error.message()))
        .collect();
    Err(OpError::new(
        code,
        format!(
            "{} not stopped: {}",
            count(failures.len(), "quest"),
            left.join(", ")
        ),
    )
    .with_details(json!({ "stopped": stopped })))
}

/// Asks the owner of the quest `record` to stop it, and waits until the quest has ended: whether
/// it was running.
pub(super) async fn stop_quest(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
    fallback_root: &Path,
) -> Result<bool, OpError> {
    let id = &record.id;
    let deadline = Instant::now() + STOP_WAIT;
    let mut running = false;
    let mut asked = false;
    loop {
        match sessions.try_lock_quest(id)? {
            LockAttempt::Acquired(_) | LockAttempt::Gone => return Ok(running),
            LockAttempt::Busy => running = true,
        }
        // Checked after the lock and before a try, so a quest that ended during a try that ran to
        // the deadline counts as stopped.
        if Instant::now() >= deadline {
            let how = if asked {
                "of being asked to stop"
            } else {
                "while its owner could not be reached"
            };
            return Err(OpError::new(
                ErrorCode::StopTimeout,
                format!(
                    "quest {id} did not end within {} seconds {how}",
                    STOP_WAIT.as_secs()
                ),
            ));
        }
        if !asked {
            asked = ask_to_stop(sessions, record, fallback_root, deadline).await?;
        }
        pause(cx, POLL).await?;
    }
}

/// Asks the owner of the quest `record` to stop it through the control socket its record names:
/// whether it was asked, waiting for the owner until `deadline` at the latest. An owner that cannot
/// be reached, or does not answer, is tried again while the quest's lock is held, since an owner
/// that is ending closes its socket first.
async fn ask_to_stop(
    sessions: &Sessions,
    record: &QuestRecord,
    fallback_root: &Path,
    deadline: Instant,
) -> Result<bool, OpError> {
    // The record is input an agent can write, so only a path where owners put their sockets is
    // connected to.
    let socket = Path::new(&record.socket);
    if !is_socket_path(sessions.data_dir(), fallback_root, socket) {
        return Err(OpError::new(
            ErrorCode::PathInvalid,
            format!(
                "quest {} records no control socket where owners put theirs",
                record.id
            ),
        ));
    }
    match stop_through(socket, &record.control, deadline).await {
        Ok(()) => Ok(true),
        Err(ControlError::Unreachable { .. } | ControlError::Timeout) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Shows what the quest `request` names printed, or its events, with `show`, until `show` breaks.
///
/// # Errors
///
/// `quest_id_not_found` and `quest_ambiguous` for a QUEST that selects no one quest,
/// `record_invalid` for a full ID whose record cannot be used, `record_invalid` or `io_error` when
/// its files cannot be read, and `interrupted` when a follow is cancelled.
pub async fn quest_logs(
    cx: &Context,
    request: &QuestLogsRequest,
    show: &mut dyn FnMut(QuestLogItem) -> ControlFlow<()>,
) -> Result<(), OpError> {
    let (sessions, record) = select(cx, &request.quest)?;
    match request.form {
        QuestLogForm::Lines(lines) => {
            let filter = LineFilter {
                lines,
                at: At::LineStart,
            };
            show_lines(cx, &sessions, &record.id, request, filter, show).await
        }
        QuestLogForm::Events => show_events(cx, &sessions, &record.id, request, show).await,
    }
}

/// Shows the lines of the quest `id`, and then, once it has ended, its output.
async fn show_lines(
    cx: &Context,
    sessions: &Sessions,
    id: &QuestId,
    request: &QuestLogsRequest,
    mut filter: LineFilter,
    show: &mut dyn FnMut(QuestLogItem) -> ControlFlow<()>,
) -> Result<(), OpError> {
    // The file, with its path for errors; none while the quest's directory is gone.
    let mut file = match sessions.quest_lines_path(id)? {
        Some(path) => match pandra_fs::open_regular(&path, OpenMode::Read)? {
            Opened::File(file) => Some((file, path)),
            Opened::Missing => None,
            Opened::NotRegular => {
                return Err(OpError::new(
                    ErrorCode::RecordInvalid,
                    format!("the lines of quest {id} are not a regular file"),
                ));
            }
        },
        None => None,
    };
    let mut pending = Vec::new();
    let ended = loop {
        // Tried before the file is read, so once the lock is free the read gets every line.
        let ended = has_ended(sessions, id)?;
        loop {
            let more = match &mut file {
                Some((file, path)) => read_more(file, &mut pending, path)?,
                None => false,
            };
            if let ControlFlow::Break(()) = show_complete(&mut pending, &mut filter, show) {
                return Ok(());
            }
            if !more {
                break;
            }
        }
        if ended || !request.follow {
            break ended;
        }
        pause(cx, POLL).await?;
    };
    if !ended {
        return Ok(());
    }
    // A line its owner did not end before it died is still a line it printed.
    if !pending.is_empty() {
        let (mark, text) = filter.mark_of(&pending);
        if filter.shows(mark)
            && let ControlFlow::Break(()) = show(line_item(&pending[text..]))
        {
            return Ok(());
        }
    }
    let answer = sessions
        .quest_events(id)?
        .into_iter()
        .rfind(|kept| matches!(kept.event, QuestEvent::Answer(Tagged { step: None, .. })));
    if let Some(answer) = answer {
        let _ = show(QuestLogItem::Event(answer));
    }
    Ok(())
}

/// Appends at most [`MAX_LINE_BYTES`] of what was added to `file` since the last read to
/// `pending`: whether it read any.
fn read_more(file: &mut File, pending: &mut Vec<u8>, path: &Path) -> Result<bool, OpError> {
    let limit = u64::try_from(MAX_LINE_BYTES).expect("the limit fits in u64");
    let read = file.by_ref().take(limit).read_to_end(pending);
    read.map(|count| count > 0).map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("{}: {error}", Escaped(path.display())),
        )
    })
}

/// Which lines of the lines file a form of `quest logs` shows, and the mark of the line being
/// read.
#[derive(Debug)]
struct LineFilter {
    /// The form.
    lines: QuestLogLines,
    /// Where the next byte read is.
    at: At,
}

/// Where in the lines file the next byte read by `quest logs` is.
#[derive(Debug, Clone, Copy)]
enum At {
    /// At the start of a line.
    LineStart,
    /// Inside a line with this mark, whose start was read and whose end was not.
    Within(Option<QuestLineMark>),
}

impl LineFilter {
    /// The mark of the line that `bytes` starts or goes on with, and where its text starts in
    /// `bytes`: past the mark at the start of a line, so the mark counts toward no piece.
    fn mark_of(&mut self, bytes: &[u8]) -> (Option<QuestLineMark>, usize) {
        let (mark, text) = if let At::Within(mark) = self.at {
            (mark, 0)
        } else {
            let (mark, text) = QuestLineMark::split(bytes);
            (mark, bytes.len() - text.len())
        };
        self.at = At::Within(mark);
        (mark, text)
    }

    /// Whether the form shows a line with `mark`.
    fn shows(&self, mark: Option<QuestLineMark>) -> bool {
        match mark {
            None => true,
            Some(QuestLineMark::CommandOutput) => self.lines == QuestLogLines::Full,
            Some(QuestLineMark::VerdictTail) => self.lines == QuestLogLines::WithoutCommands,
        }
    }
}

/// A line, or a piece of one, as `quest logs` shows it.
fn line_item(bytes: &[u8]) -> QuestLogItem {
    QuestLogItem::Line(String::from_utf8_lossy(bytes).into_owned())
}

/// Shows each line of `pending` that its newline ends, and each piece of at most
/// [`MAX_LINE_BYTES`] of a longer line, cut before a character that would not fit, each without
/// its mark when `filter` shows it, and keeps the rest.
fn show_complete(
    pending: &mut Vec<u8>,
    filter: &mut LineFilter,
    show: &mut dyn FnMut(QuestLogItem) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let mut start = 0;
    let flow = loop {
        if start == pending.len() {
            break ControlFlow::Continue(());
        }
        let (mark, offset) = filter.mark_of(&pending[start..]);
        let text = &pending[start + offset..];
        let newline = text
            .iter()
            .take(MAX_LINE_BYTES + 1)
            .position(|byte| *byte == b'\n');
        let (end, next) = match newline {
            Some(end) => {
                filter.at = At::LineStart;
                (end, end + 1)
            }
            // A line of the limit waits for the byte after it, which may be its newline.
            None if text.len() > MAX_LINE_BYTES => {
                let cut = pandra_backend::line_cut(text);
                (cut, cut)
            }
            None => {
                start += offset;
                break ControlFlow::Continue(());
            }
        };
        start += offset + next;
        if filter.shows(mark)
            && let ControlFlow::Break(()) = show(line_item(&text[..end]))
        {
            break ControlFlow::Break(());
        }
    };
    pending.drain(..start);
    flow
}

/// Shows the events of the quest `id`.
async fn show_events(
    cx: &Context,
    sessions: &Sessions,
    id: &QuestId,
    request: &QuestLogsRequest,
    show: &mut dyn FnMut(QuestLogItem) -> ControlFlow<()>,
) -> Result<(), OpError> {
    let mut shown = 0;
    loop {
        // Tried before the file is read, so once the lock is free the read gets every event.
        let ended = has_ended(sessions, id)?;
        let events = sessions.quest_events(id)?;
        for event in events.into_iter().skip(shown) {
            shown += 1;
            if let ControlFlow::Break(()) = show(QuestLogItem::Event(event)) {
                return Ok(());
            }
        }
        if ended || !request.follow {
            return Ok(());
        }
        pause(cx, POLL).await?;
    }
}

/// Whether the quest `id` has ended: its owner no longer holds its lock, or it was removed.
fn has_ended(sessions: &Sessions, id: &QuestId) -> Result<bool, OpError> {
    Ok(!matches!(sessions.try_lock_quest(id)?, LockAttempt::Busy))
}

/// The sessions, and the quest that `argument` selects among every quest whose record remains on
/// the machine.
fn select(cx: &Context, argument: &str) -> Result<(Sessions, QuestRecord), OpError> {
    let sessions = cx.sessions()?;
    let record = select_in(cx, &sessions, argument)?;
    Ok((sessions, record))
}

/// What a quest argument selects: a record, or the record of a full ID that cannot be used.
#[derive(Debug)]
pub(super) enum Selected {
    /// The quest's record.
    Record(Box<QuestRecord>),
    /// The record of the quest whose full ID was given, which cannot be used.
    Unusable {
        /// The quest's ID.
        id: QuestId,
        /// Its record's file.
        path: PathBuf,
        /// What is wrong with the record.
        problem: RecordProblem,
    },
}

impl Selected {
    /// The selected quest's ID.
    pub(super) fn id(&self) -> QuestId {
        match self {
            Self::Record(record) => record.id,
            Self::Unusable { id, .. } => *id,
        }
    }
}

/// The quest whose ID is `argument` or starts with it, of every quest whose record remains, as
/// [`select_target`] selects it; a full ID whose record cannot be used is `record_invalid`.
pub(super) fn select_in(
    cx: &Context,
    sessions: &Sessions,
    argument: &str,
) -> Result<QuestRecord, OpError> {
    match select_target(sessions, argument)? {
        Selected::Record(record) => Ok(*record),
        Selected::Unusable { id, path, problem } => {
            Err(unusable_record(cx, sessions, &id, path, problem))
        }
    }
}

/// The error for a quest `argument` that is no quest's ID or prefix.
pub(super) fn not_found(argument: &str) -> OpError {
    OpError::new(
        ErrorCode::QuestIdNotFound,
        format!("no quest has the ID or prefix {}", Untrusted(argument)),
    )
}

/// The quest that `argument` selects: a full ID reads its record, so one that cannot be used is
/// [`Selected::Unusable`], and a prefix selects among the records that can be read.
pub(super) fn select_target(sessions: &Sessions, argument: &str) -> Result<Selected, OpError> {
    let prefix = argument.to_ascii_lowercase();
    let not_found = || not_found(argument);
    if let Ok(id) = prefix.parse::<QuestId>() {
        return match sessions.read_quest(&id) {
            Ok(Some(record)) => Ok(Selected::Record(Box::new(record))),
            Ok(None) => Err(not_found()),
            Err(SessionError::Invalid { path, problem }) => {
                Ok(Selected::Unusable { id, path, problem })
            }
            Err(error) => Err(error.into()),
        };
    }
    if prefix.len() < MIN_PREFIX || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(not_found());
    }
    let mut matches = Vec::new();
    for listed in sessions.list_quests()? {
        match listed {
            ListedQuest::Record(record) if record.id.to_string().starts_with(&prefix) => {
                matches.push(*record);
            }
            ListedQuest::Record(_) | ListedQuest::Invalid { .. } => {}
            // A record that cannot be read could be the quest asked for.
            ListedQuest::Unreadable(error) => return Err(error.into()),
        }
    }
    match <[QuestRecord; 1]>::try_from(matches) {
        Ok([record]) => Ok(Selected::Record(Box::new(record))),
        Err(matches) if matches.is_empty() => Err(not_found()),
        Err(matches) => Err(ambiguous(&prefix, &matches)),
    }
}

/// The `record_invalid` error for the record at `path` of the quest `id`, which cannot be used
/// because of `problem`. A record that a forced removal removes gets the step that removes the
/// quest, unless another process holds the quest's lock, which `quest remove --force` refuses.
fn unusable_record(
    cx: &Context,
    sessions: &Sessions,
    id: &QuestId,
    path: PathBuf,
    problem: RecordProblem,
) -> OpError {
    let removable = problem.is_removable();
    let error = OpError::from(SessionError::Invalid { path, problem });
    // The lock is dropped at once: it only tells whether the step would get past the refusal. A
    // lock file that is missing, as a quest directory made by hand has none, is no holder.
    if !removable || matches!(sessions.try_lock_quest(id), Ok(LockAttempt::Busy) | Err(_)) {
        return error;
    }
    let id = id.to_string();
    error.with_remediation(Remediation {
        command: pandra_command(cx, ["quest", "remove", "--force", id.as_str()]),
        needs_user: true,
        description: "remove the quest".to_owned(),
    })
}

/// The error for a `prefix` that several quests' IDs start with.
fn ambiguous(prefix: &str, matches: &[QuestRecord]) -> OpError {
    let listed = &matches[..matches.len().min(MAX_LISTED_MATCHES)];
    let shown: Vec<String> = listed
        .iter()
        .map(|record| format!("{} ({})", record.id.short(), record.name))
        .collect();
    let more = match matches.len() - listed.len() {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    let quests: Vec<_> = listed
        .iter()
        .map(|record| json!({ "quest_id": record.id, "name": record.name }))
        .collect();
    OpError::new(
        ErrorCode::QuestAmbiguous,
        format!(
            "{prefix} matches {} quests: {}{more}",
            matches.len(),
            shown.join(", ")
        ),
    )
    .with_details(json!({ "count": matches.len(), "quests": quests }))
}
