//! The Claude Code adapter: what Claude Code can do, how a package becomes its files, and how a
//! run of `claude` starts, headless in stream JSON mode or on the terminal in its TUI, isolated
//! from the user's and the project's Claude Code configuration but with the user's login.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::iter;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, ArgValue, Capabilities, ConversationStart, DeliveredHook, FileRole, FileSet,
    GuestLogin, GuestLoginInput, GuestLoginUnsupported, HarnessVersion, HomeEntry, HomeFiles,
    HomeUpdate, HostFile, INSTRUCTIONS_MD, InstructionFile, InstructionFiles, JsonKey, Launch,
    LaunchArg, LaunchDescription, LaunchError, LaunchFile, LaunchInput, LaunchPlace, ModelList,
    OwnedArg, PandraOption, PandraSetting, Preparation, PrepareError, PrepareInput, RecordEntry,
    RestoredCost, RoleRef, RootRule, SignIn, SignInMethod, SignInProvider, SkillDirs, StoredFile,
    StoredKeyInput, StoredKeyLookup, StructuredAnswers, Unreadable, VersionError, VersionPolicy,
    delivered_hooks, environment_identity, generation_link, home_skill_path, insert_instructions,
    plugin_links, prepare_hooks,
};
use pandra_package::{HookEvent, SkillRef};
use pandra_protocol::{
    HarnessKind, HarnessRules, InstructionsMode, InteractionMode, PermissionMode,
};
use serde_json::{Map, Value, json};

use crate::codec::{ClaudeCodec, CodecConfig};
use crate::console_key;
use crate::credential::{
    ACCOUNT_CONNECTORS, ACCOUNT_SKILLS, CLIENT_CERT_VAR, CREDENTIAL_METHODS, CREDENTIAL_REMOVALS,
    FEATURES, OTHER_SESSIONS, SETTINGS_RESERVED, USER_BROWSER,
};
use crate::env::{
    self, DISABLE_NONESSENTIAL_TRAFFIC, GUEST_NAMES, HOST_ENV, HostLogin, MCP_ALLOWLIST_ENV,
    MCP_TIMEOUT, NAMESPACE_ALLOWLIST, PROJECT_DIR_NAME, RESERVED_NAMES,
};
use crate::guest_login;
use crate::mcp_json;
use crate::schema;
use crate::settings::{add_package_hooks, read_rules, tui_settings};

/// The oldest Claude Code version the adapter supports: the one its isolation, login reuse, and
/// protocol were verified on.
const LOWER_BOUND: (u64, u64, u64) = (2, 1, 285);

/// The ID of the host settings file in [`LaunchInput::host_files`].
pub(crate) const HOST_SETTINGS: &str = "settings";

/// The most bytes of the host settings file the adapter takes; Claude Code's own settings files
/// are a few kilobytes.
const MAX_HOST_SETTINGS_BYTES: u64 = 1024 * 1024;

/// The settings file of the home, of the run's private directory, and of the host's configuration
/// directory.
const SETTINGS_JSON: &str = "settings.json";

/// Transcript cleanup at its maximum, so Pandra decides retention.
const CLEANUP_PERIOD_DAYS: u32 = 99_999;

/// The permission bits of the home's settings file.
const HOME_SETTINGS_MODE: u32 = 0o644;

/// The permission bits of the run's settings file, which can hold a host credential: an
/// `apiKeyHelper` command may carry a key itself.
const RUN_SETTINGS_MODE: u32 = 0o600;

/// The per-run file of the agent's MCP servers, in the run's private directory.
const MCP_JSON: &str = "mcp.json";

/// The permission bits of `mcp.json`, which holds the servers' arguments and headers.
const MCP_JSON_MODE: u32 = 0o600;

/// The tools that address other Claude Code sessions on the machine, which a run does not get.
const OTHER_SESSION_TOOLS: &str = "ListAgents,SendMessage";

/// The tools `read-only` denies: those that edit files; `RemoteTrigger` and `SendToProject`,
/// which create agents that run elsewhere and a Claude Project; the plan-mode tools, with which
/// the agent would leave `dontAsk` by itself; and the tools that need no approval yet write in the
/// workspace: the worktree tools (a worktree and a branch), a subagent started with an explicit
/// `isolation` (a worktree as well, or a session elsewhere), and the cron tools (durable jobs in
/// `.claude/scheduled_tasks.json`).
const READ_ONLY_DENIED: &str = "Edit,Write,NotebookEdit,RemoteTrigger,SendToProject,EnterPlanMode,\
     ExitPlanMode,EnterWorktree,ExitWorktree,Agent(isolation:*),CronCreate,CronDelete";

