//! What `agy`'s tool calls mean, which the codec and the record reader share: a call's title, its
//! kind, and the skills it loads; and to the codec, the status of a call and which permission
//! requests it answers itself.
//!
//! `session/request_permission` names an MCP tool only as `mcp_<server>_<tool>`, with no field
//! that names the server apart (`agy` 1.5.24), so a request is matched to a server by that name's
//! prefix, and only where exactly one server known to the run could have made it.

use std::sync::LazyLock;

use pandra_harness::{FileRole, RoleRef, SkillDirs, titled_tool};
use pandra_package::{Namespace, SkillName, qualified_skill_name};
use pandra_protocol::{InteractionMode, PermissionMode, ToolKind, ToolStatus};
use serde_json::{Value, json};

use crate::launch::{AcpStart, WorkspaceServers};
use crate::prepare::{HOME_PLUGINS, OWN_PLUGIN, PLUGINS};

/// The prefix of an MCP tool's name.
const MCP_PREFIX: &str = "mcp_";

/// The title of a call of `agy`'s tool `name` with the arguments `args`, and the skills it loads:
/// `Skill: <names>` for a `read_file` of a skill's `SKILL.md` below one of `skill_dirs` or a
/// `run_command` that reads such files, a plugin's skill named as [`plugin_skill`] names it, else
/// the name and the main argument.
pub(crate) fn titled(
    name: &str,
    args: Option<&Value>,
    skill_dirs: &SkillDirs,
) -> (String, Vec<String>) {
    let argument = args.and_then(|args| main_argument(name, args));
    titled_tool(name, argument, "read_file", "run_command", |path| {
        plugin_skill(skill_dirs, path).or_else(|| skill_dirs.skill_document(path))
    })
}

/// The folders of the plugins a run gives `agy`: the generation's, and the home's
/// `config/plugins`, whose links `agy` gives the model the paths through (`agy` 1.5.25).
pub(crate) static SKILL_DIRS: LazyLock<[RoleRef; 2]> = LazyLock::new(|| {
    [
        RoleRef::new(FileRole::Generation, PLUGINS),
        RoleRef::new(FileRole::Home, HOME_PLUGINS),
    ]
});

/// The skill whose `SKILL.md` `path` is, in a plugin folder below one of [`SKILL_DIRS`]:
/// `<plugin>:<name>`, or the bare name in Pandra's own plugin, as Pandra names the run's skills.
/// The path must end in the file's name, since `SKILL.md/` is a directory.
fn plugin_skill(skill_dirs: &SkillDirs, path: &str) -> Option<String> {
    if !path.ends_with("/SKILL.md") {
        return None;
    }
    let rest = SKILL_DIRS
        .iter()
        .find_map(|dir| skill_dirs.below(dir, path))?;
    // One component past the shape is enough to refuse a longer path.
    let components: Vec<&str> = rest.take(5).collect();
    let [plugin, "skills", name, "SKILL.md"] = components[..] else {
        return None;
    };
    let name: SkillName = name.parse().ok()?;
    if plugin == OWN_PLUGIN {
        return Some(name.to_string());
    }
    let namespace: Namespace = plugin.parse().ok()?;
    Some(qualified_skill_name(Some(&namespace), &name))
}

/// The argument of a call of `agy`'s tool `name` that its title shows, as `agy` 1.5.24 records
/// it; `None` for a tool whose main argument is not known, such as an MCP server's.
fn main_argument<'a>(name: &str, args: &'a Value) -> Option<&'a str> {
    let field = match name {
        "run_command" => "CommandLine",
        "read_file" | "write_file" => "Path",
        _ => return None,
    };
    args.get(field)?.as_str()
}

/// The kind of `agy`'s tool `name`; `None` for a tool the adapter does not know.
pub(crate) fn kind_of(name: &str) -> Option<ToolKind> {
    match name {
        "run_command" => Some(ToolKind::Execute),
        "read_file" => Some(ToolKind::Read),
        "write_file" => Some(ToolKind::Edit),
        _ => None,
    }
}

/// The kind of a call, by the ACP name `agy` gives it, `other` for any it does not.
pub(crate) fn tool_kind(kind: Option<&str>) -> ToolKind {
    kind.and_then(|kind| serde_json::from_value(json!(kind)).ok())
        .unwrap_or(ToolKind::Other)
}

/// The status of a call, by the ACP name `agy` gives it; `None` for one it does not name.
pub(crate) fn tool_status(status: Option<&str>) -> Option<ToolStatus> {
    status.and_then(|status| serde_json::from_value(json!(status)).ok())
}

/// The permission requests the codec answers itself, as the run's mode and servers decide.
#[derive(Debug)]
pub(crate) struct Permissions {
    mode: PermissionMode,
    interaction: InteractionMode,
    /// The servers of `session/new` other than the answer tool's, one entry each.
    declared: Vec<String>,
    /// The answer tool's name and its server's.
    answer: Option<(String, String)>,
    workspace: WorkspaceServers,
}

impl Permissions {
    pub(crate) fn new(start: &AcpStart) -> Self {
        let answer = start.answer_tool.as_ref().and_then(|tool| {
            let server = tool.strip_prefix(MCP_PREFIX)?.rsplit_once('_')?.0;
            Some((tool.clone(), server.to_owned()))
        });
        let mut declared: Vec<String> = start
            .servers
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|server| server.get("name").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        if let Some((_, server)) = &answer
            && let Some(index) = declared.iter().position(|name| name == server)
        {
            declared.remove(index);
        }
        Self {
            mode: start.mode,
            interaction: start.interaction,
            declared,
            answer,
            workspace: start.workspace_servers.clone(),
        }
    }

    /// Whether the codec allows a call of `tool` without asking: every call in `bypass`; the run's
    /// answer tool when no other server could have made its name; and in a headless run in `auto`,
    /// a declared server's tool that no other server could have made.
    pub(crate) fn allows(&self, tool: &str) -> bool {
        if self.mode == PermissionMode::Bypass {
            return true;
        }
        let Some(rest) = tool.strip_prefix(MCP_PREFIX) else {
            return false;
        };
        let answer_server = self.answer.as_ref().map(|(_, server)| server.as_str());
        let makers: Vec<&str> = (self.declared.iter().map(String::as_str))
            .chain(answer_server)
            .chain(self.workspace.names.iter().map(String::as_str))
            .filter(|server| {
                rest.strip_prefix(server)
                    .is_some_and(|after| after.starts_with('_'))
            })
            .collect();
        if let Some((answer_tool, server)) = &self.answer
            && tool == answer_tool
        {
            return makers == [server.as_str()];
        }
        self.mode == PermissionMode::Auto
            && self.interaction == InteractionMode::Headless
            && self.workspace.complete
            && makers.len() == 1
            && self.declared.iter().any(|name| name == makers[0])
    }
}
