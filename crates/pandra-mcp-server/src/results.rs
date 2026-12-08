//! A command's output as a tool's result: one text block, which `list_agents`, `wait_sessions`,
//! and `read_logs` combine or render from their commands' outputs.

use pandra_backend::{ProgramRun, ScriptEnd};
use pandra_ops::OpError;
use pandra_ops::session::log_text;
use pandra_package::Untrusted;
use pandra_protocol::{
    ErrorCode, ErrorDocument, ErrorObject, Issue, LogEvent, SCHEMA_VERSION, SessionWaitDocument,
    json_line,
};
use rmcp::model::{CallToolResult, ContentBlock};

use crate::command::MAX_OUTPUT;

/// The line that ends a log cut at the bound on a command's output.
const LOG_CUT: &str = "… log cut at 16 MiB; item, tail, or since shows the rest";

/// The result of a call that fails with `error`.
pub(crate) fn failed(error: &OpError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(line(error.to_error_object()))])
}

/// The result of a command whose output is its document: the output, an error when the command
/// did not exit 0.
pub(crate) fn output(run: &ProgramRun) -> CallToolResult {
    match kept(run) {
        Ok((text, 0)) => ok(text),
        Ok((text, _)) => error(text),
        Err(error) => failed(&error),
    }
}

/// The result of `list_agents`: the guild's document unless the directory has no guild, then the
/// agents' document, each on a line of its own.
pub(crate) fn agents(guild: &ProgramRun, agents: &ProgramRun) -> CallToolResult {
    let guild = match kept(guild) {
        Ok((text, 0)) => Some(text),
        Ok((text, _)) => match serde_json::from_str::<ErrorDocument>(&text) {
            Ok(document) if document.error.code == ErrorCode::GuildNotFound => None,
            _ => return error(text),
        },
        Err(error) => return failed(&error),
    };
    match kept(agents) {
        Ok((text, 0)) => ok(guild
            .into_iter()
            .chain([text])
            .collect::<Vec<_>>()
            .join("\n")),
        Ok((text, _)) => error(text),
        Err(error) => failed(&error),
    }
}

/// The result of `wait_sessions`: a line for each session, in order, the `session wait`
/// document or an error document; `None` for a session whose command did not answer in time, and
/// an error for one whose command could not run. An error when any line is an error document.
pub(crate) fn waited(
    sessions: &[String],
    runs: Vec<Option<Result<ProgramRun, OpError>>>,
) -> CallToolResult {
    let mut any_error = false;
    let lines: Vec<String> = sessions
        .iter()
        .zip(runs)
        .map(|(session, run)| {
            wait_line(session, run).unwrap_or_else(|line| {
                any_error = true;
                line
            })
        })
        .collect();
    let text = lines.join("\n");
    if any_error { error(text) } else { ok(text) }
}

/// The line of one session of `wait_sessions`, told by its shape rather than by its exit code,
/// which is the run's own; an error document as the error.
fn wait_line(session: &str, run: Option<Result<ProgramRun, OpError>>) -> Result<String, String> {
    let error_line = |error: OpError| line(error.to_error_object());
    let Some(run) = run else {
        return Err(error_line(OpError::new(
            ErrorCode::Interrupted,
            format!(
                "the wait for {} ran out of time; call wait_sessions again",
                Untrusted(session)
            ),
        )));
    };
    let (text, _) = run.and_then(|run| kept(&run)).map_err(error_line)?;
    if serde_json::from_str::<SessionWaitDocument>(&text).is_ok() {
        return Ok(text);
    }
    if serde_json::from_str::<ErrorDocument>(&text).is_ok() {
        return Err(text);
    }
    Err(error_line(OpError::new(
        ErrorCode::IoError,
        "pandra session wait printed no document",
    )))
}

/// The result of `read_logs`: the log as `pandra logs` writes it for people, from the lines of
/// `pandra logs --json`, or the error document of the command's failure; and the warnings that
/// `pandra logs` writes on standard error. A log whose text would pass [`MAX_OUTPUT`] ends with
/// its last whole entry within it, as one past the bound on the command's output does, and an
/// error the command printed after that entry is still the result.
pub(crate) fn logs(run: &ProgramRun) -> (CallToolResult, Vec<Issue>) {
    let mut cut = run.end == ScriptEnd::StdoutTooLarge;
    let stdout = run.stdout.as_deref().unwrap_or_default();
    let mut lines: Vec<&[u8]> = stdout.split_inclusive(|&byte| byte == b'\n').collect();
    // What follows the last newline of a log cut at its bound is an entry cut in the middle.
    if cut && lines.last().is_some_and(|line| !line.ends_with(b"\n")) {
        lines.pop();
    }
    let mut log = String::new();
    let mut warnings = Vec::new();
    // Once the text is full, the lines are still read for the warnings and the error after it.
    let mut full = false;
    for (index, text) in lines.iter().enumerate() {
        match serde_json::from_slice::<LogEvent>(text) {
            Ok(LogEvent::Error(object)) => return (error(line(object)), warnings),
            Ok(LogEvent::Warning(issue)) => warnings.push(issue),
            Ok(_) if full => {}
            Ok(event) => {
                let shown = log_text(&event);
                // The cut line is kept room for, so the text never passes the bound.
                if log.len() + shown.len() + LOG_CUT.len() > MAX_OUTPUT {
                    full = true;
                    cut = true;
                } else {
                    log.push_str(&shown);
                }
            }
            // `pandra logs --json` prints a failure before its log starts as an error document.
            Err(_) if index == 0 && serde_json::from_slice::<ErrorDocument>(text).is_ok() => {
                let document = String::from_utf8_lossy(text).trim_end().to_owned();
                return (error(document), warnings);
            }
            Err(_) => {
                let failure = OpError::new(
                    ErrorCode::IoError,
                    "pandra logs printed a line that is no log event",
                );
                return (failed(&failure), warnings);
            }
        }
    }
    if cut {
        log.push_str(LOG_CUT);
    }
    log.truncate(log.trim_end_matches('\n').len());
    let result = match run.end {
        ScriptEnd::Exited(code) if code != 0 => error(log),
        ScriptEnd::Interrupted => failed(&interrupted()),
        _ => ok(log),
    };
    (result, warnings)
}

/// A command's kept output without its trailing newlines, and its exit code.
///
/// # Errors
///
/// The `io_error` of output past the bound, and `interrupted` for a command the server stopped.
fn kept(run: &ProgramRun) -> Result<(String, i32), OpError> {
    match run.end {
        ScriptEnd::Exited(code) => {
            let stdout = run.stdout.as_deref().unwrap_or_default();
            let text = String::from_utf8_lossy(stdout);
            Ok((text.trim_end_matches('\n').to_owned(), code))
        }
        ScriptEnd::StdoutTooLarge => Err(OpError::new(
            ErrorCode::IoError,
            "the command printed more than the 16 MiB the server keeps of its output",
        )),
        ScriptEnd::Interrupted => Err(interrupted()),
    }
}

/// The error of a command the server stopped, as the call was cancelled or the server is
/// stopping.
pub(crate) fn interrupted() -> OpError {
    OpError::new(ErrorCode::Interrupted, "the server stopped the command")
}

/// The error document of `error` on one line, as the CLI prints it.
fn line(error: ErrorObject) -> String {
    let document = ErrorDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        error,
    };
    json_line(&document).trim_end().to_owned()
}

fn ok(text: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn error(text: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text)])
}

#[cfg(test)]
mod tests;