/// The tools a run in `permission` denies, as the one `--disallowedTools` value (the flag is the
/// adapter's own, and repeating it is read differently between versions): `read-only`'s, and the
/// tools that reach other sessions unless the target's `features` list `other-sessions`.
fn denied_tools(permission: PermissionMode, features: &[String]) -> String {
    let mut denied = Vec::new();
    if permission == PermissionMode::ReadOnly {
        denied.push(READ_ONLY_DENIED);
    }
    if !features.iter().any(|f| f == OTHER_SESSIONS) {
        denied.push(OTHER_SESSION_TOOLS);
    }
    denied.join(",")
}

/// The only model provider a run may select: Claude Code reaches Anthropic's API without an
/// argument, and its cloud providers come from the host's settings, not from `--provider`.
const PROVIDERS: &[&str] = &["anthropic"];

/// The model aliases Claude Code's `/model` lists, other than `default`, with its descriptions of
/// them, shortened.
const MODEL_ALIASES: &[(&str, &str)] = &[
    ("best", "The same model as opus"),
    ("fable", "Fable, for the hardest and longest tasks"),
    ("opus", "The latest Opus, for complex reasoning"),
    ("sonnet", "The latest Sonnet, for daily coding"),
    ("haiku", "Haiku, fast for simple tasks"),
    ("sonnet[1m]", "Sonnet with a 1 million token context"),
    ("opus[1m]", "Opus with a 1 million token context"),
    ("opusplan", "Opus in plan mode, then Sonnet"),
];

/// Claude Code, launched as `claude` in stream JSON mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCode {
    policy: VersionPolicy,
}

impl ClaudeCode {
    /// Makes the adapter.
    pub fn new() -> Self {
        let (major, minor, patch) = LOWER_BOUND;
        Self {
            policy: VersionPolicy::from_lower_bound(major, minor, patch),
        }
    }
}

impl Default for ClaudeCode {
    fn default() -> Self {
        Self::new()
    }
}

/// Every flag the adapter passes to `claude` or keeps for itself, in each spelling and with the
/// value it takes, so that a user's harness arguments cannot repeat or contradict one.
pub const OWNED_ARGS: &[OwnedArg] = &[
    OwnedArg::short("--print", 'p', ArgValue::Nothing),
    OwnedArg::long("--input-format", ArgValue::One),
    OwnedArg::long("--output-format", ArgValue::One),
    OwnedArg::long("--verbose", ArgValue::Nothing),
    OwnedArg::long("--session-id", ArgValue::One),
    OwnedArg::short("--resume", 'r', ArgValue::Optional),
    OwnedArg::short("--continue", 'c', ArgValue::Nothing),
    OwnedArg::long("--fork-session", ArgValue::Nothing),
    OwnedArg::long("--permission-mode", ArgValue::One),
    OwnedArg::long("--dangerously-skip-permissions", ArgValue::Nothing),
    OwnedArg::long("--allow-dangerously-skip-permissions", ArgValue::Nothing),
    OwnedArg::long("--permission-prompts", ArgValue::One),
    OwnedArg::long("--permission-prompt-tool", ArgValue::One),
    OwnedArg::long("--setting-sources", ArgValue::One),
    OwnedArg::long("--settings", ArgValue::One),
    OwnedArg::long("--strict-mcp-config", ArgValue::Nothing),
    OwnedArg::long("--mcp-config", ArgValue::Many),
    OwnedArg::long("--append-system-prompt", ArgValue::One),
    OwnedArg::long("--append-system-prompt-file", ArgValue::One),
    OwnedArg::long("--system-prompt", ArgValue::One),
    OwnedArg::long("--system-prompt-file", ArgValue::One),
    OwnedArg::long("--disallowedTools", ArgValue::Many),
    OwnedArg::long("--disallowed-tools", ArgValue::Many),
    OwnedArg::long("--model", ArgValue::One),
    OwnedArg::long("--effort", ArgValue::One),
    OwnedArg::long("--json-schema", ArgValue::One),
    OwnedArg::long("--replay-user-messages", ArgValue::Nothing),
    OwnedArg::long("--include-partial-messages", ArgValue::Nothing),
    OwnedArg::long("--no-session-persistence", ArgValue::Nothing),
    OwnedArg::long("--bare", ArgValue::Nothing),
    OwnedArg::long("--safe-mode", ArgValue::Nothing),
    OwnedArg::long("--managed-settings", ArgValue::One),
    OwnedArg::long("--project-config-root", ArgValue::One),
    OwnedArg::long("--messaging-socket-path", ArgValue::One),
    OwnedArg::long("--chrome", ArgValue::Nothing),
    OwnedArg::long("--no-chrome", ArgValue::Nothing),
];

