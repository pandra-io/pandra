//! Claude Code's record of a conversation, `projects/<project>/<uuid>.jsonl` in its configuration
//! directory, read one line at a time for a session's log.
//!
//! `user` and `assistant` lines hold the conversation, and so does a `queued_command` attachment:
//! a prompt sent while a turn ran, which the agent read within that turn. Every other type is
//! Claude Code's bookkeeping (queue operations, other attachments, request shapes, costs) and
//! gives nothing, as does a type a newer version adds. The line's `message` is the Anthropic message, as in the stream
//! JSON protocol, so its blocks read with the codec's types.

use pandra_harness::{EntryBody, IMAGE_TEXT, RecordEntry, Unreadable, stamped, tool_title};
use serde::Deserialize;
use serde_json::Value;

use crate::messages::{AssistantBlock, AssistantBody, UserBlock};
use crate::tools::{PLAN_TOOL, SKILL_TOOL, main_argument, plan_entries, tool_kind};

/// The start of a prompt that Claude Code wrote itself rather than the user: a local command, its
/// output, the caveat before them, and the notice that a background task ended.
const HIDDEN_PREFIXES: [&str; 5] = [
    "<command-name>",
    "<command-message>",
    "<local-command-stdout>",
    "<local-command-caveat>",
    "<task-notification>",
];

/// The type of a line, read before the rest so that a bookkeeping line, which can hold a whole
/// API request, is only scanned: its other fields are skipped without being kept.
#[derive(Debug, Deserialize)]
struct Head {
    #[serde(rename = "type")]
    kind: Option<String>,
    /// An attachment's own type.
    attachment: Option<AttachmentHead>,
}

/// The type of an attachment, read before the rest for the same reason.
#[derive(Debug, Deserialize)]
struct AttachmentHead {
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// A `queued_command` attachment line: a command sent while a turn ran, which Claude Code gave
/// the agent within that turn.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueuedLine {
    /// Set on a subagent's line.
    is_sidechain: Option<bool>,
    timestamp: Option<String>,
    attachment: Queued,
}

/// The command of a `queued_command` attachment.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Queued {
    /// Its text.
    prompt: String,
    /// `prompt` for a message; another mode, such as `bash`, is a command the user typed.
    command_mode: Option<String>,
}

/// A `user` or `assistant` line of the record.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    /// Set on a message Claude Code added for the model, such as an image's path.
    is_meta: Option<bool>,
    /// Set on a subagent's message.
    is_sidechain: Option<bool>,
    /// Set on the summary that replaces a compacted conversation.
    is_compact_summary: Option<bool>,
    /// `system` on a prompt Claude Code made itself, such as a background task's end, and on a
    /// message sent with `isSynthetic`.
    prompt_source: Option<String>,
    /// `host_synthetic` on a message sent with `isSynthetic`, such as one Pandra sends in the
    /// agent's voice, which Claude Code also marks `isMeta`.
    turn_origin: Option<String>,
    timestamp: Option<String>,
    message: Value,
}

impl Line {
    fn hidden(&self) -> bool {
        let made_by_claude =
            self.is_meta == Some(true) || self.prompt_source.as_deref() == Some("system");
        let sent = self.turn_origin.as_deref() == Some("host_synthetic");
        [self.is_sidechain, self.is_compact_summary].contains(&Some(true))
            || made_by_claude && !sent
    }
}

/// The message of a `user` line: a prompt as text, or an array of [`UserBlock`]s.
#[derive(Debug, Deserialize)]
struct UserMessage {
    content: Value,
}

/// The entries that `line` of a Claude Code record gives, in order.
///
/// # Errors
///
/// [`Unreadable`] when the line is not JSON, its `type` is not a string, or it is a
/// `user` or `assistant` line whose fields have other types than Claude Code writes.
pub(crate) fn entries(line: &[u8]) -> Result<Vec<RecordEntry>, Unreadable> {
    let head: Head = serde_json::from_slice(line).map_err(|_| Unreadable)?;
    let read: fn(Value) -> Result<Vec<EntryBody>, Unreadable> = match head.kind.as_deref() {
        Some("user") => user,
        Some("assistant") => assistant,
        Some("attachment")
            if head
                .attachment
                .and_then(|attachment| attachment.kind)
                .as_deref()
                == Some("queued_command") =>
        {
            return queued(line);
        }
        _ => return Ok(Vec::new()),
    };
    let line: Line = serde_json::from_slice(line).map_err(|_| Unreadable)?;
    if line.hidden() {
        return Ok(Vec::new());
    }
    let bodies = read(line.message)?;
    Ok(stamped(line.timestamp.as_deref(), bodies))
}

