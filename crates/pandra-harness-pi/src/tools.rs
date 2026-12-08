//! What Pi's tool names mean, which the live codec and the record reader share: a call's title
//! and the kind of tool.

use pandra_harness::{SkillDirs, titled_tool};
use pandra_protocol::ToolKind;
use serde_json::Value;

/// The title of a call of the tool `name` with the arguments `args`, and the skills it loads:
/// `Skill: <names>` for a `read` of a skill's `SKILL.md` below one of `skill_dirs` or a `bash`
/// command that reads such files, else the name and the main argument.
pub(crate) fn titled(
    name: &str,
    args: Option<&Value>,
    skill_dirs: &SkillDirs,
) -> (String, Vec<String>) {
    let argument = args.and_then(|args| main_argument(name, args));
    titled_tool(name, argument, "read", "bash", |path| {
        skill_dirs.skill_document(path)
    })
}

/// The argument of a call of the tool `name` that its title shows, or `None` for a tool whose
/// main argument is not known, such as an extension's, or arguments without it.
fn main_argument<'a>(name: &str, args: &'a Value) -> Option<&'a str> {
    let field = match name {
        "bash" => "command",
        "read" | "write" | "edit" | "ls" => "path",
        "grep" | "find" => "pattern",
        _ => return None,
    };
    args.get(field)?.as_str()
}

/// The kind of tool, by Pi's tool name.
pub(crate) fn tool_kind(name: &str) -> ToolKind {
    match name {
        "bash" => ToolKind::Execute,
        "read" => ToolKind::Read,
        "write" | "edit" => ToolKind::Edit,
        "grep" | "find" | "ls" => ToolKind::Search,
        _ => ToolKind::Other,
    }
}
