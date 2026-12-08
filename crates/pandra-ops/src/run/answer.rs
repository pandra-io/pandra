//! The answer tool in a run: for a run with an output schema on a harness without structured
//! answers of its own, the MCP server the launch adds (`pandra __answer-tool`), the answer file
//! its calls write in the session's home, the reads of that file, and the reminder of a run
//! about to end without an accepted answer.
//!
//! The answer file lies in the session's home, which a microVM guest can write, so it is read
//! only through directories [`check_own_dir`] accepts, opened with [`open_regular`], within
//! 2 MiB, and its value checked again by the run's validator; nothing written there is trusted.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_backend::FileLocations;
use pandra_fs::{
    CancelToken, OpenMode, Opened, check_own_dir, open_regular, remove_file_if_present,
};
use pandra_harness::{
    ANSWER_TOOL, LaunchFile, McpLaunchServer, McpLaunchTransport, StructuredAnswers, SubmissionId,
    TurnEnd, answer_server_name,
};
use pandra_package::{Escaped, ServerName, Untrusted};
use pandra_protocol::{ErrorCode, Outcome, RunId, SessionId};
use pandra_state::Environments;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::run::Run;
use crate::run::driver::{Controller, DriveError, DriveErrorKind};
use crate::run::plan::RunPlan;
use crate::run::report::{Report, add_usage};
use crate::{Context, OpError};

/// The answer file, in the session's home.
const ANSWER_FILE: &str = "pandra-answer.json";

/// The file of the answer tool's counts, beside the answer file.
const USED_FILE: &str = "pandra-answer.json.used";

/// The schema's file, in the run's private directory.
const SCHEMA_FILE: &str = "output-schema.json";

/// The most bytes of the answer file read.
const MAX_ANSWER_FILE: u64 = 2 * 1024 * 1024;

/// How many ends of the tool's calls a run reads the answer file at: one more than the 20 calls
/// the tool takes, so the end of a call the tool refused for its budget is read too.
const MAX_CALL_READS: u32 = 21;

/// Whether `plan` answers its output schema through the answer tool.
pub(crate) fn uses_answer_tool(plan: &RunPlan) -> bool {
    plan.output_schema.is_some()
        && plan.harness.capabilities.structured_answers == StructuredAnswers::AnswerTool
}

/// The answer server a launch adds, and the schema file it reads.
pub(crate) struct AnswerServer {
    /// The server's name, which the launch gives the adapter.
    pub(crate) name: ServerName,
    /// The server, appended to the run's servers.
    pub(crate) server: McpLaunchServer,
    /// The schema's file, written to the run's private directory.
    pub(crate) file: LaunchFile,
}

/// The answer server of the run `run` of `plan`, for a launch that places its files at
/// `locations`: the Pandra binary where the harness runs, with the schema file in the run's
/// private directory and the answer file in the session's home, both by the paths the harness
/// sees; `None` for a run that does not use the answer tool.
///
/// # Errors
///
/// `launch_failed` when one of the paths is not UTF-8.
pub(crate) fn answer_server(
    plan: &RunPlan,
    run: &RunId,
    locations: &FileLocations,
) -> Result<Option<AnswerServer>, OpError> {
    let Some(planned) = plan
        .output_schema
        .as_ref()
        .filter(|_| uses_answer_tool(plan))
    else {
        return Ok(None);
    };
    let text = |path: &Path| {
        path.to_str().map(str::to_owned).ok_or_else(|| {
            OpError::new(
                ErrorCode::LaunchFailed,
                format!(
                    "{}: the answer tool's path is not valid UTF-8",
                    Escaped(path.display())
                ),
            )
        })
    };
    let name: ServerName = answer_server_name(run)
        .parse()
        .expect("the answer server's name is a server name");
    let server = McpLaunchServer {
        name: name.clone(),
        transport: McpLaunchTransport::Stdio {
            program: text(&locations.pandra_bin)?,
            args: vec![
                "__answer-tool".to_owned(),
                "--schema".to_owned(),
                text(&locations.run.join(SCHEMA_FILE))?,
                "--answer".to_owned(),
                text(&locations.home.join(ANSWER_FILE))?,
            ],
            env: Vec::new(),
        },
    };
    let file = LaunchFile {
        path: SCHEMA_FILE.to_owned(),
        contents: planned.schema.bytes.clone(),
        mode: 0o600,
    };
    Ok(Some(AnswerServer { name, server, file }))
}

