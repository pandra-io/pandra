//! How a package becomes Pi's files, and how a run of `pi --mode rpc` starts: isolated from the
//! user's and the project's Pi configuration by its flags and its own agent directory (the
//! session's home), with links to the user's logins.

use std::ffi::OsString;
use std::path::Path;

use pandra_harness::{
    ANSWER_TOOL, ConversationStart, DeliveredHook, FileRole, HomeEntry, HomeUpdate,
    INSTRUCTIONS_MD, Launch, LaunchArg, LaunchDescription, LaunchError, LaunchFile, LaunchInput,
    LaunchPlace, LinkTarget, Preparation, PrepareInput, RoleRef, answer_instruction,
    delivered_hooks, environment_identity, insert_instructions, prepare_hooks,
};
use pandra_package::{PackagePath, ServerName};
use pandra_protocol::{InstructionsMode, InteractionMode, PermissionMode};

use crate::adapter::{
    AUTH_JSON, HOST_MODELS, MODELS_JSON, SESSIONS, SETTINGS_JSON, host_agent_dir,
};
use crate::codec::{CodecStart, PiCodec};
use crate::mcp;
use crate::rules::{
    AGENT_DIR, HOOKS_FILE_VAR, MODEL_CATALOG, PERMISSION_MODES, PROMPT_FILE_VAR,
    SKIP_VERSION_CHECK, TELEMETRY,
};

/// The tools of a `read-only` run (`--tools`): those that read, none that writes or runs a command.
const READ_ONLY_TOOLS: &str = "read,grep,find,ls";

/// The directory of the prepared skills in the generation.
const SKILLS: &str = "skills";

/// The directory of the prepared skills that have a namespace in the generation, each at
/// `plugins/<namespace>/skills/<name>`, as `prepare_skills` places them.
const PLUGINS: &str = "plugins";

/// Pi's file of MCP servers, in the run's private directory and, as a link, in the home.
const MCP_JSON: &str = "mcp.json";

/// The permission bits of `mcp.json`, which holds the servers' arguments and headers.
const MCP_JSON_MODE: u32 = 0o600;

/// Pandra's extension for the TUI, and the file of the first prompt it sends, in the run's private
/// directory.
const EXTENSION: &str = "pandra-tui.js";
const PROMPT_TXT: &str = "prompt.txt";

/// The extension's text, which only a TUI launch writes.
const EXTENSION_JS: &str = include_str!("../assets/pandra-tui.js");

/// Pandra's extension that runs the agent's hooks, and the file it reads them from, in the run's
/// private directory of a launch with hooks.
const HOOKS_EXTENSION: &str = "pandra-hooks.js";
const HOOKS_JSON: &str = "hooks.json";

/// The hooks extension's text.
const HOOKS_EXTENSION_JS: &str = include_str!("../assets/pandra-hooks.js");

/// The permission bits of the extension and of the prompt's file, which only the user reads.
const RUN_FILE_MODE: u32 = 0o600;

/// The permission bits of the home's `settings.json`, which holds only the user's own settings
/// for Pi but may name a provider's key command.
const HOME_SETTINGS_MODE: u32 = 0o600;

/// The generation holds `instructions.md`, when the run has instructions, and the prepared skills,
/// under `skills/` and, for those with a namespace, under `plugins/`; both directories are always
/// there, since the launch passes both to `--skill`, and the package's hooks with their wrappers,
/// which run through the home. The home gets a `settings.json` only when the user sets
/// `[harnesses.pi] settings`, holding exactly them, and the link to the hooks. Nothing from the
/// host goes into the home.
pub(crate) fn prepare(input: &PrepareInput<'_>) -> Preparation {
    let mut generation = input.skills.tree.clone();
    // Pi warns about a `--skill` path that does not exist and reads an empty directory in
    // silence, so both directories the launch names are always there.
    for dir in [SKILLS, PLUGINS] {
        let path = PackagePath::try_new(dir).expect("a directory name is a package path");
        generation
            .insert_dir(path)
            .expect("the prepared skills hold these as directories, if at all");
    }
    if let Some(instructions) = &input.instructions {
        insert_instructions(&mut generation, &instructions.text);
    }
    let mut home = Vec::new();
    if !input.harness_settings.is_empty() {
        home.push(HomeEntry::File {
            path: SETTINGS_JSON.to_owned(),
            contents: serde_json::to_vec(input.harness_settings).expect("a JSON object serializes"),
            mode: HOME_SETTINGS_MODE,
        });
    }
    prepare_hooks(
        input.hooks,
        input.package,
        AGENT_DIR,
        &mut generation,
        &mut home,
    );
    Preparation {
        settings: environment_identity(input),
        generation,
        home,
    }
}

