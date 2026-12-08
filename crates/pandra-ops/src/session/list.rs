//! Listing sessions with the state a reader derives for each, finding the one a selector names,
//! and the cells of the table that shows them.
//!
//! Records are input an agent can write: one that cannot be used is reported as a warning, never
//! listed, and never changed.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::SystemTime;

use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    ErrorCode, Issue, IssueCode, Outcome, SessionId, SessionName, SessionSelector, SessionState,
    SessionSummary,
};
use pandra_state::{Listed, RecordProblem, SessionError, SessionRecord, Sessions};
use serde_json::json;

use super::select::ps_step;
use super::time::relative_time;
use crate::remedy::pandra_command;
use crate::{Context, OpError, Remediation};

/// The most sessions an ambiguous selector's error lists.
const MAX_LISTED_MATCHES: usize = 10;

/// The most session names a selector that matches none suggests.
const MAX_SUGGESTED_NAMES: usize = 3;

/// The most edits between a selector and a session name it suggests, as a misspelled key's
/// suggestion allows, unless one begins with the other.
const MAX_SUGGESTED_EDITS: usize = 2;

/// The headings of the table `pandra ps` prints and the resume picker shows, in the order of
/// [`session_cells`].
pub const SESSION_COLUMNS: [&str; 7] = [
    "SESSION", "NAME", "AGENT", "HARNESS", "STATUS", "LAST RUN", "UPDATED",
];

/// The columns of [`SESSION_COLUMNS`] a terminal too narrow for the rows shortens: the name and
/// the agent, the free text among them.
pub const SESSION_CUTTABLE: [usize; 2] = [1, 2];

/// The cells of `session`'s row under [`SESSION_COLUMNS`]: its short ID, its name or `-`, the
/// agent's identity, the harness, its state, how its last run ended or `-`, and when it was last
/// active relative to `now`.
///
/// The cells are not escaped: the agent's identity comes from a project, and whoever shows the
/// row escapes it for its medium.
pub fn session_cells(session: &SessionSummary, now: SystemTime) -> [String; 7] {
    [
        session.session_id.short(),
        session
            .name
            .as_ref()
            .map_or_else(|| "-".to_owned(), |name| name.as_str().to_owned()),
        session.agent.clone(),
        session.harness.as_str().to_owned(),
        state_name(session.state).to_owned(),
        session
            .last_run_outcome
            .map_or("-", Outcome::as_str)
            .to_owned(),
        relative_time(&session.updated_at, now),
    ]
}

/// The name of `state`, as JSON spells it.
pub fn state_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Creating => "creating",
        SessionState::Active => "active",
        SessionState::Idle => "idle",
        SessionState::Unavailable => "unavailable",
        SessionState::Removing => "removing",
    }
}

/// The sessions in the data directory and the records that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionListing {
    /// Every valid session, the most recently active first.
    pub sessions: Vec<SessionRecord>,
    /// A `record_invalid` warning for each record that cannot be used. The warnings of records of
    /// an older form come last, and the last of them carries in `details.remediation` the step that
    /// removes all their sessions.
    pub warnings: Vec<Issue>,
}

/// The session records for reading only, which creates nothing; `None` when the data directory
/// does not exist yet, which holds no session.
///
/// # Errors
///
/// `io_error` when the data directory cannot be looked at or resolved.
pub(crate) fn read_only_sessions(cx: &Context) -> Result<Option<Sessions>, OpError> {
    let data = cx.dirs().data_dir();
    let exists = data.try_exists().map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot read {}: {error}", Untrusted(data.display())),
        )
    })?;
    if !exists {
        return Ok(None);
    }
    Ok(Some(Sessions::read_only(cx.dirs())?))
}

/// Lists the sessions, each in the state a reader derives for it: one whose owner died shows as
/// `idle` or `unavailable`, and nothing is written or created. They are ordered by last activity,
/// newest first; ties go by creation, newest first, then by ID, highest first.
///
/// # Errors
///
/// `io_error` when the records cannot be listed or read.
pub fn list_sessions(cx: &Context) -> Result<SessionListing, OpError> {
    let parts = list_session_parts(cx)?;
    let mut warnings = parts.warnings;
    warnings.extend(removable_warnings(cx, parts.removable.iter()));
    Ok(SessionListing {
        sessions: parts.sessions,
        warnings,
    })
}

