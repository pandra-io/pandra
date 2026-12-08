//! A run inside a sandbox: what the sandbox refuses it, the data directory or a Unix socket
//! there, is one typed error (in a top-level run, only a read-only file system or `EPERM`, as
//! `sandboxed` says) that asks for the sandbox's escalation, or, when a nested run's calling agent
//! runs in `read-only`, which gets none, for the user to run the command outside the agent.
//! Pandra never widens the sandbox the user chose.

use std::io;
use std::path::Path;

use pandra_package::Escaped;
use pandra_protocol::{ErrorCode, Issue, IssueCode, PermissionMode};
use pandra_state::Sessions;
use rustix::fs::{Access, access};
use rustix::io::Errno;
use serde_json::json;

use crate::problems::issue;
use crate::session::ancestry::{calling_run, is_nested};
use crate::{Context, OpError};

/// The issue of `error`, met at `path` by `call` (`None` for writing the data directory), when it
/// is a sandbox's refusal. A nested invocation runs inside a harness, so a read-only file system
/// and a denied permission are both the sandbox's. A top-level one may run in an agent's sandbox
/// or not, so only what a directory's permissions never give counts: a read-only file system and
/// the `EPERM` a seccomp filter answers, not `EACCES`. Anything else is `None`, so it stays the
/// error it is.
pub(crate) fn sandboxed(
    cx: &Context,
    error: &io::Error,
    path: &Path,
    call: Option<&str>,
) -> Option<Issue> {
    let nested = is_nested(cx);
    let refused = match error.kind() {
        io::ErrorKind::ReadOnlyFilesystem => true,
        // `EPERM` is `PermissionDenied` as `EACCES` is.
        io::ErrorKind::PermissionDenied => {
            nested || Errno::from_io_error(error) == Some(Errno::PERM)
        }
        _ => false,
    };
    if !refused {
        return None;
    }
    let path_text = path.to_string_lossy().into_owned();
    let (what, details) = match call {
        Some(call) => (
            format!("cannot {call} a Unix socket at {}", Escaped(path.display())),
            json!({ "call": call, "path": path_text }),
        ),
        None => (
            format!(
                "cannot write Pandra's data directory {}",
                Escaped(path.display())
            ),
            json!({ "path": path_text }),
        ),
    };
    let message = if nested {
        let advice = if caller_is_read_only(cx) {
            "the calling agent runs in the `read-only` permission mode, which starts no nested runs, so the command is the user's to run outside the agent"
        } else {
            "run the command again with the harness's sandbox escalation"
        };
        format!("a nested run {what} inside the harness's sandbox; {advice}")
    } else {
        format!(
            "{what}: {error}; if this command runs inside an agent's sandbox, run it again with the sandbox's escalation or outside the sandbox"
        )
    };
    Some(issue(IssueCode::HarnessSandboxed, message, details))
}

/// Whether the run that started this invocation records the `read-only` permission mode, in
/// which no harness grants an escalation. It only picks the advice, so a parent run that cannot
/// be read counts as not. It reads the record and writes nothing, as a sandbox allows.
fn caller_is_read_only(cx: &Context) -> bool {
    Sessions::read_only(cx.dirs())
        .ok()
        .and_then(|sessions| calling_run(cx, Some(&sessions)).ok().flatten())
        .is_some_and(|(_, parent)| {
            parent.effective.permission_mode == Some(PermissionMode::ReadOnly)
        })
}

/// The issue of a run whose data directory, or the nearest existing directory above it when it
/// does not exist yet, as a first run creates it, a sandbox keeps it from writing. It writes
/// nothing, so a dry run checks it too.
pub(crate) fn check_data_dir(cx: &Context) -> Option<Issue> {
    let data_dir = cx.dirs().data_dir();
    let existing = data_dir.ancestors().find(|dir| dir.exists())?;
    let error = access(existing, Access::WRITE_OK).err()?;
    sandboxed(cx, &io::Error::from(error), existing, None)
}

/// The `harness_sandboxed` error of `issue`, which has no `pandra` step: the way out is the
/// sandbox's escalation, or a nested run's user running it outside the agent.
pub(crate) fn into_error(issue: Issue) -> OpError {
    OpError::new(ErrorCode::HarnessSandboxed, issue.message.clone()).with_issues(vec![issue])
}

/// Refuses a run whose data directory a sandbox keeps it from writing.
///
/// # Errors
///
/// `harness_sandboxed`, before anything is written.
pub(crate) fn refuse_unwritable(cx: &Context) -> Result<(), OpError> {
    check_data_dir(cx).map_or(Ok(()), |issue| Err(into_error(issue)))
}

#[cfg(test)]
mod tests;
