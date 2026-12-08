//! `agy`'s transcript of a conversation, `antigravity-cli/brain/<id>/.system_generated/logs/
//! transcript_full.jsonl` in the home's `.gemini` folder (`agy` 1.5.24), read one line at a time
//! for a session's log.
//!
//! Each line is a step of the conversation. A prompt is a `USER_INPUT` step, the model's answer a
//! `PLANNER_RESPONSE` step with its thinking, its text, and its tool calls, and each call's result
//! a `GENERIC` step of the model's that follows it, in the order of the calls. A result fails when
//! its step's status is `ERROR`, or when it is a command's that exited with a code other than 0,
//! which only the result's text says. The calls carry no ID, so each is named by the index of the
//! step its result takes: the `n`th call of step `s` by `s + n`, counting from 1; a step whose
//! calls would take an index past `u64::MAX` is unreadable. Every other step gives nothing. `agy`
//! keeps the same steps in `transcript.jsonl` with each tool argument encoded as JSON text once
//! more, which this reader does not read.

use pandra_harness::{EntryBody, RecordEntry, SkillDirs, Unreadable, record_type, stamped};
use pandra_protocol::ToolKind;
use serde::Deserialize;
use serde_json::Value;

use crate::tools::{kind_of, titled};

/// What a prompt's text is wrapped in, among the metadata `agy` adds to the step.
const USER_REQUEST: (&str, &str) = ("<USER_REQUEST>\n", "\n</USER_REQUEST>");

/// The lines a tool result's text starts with, which say when the call ran.
const RESULT_HEADERS: [&str; 2] = ["Created At: ", "Completed At: "];

/// What a `run_command` result's text starts with after its time lines, around the command's exit
/// code, which the step gives nowhere else (`agy` 1.5.25).
const EXIT_CODE: (&str, &str) = ("Command exited with code ", ".");

/// A step of the kinds the reader shows.
#[derive(Debug, Deserialize)]
struct Step {
    #[serde(rename = "step_index")]
    index: u64,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
}

/// A tool call of the model's answer.
#[derive(Debug, Deserialize)]
struct ToolCall {
    name: String,
    #[serde(default)]
    args: Option<Value>,
}

/// The entries that `line` of an `agy` transcript gives, in order.
///
/// # Errors
///
/// [`Unreadable`] when the line is not a JSON object, or it is a step the reader shows whose fields
/// have other types than `agy` writes, or whose calls would take a step index past `u64::MAX`.
pub(crate) fn entries(line: &[u8], skill_dirs: &SkillDirs) -> Result<Vec<RecordEntry>, Unreadable> {
    let kind = record_type(line)?;
    if !matches!(
        kind.as_deref(),
        Some("USER_INPUT" | "PLANNER_RESPONSE" | "GENERIC")
    ) {
        return Ok(Vec::new());
    }
    let mut step: Step = serde_json::from_slice(line).map_err(|_| Unreadable)?;
    let created_at = step.created_at.take();
    let bodies = match kind.as_deref() {
        Some("USER_INPUT") => vec![EntryBody::UserMessage {
            text: prompt(step.content.unwrap_or_default()),
        }],
        Some("PLANNER_RESPONSE") => answer(step, skill_dirs)?,
        // A `GENERIC` step of the system's is not a call's result.
        _ if step.source.as_deref() == Some("MODEL") => {
            let output = match step.error {
                Some(error) => error,
                None => result(step.content.as_deref().unwrap_or_default()),
            };
            vec![EntryBody::ToolResult {
                id: step.index.to_string(),
                failed: step.status.as_deref() == Some("ERROR") || exited_with_failure(&output),
                output,
            }]
        }
        _ => Vec::new(),
    };
    Ok(stamped(created_at.as_deref(), bodies))
}

/// The prompt's text: what `agy` wrapped as the user's request, or the whole text when it wrapped
/// none.
fn prompt(content: String) -> String {
    let (open, close) = USER_REQUEST;
    let request = content
        .split_once(open)
        .and_then(|(_, rest)| rest.split_once(close))
        .map(|(request, _)| request.to_owned());
    request.unwrap_or(content)
}

/// The model's thinking, its text, and its tool calls, each named by its result's step; a call
/// that reads a skill's `SKILL.md` below one of `skill_dirs` is titled by the skill.
fn answer(step: Step, skill_dirs: &SkillDirs) -> Result<Vec<EntryBody>, Unreadable> {
    let calls = u64::try_from(step.tool_calls.len()).map_err(|_| Unreadable)?;
    step.index.checked_add(calls).ok_or(Unreadable)?;
    let mut bodies: Vec<EntryBody> = [
        step.thinking.and_then(EntryBody::thought),
        step.content.and_then(EntryBody::agent_text),
    ]
    .into_iter()
    .flatten()
    .collect();
    // Numbered from each call's position, so a step without calls adds nothing to its index.
    for (position, call) in (1..=calls).zip(step.tool_calls) {
        let (title, skills) = titled(&call.name, call.args.as_ref(), skill_dirs);
        bodies.push(EntryBody::ToolCall {
            id: (step.index + position).to_string(),
            title,
            kind: kind_of(&call.name).unwrap_or(ToolKind::Other),
            input: call.args,
            skills,
        });
    }
    Ok(bodies)
}

/// Whether `output`, a result's text without its time lines, says that a command exited with a
/// code other than 0, which `agy` records as a call that succeeded.
fn exited_with_failure(output: &str) -> bool {
    let (open, close) = EXIT_CODE;
    output
        .strip_prefix(open)
        .and_then(|rest| rest.split_once(close))
        .and_then(|(code, _)| code.parse::<i64>().ok())
        .is_some_and(|code| code != 0)
}

/// A result's text without the lines that say when the call ran.
fn result(content: &str) -> String {
    let mut rest = content;
    for header in RESULT_HEADERS {
        if rest.starts_with(header) {
            rest = rest.split_once('\n').map_or("", |(_, after)| after);
        }
    }
    rest.to_owned()
}
