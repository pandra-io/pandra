//! Nested invocations, started by an agent inside a run: they change no configuration and approve
//! no package.

use pandra_protocol::{CommandLine, ErrorCode};

use crate::session::ancestry::is_nested;
use crate::{Context, OpError, Remediation};

/// Whether this invocation runs inside an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invocation {
    /// Started by a user.
    TopLevel,
    /// Started by an agent inside a run.
    Nested,
}

/// `Nested` when `PANDRA_RUN_ID` is non-empty, `TopLevel` otherwise.
pub fn invocation(cx: &Context) -> Invocation {
    if is_nested(cx) {
        Invocation::Nested
    } else {
        Invocation::TopLevel
    }
}

/// Refuses to approve the package `reference` names in a nested invocation: approving is the
/// user's act, so an agent never approves what it fetched or loaded.
///
/// # Errors
///
/// `nested_refused` in a nested invocation.
pub(crate) fn refuse_nested_approval(cx: &Context, reference: &str) -> Result<(), OpError> {
    if is_nested(cx) {
        return Err(OpError::new(
            ErrorCode::NestedRefused,
            "a nested run cannot approve a package",
        )
        .with_remediation(Remediation {
            command: CommandLine::new(["pandra", "agent", "trust", reference]),
            needs_user: true,
            description: "Ask the user to approve it".to_owned(),
        }));
    }
    Ok(())
}

/// Refuses a configuration write from a nested invocation: one whose environment has a non-empty
/// `PANDRA_RUN_ID`.
///
/// # Errors
///
/// `nested_refused` in a nested invocation.
pub(crate) fn refuse_if_nested(cx: &Context) -> Result<(), OpError> {
    if is_nested(cx) {
        return Err(OpError::new(
            ErrorCode::NestedRefused,
            "a nested run cannot change the configuration; ask the user to run this command",
        ));
    }
    Ok(())
}
