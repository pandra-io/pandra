//! `pandra session wait` and `pandra session stop`: the exit code of a wait, and how the results
//! of both are shown.

use std::io;
use std::process::ExitCode;

use pandra_ops::OpError;
use pandra_protocol::{
    ErrorCode, Outcome, SessionSendDocument, SessionStopDocument, SessionWaitDocument,
    StoppedSession,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::output;
use crate::render::{
    Format, Shown, Style, done_before, error_text, json_or_warnings, lines, shell_lines, titled,
    warnings,
};
use crate::run::{FieldPlacement, render_answer, render_fields, render_interrupted, skills_fields};

/// The exit code of `pandra session wait` when the timeout ends the wait while the run goes on,
/// as `timeout(1)` exits.
pub(crate) const EXIT_TIMEOUT: u8 = 124;

/// The exit code of a run interrupted without an exit code of its own, as a headless run exits.
const EXIT_INTERRUPTED: u8 = 130;

/// The exit code of a run that failed without an exit code of its own.
const EXIT_FAILURE: u8 = 1;

/// Shows how the run `pandra session wait` waited for ended: its warnings, its answer on standard
/// output as a headless run prints it, its error, and the fields of the skills it loaded, or that it
/// still runs; the exit code is the
/// run's, 130 for an owner that died, and 124 at the timeout.
pub(crate) fn render_session_wait(
    style: Style,
    document: &SessionWaitDocument,
) -> io::Result<ExitCode> {
    if style.format == Format::Json {
        output::stdout_json(document)?;
    } else {
        warnings(style, &inert(&document.warnings))?;
        if document.running {
            output::stderr_text(&format!(
                "run {} of session {} is still running\n",
                document.run_id,
                document.session_id.short()
            ))?;
        }
        if let Some(answer) = &document.answer {
            output::stdout_text(&render_answer(answer))?;
        }
        // As a headless run shows its end: an interrupted run as one line.
        match &document.error {
            Some(error) if error.code != ErrorCode::Interrupted => {
                output::stderr_text(&error_text(&inert(error), style.stderr))?;
            }
            None if document.outcome != Some(Outcome::Interrupted) => {}
            _ => output::stderr_text(&render_interrupted(Some(&document.session_id)))?,
        }
        // A running run has no lists yet, so only the end of one prints the fields.
        if !style.quiet
            && let Some(skills) = &document.skills
        {
            output::stderr_text(&render_fields(
                &skills_fields(skills),
                FieldPlacement::Alone,
            ))?;
        }
    }
    Ok(ExitCode::from(wait_exit_code(document)))
}

/// `value` with each line of every string in it written as [`shell_lines`] writes one: the kept
/// events are a file in the data directory, so their text is shown inert, and text the run
/// already escaped shows as it did then.
pub(crate) fn inert<T: Serialize + DeserializeOwned>(value: &T) -> T {
    fn walk(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => {
                *text = shell_lines(text).join("\n");
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            serde_json::Value::Object(fields) => fields.values_mut().for_each(walk),
            _ => {}
        }
    }
    let mut json = serde_json::to_value(value).expect("a protocol value serializes");
    walk(&mut json);
    serde_json::from_value(json).expect("only the text of its strings changed")
}

/// The exit code of `pandra session wait` for `document`.
fn wait_exit_code(document: &SessionWaitDocument) -> u8 {
    if document.running {
        return EXIT_TIMEOUT;
    }
    ended_exit_code(document.exit_code, document.outcome)
}

/// The exit code of a wait for something that ended with `exit_code` and `outcome`.
pub(crate) fn ended_exit_code(exit_code: Option<i32>, outcome: Option<Outcome>) -> u8 {
    match (exit_code, outcome) {
        // The record is a file an agent can write, so a code no process exits with is a failure.
        (Some(code), _) => u8::try_from(code).unwrap_or(EXIT_FAILURE),
        (None, Some(Outcome::Interrupted)) => EXIT_INTERRUPTED,
        (None, Some(Outcome::Completed)) => 0,
        (None, _) => EXIT_FAILURE,
    }
}

/// Shows the sessions `pandra session stop` handled, one line each.
pub(crate) fn render_session_stop(style: Style, document: &SessionStopDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&stopped_sessions_text(&document.stopped))
}

/// Shows the session `pandra session send` reached: `Sent a message to session ID`, with its name
/// when it has one.
pub(crate) fn render_session_send(style: Style, document: &SessionSendDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let id = titled(document.session_id, document.name.as_ref());
    output::stdout_text(&format!("Sent a message to session {id}\n"))
}

/// Shows the sessions handled before `pandra session stop` failed, which the error carries in its
/// details. The error follows on standard error.
pub(crate) fn render_session_stop_partial(_style: Style, error: &OpError) -> io::Result<()> {
    output::stdout_text(&stopped_sessions_text(&done_before(error, "stopped")))
}

/// One line per handled session, with its full ID and its name.
fn stopped_sessions_text(stopped: &[StoppedSession]) -> String {
    lines(stopped.iter().map(|session| {
        let id = titled(session.session_id, session.name.as_ref());
        match session.run_id {
            Some(_) => format!("Stopped session {id}"),
            None => format!("Session {id} is not running"),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_without_an_exit_code_exits_by_its_outcome() {
        let ended = |outcome: &str| -> SessionWaitDocument {
            serde_json::from_value(serde_json::json!({
                "schema_version": "1.0",
                "session_id": "32af0aad919b4a84aacc8dc06c4dd2c0",
                "run_id": "b7a5a4aaf2b544fc87989ea68f08a1ef",
                "running": false,
                "outcome": outcome,
                "exit_code": null,
                "usage": null,
                "answer": null,
                "error": null,
                "warnings": [],
            }))
            .expect("a wait document")
        };
        assert_eq!(wait_exit_code(&ended("interrupted")), 130);
        assert_eq!(wait_exit_code(&ended("completed")), 0);
        assert_eq!(wait_exit_code(&ended("failed")), 1);
    }
}
