//! Codex's rollout of a thread, `sessions/<yyyy>/<mm>/<dd>/rollout-<time>-<thread>.jsonl` in its
//! home, read one line at a time for a session's log.
//!
//! The conversation is in two kinds of lines. `event_msg` lines with an `item_completed` event
//! hold the items Codex shows a client (the prompt, the answer, the reasoning, and the end of a
//! command, a file change, or an MCP tool call); `response_item` lines hold what the model
//! sent and got back (its tool calls and their outputs). A call is read from its
//! `response_item` line, where the model's arguments are, and ends at its item and again at its
//! output; the log keeps the first end. A command still running when its output is returned
//! ends at its item alone, which comes when it exits; the calls that poll it (`write_stdin`) give
//! nothing. In code mode the model's one call runs a script, and the
//! calls the script makes have no `response_item` line: each is read from its item alone, which
//! gives the call and its end. Every other line is Codex's bookkeeping (the thread's
//! settings, token counts, a compacted history) and gives nothing, as does a type a newer
//! version adds.

use pandra_harness::{
    EntryBody, IMAGE_TEXT, RecordEntry, SkillDirs, Unreadable, record_type, stamped,
};
use pandra_protocol::{PlanEntry, PlanPriority, PlanStatus, ToolKind};
use serde::Deserialize;
use serde_json::Value;

use crate::tools::{
    COMMAND_TOOL, Call, Command, PATCH_TOOL, kind_and_title, patch_paths, web_search_query,
};

/// The tool whose call is the plan.
const PLAN_TOOL: &str = "update_plan";

/// The prefix of the ID Codex gives every call a code-mode script makes (`exec-<uuid>`), which no
/// `response_item` line starts; a call the model makes keeps the model's ID.
const NESTED_CALL_PREFIX: &str = "exec-";

/// The source of a command the user ran with `!` in Codex's TUI, which no `response_item` line
/// records either.
const USER_SHELL_SOURCE: &str = "user_shell";

/// The tool that writes to, or polls, a command still running after its first output, whose
/// calls the live codec does not show either.
const STDIN_TOOL: &str = "write_stdin";

/// The line of an output header (the lines before `Output:`) that says the command is still
/// running: its end is the command's item, which comes later.
const RUNNING_LINE: &str = "Process running with session ID ";
/// How Codex answers a call it never ran, whichever tool carried it: a patch it could not apply
/// (`core/src/tools/handlers/apply_patch.rs`) or a call a `PreToolUse` hook blocked
/// (`core/src/hook_runtime.rs`). Such a call has no item; a command that ran starts its output
/// with Codex's own header instead.
const NOT_RUN: [&str; 5] = [
    "apply_patch verification failed: ",
    "failed to parse apply_patch: ",
    "apply_patch handler received ",
    "Command blocked by PreToolUse hook: ",
    "Tool call blocked by PreToolUse hook: ",
];

/// How Codex starts the result of a code-mode script that ended with an error, whose
/// `Script error:` part follows: the status line of the result's first part
/// (`format_script_status` and `CodeModeToolOutput::new` in `core/src/tools/code_mode/`).
const SCRIPT_FAILED: &str = "Script failed\n";

/// The namespace prefix of an MCP server's tools: `mcp__<server>`.
const MCP_NAMESPACE: &str = "mcp__";

/// A line of the rollout whose payload is `P`.
#[derive(Debug, Deserialize)]
struct Line<P> {
    timestamp: Option<String>,
    payload: P,
}

/// The payload of a `response_item` line: what the model sent or got back.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ResponseItem {
    FunctionCall {
        name: String,
        namespace: Option<String>,
        arguments: String,
        call_id: String,
    },
    CustomToolCall {
        name: String,
        input: String,
        call_id: String,
    },
    LocalShellCall {
        id: Option<String>,
        call_id: Option<String>,
        action: ShellAction,
    },
    FunctionCallOutput {
        call_id: String,
        output: Output,
    },
    CustomToolCallOutput {
        call_id: String,
        output: Output,
    },
    WebSearchCall {
        /// Absent when the API sends none; Codex then gives the live item the ID "".
        id: Option<String>,
        status: Option<String>,
        action: Option<Value>,
    },
    #[serde(other)]
    Other,
}

/// What a `local_shell_call` runs.
#[derive(Debug, Deserialize)]
struct ShellAction {
    command: Vec<String>,
}