/// Launches Pi on the session file `sessions/<native>.jsonl` of the home, new or resumed alike: in
/// RPC mode, or in its TUI with Pandra's extension (`-e`), which reports the conversations and
/// checks each switch and turn with the run's owner and sends the first prompt, from a file of the
/// run's private directory, as text. Context files (`-nc`), the workspace's own Pi files (`-na`),
/// skill discovery (`-ns`, unless the run gets the user's skills), and prompt templates (`-np`) are
/// off, and so is the model catalog's download (`--offline`, unless the target lists
/// `model-catalog`); the instructions and the prepared skills are files named by their role; the
/// provider, model, and thinking level are flags; a `read-only` run gets only the tools that read
/// (`--tools`); and the user's harness arguments come last. A run with hooks, in every mode, also
/// loads Pandra's hooks extension (`-e`), which reads them and the permission mode from a file of
/// the run's private directory. The home is Pi's agent directory; a
/// launch on the host without a target credential links it to the user's `auth.json` and
/// `models.json`, and a target's credential makes its provider the run's. A launch in a guest
/// links neither file and turns telemetry off.
pub(crate) fn launch(input: &LaunchInput<'_>, session: RoleRef) -> Result<Launch, LaunchError> {
    // Pi has no permission system: a run that asked for checks is refused before it starts.
    if !PERMISSION_MODES.contains(&input.permission) {
        return Err(LaunchError::Unsupported {
            feature: "permission checks",
        });
    }
    let tui = input.interaction == InteractionMode::Tui;
    let provider = input
        .credential
        .map(|method| method.provider)
        .or(input.provider);
    let args = arguments(input, session, provider);

    let mut env: Vec<(OsString, LaunchArg)> = vec![
        (AGENT_DIR.into(), LaunchArg::path(FileRole::Home, "")),
        (SKIP_VERSION_CHECK.into(), LaunchArg::text("1")),
    ];
    if input.place == LaunchPlace::Guest {
        env.push((TELEMETRY.into(), LaunchArg::text("0")));
    }
    // The servers are the run's, so they live in its private directory, and the home, which
    // Pi reads them from, only links to them.
    let mcp_file = LaunchFile {
        path: MCP_JSON.to_owned(),
        contents: mcp::render(input.mcp, input.answer_server),
        mode: MCP_JSON_MODE,
    };
    let mut files = vec![mcp_file];
    if tui {
        let (run_files, prompt_var) = tui_files(input.prompt);
        files.extend(run_files);
        env.push((PROMPT_FILE_VAR.into(), prompt_var));
    }
    let hooks = delivered_hooks(input.hooks, AGENT_DIR);
    if !hooks.is_empty() {
        files.extend(hook_files(&hooks, input.permission, &input.conversation));
        env.push((
            HOOKS_FILE_VAR.into(),
            LaunchArg::path(FileRole::Run, HOOKS_JSON),
        ));
    }
    let mut home_updates = vec![HomeUpdate::Link {
        path: MCP_JSON.to_owned(),
        target: LinkTarget::Role(RoleRef::new(FileRole::Run, MCP_JSON)),
    }];
    // A guest's own `auth.json` holds the host login's placeholder instead.
    if input.credential.is_none() && input.place == LaunchPlace::Host {
        home_updates.extend(login_links(input));
    }
    let description = LaunchDescription {
        args,
        env,
        files,
        cwd: FileRole::Workspace,
        home_updates,
        sign_in: None,
        credential_variable: None,
    };
    if tui {
        return Ok(Launch::terminal(description));
    }
    // The model Pi will report: a model already written with the run's provider stays as it is.
    let model = match (provider, input.model) {
        (Some(provider), Some(model))
            if !model
                .strip_prefix(provider)
                .is_some_and(|id| id.starts_with('/')) =>
        {
            Some(format!("{provider}/{model}"))
        }
        (_, model) => model.map(str::to_owned),
    };
    Ok(Launch::Driven {
        description,
        codec: Box::new(PiCodec::new(CodecStart {
            conversation: input.conversation.clone(),
            effort: input.effort,
            model,
            skill_dirs: input.skill_dirs.clone(),
            answer_tool: input.answer_server.map(answer_tool_name),
        })),
    })
}