/// The owned flags a Pandra option sets.
pub(crate) const PANDRA_OPTIONS: &[PandraOption] = &[
    PandraOption {
        owned: "--model",
        sets: PandraSetting::Model,
    },
    PandraOption {
        owned: "--effort",
        sets: PandraSetting::Effort,
    },
    PandraOption {
        owned: "--dangerously-skip-permissions",
        sets: PandraSetting::SkipPermissions,
    },
];

/// The file in the home where Claude Code keeps its own state, such as which projects are trusted.
const CLAUDE_JSON: &str = ".claude.json";

/// The variable Claude Code reads an Anthropic API key from.
const API_KEY_VAR: &str = "ANTHROPIC_API_KEY";

/// How many of a key's last characters Claude Code records to remember that it was approved.
const APPROVED_KEY_CHARS: usize = 20;

/// The variable that turns background sessions off, beside the `disableAgentView` setting.
const DISABLE_AGENT_VIEW: &str = "CLAUDE_CODE_DISABLE_AGENT_VIEW";

/// The host settings file, `settings.json` in the host's configuration directory:
/// `$CLAUDE_CONFIG_DIR` as the host has it, or `~/.claude`.
pub(crate) fn host_settings_file(env: &EnvVars, home: &Path) -> HostFile {
    let dir = env::host_config_dir(env).map_or_else(|| home.join(".claude"), PathBuf::from);
    HostFile {
        id: HOST_SETTINGS,
        path: dir.join(SETTINGS_JSON),
        max_bytes: MAX_HOST_SETTINGS_BYTES,
    }
}

impl Adapter for ClaudeCode {
    fn kind(&self) -> HarnessKind {
        HarnessKind::ClaudeCode
    }

    fn releases(&self) -> Option<&dyn pandra_harness::managed::Releases> {
        Some(&crate::release::ClaudeReleases)
    }