/// Removes the answer file and the tool's counts from `home`, below the data directory
/// `data_dir`, so a file an earlier run of the session left never answers this one.
///
/// # Errors
///
/// `io_error` when a directory on the way is a link or a file, or a file cannot be removed.
pub(crate) fn remove_answer_files(data_dir: &Path, home: &Path) -> Result<(), OpError> {
    if !check_own_dir(data_dir, home)? {
        return Ok(());
    }
    for name in [ANSWER_FILE, USED_FILE] {
        let path = home.join(name);
        remove_file_if_present(&path).map_err(|error| io_failure("remove", &path, &error))?;
    }
    Ok(())
}

/// The answer file of a run: the session's home, below the data directory, and how many ends of
/// the tool's calls it was read at.
#[derive(Debug)]
pub(crate) struct AnswerFile {
    data_dir: PathBuf,
    home: PathBuf,
    call_reads: u32,
}

impl AnswerFile {
    /// The answer file in `home`, below `data_dir`.
    pub(crate) fn new(data_dir: PathBuf, home: PathBuf) -> Self {
        Self {
            data_dir,
            home,
            call_reads: 0,
        }
    }

    /// Reads the file at the end of a call of the tool, after at most 21 such reads; the 22nd
    /// call fails the run, since the tool takes 20.
    pub(crate) fn read_at_call(&mut self) -> Result<ToolAnswer, OpError> {
        self.call_reads += 1;
        if self.call_reads > MAX_CALL_READS {
            return Err(mismatch(
                &Value::Null,
                &["the agent called the answer tool more often than a run allows".to_owned()],
            ));
        }
        self.read()
    }

    /// Reads the file: what it holds, nothing for a missing file or a refused call.
    ///
    /// # Errors
    ///
    /// `output_schema_mismatch` when the tool's answers ended, and when the file is not a regular
    /// file, is larger than 2 MiB, or does not hold a record of the tool; `io_error` when a
    /// directory on the way is a link or a file.
    pub(crate) fn read(&self) -> Result<ToolAnswer, OpError> {
        if !check_own_dir(&self.data_dir, &self.home)? {
            return Ok(ToolAnswer::Nothing);
        }
        let path = self.home.join(ANSWER_FILE);
        let unreadable = |why: &str| {
            mismatch(
                &Value::Null,
                &[format!("the answer tool's answer file {why}")],
            )
        };
        let file = match open_regular(&path, OpenMode::Read)? {
            Opened::Missing => return Ok(ToolAnswer::Nothing),
            Opened::NotRegular => return Err(unreadable("is not a regular file")),
            Opened::File(file) => file,
        };
        let mut bytes = Vec::new();
        file.take(MAX_ANSWER_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| io_failure("read", &path, &error))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ANSWER_FILE {
            return Err(unreadable("is larger than 2 MiB"));
        }
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|_| unreadable("does not hold an answer"))?;
        Ok(match record {
            Record::Accepted { answer } => ToolAnswer::Accepted(answer),
            Record::Refused => ToolAnswer::Nothing,
            Record::Exhausted { answer, reasons } => {
                ToolAnswer::Exhausted(mismatch(&answer, &reasons))
            }
        })
    }
}

/// The `io_error` of a file at `path` that could not be read or removed (`verb`).
fn io_failure(verb: &str, path: &Path, error: &io::Error) -> OpError {
    OpError::new(
        ErrorCode::IoError,
        format!(
            "{}: cannot {verb} the file: {error}",
            Escaped(path.display())
        ),
    )
}

/// What the answer file says.
#[derive(Debug)]
pub(crate) enum ToolAnswer {
    /// No answer yet: no file, or a refused call.
    Nothing,
    /// The latest accepted answer.
    Accepted(Value),
    /// The tool takes no more answers: the error that fails the run.
    Exhausted(OpError),
}