/// Pi's name for the answer tool of the server `server`: `mcp__<server>__submit`, each character
/// outside `[A-Za-z0-9_]` written as `_`, as Pi's `createMcpToolName` writes it.
fn answer_tool_name(server: &ServerName) -> String {
    format!("mcp__{server}__{ANSWER_TOOL}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// The generation's directories the launch gives Pi to load skills from.
pub(crate) fn skill_dirs() -> Vec<RoleRef> {
    [SKILLS, PLUGINS]
        .map(|dir| RoleRef {
            role: FileRole::Generation,
            path: dir.to_owned(),
        })
        .to_vec()
}

/// The arguments of a launch on the session file `session` with `provider`: RPC mode, or the TUI
/// with Pandra's extension, then the flags of the module's launch, and the user's arguments last.
fn arguments(input: &LaunchInput<'_>, session: RoleRef, provider: Option<&str>) -> Vec<LaunchArg> {
    let tui = input.interaction == InteractionMode::Tui;
    let has = |feature: &str| input.features.iter().any(|f| f == feature);
    let mode: &[&str] = if tui { &[] } else { &["--mode", "rpc"] };
    let mut args: Vec<LaunchArg> = mode
        .iter()
        .copied()
        .chain(["-nc", "-na"])
        .chain((!input.home_skills).then_some("-ns"))
        .chain(["-np", "--session-dir"])
        .map(LaunchArg::text)
        .collect();
    args.push(LaunchArg::path(FileRole::Home, SESSIONS));
    args.push(LaunchArg::text("--session"));
    args.push(LaunchArg::Path(session));
    if let Some(mode) = input.instructions {
        args.push(LaunchArg::text(match mode {
            InstructionsMode::Append => "--append-system-prompt",
            InstructionsMode::Replace => "--system-prompt",
        }));
        args.push(LaunchArg::path(FileRole::Generation, INSTRUCTIONS_MD));
    }
    // The run's own instruction names its answer server, so it is no part of the generation,
    // which every run of the session shares.
    if let Some(server) = input.answer_server {
        args.push(LaunchArg::text("--append-system-prompt"));
        args.push(LaunchArg::text(&answer_instruction(server)));
    }
    for (flag, value) in [("--provider", provider), ("--model", input.model)] {
        if let Some(value) = value {
            args.extend([LaunchArg::text(flag), LaunchArg::text(value)]);
        }
    }
    if let Some(effort) = input.effort {
        args.extend([
            LaunchArg::text("--thinking"),
            LaunchArg::text(effort.as_str()),
        ]);
    }
    // Pi loads every skill below each directory, under the name its `SKILL.md` gives; `prepare`
    // makes both exist.
    for dir in skill_dirs() {
        args.push(LaunchArg::text("--skill"));
        args.push(LaunchArg::Path(dir));
    }
    if !has(MODEL_CATALOG) {
        args.push(LaunchArg::text("--offline"));
    }
    if tui {
        args.push(LaunchArg::text("-e"));
        args.push(LaunchArg::path(FileRole::Run, EXTENSION));
    }
    if !input.hooks.is_empty() {
        args.push(LaunchArg::text("-e"));
        args.push(LaunchArg::path(FileRole::Run, HOOKS_EXTENSION));
    }
    if input.permission == PermissionMode::ReadOnly {
        let tools = match input.answer_server {
            Some(server) => format!("{READ_ONLY_TOOLS},{}", answer_tool_name(server)),
            None => READ_ONLY_TOOLS.to_owned(),
        };
        args.extend([LaunchArg::text("--tools"), LaunchArg::text(&tools)]);
    }
    args.extend(input.harness_args.iter().cloned().map(LaunchArg::Text));

    args
}

/// The TUI's files, the extension and, with a first prompt, its file, and the value that names the
/// prompt's file to the extension: empty without one, so a value the harness inherited is not read.
fn tui_files(prompt: Option<&str>) -> (Vec<LaunchFile>, LaunchArg) {
    let extension = LaunchFile {
        path: EXTENSION.to_owned(),
        contents: EXTENSION_JS.as_bytes().to_vec(),
        mode: RUN_FILE_MODE,
    };
    let Some(prompt) = prompt else {
        return (vec![extension], LaunchArg::Text(OsString::new()));
    };
    let prompt_file = LaunchFile {
        path: PROMPT_TXT.to_owned(),
        contents: prompt.as_bytes().to_vec(),
        mode: RUN_FILE_MODE,
    };
    let named = LaunchArg::path(FileRole::Run, PROMPT_TXT);
    (vec![extension, prompt_file], named)
}

/// The hooks extension and its file: the run's permission mode as Claude Code names it, which
/// each hook reads, whether the launch resumes a conversation, which Pi starts up as a new
/// process and so reports as `startup`, and `hooks`.
fn hook_files(
    hooks: &[DeliveredHook],
    permission: PermissionMode,
    conversation: &ConversationStart,
) -> [LaunchFile; 2] {
    let permission_mode = match permission {
        PermissionMode::Bypass => "bypassPermissions",
        _ => "default",
    };
    let hooks: Vec<serde_json::Value> = hooks
        .iter()
        .map(|hook| {
            serde_json::json!({
                "event": hook.event.as_str(),
                "matcher": hook.matcher,
                "command": hook.command,
                "timeout": hook.timeout,
            })
        })
        .collect();
    let config = serde_json::json!({
        "permission_mode": permission_mode,
        "resumed": matches!(conversation, ConversationStart::Resume { .. }),
        "hooks": hooks,
    });
    [
        LaunchFile {
            path: HOOKS_EXTENSION.to_owned(),
            contents: HOOKS_EXTENSION_JS.as_bytes().to_vec(),
            mode: RUN_FILE_MODE,
        },
        LaunchFile {
            path: HOOKS_JSON.to_owned(),
            contents: serde_json::to_vec(&config).expect("JSON serializes"),
            mode: RUN_FILE_MODE,
        },
    ]
}

/// Links in the home to the user's `auth.json`, whether it exists or not, and `models.json` when
/// it exists, so that Pi reads the user's logins and models and stores a refreshed login, or a
/// first sign-in, where the user's own Pi finds it.
fn login_links(input: &LaunchInput<'_>) -> Vec<HomeUpdate> {
    let home = Path::new(input.env.get("HOME").unwrap_or_default());
    let dir = host_agent_dir(input.env, home);
    // A link relative to the home would point into the home itself.
    if !dir.is_absolute() {
        return Vec::new();
    }
    [(None, AUTH_JSON), (Some(HOST_MODELS), MODELS_JSON)]
        .into_iter()
        .filter(|(id, _)| id.is_none_or(|id| input.host_files.contains_key(id)))
        .map(|(_, file)| HomeUpdate::Link {
            path: file.to_owned(),
            target: LinkTarget::Host(dir.join(file)),
        })
        .collect()
}
