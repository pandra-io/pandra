//! Where a run sits in a tree of nested invocations, read from its parent's run record.

use pandra_protocol::{CommandLine, ErrorCode, Issue, IssueCode, RunId, SessionId};
use pandra_state::{NestedLimits, RunAncestry, RunRecord, Sessions};
use serde_json::json;

use super::select::ps_step;
use crate::context::{RUN_VAR, is_nested_env};
use crate::{Context, OpError, Remediation};

/// Whether this invocation is nested: its environment has a non-empty `PANDRA_RUN_ID`.
pub(crate) fn is_nested(cx: &Context) -> bool {
    is_nested_env(cx.env_vars())
}

/// Why the run `PANDRA_RUN_ID` names cannot be used as a parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParentRunError {
    /// The value is not a run ID.
    Malformed,
    /// No record of the run exists.
    NoRecord,
    /// The run's record, or the store that holds it, cannot be read.
    Unreadable,
}

impl ParentRunError {
    /// The reason as `parent_run_not_found` details name it.
    fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::NoRecord => "no_record",
            Self::Unreadable => "unreadable",
        }
    }
}

/// The run `PANDRA_RUN_ID` names, the one this invocation was started in, and its record, or
/// `None` at the top level. `sessions` is `None` when the data directory does not exist, which
/// holds no record.
///
/// # Errors
///
/// Why the parent cannot be read.
pub(crate) fn calling_run(
    cx: &Context,
    sessions: Option<&Sessions>,
) -> Result<Option<(RunId, RunRecord)>, ParentRunError> {
    let Some(parent_id) = calling_run_id(cx)? else {
        return Ok(None);
    };
    let Some(sessions) = sessions else {
        return Err(ParentRunError::NoRecord);
    };
    match sessions.read_run(&parent_id) {
        Ok(Some(parent)) => Ok(Some((parent_id, parent))),
        Ok(None) => Err(ParentRunError::NoRecord),
        Err(_) => Err(ParentRunError::Unreadable),
    }
}

/// The run `PANDRA_RUN_ID` names, without reading its record, or `None` at the top level.
///
/// # Errors
///
/// [`ParentRunError::Malformed`] when the value is not a run ID.
pub(crate) fn calling_run_id(cx: &Context) -> Result<Option<RunId>, ParentRunError> {
    let Some(value) = cx.env_vars().get(RUN_VAR).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    // A value that is not UTF-8 is malformed, not unset.
    value
        .to_str()
        .and_then(|text| text.parse().ok())
        .map(Some)
        .ok_or(ParentRunError::Malformed)
}

/// The session that the run this invocation was started in has active now, which a command that
/// is given no session shows.
///
/// # Errors
///
/// `usage_error` outside a run; `session_not_found` when `PANDRA_RUN_ID` names no run with a
/// usable record, or a run that has no session yet.
pub(crate) fn calling_session(cx: &Context) -> Result<SessionId, OpError> {
    let outside = || {
        OpError::new(
            ErrorCode::UsageError,
            "session inspect needs a SESSION outside a Pandra run",
        )
        .with_remediation(ps_step())
    };
    // Checked first, so that a usage error touches nothing on disk.
    if !is_nested(cx) {
        return Err(outside());
    }
    let sessions = cx.sessions()?;
    match calling_run(cx, Some(&sessions)) {
        Ok(Some((run, record))) => active_session(&run, &record),
        Ok(None) => Err(outside()),
        // The steps of a run's refusal would only lead back to the usage error here.
        Err(reason) => {
            let issue = parent_not_found(reason).issue;
            Err(
                OpError::new(ErrorCode::SessionNotFound, issue.message.clone())
                    .with_issues([issue])
                    .with_remediation(ps_step()),
            )
        }
    }
}

/// The session that the run `run` has active now, which `session inspect --run` shows.
///
/// # Errors
///
/// `session_not_found` when `run` has no record or no session yet; `record_invalid` or
/// `io_error` when its record cannot be read.
pub(crate) fn run_session(sessions: &Sessions, run: &RunId) -> Result<SessionId, OpError> {
    Ok(run_and_session(sessions, run)?.0)
}

