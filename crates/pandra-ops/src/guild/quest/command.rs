//! A quest's commands: a step or check that runs a bash script in the quest's workspace instead
//! of a member, its lines passed on as the step's activity and its report clipped.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use pandra_backend::{ScriptEnd, ScriptRun, ScriptSpec, run_script};
use pandra_fs::CancelToken;
use pandra_package::{AgentName, ShellCommand};
use pandra_protocol::{
    ConversationUpdate, ErrorCode, Event, FinalAnswer, Outcome, QuestNotice, RunResult,
};
use pandra_state::{QuestInputFile, SessionError};
use serde_json::json;

use super::input::ScriptInput;
use super::step_sink::StepSink;
use super::{NO_USAGE, Runner, Stop};
use crate::OpError;
use crate::events::EventSink as _;
use crate::limits::PROMPT_STDIN_MAX;
use crate::run::{DriverLimits, RunOutcome, launch_failed};

/// How long a process the script left may hold its output open once bash has ended.
const DRAIN: Duration = Duration::from_secs(2);

/// How many characters of what a script wrote the report keeps from its start, and from its end.
const REPORT_HALF: usize = 5_000;

/// The exit code of a command that no status ended, or whose status is not an exit code.
const EXIT_FAILURE: u8 = 1;

/// The exit code of an interrupted run.
const EXIT_INTERRUPTED: i32 = 130;

/// One run of a command step or check.
pub(super) struct CommandRun<'a> {
    /// The step's or check's name, which labels its events.
    pub(super) label: &'a AgentName,
    /// The step a check checks.
    pub(super) check_of: Option<&'a AgentName>,
    pub(super) script: &'a str,
    /// 1, then 2 and up each time it runs again.
    pub(super) turn: u32,
    /// Where it runs: the quest's workspace.
    pub(super) dir: PathBuf,
    /// What its input file holds.
    pub(super) input: ScriptInput<'a>,
}

impl Runner<'_> {
    /// Announces `run`, writes its input file, then runs its script with the quest's
    /// variables, passing each line on as the step's activity, stopped when `cancel` is
    /// cancelled; how it ended and what it wrote, clipped for the report. A step's stdout is
    /// kept, up to the size of a prompt. The input file is removed once the run has returned.
    ///
    /// # Errors
    ///
    /// `launch_failed` when the input file cannot be written, the script cannot be started, or
    /// its output cannot be read.
    pub(super) async fn script(
        &self,
        run: &CommandRun<'_>,
        cancel: &CancelToken,
    ) -> Result<(ScriptRun, String), OpError> {
        self.cx.emit(Event::Quest(QuestNotice::RunStarted {
            step: run.label.to_string(),
            check_of: run.check_of.map(ToString::to_string),
            member: None,
            run: Some(run.script.to_owned()),
            turn: run.turn,
        }));
        // Dropped, which removes the file, only once the run has returned.
        let input = self.write_input(run).map_err(input_failed)?;
        let mut env = self.cx.env_vars().to_pairs();
        // After the inherited ones, so that an outer quest's values never reach the script.
        env.extend([
            ("PANDRA_QUEST_ID".into(), self.id.to_string().into()),
            ("PANDRA_QUEST_STEP".into(), run.label.to_string().into()),
            (
                "PANDRA_QUEST_ATTEMPT".into(),
                self.attempt.to_string().into(),
            ),
            (
                "PANDRA_QUEST_INPUT_FILE".into(),
                input.path().as_os_str().to_owned(),
            ),
        ]);
        let spec = ScriptSpec {
            program: self
                .prepared
                .shell
                .clone()
                .expect("the preflight found bash for a quest that runs commands"),
            script: run.script.to_owned(),
            dir: run.dir.clone(),
            env,
            keep_stdout: run.check_of.is_none().then_some(PROMPT_STDIN_MAX),
            term_grace: DriverLimits::PRODUCTION.term_grace,
            drain: DRAIN,
        };
        let sink = self.step_sink(run.label);
        let mut clip = Clip::default();
        let ran = run_script(&spec, cancel, |text| {
            clip.push(&text);
            sink.emit(Event::Activity(ConversationUpdate::Output { text }));
        })
        .await
        .map_err(|error| launch_failed(&error))?;
        Ok((ran, clip.text()))
    }

    /// Creates the input file of `run` and writes its input into it.
    fn write_input(&self, run: &CommandRun<'_>) -> Result<QuestInputFile, SessionError> {
        let (input, file) = self
            .sessions
            .create_quest_input(&self.id, self.attempt, run.label)?;
        write_json(file, &run.input).map_err(|source| SessionError::Io {
            path: input.path().to_owned(),
            source,
        })?;
        Ok(input)
    }

    /// The sink that labels events with the step or check `label`.
    pub(super) fn step_sink(&self, label: &AgentName) -> StepSink {
        StepSink {
            step: label.to_string(),
            inner: self.cx.shared_events(),
        }
    }
}