    /// Claude Code loads the home's subagents, commands, and skills under `--setting-sources user`,
    /// and they can bring their own permission mode, pre-approved tools, or hooks.
    fn read_only_home_dirs(&self) -> &'static [&'static str] {
        &["agents", "commands", "skills"]
    }

    /// Claude Code downloads the account's skills into `skills/synced`, which it loads only with
    /// `account-skills`, and moves them to `skills/.trash`, which it never loads, once syncing is off.
    fn harness_home_entries(&self) -> &'static [&'static str] {
        &["skills/synced", "skills/.trash"]
    }

    fn program_name(&self) -> &'static str {
        "claude"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn hook_events(&self) -> &'static [HookEvent] {
        &HookEvent::ALL
    }

    /// `claude auth login`; the login it stores is the one runs reuse.
    fn sign_in(&self) -> SignIn {
        SignIn {
            args: &["auth", "login"],
            provider: SignInProvider::None,
            methods: &[
                SignInMethod {
                    label: "Claude subscription",
                    args: &[],
                },
                SignInMethod {
                    label: "Anthropic Console account (API usage billing)",
                    args: &["--console"],
                },
            ],
            description: "sign in to Claude Code",
            env: &[],
        }
    }

    fn pandra_options(&self) -> &'static [PandraOption] {
        PANDRA_OPTIONS
    }

    /// Claude Code expands `${NAME}` in the command, every argument, environment value, and
    /// header value of an MCP server, against its own environment.
    fn expands_dollar_brace(&self) -> bool {
        true
    }

    /// Claude Code records the system prompt of a conversation's first launch with the
    /// conversation, and `--resume` continues with it until the conversation compacts.
    fn resume_keeps_instructions(&self, _mode: InstructionsMode) -> bool {
        true
    }

    /// Claude Code's skill list names no skill's path, so its agents would load a preloaded skill
    /// again to find the files it refers to. The path is the skill's in the home, written from
    /// `$CLAUDE_CONFIG_DIR`, which every launch of the session sets to the home: the home's own
    /// path holds the session's ID, which would make the text differ for every session. The Read
    /// tool does not expand the variable, so a launch with [`LaunchInput::preloaded_skills`] gives
    /// its value in a line after the instructions.
    fn preloaded_skill_path(&self, skill: &SkillRef) -> Option<String> {
        Some(format!("${}/{}", env::CONFIG_DIR, home_skill_path(skill)))
    }

    fn client_cert_env(&self) -> Option<&'static str> {
        Some(CLIENT_CERT_VAR)
    }

    fn parse_version(&self, output: &[u8]) -> Result<HarnessVersion, VersionError> {
        HarnessVersion::from_output(output)
    }

    fn version_policy(&self) -> &VersionPolicy {
        &self.policy
    }

    /// Every supported version, 2.1.285 and later, has the same capabilities: headless runs, the
    /// TUI, and ACP; `auto` and `bypassPermissions`; no bypass as root unless `IS_SANDBOX=1`;
    /// prompts as text, because the codec marks them as composed by the client, which turns off
    /// slash commands; Anthropic as the only provider; and structured answers.
    fn capabilities(&self, _version: &HarnessVersion) -> Capabilities {
        Capabilities {
            bypass_as_root: RootRule::RefusedUnless {
                variable: "IS_SANDBOX",
                value: "1",
            },
            owned_args: OWNED_ARGS,
            providers: PROVIDERS,
            structured_answers: StructuredAnswers::Native,
            interactions: &[
                InteractionMode::Headless,
                InteractionMode::Tui,
                InteractionMode::Acp,
            ],
            other_providers: false,
        }
    }

    fn check_output_schema(&self, schema: &Value) -> Vec<String> {
        schema::unsupported_keywords(schema)
    }

    fn env_allowlist(&self) -> &'static [&'static str] {
        NAMESPACE_ALLOWLIST
    }

    fn guest_env(&self) -> &'static [&'static str] {
        GUEST_NAMES
    }

    fn rules(&self) -> HarnessRules {
        HarnessRules {
            kind: HarnessKind::ClaudeCode,
            reserved_env: RESERVED_NAMES,
            credential_methods: CREDENTIAL_METHODS,
            credential_removals: CREDENTIAL_REMOVALS,
            settings_reserved: SETTINGS_RESERVED,
            features: FEATURES,
            owned_args: OWNED_ARGS,
            provider_requires_model: false,
            default_model_keys: None,
            permission_modes: &PermissionMode::ALL,
            blank_headers_dropped: false,
            server_env_by_name: false,
            server_env_baseline: &[],
            server_env_whole: false,
            secret_headers_in_file: false,
            sse_servers: true,
            tilde_args_expanded: false,
            other_providers: false,
        }
    }

    fn host_env(&self) -> &'static [&'static str] {
        HOST_ENV
    }

    /// The host settings file, `settings.json` in the host's configuration directory:
    /// `$CLAUDE_CONFIG_DIR` as the host has it, or `~/.claude`.
    fn host_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile> {
        vec![host_settings_file(env, home)]
    }

    /// On Linux, the settings file, the global configuration files, and `.credentials.json`;
    /// none on macOS, where the keychain holds the key, or beside a login in `run_env`.
    fn stored_key_files(&self, env: &EnvVars, run_env: &EnvVars, home: &Path) -> Vec<HostFile> {
        console_key::stored_key_files(env, run_env, home)
    }

    /// The Console key, unless a login Claude Code takes first, a client certificate, a base URL
    /// in the settings, or a file past its bound stands in its way.
    fn stored_key(&self, input: &StoredKeyInput<'_>) -> StoredKeyLookup {
        console_key::stored_key(input)
    }

    /// The home's `.claude.json`, where `/login` in a TUI run keeps a Console key on Linux.
    fn session_login_file(&self, home: &Path) -> Option<HostFile> {
        console_key::session_login_file(home)
    }

    /// A Console key in the session's `.claude.json` while the user's global file holds none.
    fn session_only_login(
        &self,
        session: &[u8],
        user: &BTreeMap<&'static str, StoredFile>,
    ) -> bool {
        console_key::session_only_login(session, user)
    }

    /// The host's `.credentials.json` beside the settings, the login when no keychain holds it.
    fn guest_login_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile> {
        guest_login::guest_login_files(env, home)
    }

    /// The host's subscription through `CLAUDE_CODE_OAUTH_TOKEN`, unless its settings log Claude
    /// Code in with an `apiKeyHelper` or a variable of their `env`.
    fn guest_login(
        &self,
        input: &GuestLoginInput<'_>,
    ) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
        guest_login::guest_login(input)
    }

    /// Claude Code's `CLAUDE.md` and `rules/` in its configuration directory, and a
    /// repository's `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`, `.claude/rules/`, and
    /// the `AGENTS.md` and `.claude/AGENTS.md` Pandra also reads for it.
    fn instruction_files(&self, env: &EnvVars, home: &Path) -> InstructionFiles {
        let dir = env::host_config_dir(env).map_or_else(|| home.join(".claude"), PathBuf::from);
        InstructionFiles {
            home: HomeFiles {
                dir,
                files: FileSet::Each(&[
                    InstructionFile::File("CLAUDE.md"),
                    InstructionFile::Rules("rules"),
                ]),
            },
            repo: FileSet::Each(&[
                InstructionFile::File("CLAUDE.md"),
                InstructionFile::File(".claude/CLAUDE.md"),
                InstructionFile::File("CLAUDE.local.md"),
                InstructionFile::Rules(".claude/rules"),
                InstructionFile::File("AGENTS.md"),
                InstructionFile::File(".claude/AGENTS.md"),
            ]),
        }
    }

    /// `skills` in `$CLAUDE_CONFIG_DIR` as the command's own environment has it, or in
    /// `~/.claude`: the command runs outside a run, so a carried `PANDRA_HOST_CLAUDE_CONFIG_DIR`
    /// is not the directory this shell's Claude Code reads.
    fn user_skill_dir(&self, env: &EnvVars, home: &Path) -> PathBuf {
        env.get(env::CONFIG_DIR)
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join(".claude"), PathBuf::from)
            .join("skills")
    }

    /// The home's `skills`, where the agent finds its skills, and the generation, where their
    /// links lead.
    fn readable_dirs(&self) -> Vec<RoleRef> {
        vec![
            RoleRef::new(FileRole::Home, "skills"),
            RoleRef::new(FileRole::Generation, ""),
        ]
    }

    /// The generation holds `instructions.md`, when the run has instructions, and the prepared
    /// skills: those without a namespace under `skills/`, and each namespace as a plugin folder
    /// under `plugins/`. The home gets its `settings.json`, a link `skills/<name>` into the
    /// generation for each skill under `skills/`, and a link `skills/plugin_<namespace>` to each
    /// plugin folder, all where Claude Code finds user-level skills: it reads a folder there that
    /// has `.claude-plugin/plugin.json` as a plugin and presents the skills below it as `<plugin
    /// name>:<skill name>`. The run's hooks add their files and wrappers under `hooks/` and the
    /// home's link `pandra-hooks` to them. Nothing from the host goes into the home.
    fn prepare(&self, input: &PrepareInput<'_>) -> Result<Preparation, PrepareError> {
        let mut generation = input.skills.tree.clone();
        if let Some(instructions) = &input.instructions {
            insert_instructions(&mut generation, &instructions.text);
        }
        let skills = input
            .skills
            .names
            .iter()
            .map(|skill| generation_link(format!("skills/{skill}")));
        let settings = HomeEntry::File {
            path: SETTINGS_JSON.to_owned(),
            contents: home_settings(input),
            mode: HOME_SETTINGS_MODE,
        };
        let mut home: Vec<HomeEntry> = iter::once(settings)
            .chain(skills)
            .chain(plugin_links(input.package.manifest()))
            .collect();
        prepare_hooks(
            input.hooks,
            input.package,
            env::CONFIG_DIR,
            &mut generation,
            &mut home,
        );
        Ok(Preparation {
            settings: environment_identity(input),
            generation,
            home,
        })
    }

    /// Claude Code's model aliases, which need no run.
    fn models(&self, _home: &Path) -> ModelList {
        ModelList::Fixed(MODEL_ALIASES)
    }

    /// Launches a new conversation (`--session-id`) or resumes one (`--resume`), in headless mode
    /// or in the TUI. Settings come only from the home (`--setting-sources user`); the only MCP
    /// servers are those Pandra passes (`--strict-mcp-config`, unless the target lists
    /// `account-connectors`) in the run's `mcp.json` (`--mcp-config`); headless permission
    /// requests are denied without asking (`--permission-prompts none`), while the TUI asks the
    /// user; the tools that reach other sessions are removed; and Claude in Chrome is off unless the
    /// target lists `user-browser`, which turns it on with `--chrome`. A TUI launch takes the first
    /// prompt after `--`, turns background sessions off, gives Pandra's hooks in its settings
    /// file, and marks the project roots trusted in the home's `.claude.json`. The model and
    /// effort are passed as `--model` and `--effort`; the output schema goes to the codec, which
    /// sends it in the `initialize` request; and the user's harness arguments come last. Neither
    /// package text nor host settings reach the command line: the instructions are a file named
    /// by its role, and an imported `apiKeyHelper` goes into a settings file of the run's private
    /// directory, passed to `--settings` by path, as do, in `read-only`, the rules that let the
    /// agent read the directories of its skills (`Read(//<dir>/**)`), which `dontAsk` would
    /// otherwise refuse, and the run's hooks, each running its wrapper in the home.
    /// A run that preloads skills gets the value of `$CLAUDE_CONFIG_DIR` in a line appended after
    /// the instructions (`--append-system-prompt`), since the Read tool does not expand it. A
    /// launch in a guest turns nonessential traffic off.
    fn launch(&self, input: &LaunchInput<'_>) -> Result<Launch, LaunchError> {
        let (conversation, conversation_id) = match &input.conversation {
            ConversationStart::New { session } => {
                let id = session.as_uuid();
                (vec!["--session-id".to_owned(), id.clone()], id)
            }
            ConversationStart::Resume { native, .. } => {
                (vec![format!("--resume={native}")], native.clone())
            }
        };
        // A target's credential is the only one: no host login competes with it. A guest uses
        // the host's subscription through a placeholder and nothing else of the host's login.
        let login = input
            .host_files
            .get(HOST_SETTINGS)
            .filter(|_| input.credential.is_none() && input.place == LaunchPlace::Host)
            .map_or_default(|settings| HostLogin::from_settings(settings));

        let mode = match input.permission {
            PermissionMode::Auto => "auto",
            PermissionMode::Bypass => "bypassPermissions",
            PermissionMode::ReadOnly => "dontAsk",
        };
        let tui = input.interaction == InteractionMode::Tui;
        let mut args = leading_args(&conversation, mode, input.features, input.interaction);
        let mut files = Vec::new();
        let mut env = env::launch_env(input.env, &login, input.features);
        if tui {
            env.push((DISABLE_AGENT_VIEW.into(), LaunchArg::text("1")));
        }
        if input.place == LaunchPlace::Guest {
            env.push((DISABLE_NONESSENTIAL_TRAFFIC.into(), LaunchArg::text("1")));
        }
        if input.features.iter().any(|f| f == USER_BROWSER) {
            args.push(LaunchArg::text("--chrome"));
        }
        if let Some(mcp) = mcp_launch(input) {
            args.extend(mcp.args);
            files.push(mcp.file);
            env.extend(mcp.env);
        }
        let denied = denied_tools(input.permission, input.features);
        if !denied.is_empty() {
            args.extend([
                LaunchArg::text("--disallowedTools"),
                LaunchArg::text(&denied),
            ]);
        }
        if let Some(model) = input.model {
            args.push(LaunchArg::text(&format!("--model={model}")));
        }
        if let Some(effort) = input.effort {
            args.extend([
                LaunchArg::text("--effort"),
                LaunchArg::text(effort.as_str()),
            ]);
        }
        if let Some(mode) = input.instructions {
            args.extend(instructions_args(mode));
            if input.preloaded_skills {
                args.extend(preload_home_args());
            }
        }
        if let Some(file) = settings_file(
            &login,
            input.interaction,
            input.permission,
            input.readable_dirs,
            &delivered_hooks(input.hooks, env::CONFIG_DIR),
        ) {
            files.push(file);
            args.push(LaunchArg::text("--settings"));
            args.push(LaunchArg::path(FileRole::Run, SETTINGS_JSON));
        }
        args.extend(input.harness_args.iter().cloned().map(LaunchArg::Text));
        // After `--`, so it is the prompt whatever it holds; a leading `/` is refused before.
        if let Some(prompt) = input.prompt.filter(|_| tui) {
            args.extend([LaunchArg::text("--"), LaunchArg::text(prompt)]);
        }
        let description = LaunchDescription {
            args,
            env,
            files,
            cwd: FileRole::Workspace,
            home_updates: tui
                .then(|| trust_update(input.project_roots))
                .into_iter()
                .collect(),
            sign_in: None,
            credential_variable: None,
        };
        if tui {
            return Ok(Launch::terminal(description));
        }
        Ok(Launch::Driven {
            description,
            codec: Box::new(ClaudeCodec::new(CodecConfig {
                session_uuid: conversation_id,
                effort: input.effort,
                schema: input.output_schema.cloned(),
                restored_cost: input.restored_cost,
            })),
        })
    }

    /// In the TUI, the approval of the `ANTHROPIC_API_KEY` in `env`, which Claude Code records in
    /// `.claude.json` by the last 20 characters of the trimmed key and asks for once per home
    /// otherwise, with
    /// "No" as its default answer; headless runs use the key without asking.
    fn credential_approval(
        &self,
        interaction: InteractionMode,
        env: &[(OsString, OsString)],
    ) -> Option<HomeUpdate> {
        if interaction != InteractionMode::Tui {
            return None;
        }
        let key = env
            .iter()
            .rev()
            .find(|(name, _)| name == API_KEY_VAR)
            .and_then(|(_, value)| value.to_str())
            .map(str::trim)
            .filter(|key| !key.is_empty())?;
        let suffix: String = {
            let tail: Vec<char> = key.chars().rev().take(APPROVED_KEY_CHARS).collect();
            tail.into_iter().rev().collect()
        };
        Some(HomeUpdate::JsonKeys {
            path: CLAUDE_JSON.to_owned(),
            keys: vec![JsonKey {
                pointer: vec!["customApiKeyResponses".to_owned(), "approved".to_owned()],
                value: json!([suffix]),
            }],
        })
    }

    /// A first prompt whose first non-blank character is `/`, which the TUI runs as a slash
    /// command, or `!`, which it runs in the shell (bash mode). A byte order mark counts as blank,
    /// as Claude Code trims it before it looks for a command.
    fn terminal_command(&self, prompt: &str) -> Option<String> {
        let word = prompt
            .split(|c: char| c.is_whitespace() || c == '\u{feff}')
            .find(|word| !word.is_empty())?;
        word.starts_with(['/', '!']).then(|| word.to_owned())
    }

    /// `projects/pandra/<uuid>.jsonl` in the home, where `CLAUDE_CODE_PROJECT_DIR_NAME` puts the
    /// transcript of the conversation `native`; `None` for an ID with anything but hexadecimal
    /// digits and hyphens, which Claude Code's UUIDs never have, so an ID never leaves the
    /// directory.
    fn conversation_file(&self, native: &str) -> Option<RoleRef> {
        let uuid_form = !native.is_empty()
            && native
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
        uuid_form.then(|| RoleRef {
            role: FileRole::Home,
            path: format!("projects/{PROJECT_DIR_NAME}/{native}.jsonl"),
        })
    }

    /// Claude Code's Skill tool names the skill it loads, so no read of a `SKILL.md` is one.
    fn record_entries(
        &self,
        line: &[u8],
        _skill_dirs: &SkillDirs,
    ) -> Result<Vec<RecordEntry>, Unreadable> {
        crate::record::entries(line)
    }

    /// Claude Code restores the `totalCostUSD` of the conversation's last valid `cost-state` line.
    fn restored_cost(&self) -> Option<RestoredCost> {
        Some(crate::cost_state::restored_cost)
    }
}

