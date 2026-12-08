//! A turn's items as Pandra's activity (tool calls and the plan), and the questions of the
//! server's requests.

use pandra_harness::{InputAnswer, InputKind, InputQuestion, SkillDirs, tool_title};
use pandra_protocol::{ConversationUpdate, PlanEntry, PlanPriority, PlanStatus, ToolStatus};
use serde_json::{Map, Value, json};

use crate::protocol::PlanUpdated;
use crate::tools::{self, COMMAND_TOOL, Call, Command, PATCH_TOOL};

/// A tool call that started, for the items that are one, a read of a skill below one of
/// `skill_dirs` titled by the skill.
pub(crate) fn tool_call(item: &Value, skill_dirs: &SkillDirs) -> Option<ConversationUpdate> {
    let (kind, title, _) = tools::kind_and_title(call(item)?(item), skill_dirs);
    Some(ConversationUpdate::ToolCall {
        id: text(item, "id").to_owned(),
        title,
        kind,
        status: status(item),
        input: None,
    })
}

/// A tool call that ended, for the items that are one.
pub(crate) fn tool_call_end(item: &Value) -> Option<ConversationUpdate> {
    call(item)?;
    let output = item
        .get("aggregatedOutput")
        .filter(|output| output.is_string())
        .cloned();
    Some(ConversationUpdate::ToolCallUpdate {
        id: text(item, "id").to_owned(),
        status: status(item),
        output,
    })
}

/// The plan, with every step at medium priority: Codex's steps have none.
pub(crate) fn plan(plan: PlanUpdated) -> ConversationUpdate {
    let entries = plan
        .plan
        .into_iter()
        .map(|step| PlanEntry {
            content: step.step,
            priority: PlanPriority::Medium,
            status: match step.status.as_str() {
                "completed" => PlanStatus::Completed,
                "inProgress" => PlanStatus::InProgress,
                _ => PlanStatus::Pending,
            },
        })
        .collect();
    ConversationUpdate::Plan { entries }
}

/// How to read the call of an item that is one: a command, a file change, an MCP tool call, or a
/// web search. The call is read only when it is titled, so the end of a call reads nothing.
fn call(item: &Value) -> Option<fn(&Value) -> Call<'_>> {
    Some(match text(item, "type") {
        "commandExecution" => |item| Call::Command(Some(Command::Line(text(item, "command")))),
        "fileChange" => |item| Call::Patch(change_paths(item).collect()),
        "mcpToolCall" => |item| Call::Mcp {
            server: text(item, "server"),
            tool: text(item, "tool"),
        },
        "webSearch" => |item| Call::WebSearch(text(item, "query")),
        _ => return None,
    })
}

/// The title of a command line, the tool named as the model calls it, also when the command reads
/// a skill: a permission request asks to run the whole command.
pub(crate) fn command_title(command: &str) -> String {
    tool_title(COMMAND_TOOL, Some(&tools::command_line_title(command)))
}

/// Where an item's call is.
fn status(item: &Value) -> ToolStatus {
    match text(item, "status") {
        "completed" => ToolStatus::Completed,
        "failed" | "declined" => ToolStatus::Failed,
        _ => ToolStatus::InProgress,
    }
}

/// The text field `name` of `value`, empty when it has none.
pub(crate) fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// The ID and the full paths of an item that is a file change, which its approval names: the
/// approval's own params name no path.
pub(crate) fn file_change(item: &Value) -> Option<(String, String)> {
    (text(item, "type") == "fileChange").then(|| {
        let paths: Vec<&str> = change_paths(item).collect();
        (text(item, "id").to_owned(), paths.join(", "))
    })
}

/// The paths a file change touches.
fn change_paths(item: &Value) -> impl Iterator<Item = &str> {
    item.get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|change| text(change, "path"))
}

/// The tool of an item that Codex's permission system declined.
pub(crate) fn declined_tool(item: &Value) -> Option<&'static str> {
    if text(item, "status") != "declined" {
        return None;
    }
    match text(item, "type") {
        "commandExecution" => Some(COMMAND_TOOL),
        "fileChange" => Some(PATCH_TOOL),
        _ => None,
    }
}

/// The questions of `item/tool/requestUserInput`: a choice among the options' labels, or text
/// for a question without options.
pub(crate) fn questions(params: &Value) -> Vec<InputQuestion> {
    params
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|question| {
            let options: Vec<String> = question
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|option| text(option, "label").to_owned())
                .collect();
            let kind = if options.is_empty() {
                InputKind::Text
            } else {
                InputKind::Choice {
                    options,
                    multiple: false,
                }
            };
            InputQuestion {
                id: text(question, "id").to_owned(),
                text: text(question, "question").to_owned(),
                kind,
            }
        })
        .collect()
}

/// The answers of `item/tool/requestUserInput`, by question ID: the labels of the options picked,
/// the text written, or `yes` or `no`.
pub(crate) fn input_answers(
    questions: &[InputQuestion],
    answers: &[(String, InputAnswer)],
) -> Value {
    let mut by_id = Map::new();
    for (id, answer) in answers {
        let texts: Vec<String> = match answer {
            InputAnswer::Choice(picked) => {
                let options = questions
                    .iter()
                    .find(|q| &q.id == id)
                    .and_then(|q| match &q.kind {
                        InputKind::Choice { options, .. } => Some(options),
                        _ => None,
                    });
                picked
                    .iter()
                    .filter_map(|index| options.and_then(|options| options.get(*index)).cloned())
                    .collect()
            }
            InputAnswer::Text(text) => vec![text.clone()],
            InputAnswer::Confirm(yes) => vec![if *yes { "yes" } else { "no" }.to_owned()],
        };
        by_id.insert(id.clone(), json!({ "answers": texts }));
    }
    Value::Object(by_id)
}