/// The output of a call: text, or content items with each image as `[image]`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Output {
    Text(String),
    Items(Vec<OutputItem>),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OutputItem {
    InputText {
        text: String,
    },
    InputImage,
    #[serde(other)]
    Other,
}

/// The payload of an `event_msg` line; only a completed item holds the conversation.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    ItemCompleted {
        item: Item,
    },
    #[serde(other)]
    Other,
}

/// A completed item, as the rollout names its types.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum Item {
    UserMessage {
        content: Vec<UserInput>,
    },
    AgentMessage {
        content: Vec<AgentContent>,
    },
    Reasoning {
        summary_text: Vec<String>,
    },
    CommandExecution {
        id: String,
        #[serde(default)]
        command: Vec<String>,
        source: Option<String>,
        status: String,
        aggregated_output: Option<String>,
    },
    FileChange {
        id: String,
        #[serde(default)]
        changes: serde_json::Map<String, Value>,
        status: Option<String>,
        stdout: Option<String>,
        stderr: Option<String>,
    },
    McpToolCall {
        id: String,
        #[serde(default)]
        server: String,
        #[serde(default)]
        tool: String,
        arguments: Option<Value>,
        status: String,
        result: Option<McpResult>,
        error: Option<McpError>,
    },
    #[serde(other)]
    Other,
}

