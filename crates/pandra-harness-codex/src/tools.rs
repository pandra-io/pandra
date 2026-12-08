//! The titles of Codex's tool calls, which the live codec and the record reader share, so a call
//! is shown under one title while it runs and in the session's log.

use std::borrow::Cow;
use std::path::Path;
use std::sync::LazyLock;

use pandra_harness::{BraceLists, FileRole, RoleRef, SkillDirs, command_skill_read, tool_title};
use pandra_package::{Namespace, SkillName, qualified_skill_name};
use pandra_protocol::ToolKind;
use serde_json::Value;

/// The tool a command's approval is for, by the name the model calls it.
pub(crate) const COMMAND_TOOL: &str = "exec_command";

/// The tool a file change's approval is for.
pub(crate) const PATCH_TOOL: &str = "apply_patch";

/// The tool that searches the web.
pub(crate) const WEB_SEARCH_TOOL: &str = "web_search";

/// The tool that asks for extra permissions.
pub(crate) const PERMISSIONS_TOOL: &str = "request_permissions";

/// The directory of Codex's own skills in its home's `skills/`.
const SYSTEM_SKILLS: &str = ".system";

/// The directories of the home where Codex loads skills: `skills`, which holds the skills Pandra
/// installed and Codex's own `.system`, and `plugins/cache`, Codex's `PLUGINS_CACHE_DIR`, where
/// it keeps the plugins of `account-plugins`.
pub(crate) static SKILL_DIRS: LazyLock<[RoleRef; 2]> = LazyLock::new(|| {
    ["skills", "plugins/cache"].map(|path| RoleRef {
        role: FileRole::Home,
        path: path.to_owned(),
    })
});

