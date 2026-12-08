//! Pi's session file, `sessions/<native>.jsonl` in its home (version 3), read one line at a time
//! for a session's log.
//!
//! Each line is an entry of the session's tree. Only `message` entries hold the conversation; the
//! header and the other entries (model and thinking changes, compactions, labels, extensions'
//! data) give nothing, as does a type a newer version adds. Every branch's entries are read in the
//! order Pi appended them.

use pandra_harness::{
    EntryBody, IMAGE_TEXT, RecordEntry, SkillDirs, Unreadable, record_type, stamped,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::{titled, tool_kind};

/// The tool a command the user ran in Pi shows as.
const BASH_TOOL: &str = "bash";

/// A `message` entry.
#[derive(Debug, Deserialize)]
struct Entry {
    id: String,
    timestamp: Option<String>,
    message: Message,
}

/// A message, by its role; `system`, `custom`, and the summaries are Pi's and give nothing.
#[derive(Debug, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
enum Message {
    User {
        content: Content,
    },
    #[serde(rename_all = "camelCase")]
    Assistant {
        content: Vec<AssistantBlock>,
        #[serde(default)]
        stop_reason: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ToolResult {
        tool_call_id: String,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        content: Vec<Block>,
    },
    /// A command the user ran with `!` or over RPC, with its output. Pi leaves out the exit
    /// code of a command that was killed, so a command without one failed, as did a cancelled one.
    #[serde(rename_all = "camelCase")]
    BashExecution {
        command: String,
        output: String,
        exit_code: Option<i64>,
        #[serde(default)]
        cancelled: bool,
    },
    #[serde(other)]
    Other,
}

/// A prompt's content: text, or blocks.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

/// A block of a prompt or a tool's result.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Block {
    Text {
        text: String,
    },
    Image,
    #[serde(other)]
    Other,
}

/// A block of the agent's message.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum AssistantBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    #[serde(other)]
    Other,
}

/// The entries that `line` of a Pi session file gives, in order.
///
/// # Errors
///
/// [`Unreadable`] when the line is not a JSON object, or it is a `message` entry whose fields have
/// other types than Pi writes.
pub(crate) fn entries(line: &[u8], skill_dirs: &SkillDirs) -> Result<Vec<RecordEntry>, Unreadable> {
    if record_type(line)?.as_deref() != Some("message") {
        return Ok(Vec::new());
    }
    let entry: Entry = serde_json::from_slice(line).map_err(|_| Unreadable)?;
    let bodies = match entry.message {
        Message::User { content } => vec![EntryBody::UserMessage {
            text: match content {
                Content::Text(text) => text,
                Content::Blocks(blocks) => joined(&blocks),
            },
        }],
        Message::Assistant {
            content,
            stop_reason,
        } => {
            // Pi runs no tool call of a message that was aborted or failed, and drops them.
            let ran = !matches!(stop_reason.as_deref(), Some("aborted" | "error"));
            content
                .into_iter()
                .filter(|block| ran || !matches!(block, AssistantBlock::ToolCall { .. }))
                .filter_map(|block| assistant(block, skill_dirs))
                .collect()
        }
        Message::ToolResult {
            tool_call_id,
            is_error,
            content,
        } => vec![EntryBody::ToolResult {
            id: tool_call_id,
            failed: is_error,
            output: joined(&content),
        }],
        Message::BashExecution {
            command,
            output,
            exit_code,
            cancelled,
        } => {
            let input = json!({ "command": command });
            let (title, skills) = titled(BASH_TOOL, Some(&input), skill_dirs);
            vec![
                EntryBody::ToolCall {
                    id: entry.id.clone(),
                    title,
                    kind: tool_kind(BASH_TOOL),
                    input: Some(input),
                    skills,
                },
                EntryBody::ToolResult {
                    id: entry.id,
                    failed: cancelled || exit_code != Some(0),
                    output,
                },
            ]
        }
        Message::Other => Vec::new(),
    };
    // The entry's time, not the message's.
    Ok(stamped(entry.timestamp.as_deref(), bodies))
}

/// The agent's text, its thinking when there is any, or a tool call titled as the live codec
/// titles it.
fn assistant(block: AssistantBlock, skill_dirs: &SkillDirs) -> Option<EntryBody> {
    match block {
        AssistantBlock::Text { text } => EntryBody::agent_text(text),
        AssistantBlock::Thinking { thinking } => EntryBody::thought(thinking),
        AssistantBlock::ToolCall {
            id,
            name,
            arguments,
        } => {
            let (title, skills) = titled(&name, Some(&arguments), skill_dirs);
            Some(EntryBody::ToolCall {
                id,
                title,
                kind: tool_kind(&name),
                input: Some(arguments),
                skills,
            })
        }
        AssistantBlock::Other => None,
    }
}

/// The text of blocks, one line each but for empty ones, with each image as `[image]`.
fn joined(blocks: &[Block]) -> String {
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Text { text } => (!text.is_empty()).then_some(text.as_str()),
            Block::Image => Some(IMAGE_TEXT),
            Block::Other => None,
        })
        .collect();
    parts.join("\n")
}