/// The message a `queued_command` attachment `line` holds, as the user's: a prompt sent while
/// the turn ran, such as one `pandra session send` wrote.
fn queued(line: &[u8]) -> Result<Vec<RecordEntry>, Unreadable> {
    let line: QueuedLine = serde_json::from_slice(line).map_err(|_| Unreadable)?;
    let Queued {
        prompt,
        command_mode,
    } = line.attachment;
    let message = line.is_sidechain != Some(true)
        && command_mode.as_deref().is_none_or(|mode| mode == "prompt")
        && shown(&prompt);
    let bodies = if message {
        vec![EntryBody::UserMessage { text: prompt }]
    } else {
        Vec::new()
    };
    Ok(stamped(line.timestamp.as_deref(), bodies))
}

/// A prompt's text, or a tool's results and then the text beside them.
fn user(message: Value) -> Result<Vec<EntryBody>, Unreadable> {
    let message: UserMessage = serde_json::from_value(message).map_err(|_| Unreadable)?;
    let blocks: Vec<UserBlock> = match message.content {
        Value::String(text) => vec![UserBlock::Text { text }],
        content @ Value::Array(_) => serde_json::from_value(content).map_err(|_| Unreadable)?,
        _ => return Err(Unreadable),
    };
    let mut bodies = Vec::new();
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            UserBlock::Text { text } if shown(&text) => parts.push(text),
            UserBlock::Image => parts.push(IMAGE_TEXT.to_owned()),
            UserBlock::ToolResult {
                tool_use_id,
                is_error,
                content,
            } => bodies.push(EntryBody::ToolResult {
                id: tool_use_id,
                failed: is_error == Some(true),
                output: output(content)?,
            }),
            UserBlock::Text { .. } | UserBlock::Other => {}
        }
    }
    if !parts.is_empty() {
        bodies.push(EntryBody::UserMessage {
            text: parts.join("\n"),
        });
    }
    Ok(bodies)
}

/// Whether a prompt's `text` is the user's: not empty, not only `<system-reminder>` blocks, and
/// not one Claude Code wrote itself.
fn shown(text: &str) -> bool {
    let text = text.trim_start();
    !HIDDEN_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
        && !only_reminders(text)
}

/// Whether `text` holds nothing but `<system-reminder>` blocks and white space; true for empty
/// text.
fn only_reminders(mut text: &str) -> bool {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    loop {
        text = text.trim_start();
        if text.is_empty() {
            return true;
        }
        let Some(end) = text.strip_prefix(OPEN).and_then(|rest| rest.find(CLOSE)) else {
            return false;
        };
        text = &text[OPEN.len() + end + CLOSE.len()..];
    }
}

/// The text of a tool's result: a string, or blocks of text with each image as `[image]`.
fn output(content: Option<Value>) -> Result<String, Unreadable> {
    let blocks: Vec<UserBlock> = match content {
        None | Some(Value::Null) => return Ok(String::new()),
        Some(Value::String(text)) => return Ok(text),
        Some(content @ Value::Array(_)) => {
            serde_json::from_value(content).map_err(|_| Unreadable)?
        }
        Some(_) => return Err(Unreadable),
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => Some(text.as_str()),
            UserBlock::Image => Some(IMAGE_TEXT),
            UserBlock::ToolResult { .. } | UserBlock::Other => None,
        })
        .collect();
    Ok(parts.join("\n"))
}

/// The agent's messages, thinking, tool calls, and plan, one per block.
fn assistant(message: Value) -> Result<Vec<EntryBody>, Unreadable> {
    let message: AssistantBody = serde_json::from_value(message).map_err(|_| Unreadable)?;
    let bodies = message
        .content
        .into_iter()
        .filter_map(|block| match block {
            AssistantBlock::Text { text } => EntryBody::agent_text(text),
            AssistantBlock::Thinking { thinking } => EntryBody::thought(thinking),
            AssistantBlock::ToolUse { id, name, input } => Some(tool_use(id, &name, input)),
            AssistantBlock::Other => None,
        })
        .collect();
    Ok(bodies)
}

/// A tool call, or the plan a `TodoWrite` call holds, as the live codec reads it.
fn tool_use(id: String, name: &str, input: Value) -> EntryBody {
    if name == PLAN_TOOL
        && let Some(entries) = plan_entries(&input)
    {
        return EntryBody::Plan { entries };
    }
    let argument = main_argument(name, &input);
    let skills = argument
        .filter(|_| name == SKILL_TOOL)
        .map(str::to_owned)
        .into_iter()
        .collect();
    EntryBody::ToolCall {
        id,
        title: tool_title(name, argument),
        kind: tool_kind(name),
        input: Some(input),
        skills,
    }
}
