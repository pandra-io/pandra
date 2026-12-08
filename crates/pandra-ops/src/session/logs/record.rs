//! Finding and opening the harness's record of a session's conversation, which lies in the
//! harness home the session's agent can write, so a link or a FIFO there is never followed.

use std::fs::File;
use std::path::{Component, Path, PathBuf};

use pandra_fs::{Opened, open_regular_below};
use pandra_package::Untrusted;
use pandra_protocol::{Issue, IssueCode};
use pandra_state::{Environments, SessionRecord};
use serde_json::json;

/// The record of the conversation of the session of `record`, open for reading; `None` when the
/// harness has not opened a conversation yet.
///
/// # Errors
///
/// The warning `conversation_record_missing` when the record is not known, lies outside the
/// session's harness home or below a link there, is missing, is no regular file, or cannot be
/// opened. A path spelled under the home with its links resolved counts as under the home.
pub(super) fn open_record(
    environments: &Environments,
    record: &SessionRecord,
) -> Result<Option<File>, Issue> {
    let Some(conversation) = &record.conversation else {
        return Ok(None);
    };
    let path = conversation.path.as_deref();
    let home = environments.home_dir(record.home_id());
    let opened = path
        .and_then(|path| rebased(&home, Path::new(path)))
        .map(|path| open_regular_below(&home, &path));
    match opened {
        Some(Ok(Opened::File(file))) => Ok(Some(file)),
        _ => Err(missing(path)),
    }
}

/// `path` spelled under `home` as Pandra spells it. A harness may record the path with the links
/// of its home resolved (Codex does), so a path below the resolved home is rejoined onto `home`,
/// unless what follows the home is anything but names; `None` when it is below neither.
fn rebased(home: &Path, path: &Path) -> Option<PathBuf> {
    if path.starts_with(home) {
        return Some(path.to_owned());
    }
    let resolved = std::fs::canonicalize(home).ok()?;
    let rest = path.strip_prefix(resolved).ok()?;
    rest.components()
        .all(|component| matches!(component, Component::Normal(_)))
        .then(|| home.join(rest))
}

/// The warning that the record at `path`, or an unknown one, cannot be read.
fn missing(path: Option<&str>) -> Issue {
    let message = match path {
        Some(path) => format!(
            "the harness's record of the conversation at {} is missing or cannot be read, so the \
             log shows the runs alone",
            Untrusted(path)
        ),
        None => "the harness did not say where it records the conversation, so the log shows the \
                 runs alone"
            .to_owned(),
    };
    Issue {
        code: IssueCode::ConversationRecordMissing,
        message,
        details: Some(json!({ "path": path })),
    }
}
