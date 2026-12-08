//! How a run starts `agy`: `agy acp` for a headless or ACP run, with what the codec sends in
//! `session/new`, or `agy` on the terminal for a TUI run; their arguments, their variables, the
//! files of the run, and the changes to the session's home.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_harness::{
    ANSWER_TOOL, ConversationStart, EffortReport, FileRole, HomeUpdate, JsonKey, Launch, LaunchArg,
    LaunchDescription, LaunchError, LaunchFile, LaunchInput, LaunchPlace, LinkTarget, RoleRef,
    SkillDirs, WorkspaceItems, answer_instruction,
};
use pandra_protocol::{Effort, InteractionMode, PermissionMode};
use serde_json::{Map, Value, json};

use crate::adapter::{HOST_SETTINGS, HOST_TOKEN, TOKEN_FILE};
use crate::codec::AntigravityCodec;
use crate::prepare::{NO_RULES, RULES, SETTINGS_JSON};
use crate::rules::PERMISSION_MODES;
use crate::{effort, mcp};

/// The variable that keeps `agy` from updating itself, which would replace the version Pandra
/// checked.
pub(crate) const NO_AUTO_UPDATE: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";

/// The home's folder of `agy`'s user configuration, which holds its rules and manifests.
const CONFIG: &str = ".gemini/config";

/// The keys of the user's `settings.json` that choose how `agy` signs in, which a run imports
/// where `[harnesses.antigravity.settings]` leaves them unset.
const IMPORTED_SETTINGS: &[&str] = &["modelProvider", "gcp", "customModelsConfig"];

/// The `modelProvider` that makes `agy` sign in with a Gemini API key.
const GEMINI_PROVIDER: &str = "gemini";

/// The permission bits of the run's files that `agy` reads.
const RUN_FILE_MODE: u32 = 0o600;

/// A TUI run's hooks, named with Pandra's own prefix, which the workspace's may not take: one
/// reports each conversation that starts, the other asks the run's owner whether a turn may
/// reach the model, and stops it before the model when the owner says no or cannot be asked.
/// `agy` reads a hook's answer from its standard output, so the turn check, which prints nothing
/// when it lets the turn go on, prints the answer that stops the turn when it fails.
const TUI_HOOKS: [(&str, &str, &str); 2] = [
    (
        "pandra-session-start",
        "SessionStart",
        "\"$PANDRA_BIN\" __tui-hook antigravity session-start",
    ),
    (
        "pandra-prompt",
        "PreInvocation",
        "\"$PANDRA_BIN\" __tui-hook antigravity prompt || printf '%s' '{\"terminationBehavior\":\"terminate\",\"errorMessage\":{\"userMessage\":\"Pandra stopped this turn: another process owns this conversation.\"}}'",
    ),
];

/// How long `agy` gives each of a TUI run's hooks, longer than the hook waits for the run's owner.
const HOOK_TIMEOUT_SECONDS: u64 = 15;

/// The run's file of the servers a TUI run reads, linked into the home's configuration.
const MCP_CONFIG: &str = "mcp_config.json";

/// What the codec needs to start the conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpStart {
    /// A new conversation or the one to resume.
    pub session: SessionStart,
    /// The workspace, which `session/new` names.
    pub cwd: PathBuf,
    /// ACP's `mcpServers` array.
    pub servers: Value,
    /// The instructions `session/new` appends to `agy`'s system prompt, with the answer tool's
    /// sentence after them.
    pub append: Option<String>,
    /// The model the codec selects.
    pub model: Option<String>,
    /// The effort the codec selects.
    pub effort: Option<Effort>,
    /// The permission mode the codec selects.
    pub mode: PermissionMode,
    /// How the run talks to the harness.
    pub interaction: InteractionMode,
    /// The name `agy` gives the run's answer tool, `mcp_<server>_submit`.
    pub answer_tool: Option<String>,
    /// The servers the workspace's MCP files add, which `agy` starts on its own.
    pub workspace_servers: WorkspaceServers,
    /// The run's skill directories, by which a call that reads a skill's `SKILL.md` is titled.
    pub skill_dirs: SkillDirs,
}

