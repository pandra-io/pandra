//! Tasks of the Tasks extension: the task `run_agent` and `resume_session` answer with, and
//! `tasks/get` and `tasks/cancel`, answered from Pandra's records, so a task outlives the server.
//! A task's ID is the ID of the run its call started.

use std::time::Duration;

use pandra_ops::session::{StopSessionsRequest, find_run, session_stop, wait_for_run};
use pandra_ops::{Context, OpError};
use pandra_protocol::{
    DetachedRunDocument, ErrorCode, Outcome, RunId, SessionWaitDocument, json_line,
};
use pandra_state::RunRecord;
use rmcp::ErrorData as McpError;
use rmcp::model::{
    CallToolResult, ContentBlock, CreateTaskResult, DetailedTask, GetTaskResult, Task, TaskPayload,
    TaskStatus,
};

use crate::command::MAX_OUTPUT;

/// How often a client is asked to poll a task, in milliseconds.
const POLL_INTERVAL_MS: u64 = 10_000;

/// How many slots a `tasks/get` or `tasks/cancel` takes: the run's kept events it may read are
/// 64 MiB, four times what a command's slot keeps.
pub(crate) const TASK_SLOTS: u32 = 4;

/// How long `tasks/cancel` takes at most, from its arrival to its answer.
pub(crate) const CANCEL_WAIT: Duration = Duration::from_secs(25);

/// The longest text of a task's result: what the slots a task takes keep.
const MAX_TEXT: usize = 4 * MAX_OUTPUT;

/// The task of the run that `detached` names.
///
/// # Errors
///
/// The errors of reading the run's records.
pub(crate) fn created(
    cx: &Context,
    detached: &DetachedRunDocument,
) -> Result<CreateTaskResult, OpError> {
    let run = detached
        .session
        .run_id
        .expect("a detached run's session event names its run");
    let (_, record) = find_run(cx, &run)?;
    Ok(CreateTaskResult::new(task(run, &record)))
}

/// The task of `run`: `working` while it runs, `completed` with the result `wait_sessions` gives
/// for the run once it has ended.
///
/// # Errors
///
/// `-32602` for a run that has no record, and `-32603` for a record that cannot be read.
pub(crate) async fn get(cx: &Context, run: RunId) -> Result<GetTaskResult, McpError> {
    let (session, record) = find_run(cx, &run).map_err(|error| unknown_or_internal(&error))?;
    let document = wait_for_run(cx, session, run, Some(Duration::ZERO))
        .await
        .map_err(|error| unknown_or_internal(&error))?;
    let task = task(run, &record);
    let detailed = if document.running {
        DetailedTask::new(task, TaskPayload::Working)
    } else {
        DetailedTask::new(
            task,
            TaskPayload::Completed {
                result: completed(&document),
            },
        )
    };
    Ok(GetTaskResult::new(detailed))
}

/// Stops `run`, the run of a task, as `pandra session stop` does while it runs, which
/// `wait_for_run` reports only for its session's last run; any outcome of the stop is an empty
/// answer, since `tasks/get` reports how the run ended.
///
/// # Errors
///
/// `-32602` for a run that has no record, and `-32603` for a record that cannot be read.
pub(crate) async fn cancel(cx: &Context, run: RunId) -> Result<(), McpError> {
    let (session, _) = find_run(cx, &run).map_err(|error| unknown_or_internal(&error))?;
    let document = wait_for_run(cx, session, run, Some(Duration::ZERO))
        .await
        .map_err(|error| unknown_or_internal(&error))?;
    if document.running {
        let _ = session_stop(
            cx,
            StopSessionsRequest {
                sessions: vec![session.to_string()],
            },
        )
        .await;
    }
    Ok(())
}

/// The task of `run`, working, with the times of its record and the polling the extension asks
/// for.
fn task(run: RunId, record: &RunRecord) -> Task {
    let created = record.started_at.to_string();
    let updated = record
        .ended_at
        .map_or_else(|| created.clone(), |ended| ended.to_string());
    Task::new(run.to_string(), TaskStatus::Working, created, updated)
        .with_poll_interval_ms(POLL_INTERVAL_MS)
}

/// The result of a task whose run has ended: the `session wait` document as `wait_sessions` gives
/// it, an error unless the run completed.
fn completed(document: &SessionWaitDocument) -> serde_json::Map<String, serde_json::Value> {
    let text = json_line(document);
    let text = text.trim_end();
    let result = if text.len() > MAX_TEXT {
        crate::results::failed(&OpError::new(
            ErrorCode::IoError,
            "the run's report is longer than the server keeps",
        ))
    } else if document.outcome == Some(Outcome::Completed) {
        CallToolResult::success(vec![ContentBlock::text(text)])
    } else {
        CallToolResult::error(vec![ContentBlock::text(text)])
    };
    match serde_json::to_value(result) {
        Ok(serde_json::Value::Object(object)) => object,
        _ => unreachable!("a tool's result is a JSON object"),
    }
}

/// The run a task ID names.
pub(crate) fn parse(id: &str) -> Result<RunId, McpError> {
    id.parse()
        .map_err(|_| McpError::invalid_params("no task has this ID", None))
}

/// `-32602` for a run or session that is not there, `-32603` for any other failure.
fn unknown_or_internal(error: &OpError) -> McpError {
    match error.code() {
        ErrorCode::SessionNotFound | ErrorCode::RunNotFound => {
            McpError::invalid_params("no task has this ID", None)
        }
        _ => McpError::internal_error(error.to_error_object().message, None),
    }
}