/// A part of a prompt; mentions and skills are the model's context, not the prompt's text.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum UserInput {
    Text {
        text: String,
    },
    Image,
    LocalImage,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum AgentContent {
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct McpResult {
    content: Vec<McpContent>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum McpContent {
    Text {
        text: String,
    },
    Image,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct McpError {
    message: String,
}

/// The entries that `line` of a Codex rollout gives, in order.
///
/// # Errors
///
/// [`Unreadable`] when the line is not a JSON object, or it is a `response_item` or `event_msg`
/// line whose fields have other types than Codex writes.
pub(crate) fn entries(line: &[u8], skill_dirs: &SkillDirs) -> Result<Vec<RecordEntry>, Unreadable> {
    let (timestamp, bodies) = match record_type(line)?.as_deref() {
        Some("response_item") => {
            let line: Line<ResponseItem> = serde_json::from_slice(line).map_err(|_| Unreadable)?;
            (line.timestamp, response_item(line.payload, skill_dirs))
        }
        Some("event_msg") => {
            let line: Line<Event> = serde_json::from_slice(line).map_err(|_| Unreadable)?;
            let bodies = match line.payload {
                Event::ItemCompleted { item } => item_completed(item, skill_dirs),
                Event::Other => Vec::new(),
            };
            (line.timestamp, bodies)
        }
        _ => return Ok(Vec::new()),
    };
    Ok(stamped(timestamp.as_deref(), bodies))
}

/// A tool call, its output, or a web search, which is its call and its end at once.
fn response_item(item: ResponseItem, skill_dirs: &SkillDirs) -> Vec<EntryBody> {
    match item {
        ResponseItem::FunctionCall {
            name, namespace, ..
        } if name == STDIN_TOOL && namespace.is_none() => Vec::new(),
        ResponseItem::FunctionCall {
            name,
            namespace,
            arguments,
            call_id,
        } => vec![function_call(
            call_id,
            &name,
            namespace.as_deref(),
            &arguments,
            skill_dirs,
        )],
        ResponseItem::CustomToolCall {
            name,
            input,
            call_id,
        } => {
            let call = if name == PATCH_TOOL {
                Call::Patch(patch_paths(&input))
            } else {
                Call::Tool(&name)
            };
            let (kind, title, skills) = kind_and_title(call, skill_dirs);
            vec![EntryBody::ToolCall {
                id: call_id,
                title,
                kind,
                input: Some(Value::String(input)),
                skills,
            }]
        }
        ResponseItem::LocalShellCall {
            id,
            call_id,
            action,
        } => {
            let Some(id) = call_id.or(id) else {
                return Vec::new();
            };
            let call = Call::Command(Some(Command::Argv(&action.command)));
            let (kind, title, skills) = kind_and_title(call, skill_dirs);
            vec![EntryBody::ToolCall {
                id,
                title,
                kind,
                input: Some(serde_json::json!({ "command": action.command })),
                skills,
            }]
        }
        ResponseItem::FunctionCallOutput { call_id, output }
        | ResponseItem::CustomToolCallOutput { call_id, output } => {
            let output = output.text();
            if still_running(&output) {
                return Vec::new();
            }
            vec![EntryBody::ToolResult {
                id: call_id,
                failed: output.starts_with(SCRIPT_FAILED)
                    || NOT_RUN.iter().any(|text| output.starts_with(text)),
                output,
            }]
        }
        ResponseItem::WebSearchCall { id, status, action } => {
            let id = id.unwrap_or_default();
            let action = action.unwrap_or(Value::Null);
            let query = web_search_query(&action);
            let (kind, title, skills) = kind_and_title(Call::WebSearch(&query), skill_dirs);
            vec![
                EntryBody::ToolCall {
                    id: id.clone(),
                    title,
                    kind,
                    input: Some(action),
                    skills,
                },
                EntryBody::ToolResult {
                    id,
                    failed: status.as_deref() == Some("failed"),
                    output: String::new(),
                },
            ]
        }
        ResponseItem::Other => Vec::new(),
    }
}

/// A function call, titled as the live codec titles the item it runs as, or the plan an
/// `update_plan` call holds.
fn function_call(
    id: String,
    name: &str,
    namespace: Option<&str>,
    arguments: &str,
    skill_dirs: &SkillDirs,
) -> EntryBody {
    let input: Option<Value> = serde_json::from_str(arguments).ok();
    let argument = |field| {
        input
            .as_ref()
            .and_then(|input| input.get(field))
            .and_then(Value::as_str)
    };
    if name == PLAN_TOOL
        && namespace.is_none()
        && let Some(entries) = input.as_ref().and_then(plan_entries)
    {
        return EntryBody::Plan { entries };
    }
    // Declared here so the call can borrow the arguments a `shell` call holds.
    let argv: Option<Vec<String>>;
    let call = match (
        namespace.and_then(|ns| ns.strip_prefix(MCP_NAMESPACE)),
        name,
    ) {
        (Some(server), tool) => Call::Mcp { server, tool },
        (None, COMMAND_TOOL) => Call::Command(argument("cmd").map(Command::Script)),
        (None, "shell_command") => Call::Command(argument("command").map(Command::Script)),
        (None, "shell") => {
            argv = input
                .as_ref()
                .and_then(|input| input.get("command"))
                .and_then(|command| Vec::deserialize(command).ok());
            Call::Command(argv.as_deref().map(Command::Argv))
        }
        (None, PATCH_TOOL) => Call::Patch(argument("input").map_or_else(Vec::new, patch_paths)),
        (None, name) => Call::Tool(name),
    };
    let (kind, title, skills) = kind_and_title(call, skill_dirs);
    EntryBody::ToolCall {
        id,
        title,
        kind,
        input: Some(input.unwrap_or_else(|| Value::String(arguments.to_owned()))),
        skills,
    }
}

/// Whether a command's output says, in its header, that the command was still running when its
/// first output was returned, so this is not its end.
fn still_running(output: &str) -> bool {
    output.starts_with("Chunk ID: ")
        && output
            .lines()
            .take_while(|line| *line != "Output:")
            .any(|line| line.starts_with(RUNNING_LINE))
}

/// The steps of an `update_plan` call's arguments, each at medium priority: Codex's steps have
/// none.
fn plan_entries(input: &Value) -> Option<Vec<PlanEntry>> {
    #[derive(Deserialize)]
    struct Plan {
        plan: Vec<Step>,
    }
    #[derive(Deserialize)]
    struct Step {
        step: String,
        status: String,
    }
    let plan = Plan::deserialize(input).ok()?;
    let entries = plan
        .plan
        .into_iter()
        .map(|step| PlanEntry {
            content: step.step,
            priority: PlanPriority::Medium,
            status: match step.status.as_str() {
                "completed" => PlanStatus::Completed,
                "in_progress" => PlanStatus::InProgress,
                _ => PlanStatus::Pending,
            },
        })
        .collect();
    Some(entries)
}

impl Output {
    fn text(self) -> String {
        match self {
            Output::Text(text) => text,
            Output::Items(items) => joined(items.into_iter().filter_map(|item| match item {
                OutputItem::InputText { text } => Some(text),
                OutputItem::InputImage => Some(IMAGE_TEXT.to_owned()),
                OutputItem::Other => None,
            })),
        }
    }
}

/// The prompt, the answer, the reasoning's summary, or the end of a call that runs as an item,
/// after the call itself when a code-mode script made it.
fn item_completed(item: Item, skill_dirs: &SkillDirs) -> Vec<EntryBody> {
    let body = match item {
        Item::UserMessage { content } => {
            let text = joined(content.into_iter().filter_map(|input| match input {
                UserInput::Text { text } => Some(text),
                UserInput::Image | UserInput::LocalImage => Some(IMAGE_TEXT.to_owned()),
                UserInput::Other => None,
            }));
            (!text.is_empty()).then_some(EntryBody::UserMessage { text })
        }
        Item::AgentMessage { content } => {
            let text = joined(content.into_iter().filter_map(|content| match content {
                AgentContent::Text { text } => Some(text),
                AgentContent::Other => None,
            }));
            EntryBody::agent_text(text)
        }
        Item::Reasoning { summary_text } => EntryBody::thought(summary_text.join("\n")),
        Item::CommandExecution {
            id,
            command,
            source,
            status,
            aggregated_output,
        } => {
            let result = EntryBody::ToolResult {
                id: id.clone(),
                failed: failed(&status),
                output: aggregated_output.unwrap_or_default(),
            };
            return ended(
                &id,
                source.as_deref(),
                || {
                    let call = Call::Command(Some(Command::Argv(&command)));
                    let (kind, title, skills) = kind_and_title(call, skill_dirs);
                    let input = serde_json::json!({ "command": command });
                    (title, kind, Some(input), skills)
                },
                result,
            );
        }
        Item::FileChange {
            id,
            changes,
            status,
            stdout,
            stderr,
        } => {
            let result = EntryBody::ToolResult {
                id: id.clone(),
                failed: status.as_deref().is_some_and(failed),
                output: joined(
                    [stdout, stderr]
                        .into_iter()
                        .flatten()
                        .filter(|part| !part.is_empty()),
                ),
            };
            return ended(
                &id,
                None,
                || {
                    let call = Call::Patch(changes.keys().map(String::as_str).collect());
                    let (kind, title, skills) = kind_and_title(call, skill_dirs);
                    (title, kind, Some(Value::Object(changes)), skills)
                },
                result,
            );
        }
        Item::McpToolCall {
            id,
            server,
            tool,
            arguments,
            status,
            result,
            error,
        } => {
            let result = EntryBody::ToolResult {
                id: id.clone(),
                failed: failed(&status),
                output: mcp_output(error, result),
            };
            return ended(
                &id,
                None,
                || {
                    let call = Call::Mcp {
                        server: &server,
                        tool: &tool,
                    };
                    let (kind, title, skills) = kind_and_title(call, skill_dirs);
                    (title, kind, arguments, skills)
                },
                result,
            );
        }
        Item::Other => None,
    };
    body.into_iter().collect()
}

/// The end of a call that runs as an item, after the call itself (its title, kind, input, and skills)
/// when only the item records it: a code-mode script's call, or one the user made, by the item's
/// `source`.
fn ended(
    id: &str,
    source: Option<&str>,
    call: impl FnOnce() -> (String, ToolKind, Option<Value>, Vec<String>),
    result: EntryBody,
) -> Vec<EntryBody> {
    let only_item = source == Some(USER_SHELL_SOURCE) || id.starts_with(NESTED_CALL_PREFIX);
    let call = only_item.then(|| {
        let (title, kind, input, skills) = call();
        EntryBody::ToolCall {
            id: id.to_owned(),
            title,
            kind,
            input,
            skills,
        }
    });
    call.into_iter().chain([result]).collect()
}

/// What an MCP tool call gave: its error, or its result's text with each image as `[image]`.
fn mcp_output(error: Option<McpError>, result: Option<McpResult>) -> String {
    match (error, result) {
        (Some(error), _) => error.message,
        (None, Some(result)) => joined(result.content.into_iter().filter_map(
            |content| match content {
                McpContent::Text { text } => Some(text),
                McpContent::Image => Some(IMAGE_TEXT.to_owned()),
                McpContent::Other => None,
            },
        )),
        (None, None) => String::new(),
    }
}

/// Whether an item's `status` is an end that did not do what was asked.
fn failed(status: &str) -> bool {
    matches!(status, "failed" | "declined")
}

fn joined(parts: impl Iterator<Item = String>) -> String {
    parts.collect::<Vec<_>>().join("\n")
}