/// The flag that passes the run's instructions as `mode` says, and their file.
fn instructions_args(mode: InstructionsMode) -> [LaunchArg; 2] {
    let flag = match mode {
        InstructionsMode::Append => "--append-system-prompt-file",
        InstructionsMode::Replace => "--system-prompt-file",
    };
    [
        LaunchArg::text(flag),
        LaunchArg::path(FileRole::Generation, INSTRUCTIONS_MD),
    ]
}

/// The flag and the line that give the value of `$CLAUDE_CONFIG_DIR`, the session's home, which
/// the paths of the preloaded skills' blocks start with and which the Read tool does not expand.
fn preload_home_args() -> [LaunchArg; 2] {
    [
        LaunchArg::text("--append-system-prompt"),
        LaunchArg::Prefixed {
            prefix: format!("In this session, ${} is ", env::CONFIG_DIR).into(),
            path: RoleRef::new(FileRole::Home, ""),
        },
    ]
}

/// The file `--settings` names, when the launch needs one: the host login's `apiKeyHelper`, in
/// `read-only` the rules that let the agent read `readable_dirs`, for a TUI Pandra's hooks
/// with background sessions off, and the package's `hooks`. It goes in the run's private directory:
/// not in the home, which holds only what Pandra generates and what a headless run of the same
/// home must not see, and not on the command line, which other users can read.
fn settings_file(
    login: &HostLogin,
    interaction: InteractionMode,
    permission: PermissionMode,
    readable_dirs: &[PathBuf],
    hooks: &[DeliveredHook],
) -> Option<LaunchFile> {
    let mut settings = Map::new();
    if let Some(helper) = &login.api_key_helper {
        settings.insert("apiKeyHelper".to_owned(), json!(helper));
    }
    if permission == PermissionMode::ReadOnly {
        let rules = read_rules(readable_dirs);
        if !rules.is_empty() {
            settings.insert("permissions".to_owned(), json!({ "allow": rules }));
        }
    }
    if interaction == InteractionMode::Tui {
        settings = tui_settings(settings, permission);
    }
    add_package_hooks(&mut settings, hooks);
    if settings.is_empty() {
        return None;
    }
    Some(LaunchFile {
        path: SETTINGS_JSON.to_owned(),
        contents: Value::Object(settings).to_string().into_bytes(),
        mode: RUN_SETTINGS_MODE,
    })
}