/// A tool call's shape, which the live items and the rollout both map their calls to, so a call
/// gets one kind and one title while it runs and in the session's log.
pub(crate) enum Call<'a> {
    /// A command, `None` when the call names none.
    Command(Option<Command<'a>>),
    /// A patch, by the paths it adds, updates, or deletes as the call names them.
    Patch(Vec<&'a str>),
    /// An MCP server's tool.
    Mcp { server: &'a str, tool: &'a str },
    /// A web search, by what it looks for.
    WebSearch(&'a str),
    /// Any other tool, by the name the model calls it.
    Tool(&'a str),
}

/// What a command runs, as the call gives it.
pub(crate) enum Command<'a> {
    /// The script itself.
    Script(&'a str),
    /// The arguments, titled as [`command_title`] gives them.
    Argv(&'a [String]),
    /// A command line, titled as [`command_line_title`] gives it.
    Line(&'a str),
}

/// The kind and the title of `call`, and the skills it loads. A command that reads skills'
/// `SKILL.md` below one of `skill_dirs` is titled `Skill: <names>`, else by its script under the
/// tool's name; a permission request keeps the command's title (`items::command_title`).
pub(crate) fn kind_and_title(
    call: Call<'_>,
    skill_dirs: &SkillDirs,
) -> (ToolKind, String, Vec<String>) {
    match call {
        Call::Command(command) => {
            let script = command.map(|command| match command {
                Command::Script(script) => (Cow::Borrowed(script), BraceLists::Expand),
                Command::Argv(argv) => argv_script(argv),
                Command::Line(line) => match shlex::split(line) {
                    Some(argv) => argv_script(&argv),
                    None => (Cow::Borrowed(line), BraceLists::AsWritten),
                },
            });
            let read = script.as_ref().and_then(|(script, braces)| {
                command_skill_read(script, *braces, |path| codex_skill(skill_dirs, path))
            });
            let (title, skills) = read.map_or_else(
                || {
                    let script = script.as_ref().map(|(script, _)| script.as_ref());
                    (tool_title(COMMAND_TOOL, script), Vec::new())
                },
                |read| (read.title, read.names),
            );
            (ToolKind::Execute, title, skills)
        }
        Call::Patch(paths) => (
            ToolKind::Edit,
            tool_title(PATCH_TOOL, Some(&file_names(paths))),
            Vec::new(),
        ),
        Call::Mcp { server, tool } => (
            ToolKind::Other,
            tool_title(&format!("{server}.{tool}"), None),
            Vec::new(),
        ),
        Call::WebSearch(query) => (
            ToolKind::Fetch,
            tool_title(WEB_SEARCH_TOOL, Some(query)),
            Vec::new(),
        ),
        Call::Tool(name) => (ToolKind::Other, tool_title(name, None), Vec::new()),
    }
}

/// The skill whose `SKILL.md` `path` is, below one of `skill_dirs`: an account plugin's in the
/// home's `plugins/cache`, named with its plugin as Codex names it, one Pandra installed, or one of
/// Codex's own in the home's `skills/.system`. The arms read the path's components with empty ones
/// and `.` passed over, so the path itself must end in the file's name: `SKILL.md/` is a directory.
fn codex_skill(skill_dirs: &SkillDirs, path: &str) -> Option<String> {
    if !path.ends_with("/SKILL.md") {
        return None;
    }
    let [skills, cache] = &*SKILL_DIRS;
    skill_dirs
        .below(cache, path)
        .and_then(cache_skill)
        .or_else(|| skill_dirs.skill_document(path))
        .or_else(|| skill_dirs.below(skills, path).and_then(system_skill))
}

/// The skill whose `SKILL.md` lies at the components `rest` in Codex's plugin cache,
/// `<marketplace>/<plugin>/<version>/skills/<name>/SKILL.md`, named `<plugin>:<name>`: Codex
/// takes the namespace from the plugin's manifest, whose name its installer requires to equal the
/// plugin's directory. `None` for a plugin that is no namespace, whose skill the shape rule names.
fn cache_skill<'p>(rest: impl Iterator<Item = &'p str>) -> Option<String> {
    // One component past the shape is enough to refuse a longer path.
    let components: Vec<&str> = rest.take(7).collect();
    let [_marketplace, plugin, _version, "skills", name, "SKILL.md"] = components[..] else {
        return None;
    };
    let namespace: Namespace = plugin.parse().ok()?;
    let name: SkillName = name.parse().ok()?;
    Some(qualified_skill_name(Some(&namespace), &name))
}

/// The skill of Codex's own whose `SKILL.md` lies at the components `rest` in the home's
/// `skills`, `.system/<name>/SKILL.md`.
fn system_skill<'p>(rest: impl Iterator<Item = &'p str>) -> Option<String> {
    // One component past the shape is enough to refuse a longer path.
    let components: Vec<&str> = rest.take(4).collect();
    let [SYSTEM_SKILLS, name, "SKILL.md"] = components[..] else {
        return None;
    };
    Some(name.parse::<SkillName>().ok()?.to_string())
}

/// The script of `bash -lc SCRIPT` (or `zsh` or `sh`, with `-lc` or `-c`).
fn shell_script(argv: &[String]) -> Option<&str> {
    match argv {
        [shell, flag, script]
            if matches!(flag.as_str(), "-lc" | "-c")
                && Path::new(shell)
                    .file_stem()
                    .is_some_and(|stem| matches!(stem.to_str(), Some("bash" | "zsh" | "sh"))) =>
        {
            Some(script)
        }
        _ => None,
    }
}

/// The arguments quoted and joined, as Codex shows a command it runs without a shell.
fn joined_argv(argv: &[String]) -> String {
    shlex::try_join(argv.iter().map(String::as_str)).unwrap_or_else(|_| argv.join(" "))
}

/// What a command runs, as Codex's own interface shows it: the script of a shell, or the
/// arguments quoted and joined.
fn command_title(argv: &[String]) -> String {
    shell_script(argv).map_or_else(|| joined_argv(argv), str::to_owned)
}

/// What the arguments `argv` run, as [`command_title`] shows it, and how its brace lists read: a
/// shell's script expands them, and arguments Codex runs without a shell keep them as written.
fn argv_script(argv: &[String]) -> (Cow<'static, str>, BraceLists) {
    match shell_script(argv) {
        Some(script) => (Cow::Owned(script.to_owned()), BraceLists::Expand),
        None => (Cow::Owned(joined_argv(argv)), BraceLists::AsWritten),
    }
}

/// What a command line runs, split as a shell would: a line `shlex` cannot split is shown as it
/// is.
pub(crate) fn command_line_title(command: &str) -> String {
    match shlex::split(command) {
        Some(argv) => command_title(&argv),
        None => command.to_owned(),
    }
}

/// The file names of `paths`, sorted, each once, and joined with `, `: a reader of the record
/// sees the paths as the patch wrote them, and the live item sees them joined to the turn's
/// directory, so only their last components agree.
fn file_names(mut paths: Vec<&str>) -> String {
    for path in &mut paths {
        if let Some(name) = Path::new(*path).file_name().and_then(|name| name.to_str()) {
            *path = name;
        }
    }
    paths.sort_unstable();
    paths.dedup();
    paths.join(", ")
}

/// The paths a patch's `*** Add File:`, `*** Update File:`, and `*** Delete File:` lines name, as
/// written.
pub(crate) fn patch_paths(patch: &str) -> Vec<&str> {
    const MARKERS: [&str; 3] = ["*** Add File: ", "*** Update File: ", "*** Delete File: "];
    patch
        .lines()
        .filter_map(|line| {
            MARKERS
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
                .map(str::trim)
        })
        .collect()
}

/// What a web search's `action` looks for, as Codex's `web_search_action_detail` makes the query
/// of the live item from it: the query (or the first of several, then ` ...`), the page opened,
/// or the pattern looked for in a page.
pub(crate) fn web_search_query(action: &Value) -> String {
    let text = |name| action.get(name).and_then(Value::as_str);
    match text("type") {
        Some("search") => {
            if let Some(query) = text("query").filter(|query| !query.is_empty()) {
                return query.to_owned();
            }
            let queries: Vec<&str> = action
                .get("queries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            match queries.as_slice() {
                [first, _, ..] if !first.is_empty() => format!("{first} ..."),
                [first, ..] => (*first).to_owned(),
                [] => String::new(),
            }
        }
        Some("open_page") => text("url").unwrap_or_default().to_owned(),
        Some("find_in_page") => match (text("pattern"), text("url")) {
            (Some(pattern), Some(url)) => format!("'{pattern}' in {url}"),
            (Some(pattern), None) => format!("'{pattern}'"),
            (None, Some(url)) => url.to_owned(),
            (None, None) => String::new(),
        },
        _ => String::new(),
    }
}