/// The session the run `run` has active now, and the run's record.
///
/// # Errors
///
/// `session_not_found` when there is no such run, or it has no session yet, and the errors of
/// reading its record.
pub(crate) fn run_and_session(
    sessions: &Sessions,
    run: &RunId,
) -> Result<(SessionId, RunRecord), OpError> {
    let Some(record) = sessions.read_run(run)? else {
        return Err(
            OpError::new(ErrorCode::SessionNotFound, format!("there is no run {run}"))
                .with_remediation(ps_step()),
        );
    };
    Ok((active_session(run, &record)?, record))
}

/// The session `record`, the record of `run`, has active now.
fn active_session(run: &RunId, record: &RunRecord) -> Result<SessionId, OpError> {
    record.active_session.ok_or_else(|| {
        OpError::new(
            ErrorCode::SessionNotFound,
            format!("run {run} has no session yet"),
        )
        .with_remediation(ps_step())
    })
}

/// Why a run may not start nested: the problem and the steps that fix it. The issue carries no
/// steps itself, so a caller that reports several problems together keeps them apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AncestryError {
    /// What is wrong.
    pub(crate) issue: Issue,
    /// The steps that fix it, possibly none.
    pub(crate) remediation: Vec<Remediation>,
}

/// The ancestry of the run `own_run`: the root of a tree unless `PANDRA_RUN_ID` names the
/// run whose agent started this one; and the nested limits the run records. A root run records
/// `limits_at_root`, from its configuration; a child records its parent's copy of the root's
/// limits, which bound its depth, so a child's own configuration cannot raise them.
///
/// The parent's record is in the data directory, where an agent can write, so a variable that is
/// not an ID, a run without a usable record, and a depth beyond the maximum are errors.
/// `sessions` is `None` when the data directory does not exist.
///
/// # Errors
///
/// `parent_run_not_found` for the first two, `nesting_depth_exceeded` for the last.
pub(crate) fn ancestry(
    cx: &Context,
    sessions: Option<&Sessions>,
    own_run: &RunId,
    limits_at_root: NestedLimits,
) -> Result<(RunAncestry, NestedLimits), AncestryError> {
    let root = RunAncestry::root(*own_run);
    let Some((parent_id, parent)) = calling_run(cx, sessions).map_err(parent_not_found)? else {
        return Ok((root, limits_at_root));
    };
    let ancestry = RunAncestry {
        parent_run: Some(parent_id),
        parent_session: parent.active_session,
        root_run: parent.ancestry.root_run,
        depth: depth_below(&parent)?,
    };
    Ok((ancestry, parent.nested))
}

/// The depth a run that `parent`'s agent starts gets: one below it, within the limits `parent`
/// carries.
///
/// # Errors
///
/// `nesting_depth_exceeded` when that is beyond the maximum.
fn depth_below(parent: &RunRecord) -> Result<u32, AncestryError> {
    // Saturating: a hostile record with the largest depth must not wrap around to a shallow one.
    let depth = parent.ancestry.depth.saturating_add(1);
    let max = parent.nested.max_depth;
    if depth > max {
        return Err(AncestryError {
            issue: Issue {
                code: IssueCode::NestingDepthExceeded,
                message: format!("this run would nest {depth} levels deep; the maximum is {max}"),
                details: Some(json!({"depth": depth, "max_depth": max})),
            },
            remediation: Vec::new(),
        });
    }
    Ok(depth)
}

/// What would stop every run this invocation starts, by the check a run's preflight makes:
/// `nesting_depth_exceeded` or `parent_run_not_found`; `None` at the top level and within the
/// limit. Read only, without a run of its own.
pub(crate) fn nested_blocker(cx: &Context) -> Option<Issue> {
    if !is_nested(cx) {
        return None;
    }
    let Ok(sessions) = Sessions::read_only(cx.dirs()) else {
        return Some(parent_not_found(ParentRunError::Unreadable).issue);
    };
    match calling_run(cx, Some(&sessions)) {
        Ok(Some((_, parent))) => depth_below(&parent).err().map(|error| error.issue),
        Ok(None) => None,
        Err(reason) => Some(parent_not_found(reason).issue),
    }
}