/// The servers of the workspace's MCP files, as the run's checks found them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceServers {
    /// The servers found, by name.
    pub names: Vec<String>,
    /// Whether they are every server: false when a file could not be read or the scan stopped.
    pub complete: bool,
}

impl WorkspaceServers {
    fn of(items: &WorkspaceItems) -> Self {
        let files = &items.mcp_files;
        Self {
            names: (files.iter())
                .flat_map(|file| file.servers.iter().flatten())
                .cloned()
                .collect(),
            complete: items.complete && files.iter().all(|file| file.servers.is_some()),
        }
    }
}

/// Whether a run starts a conversation or resumes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStart {
    /// A new conversation.
    New,
    /// The conversation of this ID.
    Resume(String),
}

/// The launch of a run: `agy` on the terminal for a TUI run, otherwise `agy acp` with its codec.
///
/// # Errors
///
/// As [`launch_acp`] and [`launch_tui`].
pub(crate) fn launch(input: &LaunchInput<'_>) -> Result<Launch, LaunchError> {
    if input.interaction == InteractionMode::Tui {
        let (description, effort) = launch_tui(input)?;
        return Ok(Launch::Terminal {
            description,
            effort: Some(effort),
        });
    }
    let (description, start) = launch_acp(input)?;
    Ok(Launch::Driven {
        description,
        codec: Box::new(AntigravityCodec::new(start)),
    })
}

/// What every launch has: the workspace and the home where `agy` runs, its servers, and the files
/// and home links they and the workspace's exclusions need.
struct Shared<'a> {
    cwd: &'a Path,
    servers: mcp::Servers,
    files: Vec<LaunchFile>,
    home_updates: Vec<HomeUpdate>,
}

/// The parts of a launch whose rules link to `rules`, whose hooks file also holds `own_hooks`.
///
/// # Errors
///
/// [`LaunchError::Unsupported`] for a permission mode `agy` lacks, a launch without a workspace
/// or a home, and an MCP server the wrappers cannot give.
fn shared<'a>(
    input: &LaunchInput<'a>,
    rules: &str,
    own_hooks: Map<String, Value>,
) -> Result<Shared<'a>, LaunchError> {
    if !PERMISSION_MODES.contains(&input.permission) {
        return Err(LaunchError::Unsupported {
            feature: "permission checks",
        });
    }
    let (Some(cwd), Some(home)) = (input.cwd, input.home) else {
        return Err(LaunchError::Unsupported {
            feature: "a launch without a workspace and a home",
        });
    };
    let mut servers = mcp::servers(input.mcp, |file| {
        home.join(wrapper_link(file)).to_string_lossy().into_owned()
    })?;
    let mut home_updates: Vec<HomeUpdate> = servers
        .wrappers
        .iter()
        .map(|file| HomeUpdate::Link {
            path: wrapper_link(&file.path),
            target: LinkTarget::Role(RoleRef::new(FileRole::Run, &file.path)),
        })
        .collect();
    home_updates.push(HomeUpdate::Link {
        path: format!("{CONFIG}/rules"),
        target: LinkTarget::Role(RoleRef::new(FileRole::Generation, rules)),
    });
    let (exclusions, links) = exclusions(input.workspace, own_hooks);
    home_updates.extend(links);
    home_updates.extend(host_links(input));
    let mut files = std::mem::take(&mut servers.wrappers);
    files.extend(exclusions);
    Ok(Shared {
        cwd,
        servers,
        files,
        home_updates,
    })
}

/// `--gemini_dir=`, which points `agy` at the home's `.gemini` folder.
fn gemini_dir() -> LaunchArg {
    LaunchArg::Prefixed {
        prefix: "--gemini_dir=".into(),
        path: RoleRef::new(FileRole::Home, ".gemini"),
    }
}

