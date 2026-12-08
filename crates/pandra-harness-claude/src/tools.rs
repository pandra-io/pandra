//! What Claude Code's tool names mean, which the live codec and the record reader share: the main
//! argument a title shows, the kind of tool, and the plan a `TodoWrite` call holds.

use pandra_protocol::{PlanEntry, PlanPriority, ToolKind};
use serde::Deserialize;
use serde_json::Value;

use crate::messages::TodoWriteInput;

/// The tool whose calls replace the agent's plan rather than do work.
pub(crate) const PLAN_TOOL: &str = "TodoWrite";

/// The tool that loads a skill, by the name its input gives.
pub(crate) const SKILL_TOOL: &str = "Skill";

/// The input of a call of the tool `name` that its title shows, or `None` for a tool whose main
/// argument is not known, such as an MCP server's, or an input without it.
pub(crate) fn main_argument<'a>(name: &str, input: &'a Value) -> Option<&'a str> {
    let field = match name {
        "Bash" => "command",
        "Read" | "Write" | "Edit" | "MultiEdit" => "file_path",
        "NotebookEdit" => "notebook_path",
        "Grep" | "Glob" => "pattern",
        "WebFetch" => "url",
        "WebSearch" => "query",
        "Task" | "Agent" => "description",
        SKILL_TOOL => "skill",
        _ => return None,
    };
    input.get(field)?.as_str()
}

/// The kind of tool, by Claude Code's tool name.
pub(crate) fn tool_kind(name: &str) -> ToolKind {
    match name {
        "Bash" => ToolKind::Execute,
        "Read" => ToolKind::Read,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
        "Grep" | "Glob" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

/// The plan that the input of a [`PLAN_TOOL`] call holds, or `None` when the input is not a plan.
pub(crate) fn plan_entries(input: &Value) -> Option<Vec<PlanEntry>> {
    let plan = TodoWriteInput::deserialize(input).ok()?;
    let entries = plan
        .todos
        .into_iter()
        .map(|todo| PlanEntry {
            content: todo.content,
            // Claude Code's plan entries have no priority.
            priority: PlanPriority::Medium,
            status: todo.status,
        })
        .collect();
    Some(entries)
}