/// The error for a parent run that cannot give a depth, with why in its details.
pub(crate) fn parent_not_found(reason: ParentRunError) -> AncestryError {
    AncestryError {
        issue: Issue {
            code: IssueCode::ParentRunNotFound,
            // Checking the parent run is not a step before the fix: it fixes nothing.
            message: format!(
                "{RUN_VAR} does not name a run with a usable record; `pandra ps -a` lists the runs"
            ),
            details: Some(json!({"reason": reason.as_str()})),
        },
        remediation: vec![Remediation {
            command: CommandLine::new(["unset", RUN_VAR]),
            needs_user: true,
            description: "run Pandra outside the agent".to_owned(),
        }],
    }
}

#[cfg(test)]
mod tests {
    use pandra_protocol::SessionId;
    use pandra_state::testing::run_record;
    use pandra_test_support::TempDir;

    use super::*;
    use crate::testing::ContextBuilder;

    fn run_id(n: u8) -> RunId {
        format!("{n:032x}").parse().expect("32 hex digits")
    }

    /// A context whose data directory is inside `temp`, with `PANDRA_RUN_ID` set to `parent`.
    fn context(temp: &TempDir, parent: Option<&std::ffi::OsStr>) -> Context {
        context_with(temp, RUN_VAR, parent)
    }

    /// A context whose data directory is inside `temp`, with the variable `name` set to `value`.
    fn context_with(temp: &TempDir, name: &str, value: Option<&std::ffi::OsStr>) -> Context {
        ContextBuilder::new("/work")
            .var("HOME", temp.path())
            .var("XDG_DATA_HOME", temp.path().join("data"))
            .vars(value.map(|value| (name, value)))
            .build()
            .expect("HOME is set")
    }

    /// Writes the record of run 1 with `depth`, the default limits, and `active_session` 7, and
    /// opens its sessions.
    fn sessions_with_parent(cx: &Context, depth: u32) -> Sessions {
        sessions_with_limits(cx, depth, NestedLimits::default())
    }

    /// As [`sessions_with_parent`], with the root's limits copied as `nested`.
    fn sessions_with_limits(cx: &Context, depth: u32, nested: NestedLimits) -> Sessions {
        let sessions = Sessions::open(cx.dirs()).expect("opens");
        let mut record = run_record(run_id(1));
        if depth > 0 {
            record.ancestry.parent_run = Some(run_id(9));
            record.ancestry.root_run = run_id(9);
        }
        record.ancestry.depth = depth;
        record.active_session = Some(format!("{:032x}", 7).parse::<SessionId>().expect("id"));
        record.nested = nested;
        sessions.write_run(&record).expect("writes");
        sessions
    }

    #[test]
    fn top_level_runs_have_depth_zero() {
        // The last row has no data directory, so no records.
        for (parent, data) in [(None, true), (Some(""), true), (None, false)] {
            let temp = TempDir::new();
            let cx = context(&temp, parent.map(std::ffi::OsStr::new));
            let sessions = data.then(|| Sessions::open(cx.dirs()).expect("opens"));
            let own = run_id(2);
            let (found, _) =
                ancestry(&cx, sessions.as_ref(), &own, NestedLimits::default()).expect("a root");
            assert_eq!(found.depth, 0);
            assert_eq!(found.root_run, own);
            assert_eq!((found.parent_run, found.parent_session), (None, None));
        }
    }

    #[test]
    fn a_parent_variable_alone_is_top_level() {
        let temp = TempDir::new();
        let parent = run_id(1).to_string();
        let cx = context_with(&temp, "PANDRA_PARENT_RUN_ID", Some(parent.as_ref()));
        let sessions = sessions_with_parent(&cx, 0);
        let (found, _) =
            ancestry(&cx, Some(&sessions), &run_id(2), NestedLimits::default()).expect("a root");
        assert_eq!((found.depth, found.parent_run), (0, None));
        assert!(!is_nested(&cx));
    }