/// Runs the command step `index` of the quest, whose script is `script`: its output, or why the
/// quest stops.
pub(super) async fn command_step(
    runner: &Runner<'_>,
    index: usize,
    script: &str,
    input: ScriptInput<'_>,
) -> Result<FinalAnswer, Stop> {
    let step = &runner.prepared.quest.steps[index];
    let run = CommandRun {
        label: &step.name,
        check_of: None,
        script,
        turn: 1,
        dir: runner.dir.clone(),
        input,
    };
    let sink = runner.step_sink(&step.name);
    let (ran, output) = match runner.script(&run, runner.cx.cancel()).await {
        Ok(ran) => ran,
        Err(error) => return Err(Stop::Run(Box::new(not_started(&sink, &error)))),
    };
    let status = match ran.end {
        ScriptEnd::Exited(0) => {
            let stdout = ran.stdout.unwrap_or_default();
            let answer = match &runner.prepared.validators[index] {
                None => FinalAnswer {
                    text: Some(stdout),
                    data: None,
                },
                Some(validator) => match validator.check(None, Some(&stdout)) {
                    Ok(data) => FinalAnswer {
                        text: None,
                        data: Some(data),
                    },
                    Err(mismatch) => {
                        step_result(&sink, Outcome::Completed, 0);
                        return Err(Stop::Error(mismatch));
                    }
                },
            };
            sink.emit(Event::Answer(answer.clone()));
            step_result(&sink, Outcome::Completed, 0);
            return Ok(answer);
        }
        ScriptEnd::Exited(status) => Some(status),
        ScriptEnd::StdoutTooLarge => None,
        ScriptEnd::Interrupted => return Err(Stop::Run(Box::new(interrupted(&sink)))),
    };
    step_result(
        &sink,
        Outcome::Failed,
        status.unwrap_or(EXIT_FAILURE.into()),
    );
    Err(Stop::Error(command_failed(
        &step.name, script, status, &output,
    )))
}

/// Runs the command check `run`, stopped when `cancel` is cancelled, and answers its verdict as
/// a member's check does: its script's status 0 approves, and any other asks for changes with the
/// report. Its `step_result` is `completed` with the script's status whenever the script exited.
pub(super) async fn command_check(
    runner: &Runner<'_>,
    run: CommandRun<'_>,
    cancel: CancelToken,
) -> RunOutcome {
    let sink = runner.step_sink(run.label);
    let ended = |result| RunOutcome {
        refused: Vec::new(),
        session_removed: false,
        result,
        workspace_notice: None,
        answer: None,
    };
    let (ran, output) = match runner.script(&run, &cancel).await {
        Ok(ran) => ran,
        Err(error) => return ended(not_started(&sink, &error)),
    };
    let status = match ran.end {
        ScriptEnd::Exited(status) => status,
        ScriptEnd::Interrupted => return ended(interrupted(&sink)),
        ScriptEnd::StdoutTooLarge => unreachable!("a check's stdout is not kept"),
    };
    let findings = if status == 0 {
        json!([])
    } else {
        json!([{ "priority": 1, "message": report(&exited(status), run.script, &output) }])
    };
    let answer = FinalAnswer {
        text: None,
        data: Some(json!({ "approved": status == 0, "findings": findings, "notes": "" })),
    };
    sink.emit(Event::Answer(answer.clone()));
    RunOutcome {
        refused: Vec::new(),
        session_removed: false,
        result: step_result(&sink, Outcome::Completed, status),
        workspace_notice: None,
        answer: Some(answer),
    }
}

/// The first line of the report of a script that exited with `status`.
fn exited(status: i32) -> String {
    format!("The script exited with status {status}.")
}

/// The `quest_command_failed` error of the step `step`, whose script `script` exited with
/// `status`, or was stopped for its stdout without one, after writing `output`.
fn command_failed(step: &AgentName, script: &str, status: Option<i32>, output: &str) -> OpError {
    let first_line = match status {
        Some(status) => exited(status),
        None => format!(
            "The script was stopped for writing more than {} MiB on stdout.",
            PROMPT_STDIN_MAX / (1024 * 1024)
        ),
    };
    let report = report(&first_line, script, output);
    let exit_code = status
        .and_then(|status| u8::try_from(status).ok())
        .unwrap_or(EXIT_FAILURE);
    OpError::new(ErrorCode::QuestCommandFailed, inert(&report))
        .with_details(json!({
            "step": step,
            "status": status,
            "script": script,
            "output": output,
        }))
        .with_exit_code(exit_code)
}