/// The flags of Claude Code's stream JSON mode.
const STREAM: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
];

/// The arguments every launch starts with, up to `--strict-mcp-config`, which a target listing
/// `account-connectors` among its `features` leaves out: Claude Code then loads the user's
/// claude.ai connectors beside the agent's servers. A TUI launch has none of the stream JSON mode
/// flags, and asks the user for permissions in the TUI.
fn leading_args(
    conversation: &[String],
    mode: &str,
    features: &[String],
    interaction: InteractionMode,
) -> Vec<LaunchArg> {
    let account_connectors = features.iter().any(|f| f == ACCOUNT_CONNECTORS);
    // Only an ACP client can answer a permission request; a headless run asks nobody.
    let (stream, prompts): (&[&str], &[&str]) = match interaction {
        InteractionMode::Tui => (&[], &[]),
        InteractionMode::Headless => (STREAM, &["--permission-prompts", "none"]),
        InteractionMode::Acp => (STREAM, &["--permission-prompt-tool", "stdio"]),
    };
    stream
        .iter()
        .copied()
        .chain(conversation.iter().map(String::as_str))
        .chain(["--permission-mode", mode])
        .chain(prompts.iter().copied())
        .chain(["--setting-sources", "user"])
        .chain((!account_connectors).then_some("--strict-mcp-config"))
        .map(LaunchArg::text)
        .collect()
}

