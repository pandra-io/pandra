//! `--follow`: the entries of the run that owns the session, as the harness records them, until
//! that run no longer owns it.

use std::ops::ControlFlow;
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_protocol::{LogEvent, RunId, SessionId};
use pandra_state::{Environments, Sessions};

use super::LogReader;
use super::assemble::{Assembler, Show};
use crate::OpError;
use crate::session::commands::owned_run;

/// How often the log reads what the harness appended.
const POLL: Duration = Duration::from_millis(200);

/// Shows what `assembler` holds at the record's end and reads what the harness appends every
/// [`POLL`], within the bound of what `reader` reads in all, until the run `run` no longer owns
/// the session `id`; the lines appended before it let go are read too, within that bound, and
/// only then is a record that cannot be opened warned about. `read` is called before each wait,
/// once what was read is shown. Once `cancel` is cancelled it stops at the next wait, after what
/// it showed so far.
///
/// # Errors
///
/// `record_invalid` or `io_error` when the session or the record cannot be read.
pub(super) async fn follow(
    sessions: &Sessions,
    environments: &Environments,
    (id, run): (&SessionId, &RunId),
    reader: &mut LogReader,
    assembler: &mut Assembler<'_>,
    (show, read): (&mut Show<'_>, &mut dyn FnMut() -> ControlFlow<()>),
    cancel: &CancelToken,
) -> Result<ControlFlow<()>, OpError> {
    loop {
        if assembler.pause(show).is_break() || read().is_break() {
            return Ok(ControlFlow::Break(()));
        }
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = cancel.cancelled() => return Ok(ControlFlow::Break(())),
        }
        let mut record = sessions.read(id)?;
        if let Some(record) = &mut record {
            record.state = sessions.effective_state(record)?;
        }
        let owned = record.as_ref().and_then(owned_run) == Some(run);
        if let Some(record) = &record
            && let Some(issue) = reader.conversation.open(environments, record)
            && !owned
            && show(LogEvent::Warning(issue)).is_break()
        {
            return Ok(ControlFlow::Break(()));
        }
        if reader.read_into(assembler, show)?.is_break() {
            return Ok(ControlFlow::Break(()));
        }
        if !owned {
            return Ok(ControlFlow::Continue(()));
        }
    }
}