/// A record of the answer file, with only the fields the run reads.
#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Record {
    Accepted {
        answer: Value,
    },
    Refused,
    Exhausted {
        #[serde(default)]
        answer: Value,
        #[serde(default)]
        reasons: Vec<String>,
    },
}

/// The `output_schema_mismatch` of the answer tool's answers that ended with `reasons`, the
/// last answer in `details.answer`.
fn mismatch(answer: &Value, reasons: &[String]) -> OpError {
    let shown: Vec<String> = reasons
        .iter()
        .map(|reason| Untrusted(reason).to_string())
        .collect();
    OpError::new(
        ErrorCode::OutputSchemaMismatch,
        format!(
            "the agent gave no answer the output schema accepts through the answer tool: {}",
            shown.join("; ")
        ),
    )
    .with_details(json!({ "answer": answer, "errors": reasons }))
}

/// Has `controller` check the answers of a run of `plan` with an output schema, and read the
/// answer file of `session`'s home after each call of the answer tool when the run uses it.
///
/// # Errors
///
/// `io_error` when the environments' directory cannot be opened.
pub(crate) fn check_answers(
    cx: &Context,
    controller: &mut Controller,
    plan: &RunPlan,
    run: &Run,
    session: &SessionId,
) -> Result<(), OpError> {
    let Some(planned) = &plan.output_schema else {
        return Ok(());
    };
    controller.check_answers(Arc::clone(&planned.validator));
    if !uses_answer_tool(plan) {
        return Ok(());
    }
    let home = Environments::open(cx.dirs())?.home_dir(run.session(session).home_id());
    controller.read_tool_answers(AnswerFile::new(cx.dirs().data_dir().to_owned(), home));
    Ok(())
}

/// Ends a run of `plan` whose turns ended as `waited`: when they completed and the run uses the
/// answer tool, reads the answer file, and without an accepted answer submits one reminder, whose
/// turn becomes the run's last, and reads the file again; the reminder's usage is added to
/// `report`'s.
///
/// # Errors
///
/// `waited`'s error; `output_schema_mismatch` when the tool's answers ended, the file cannot be
/// read, or the reminder's turn ended without an accepted answer either; and as
/// [`Controller::submit`] for the reminder's turn.
pub(super) async fn remind(
    cx: &Context,
    controller: &mut Controller,
    plan: &RunPlan,
    (run, session): (&mut Run, &SessionId),
    waited: Result<TurnEnd, DriveError>,
    report: &mut Report,
) -> Result<TurnEnd, DriveError> {
    let last = match waited {
        Ok(last) if last.outcome == Outcome::Completed && uses_answer_tool(plan) => last,
        waited => return waited,
    };
    let failed = |error| DriveError::ended(DriveErrorKind::Answer(error), None);
    if let Some(error) = controller.read_tool_answer() {
        return Err(failed(error));
    }
    if controller.accepted().is_some() {
        return Ok(last);
    }
    let bytes = pandra_fs::random_bytes().map_err(|error| failed(error.into()))?;
    let text = format!(
        "[Pandra] Your turns ended without an accepted call of the `{ANSWER_TOOL}` tool of the `{}` MCP server. Call it now with your final answer.",
        answer_server_name(run.id())
    );
    let submitted = controller
        .submit(
            cx,
            run,
            session,
            SubmissionId::from_random_bytes(bytes),
            &text,
            &CancelToken::new(),
        )
        .await;
    // A reminder's turn that failed still spent what its turn reports.
    let turn = match submitted {
        Ok(turn) => turn,
        Err(error) => {
            if let Some(turn) = error.turn() {
                report.usage = add_usage(report.usage, turn.usage);
            }
            return Err(error);
        }
    };
    report.usage = add_usage(report.usage, turn.usage);
    if turn.outcome != Outcome::Completed {
        return Ok(turn);
    }
    if let Some(error) = controller.read_tool_answer() {
        return Err(failed(error));
    }
    if controller.accepted().is_none() {
        let reasons = ["the agent gave no answer through the answer tool".to_owned()];
        return Err(failed(mismatch(&Value::Null, &reasons)));
    }
    Ok(turn)
}