/// The keys a TUI launch sets in the home's `.claude.json`: onboarding done, and the project roots
/// trusted, so the TUI asks no question before Pandra's hooks can run. Claude Code keys a
/// workspace's trust on its Git repository's root, and a linked worktree's on the main checkout's;
/// outside a repository the root is the workspace itself.
fn trust_update(project_roots: &[PathBuf]) -> HomeUpdate {
    let mut keys = vec![JsonKey {
        pointer: vec!["hasCompletedOnboarding".to_owned()],
        value: json!(true),
    }];
    keys.extend(project_roots.iter().map(|root| JsonKey {
        pointer: vec![
            "projects".to_owned(),
            root.to_string_lossy().into_owned(),
            "hasTrustDialogAccepted".to_owned(),
        ],
        value: json!(true),
    }));
    HomeUpdate::JsonKeys {
        path: CLAUDE_JSON.to_owned(),
        keys,
    }
}

/// What a run with MCP servers adds to its launch.
struct McpLaunch {
    /// `--mcp-config` and the file's path.
    args: [LaunchArg; 2],
    /// `mcp.json`.
    file: LaunchFile,
    /// The allowlist switch when a server is a stdio server, and the wait.
    env: Vec<(OsString, LaunchArg)>,
}

/// The `mcp.json` of `input`'s servers, the arguments that pass it, and the variables that come
/// with it; `None` for a run without servers, whose launch stays as it was.
fn mcp_launch(input: &LaunchInput<'_>) -> Option<McpLaunch> {
    if input.mcp.is_empty() {
        return None;
    }
    let mcp = mcp_json::render(input.mcp, input.mcp_passthrough);
    let mut contents = serde_json::to_vec_pretty(&mcp.document).expect("a JSON value serializes");
    contents.push(b'\n');
    let mut env = Vec::new();
    if mcp.has_stdio {
        env.push((MCP_ALLOWLIST_ENV.into(), LaunchArg::text("1")));
    }
    let millis = input.mcp_wait.as_millis().to_string();
    env.push((MCP_TIMEOUT.into(), LaunchArg::Text(millis.into())));
    Some(McpLaunch {
        args: [
            LaunchArg::text("--mcp-config"),
            LaunchArg::path(FileRole::Run, MCP_JSON),
        ],
        file: LaunchFile {
            path: MCP_JSON.to_owned(),
            contents,
            mode: MCP_JSON_MODE,
        },
        env,
    })
}

/// The home's `settings.json`, in canonical JSON: the configured settings with Pandra's keys set
/// over them. Auto memory is off, so one run's memory does not shape the next; transcript cleanup
/// is at its maximum, so Pandra decides retention; and skills synchronized from the user's
/// claude.ai account are off, because they reach outside the run, unless the target lists
/// `account-skills`.
fn home_settings(input: &PrepareInput<'_>) -> Vec<u8> {
    let mut settings: Map<String, Value> = input.harness_settings.clone().into_iter().collect();
    let sync_skills = input.features.iter().any(|f| f == ACCOUNT_SKILLS);
    settings.insert("autoMemoryEnabled".to_owned(), json!(false));
    settings.insert("cleanupPeriodDays".to_owned(), json!(CLEANUP_PERIOD_DAYS));
    settings.insert("syncClaudeAiSkills".to_owned(), json!(sync_skills));
    serde_json::to_vec(&settings).expect("a JSON object serializes")
}
