//! `pandra session logs`: what a session's agent did, run by run, read from the harness's own
//! record of the conversation, which Pandra reads as untrusted input.

mod assemble;
mod entry_runs;
mod follow;
mod reader;
mod record;
pub(crate) mod since;
pub(crate) mod text;

use std::ops::{ControlFlow, RangeInclusive};

use pandra_protocol::{LogEvent, LogRun};
use pandra_state::{Environments, RunRecord};

use super::commands::{owned_run, shown_run};
use super::select::{SessionChoice, select_session};
use crate::run::Repeated;
use crate::{Context, OpError};
use assemble::{Assembler, Run, Show};
pub(crate) use entry_runs::EntryRuns;
use follow::follow;
pub(crate) use reader::{ConversationReader, ReadEnd, RecordLine, run_skill_dirs};
use since::Since;

/// What `session logs` is asked for.
#[derive(Debug, Clone)]
pub struct LogsRequest {
    /// The session: an ID, a name, or an ID prefix.
    pub session: String,
    /// Which entries to show, and how much of each.
    pub selection: LogSelection,
    /// Only the last this many of the entries the command would otherwise show.
    pub tail: Option<usize>,
    /// Only the entries recorded at or after this time.
    pub since: Option<Since>,
    /// Whether to go on showing the entries of the running run until it ends.
    pub follow: bool,
}

/// Which entries the log shows, and how much of each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogSelection {
    /// Every entry, without tool inputs, outputs, or thinking.
    Default,
    /// Only the entries with these numbers, in full.
    Items(Vec<RangeInclusive<u64>>),
    /// Only the failed tool calls, in full.
    Failed,
    /// Every entry in full, a long output cut.
    Full,
}

/// Shows the log of the session `request` names, line by line through `show`, which returns
/// `Break` to stop the command quietly, as a closed pipe does. A warning that the record cannot be
/// read comes before the runs or, with `--follow` on a session a run owns, once that run ends.
/// The log ends quietly once the context's cancel token is cancelled, after what it showed so far.
///
/// # Errors
///
/// The errors of selecting the session as `resume` does, and `record_invalid` or `io_error` when
/// the session's or a run's record cannot be read.
pub async fn session_logs(
    cx: &Context,
    request: &LogsRequest,
    show: &mut dyn FnMut(LogEvent) -> ControlFlow<()>,
) -> Result<(), OpError> {
    session_logs_read(cx, request, show, &mut || ControlFlow::Continue(())).await
}

/// [`session_logs`], with `read` called each time the log has shown what it read: before each
/// wait of `--follow`, and once at the end. `read` returns `Break` to stop the log quietly, as
/// `show` does.
///
/// # Errors
///
/// The errors of [`session_logs`].
pub async fn session_logs_read(
    cx: &Context,
    request: &LogsRequest,
    show: &mut dyn FnMut(LogEvent) -> ControlFlow<()>,
    read: &mut dyn FnMut() -> ControlFlow<()>,
) -> Result<(), OpError> {
    // A cancelled log shows nothing more, also while it reads the history before it follows.
    let mut stoppable = |event: LogEvent| {
        if cx.cancel().is_cancelled() {
            return ControlFlow::Break(());
        }
        show(event)
    };
    let show: &mut dyn FnMut(LogEvent) -> ControlFlow<()> = &mut stoppable;
    let record = select_session(
        cx,
        &SessionChoice::Named(request.session.clone()),
        Repeated::NONE,
    )?;
    let sessions = cx.sessions()?;
    let environments = Environments::open(cx.dirs())?;
    let owned = owned_run(&record);
    let mut runs = Vec::new();
    let mut dirs = Vec::new();
    for session_run in &record.runs {
        if let Some(run) = shown_run(&sessions, session_run, owned)? {
            dirs.extend(run_skill_dirs(cx, &environments, &record, &run));
            runs.push(Run {
                activated_at: session_run.activated_at,
                header: header(&run),
            });
        }
    }
    let followed = if request.follow {
        owned_run(&record).copied()
    } else {
        None
    };
    let mut reader = LogReader {
        conversation: ConversationReader::new(&record, dirs),
        left: cx.limits().log_record_bytes,
        cut: false,
    };
    // While a run owns the session, its harness may not have written the record yet.
    if let Some(issue) = reader.conversation.open(&environments, &record)
        && followed.is_none()
        && show(LogEvent::Warning(issue)).is_break()
    {
        return Ok(());
    }
    let since = request
        .since
        .and_then(|since| since.cutoff(cx.clock().now()));
    let mut assembler = Assembler::new(
        &record.id,
        request,
        since,
        runs,
        cx.limits().log_window_bytes,
    );
    if reader.read_into(&mut assembler, show)?.is_break() {
        return Ok(());
    }
    if let Some(run) = followed {
        if follow(
            &sessions,
            &environments,
            (&record.id, &run),
            &mut reader,
            &mut assembler,
            (show, read),
            cx.cancel(),
        )
        .await?
        .is_break()
        {
            return Ok(());
        }
        // The run has ended: a header not shown yet says how.
        if let Some(session_run) = record.runs.last()
            && let Some(ended) = shown_run(&sessions, session_run, None)?
        {
            assembler.ended(header(&ended));
        }
    }
    let cut = reader.cut.then_some(cx.limits().log_record_bytes);
    assembler.finish(reader.conversation.skipped(), cut, show)?;
    let _ = read();
    Ok(())
}

/// The header of the run `run`.
fn header(run: &RunRecord) -> LogRun {
    LogRun {
        run_id: run.id,
        mode: run.interaction,
        started_at: run.started_at,
        ended_at: run.ended_at,
        outcome: run.outcome,
        usage: run.usage,
    }
}

/// The harness's record of the conversation, read as far as it has been written, up to the
/// command's bound on its bytes, what `--follow` reads included.
struct LogReader {
    conversation: ConversationReader,
    /// The bytes the command may still read of the record.
    left: usize,
    /// Whether the record goes on past the bound, so that it is read no further.
    cut: bool,
}

impl LogReader {
    /// Reads the record on to its end, or to the bound, into `assembler`, which shows its entries
    /// through `show`; a line the bound cuts is dropped. `Break` when `show` stopped the log.
    fn read_into(
        &mut self,
        assembler: &mut Assembler<'_>,
        show: &mut Show<'_>,
    ) -> Result<ControlFlow<()>, OpError> {
        if self.cut {
            return Ok(ControlFlow::Continue(()));
        }
        let end = self
            .conversation
            .read(&mut self.left, &mut |line| match line {
                RecordLine::Entry(entry) => assembler.entry(entry, show),
                RecordLine::Unreadable => {
                    assembler.unreadable();
                    ControlFlow::Continue(())
                }
            })?;
        Ok(match end {
            ReadEnd::Stopped => ControlFlow::Break(()),
            ReadEnd::BudgetSpent => {
                self.cut = true;
                ControlFlow::Continue(())
            }
            ReadEnd::AtEnd => ControlFlow::Continue(()),
        })
    }
}