/// What [`list_sessions`] reads, with the sessions whose records a forced removal removes kept
/// apart, each with its warning, which carries no step.
#[derive(Debug)]
pub(crate) struct SessionParts {
    /// The sessions whose records can be read, ordered as [`list_sessions`] orders them.
    pub(crate) sessions: Vec<SessionRecord>,
    /// The warnings of the records that a newer Pandra wrote.
    pub(crate) warnings: Vec<Issue>,
    /// The sessions whose records are damaged or of an older form, in the listing's order.
    pub(crate) removable: Vec<RemovableSession>,
}

/// A session whose record is damaged or of an older form.
#[derive(Debug)]
pub(crate) struct RemovableSession {
    /// The ID its path names.
    pub(crate) id: SessionId,
    /// Whether the record is of an older form rather than damaged.
    pub(crate) older_form: bool,
    /// Its `record_invalid` warning, without a step.
    pub(crate) warning: Issue,
}

/// Lists the sessions as [`list_sessions`] does, with the sessions whose records a forced removal
/// removes kept apart.
///
/// # Errors
///
/// As for [`list_sessions`].
pub(crate) fn list_session_parts(cx: &Context) -> Result<SessionParts, OpError> {
    let mut parts = SessionParts {
        sessions: Vec::new(),
        warnings: Vec::new(),
        removable: Vec::new(),
    };
    let Some(sessions) = read_only_sessions(cx)? else {
        return Ok(parts);
    };
    for listed in sessions.list()? {
        let (id, shown) = match listed {
            Listed::Record(mut record) => (
                record.id,
                sessions.effective_state(&record).map(|state| {
                    record.state = state;
                    record
                }),
            ),
            Listed::Invalid { id, path, problem } => {
                (id, Err(SessionError::Invalid { path, problem }))
            }
        };
        match shown {
            Ok(record) => parts.sessions.push(record),
            // Also a record that became unusable after it was listed.
            Err(SessionError::Invalid { path, problem }) => {
                let warning = record_invalid(&path, &problem);
                if problem.is_removable() {
                    parts.removable.push(RemovableSession {
                        id,
                        older_form: problem.is_older_form(),
                        warning,
                    });
                } else {
                    parts.warnings.push(warning);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    parts
        .sessions
        .sort_by_key(|record| Reverse((record.updated_at, record.created_at, record.id)));
    Ok(parts)
}

/// The warnings of the sessions `removable`, the last with the one step that removes them all.
/// It takes each warning and its ID in one pass, so a filter that reads the records again
/// decides once for both, and the step never names a session whose warning is not shown.
pub(super) fn removable_warnings<'a>(
    cx: &Context,
    removable: impl IntoIterator<Item = &'a RemovableSession>,
) -> Vec<Issue> {
    let (ids, mut warnings): (Vec<String>, Vec<Issue>) = removable
        .into_iter()
        .map(|session| (session.id.to_string(), session.warning.clone()))
        .unzip();
    if let Some(details) = warnings.last_mut().and_then(|last| last.details.as_mut()) {
        details["remediation"] = json!([removal_step(cx, &ids).step()]);
    }
    warnings
}

/// Finds the session that `selector` names in `listing`.
///
/// # Errors
///
/// `session_not_found` when no session matches, naming at most 3 session names close to a
/// selector that is not a full ID, and `session_ambiguous` when several do, listing at most 10 of
/// them with their short ID, name, and agent, and how many there are.
pub fn find_session<'a>(
    listing: &'a SessionListing,
    selector: &SessionSelector,
) -> Result<&'a SessionRecord, OpError> {
    let named = |name: &SessionName| -> Vec<&SessionRecord> {
        listing
            .sessions
            .iter()
            .filter(|record| record.name.as_ref() == Some(name))
            .collect()
    };
    let matches: Vec<&SessionRecord> = match selector {
        SessionSelector::Id(id) => listing.sessions.iter().filter(|r| r.id == *id).collect(),
        SessionSelector::Name(name) => named(name),
        // A name before an ID prefix, as Docker resolves a container.
        SessionSelector::NameOrPrefix(text) => match named(text).as_slice() {
            [] => listing
                .sessions
                .iter()
                .filter(|record| record.id.to_string().starts_with(text.as_str()))
                .collect(),
            found => found.to_vec(),
        },
    };
    match matches.as_slice() {
        [] => Err(no_match(selector, &listing.sessions)),
        [record] => Ok(record),
        _ => Err(ambiguous(selector, &matches)),
    }
}

/// The `session_not_found` error for a `selector` that matches none of `sessions`, naming the
/// names of `sessions` closest to a selector that is not a full ID.
pub(crate) fn no_match(selector: &SessionSelector, sessions: &[SessionRecord]) -> OpError {
    let text = selector_text(selector);
    let closest = match selector {
        SessionSelector::Id(_) => Vec::new(),
        SessionSelector::Name(_) | SessionSelector::NameOrPrefix(_) => {
            closest_names(&text, sessions)
        }
    };
    let named = match closest.as_slice() {
        [] => String::new(),
        [name] => format!("; the closest name is {name}"),
        names => format!("; the closest names are {}", names.join(", ")),
    };
    let error = OpError::new(
        ErrorCode::SessionNotFound,
        format!("no session matches {text}{named}"),
    )
    .with_remediation(ps_step());
    if closest.is_empty() {
        error
    } else {
        error.with_details(json!({ "closest": closest }))
    }
}

/// The names of `sessions` close to `text`, the closest first and, among equally close names, in
/// the order of `sessions`: those within a few edits of it, and those that begin with it or that it
/// begins with, apart from names of a full ID's shape.
fn closest_names<'a>(text: &str, sessions: &'a [SessionRecord]) -> Vec<&'a str> {
    let mut seen = BTreeSet::new();
    let mut close: Vec<(usize, &str)> = Vec::new();
    for name in sessions.iter().filter_map(|record| record.name.as_ref()) {
        let name = name.as_str();
        // A name of a full ID's shape would be read back as an ID, which selects another session.
        if name.parse::<SessionId>().is_ok() || !seen.insert(name) {
            continue;
        }
        let apart = name.len().abs_diff(text.len());
        let distance = if name.starts_with(text) || text.starts_with(name) {
            apart
        } else if apart > MAX_SUGGESTED_EDITS {
            // The distance is at least the difference in length.
            continue;
        } else {
            match strsim::levenshtein(text, name) {
                distance if distance <= MAX_SUGGESTED_EDITS => distance,
                _ => continue,
            }
        };
        close.push((distance, name));
    }
    // A stable sort, which keeps the order of `sessions` among equally close names.
    close.sort_by_key(|(distance, _)| *distance);
    close
        .into_iter()
        .take(MAX_SUGGESTED_NAMES)
        .map(|(_, name)| name)
        .collect()
}