/// The description of `agy acp` for a headless or ACP run, and what its codec sends.
///
/// # Errors
///
/// [`LaunchError::Unsupported`] for a permission mode `agy` lacks, a launch without a workspace
/// or a home, and an MCP server the wrappers cannot give.
pub(crate) fn launch_acp(
    input: &LaunchInput<'_>,
) -> Result<(LaunchDescription, AcpStart), LaunchError> {
    let Shared {
        cwd,
        servers,
        files,
        mut home_updates,
    } = shared(input, NO_RULES, Map::new())?;
    let mut args = vec![LaunchArg::text("acp"), gemini_dir()];
    if input.permission == PermissionMode::Bypass {
        args.push(LaunchArg::text("--dangerously-skip-permissions"));
    }
    args.extend(input.harness_args.iter().cloned().map(LaunchArg::Text));
    home_updates.extend(json_keys(settings_keys(input)));
    let description = LaunchDescription {
        args,
        env: vec![(OsString::from(NO_AUTO_UPDATE), LaunchArg::text("true"))],
        files,
        cwd: FileRole::Workspace,
        home_updates,
        sign_in: None,
        credential_variable: None,
    };
    let start = AcpStart {
        session: match &input.conversation {
            ConversationStart::New { .. } => SessionStart::New,
            ConversationStart::Resume { native, .. } => SessionStart::Resume(native.clone()),
        },
        cwd: cwd.to_path_buf(),
        servers: servers.acp,
        append: append(input),
        model: input.model.map(str::to_owned),
        effort: input.effort,
        mode: input.permission,
        interaction: input.interaction,
        answer_tool: input
            .answer_server
            .map(|server| format!("mcp_{server}_{ANSWER_TOOL}")),
        workspace_servers: WorkspaceServers::of(input.workspace),
        skill_dirs: input.skill_dirs.clone(),
    };
    Ok((description, start))
}