/// A run's `step_result`: no session, no usage, and no skills.
fn step_result(sink: &StepSink, outcome: Outcome, exit_code: i32) -> RunResult {
    let result = RunResult {
        refused_beyond_limit: 0,
        session_id: None,
        outcome,
        exit_code,
        usage: NO_USAGE,
        skills: None,
    };
    sink.emit(Event::Result(result.clone()));
    result
}

/// Writes `input` into `file` as JSON, through a buffer rather than a copy of it in memory.
fn write_json(file: File, input: &ScriptInput<'_>) -> io::Result<()> {
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, input)?;
    // The last buffered bytes report their error only here.
    writer.flush()
}

/// The `launch_failed` error of an input file that could not be written, which names the file.
fn input_failed(error: SessionError) -> OpError {
    OpError::new(
        ErrorCode::LaunchFailed,
        OpError::from(error).message().to_owned(),
    )
}

/// Reports a script that could not start, `error`, as a harness that cannot start reports it.
fn not_started(sink: &StepSink, error: &OpError) -> RunResult {
    sink.emit(Event::Error(error.to_error_object()));
    step_result(sink, Outcome::Failed, EXIT_FAILURE.into())
}

/// Reports a script the quest stopped, as an interrupted run reports it.
fn interrupted(sink: &StepSink) -> RunResult {
    let error = OpError::new(ErrorCode::Interrupted, "cancelled");
    sink.emit(Event::Error(error.to_error_object()));
    step_result(sink, Outcome::Interrupted, EXIT_INTERRUPTED)
}

/// A failed script's report: `first_line`, the script without its trailing newlines, and
/// `output`, what it wrote, clipped.
fn report(first_line: &str, script: &str, output: &str) -> String {
    format!(
        "{first_line}\n\nScript:\n{}\n\nOutput:\n{output}",
        script.trim_end_matches('\n')
    )
}

/// `text` with each line escaped as a shell command is, so a message cannot act on a terminal;
/// the lines stay apart.
fn inert(text: &str) -> String {
    text.split('\n')
        .map(|line| ShellCommand(line).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a script wrote, as its report shows it: everything up to 10,000 characters, else the
/// first 5,000 and the last 5,000 with a line between them that counts what was left out.
#[derive(Debug, Default)]
struct Clip {
    head: String,
    head_chars: usize,
    tail: VecDeque<char>,
    total: usize,
}

impl Clip {
    /// Adds `line` and the newline that ended it.
    fn push(&mut self, line: &str) {
        for c in line.chars().chain(['\n']) {
            self.total += 1;
            if self.head_chars < REPORT_HALF {
                self.head.push(c);
                self.head_chars += 1;
            } else {
                if self.tail.len() == REPORT_HALF {
                    self.tail.pop_front();
                }
                self.tail.push_back(c);
            }
        }
    }

    /// The clipped text, without its trailing newlines.
    fn text(&self) -> String {
        let mut text = self.head.clone();
        let left_out = self.total - self.head_chars - self.tail.len();
        if left_out > 0 {
            let _ = write!(text, "\n[... {left_out} characters left out ...]\n");
        }
        text.extend(&self.tail);
        text.truncate(text.trim_end_matches('\n').len());
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clipped(lines: &[&str]) -> String {
        let mut clip = Clip::default();
        for line in lines {
            clip.push(line);
        }
        clip.text()
    }

    #[test]
    fn output_up_to_the_limit_is_kept_whole() {
        // 9,999 characters and the newline: 10,000 as written.
        let line = "é".repeat(9_999);
        assert_eq!(clipped(&[&line]), line);
    }

    #[test]
    fn longer_output_keeps_its_ends() {
        // 10,000 characters and the newline: 10,001 as written, `y` the one left out.
        let line = format!("{}y{}", "é".repeat(5_000), "x".repeat(4_999));
        assert_eq!(
            clipped(&[&line]),
            format!(
                "{}\n[... 1 characters left out ...]\n{}",
                "é".repeat(5_000),
                "x".repeat(4_999)
            )
        );
    }

    #[test]
    fn trailing_newlines_count_and_are_then_removed() {
        // 5,000 characters, then 6,000 newlines: 1,000 of them are left out.
        let line = "a".repeat(5_000);
        let mut lines = vec![line.as_str()];
        lines.extend(std::iter::repeat_n("", 5_999));
        assert_eq!(
            clipped(&lines),
            format!("{line}\n[... 1000 characters left out ...]")
        );
    }
}