    #[test]
    fn child_reads_its_parent_record() {
        let temp = TempDir::new();
        let parent = run_id(1).to_string();
        let cx = context(&temp, Some(parent.as_ref()));
        let sessions = sessions_with_parent(&cx, 0);
        let (found, _) =
            ancestry(&cx, Some(&sessions), &run_id(2), NestedLimits::default()).expect("a child");
        assert_eq!(found.depth, 1);
        assert_eq!(found.parent_run, Some(run_id(1)));
        assert_eq!(found.root_run, run_id(1));
        assert_eq!(
            found.parent_session.map(|id| id.to_string()),
            Some(format!("{:032x}", 7))
        );
    }

    #[test]
    fn unknown_parents_are_refused() {
        let temp = TempDir::new();
        let missing = run_id(5).to_string();
        // The last row has no data directory, so no records.
        for (value, data, reason) in [
            ("xyz", true, "malformed"),
            (missing.as_str(), true, "no_record"),
            (missing.as_str(), false, "no_record"),
        ] {
            let cx = context(&temp, Some(value.as_ref()));
            let sessions = data.then(|| Sessions::open(cx.dirs()).expect("opens"));
            let error = ancestry(&cx, sessions.as_ref(), &run_id(2), NestedLimits::default())
                .expect_err("no such parent");
            assert_eq!(
                (error.issue.code, error.issue.details),
                (
                    IssueCode::ParentRunNotFound,
                    Some(json!({ "reason": reason }))
                ),
                "{value} {data}"
            );
            let commands: Vec<String> = error
                .remediation
                .iter()
                .map(|step| step.command.render())
                .collect();
            assert_eq!(commands, ["unset PANDRA_RUN_ID"]);
        }
    }

    #[test]
    fn depth_above_the_maximum_is_refused() {
        for (parent_depth, depth) in [(1, 2), (u32::MAX, u32::MAX)] {
            let temp = TempDir::new();
            let parent = run_id(1).to_string();
            let cx = context(&temp, Some(parent.as_ref()));
            let sessions = sessions_with_parent(&cx, parent_depth);
            let error = ancestry(&cx, Some(&sessions), &run_id(2), NestedLimits::default())
                .expect_err("too deep");
            assert_eq!(error.issue.code, IssueCode::NestingDepthExceeded);
            assert_eq!(
                error.issue.details,
                Some(json!({"depth": depth, "max_depth": 1}))
            );
            assert_eq!(error.remediation, []);
        }
    }

    #[test]
    fn max_depth_comes_from_the_parent_record() {
        let parent = run_id(1).to_string();
        // A child's own configuration asks for more; the root's copy in the parent decides.
        let generous = NestedLimits { max_depth: 10 };
        let three = NestedLimits { max_depth: 3 };
        let temp = TempDir::new();
        let cx = context(&temp, Some(parent.as_ref()));
        let sessions = sessions_with_limits(&cx, 2, three);
        let (found, recorded) =
            ancestry(&cx, Some(&sessions), &run_id(2), generous).expect("depth 3 is allowed");
        assert_eq!((found.depth, recorded), (3, three));

        let temp = TempDir::new();
        let cx = context(&temp, Some(parent.as_ref()));
        let two = NestedLimits { max_depth: 2 };
        let sessions = sessions_with_limits(&cx, 2, two);
        let error = ancestry(&cx, Some(&sessions), &run_id(2), generous).expect_err("too deep");
        assert_eq!(error.issue.code, IssueCode::NestingDepthExceeded);
        assert_eq!(
            error.issue.details,
            Some(json!({"depth": 3, "max_depth": 2}))
        );
    }

    #[test]
    fn a_root_records_its_own_limits() {
        let temp = TempDir::new();
        let cx = context(&temp, None);
        let sessions = Sessions::open(cx.dirs()).expect("opens");
        let limits = NestedLimits { max_depth: 4 };
        let (_, recorded) = ancestry(&cx, Some(&sessions), &run_id(2), limits).expect("a root");
        assert_eq!(recorded, limits);
    }
}