/// The description of `agy` on the terminal for a TUI run, and what it knows of the effort.
///
/// The TUI reads the run's instructions as rule files, its servers from `mcp_config.json`, and
/// Pandra's hooks beside the workspace's exclusions, all in the home's configuration; it starts
/// in `--mode auto` or with `--dangerously-skip-permissions`, and where `agy` does not offer
/// auto mode it chooses its mode itself and asks on its own screen. The
/// home's settings trust the run's roots and its workspace, which `agy` compares with each entry
/// as it is (`agy` 1.5.24), so the TUI does not ask whether to trust them.
///
/// # Errors
///
/// [`LaunchError::Unsupported`] as [`launch_acp`] gives it for a headless run.
pub(crate) fn launch_tui(
    input: &LaunchInput<'_>,
) -> Result<(LaunchDescription, EffortReport), LaunchError> {
    let rules = if input.instructions.is_some() {
        RULES
    } else {
        NO_RULES
    };
    let own_hooks = TUI_HOOKS
        .iter()
        .map(|(name, event, command)| {
            let handler =
                json!({"type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECONDS});
            ((*name).to_owned(), json!({ *event: [handler] }))
        })
        .collect();
    let Shared {
        cwd,
        servers,
        mut files,
        mut home_updates,
    } = shared(input, rules, own_hooks)?;
    let (level, effort) = tui_effort(input);
    let mut args = vec![gemini_dir()];
    let flags = [("--model", input.model), ("--effort", level.as_deref())];
    for (flag, value) in flags {
        if let Some(value) = value {
            args.extend([LaunchArg::text(flag), LaunchArg::text(value)]);
        }
    }
    match input.permission {
        PermissionMode::Bypass => args.push(LaunchArg::text("--dangerously-skip-permissions")),
        _ => args.extend([LaunchArg::text("--mode"), LaunchArg::text("auto")]),
    }
    if let ConversationStart::Resume { native, .. } = &input.conversation {
        args.extend([LaunchArg::text("--conversation"), LaunchArg::text(native)]);
    }
    if let Some(prompt) = input.prompt {
        args.extend([LaunchArg::text("-i"), LaunchArg::text(prompt)]);
    }
    args.extend(input.harness_args.iter().cloned().map(LaunchArg::Text));
    if !input.mcp.is_empty() {
        files.push(LaunchFile {
            path: MCP_CONFIG.to_owned(),
            contents: serde_json::to_vec(&servers.file).expect("JSON serializes"),
            mode: RUN_FILE_MODE,
        });
        home_updates.push(HomeUpdate::Link {
            path: format!("{CONFIG}/{MCP_CONFIG}"),
            target: LinkTarget::Role(RoleRef::new(FileRole::Run, MCP_CONFIG)),
        });
    }
    let mut keys = settings_keys(input);
    keys.push(JsonKey {
        pointer: vec!["trustedWorkspaces".to_owned()],
        value: json!(trusted(input.project_roots, cwd)),
    });
    home_updates.extend(json_keys(keys));
    let description = LaunchDescription {
        args,
        env: vec![(OsString::from(NO_AUTO_UPDATE), LaunchArg::text("true"))],
        files,
        cwd: FileRole::Workspace,
        home_updates,
        sign_in: None,
        credential_variable: None,
    };
    Ok((description, effort))
}

/// The level a TUI run passes to `--effort`, and what the run says of it: the requested level or
/// the nearest the model offers, by the levels the effort query found; no level when the run asks
/// for none, the query found none, or the model's effort cannot be chosen.
fn tui_effort(input: &LaunchInput<'_>) -> (Option<String>, EffortReport) {
    let Some(requested) = input.effort else {
        return (None, EffortReport::NotRequested);
    };
    let Some(levels) = input.effort_levels else {
        return (None, EffortReport::Unconfirmed { requested });
    };
    let level = levels
        .adjustable
        .then(|| effort::level(requested, &levels.available))
        .flatten();
    let report = match &level {
        Some(level) if level == requested.as_str() => EffortReport::Applied(requested),
        applied => EffortReport::Adjusted {
            requested,
            applied: applied.clone(),
            levels: levels.available.clone(),
        },
    };
    (level, report)
}

/// The folders a TUI run trusts: the run's project roots, then its workspace when it is none of
/// them.
fn trusted(roots: &[PathBuf], workspace: &Path) -> Vec<String> {
    let mut folders: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    if !folders.contains(&workspace) {
        folders.push(workspace);
    }
    folders
        .into_iter()
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect()
}

/// The text `session/new` appends to `agy`'s system prompt: the run's instructions, then the
/// sentence that sends the agent to the answer tool; `None` for neither.
fn append(input: &LaunchInput<'_>) -> Option<String> {
    let parts: Vec<String> = input
        .instructions
        .and(input.instructions_text)
        .map(|text| String::from_utf8_lossy(text).into_owned())
        .into_iter()
        .chain(input.answer_server.map(answer_instruction))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The home's link to the wrapper `file` of the run's private directory, whose path the codec
/// can name, since the home's path is known when the launch is described.
fn wrapper_link(file: &str) -> String {
    format!("pandra-{file}")
}

/// The manifests and the hooks file that keep `agy` from loading the workspace's items, in the
/// run's private directory, and the home's links to them: each kind's top-level `exclude` names
/// the items, and each workspace hook gets a disabled hook of its name, beside the launch's
/// `own_hooks`.
///
/// `agy` 1.5.24 compares an `exclude` entry with an item's name as it is, although its guide calls
/// the entries patterns: `lint` keeps the skill `lint` out, while `^lint$`, `li.*`, and `li*` do
/// not. A rule or an agent is a file, named here both with and without its `.md`.
fn exclusions(
    items: &WorkspaceItems,
    own_hooks: Map<String, Value>,
) -> (Vec<LaunchFile>, Vec<HomeUpdate>) {
    let mut files = Vec::new();
    for (manifest, names, markdown) in [
        ("skills.json", &items.skills, false),
        ("rules.json", &items.rules, true),
        ("agents.json", &items.agents, true),
        ("plugins.json", &items.plugins, false),
    ] {
        if names.is_empty() {
            continue;
        }
        let excluded: Vec<String> = names
            .iter()
            .flat_map(|name| {
                let file = markdown.then(|| format!("{name}.md"));
                std::iter::once(name.clone()).chain(file)
            })
            .collect();
        files.push((manifest, json!({ "exclude": excluded })));
    }
    let mut hooks: Map<String, Value> = items
        .hooks
        .iter()
        .map(|name| (name.clone(), json!({"enabled": false})))
        .collect();
    hooks.extend(own_hooks);
    if !hooks.is_empty() {
        files.push(("hooks.json", Value::Object(hooks)));
    }
    files
        .into_iter()
        .map(|(name, value)| {
            let file = LaunchFile {
                path: name.to_owned(),
                contents: serde_json::to_vec(&value).expect("JSON serializes"),
                mode: RUN_FILE_MODE,
            };
            let link = HomeUpdate::Link {
                path: format!("{CONFIG}/{name}"),
                target: LinkTarget::Role(RoleRef::new(FileRole::Run, name)),
            };
            (file, link)
        })
        .unzip()
}

/// The links to the user's own files: the login, which a run without a target credential uses
/// and whose renewal `agy` writes back, and the user's skills when the run gets them.
fn host_links(input: &LaunchInput<'_>) -> Vec<HomeUpdate> {
    let Some(user_home) = input.env.get("HOME").map(Path::new) else {
        return Vec::new();
    };
    if input.place != LaunchPlace::Host {
        return Vec::new();
    }
    let mut links = Vec::new();
    if input.credential.is_none() && input.host_files.contains_key(HOST_TOKEN) {
        links.push(HomeUpdate::Link {
            path: format!(".gemini/{TOKEN_FILE}"),
            target: LinkTarget::Host(user_home.join(".gemini").join(TOKEN_FILE)),
        });
    }
    if input.home_skills {
        links.push(HomeUpdate::Link {
            path: ".agents/skills".to_owned(),
            target: LinkTarget::Host(user_home.join(".agents/skills")),
        });
    }
    links
}

/// The keys every launch sets in the home's `settings.json`: `modelProvider` set to `gemini` for
/// a target's credential, and the user's sign-in settings that `[harnesses.antigravity.settings]`
/// leaves unset.
fn settings_keys(input: &LaunchInput<'_>) -> Vec<JsonKey> {
    let host: Map<String, Value> = input
        .host_files
        .get(HOST_SETTINGS)
        .and_then(|bytes| serde_json::from_slice(bytes).ok())
        .unwrap_or_default();
    let mut keys: Vec<JsonKey> = IMPORTED_SETTINGS
        .iter()
        .filter(|key| !input.harness_settings.contains_key(**key))
        .filter_map(|key| {
            Some(JsonKey {
                pointer: vec![(*key).to_owned()],
                value: host.get(*key)?.clone(),
            })
        })
        .collect();
    if input.credential.is_some() {
        keys.retain(|key| key.pointer != ["modelProvider"]);
        keys.push(JsonKey {
            pointer: vec!["modelProvider".to_owned()],
            value: json!(GEMINI_PROVIDER),
        });
    }
    keys
}

/// The update that sets `keys` in the home's `settings.json`; `None` for no keys.
fn json_keys(keys: Vec<JsonKey>) -> Option<HomeUpdate> {
    (!keys.is_empty()).then(|| HomeUpdate::JsonKeys {
        path: SETTINGS_JSON.to_owned(),
        keys,
    })
}

#[cfg(test)]
mod tests;