/// The selector as the user wrote it, after lowercasing. Its grammar admits only hex digits and
/// name characters, so it needs no escaping.
fn selector_text(selector: &SessionSelector) -> String {
    match selector {
        SessionSelector::Id(id) => id.to_string(),
        SessionSelector::Name(name) | SessionSelector::NameOrPrefix(name) => name.to_string(),
    }
}

/// The error for a `selector` that `matches` several sessions.
fn ambiguous(selector: &SessionSelector, matches: &[&SessionRecord]) -> OpError {
    let listed = &matches[..matches.len().min(MAX_LISTED_MATCHES)];
    let shown: Vec<String> = listed
        .iter()
        .map(|record| {
            format!(
                "{} ({}, {})",
                record.id.short(),
                record.name.as_ref().map_or("no name", SessionName::as_str),
                Untrusted(record.agent.identity.to_string())
            )
        })
        .collect();
    let more = match matches.len() - listed.len() {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    let message = format!(
        "{} matches {} sessions: {}{more}",
        selector_text(selector),
        matches.len(),
        shown.join(", ")
    );
    let sessions: Vec<_> = listed
        .iter()
        .map(|record| {
            json!({
                "session_id": record.id,
                "name": record.name,
                "agent": record.agent.identity,
            })
        })
        .collect();
    OpError::new(ErrorCode::SessionAmbiguous, message)
        .with_details(json!({ "count": matches.len(), "sessions": sessions }))
}

/// The warning that the record at `path` cannot be used because of `problem`.
fn record_invalid(path: &Path, problem: &RecordProblem) -> Issue {
    Issue {
        code: IssueCode::RecordInvalid,
        message: format!(
            "{}: the session record cannot be used: {problem}",
            Escaped(path.display())
        ),
        details: Some(json!({ "path": path.to_string_lossy() })),
    }
}

/// The step, one command, that removes the sessions `ids`, whose records are damaged or of an older
/// form.
fn removal_step(cx: &Context, ids: &[String]) -> Remediation {
    let what = if ids.len() == 1 {
        "the session whose record is"
    } else {
        "the sessions whose records are"
    };
    let args = ["session", "remove", "--force"]
        .into_iter()
        .chain(ids.iter().map(String::as_str));
    Remediation {
        command: pandra_command(cx, args),
        // It removes sessions the user did not name, with their workspaces and harness homes.
        needs_user: true,
        description: format!("remove {what} damaged or of an older form"),
    }
}
