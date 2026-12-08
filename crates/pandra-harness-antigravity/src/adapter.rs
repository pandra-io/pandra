//! The Antigravity CLI adapter: what `agy` can do, how a package becomes its files, and how a
//! target's credential reaches it.

use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, Capabilities, EffortQuery, FileRole, FileSet, GuestLogin, GuestLoginInput,
    GuestLoginUnsupported, HarnessVersion, HomeEntry, HomeFiles, HostFile, InstructionFile,
    InstructionFiles, ItemKind, ItemSource, Launch, LaunchError, LaunchInput, LiteralPrompts,
    PandraOption, PersonalFolder, Preparation, PrepareError, PrepareInput, RecordEntry, RoleRef,
    RootRule, SignIn, SignInMethod, SignInProvider, SkillDirs, StructuredAnswers, Unreadable,
    VersionPolicy, WorkspaceCustomizations,
};
use pandra_package::{HookEvent, SkillRef};
use pandra_protocol::{HarnessKind, HarnessRules, InstructionsMode, InteractionMode};
use serde_json::Value;

use crate::effort;
use crate::launch;
use crate::prepare;
use crate::rules::{
    CREDENTIAL_METHODS, CREDENTIAL_REMOVALS, NAMESPACE_ALLOWLIST, OWNED_ARGS, PERMISSION_MODES,
    PROVIDERS, SETTINGS_RESERVED,
};

/// The folder below `.gemini` where `agy` keeps a folder for each conversation.
const TRANSCRIPTS: &str = "antigravity-cli/brain";

/// The oldest `agy` version the adapter supports.
const LOWER_BOUND: (u64, u64, u64) = (1, 5, 24);

/// The IDs of the host files in [`LaunchInput::host_files`]: `agy`'s settings, whose login
/// settings a run imports, and its login file, which a run links to.
pub(crate) const HOST_SETTINGS: &str = "settings";
pub(crate) const HOST_TOKEN: &str = "token";

/// The user's `agy` folder, and its settings and login files below it.
const GEMINI_DIR: &str = ".gemini";
const HOST_SETTINGS_FILE: &str = "antigravity-cli/settings.json";
pub(crate) const TOKEN_FILE: &str = "antigravity-cli/antigravity-oauth-token";

/// The most bytes of the host's `settings.json` the adapter takes; `agy`'s own is a few hundred.
const MAX_HOST_SETTINGS_BYTES: u64 = 64 * 1024;

/// A rules folder of `dir`, whose files `agy` reads when their front matter sets `trigger:
/// always_on`.
const fn rules(dir: &'static str) -> InstructionFile {
    InstructionFile::Triggered {
        dir,
        key: "trigger",
        value: "always_on",
    }
}

/// The user's instruction files, relative to `~/.gemini`.
const HOME_INSTRUCTIONS: &[InstructionFile] = &[
    InstructionFile::File("AGENTS.md"),
    InstructionFile::File("GEMINI.md"),
    InstructionFile::File("config/AGENTS.md"),
    InstructionFile::File("config/GEMINI.md"),
    rules("config/rules"),
];

/// A repository's instruction files, relative to each of its directories.
const REPO_INSTRUCTIONS: &[InstructionFile] = &[
    rules(".agents/rules"),
    rules(".agent/rules"),
    rules("_agents/rules"),
    rules("_agent/rules"),
];

/// What begins and what follows the label of `agy`'s include form, `@[label](path)`, which `agy`
/// replaces with the file `path` names.
const INCLUDE_FORM: (&[u8], &[u8]) = (b"@[", b"](");

/// What `agy` loads from each directory of a workspace and each `--add-dir` directory on its own
/// (`agy` 1.5.24's `agy-customizations` documentation).
pub(crate) const WORKSPACE: WorkspaceCustomizations = WorkspaceCustomizations {
    folders: &[".agents", ".agent", "_agents", "_agent"],
    skills: ItemSource {
        folder: "skills",
        manifest: "skills.json",
        kind: ItemKind::Folder {
            markers: &["SKILL.md"],
        },
    },
    rules: ItemSource {
        folder: "rules",
        manifest: "rules.json",
        kind: ItemKind::Markdown,
    },
    agents: ItemSource {
        folder: "agents",
        manifest: "agents.json",
        kind: ItemKind::Markdown,
    },
    plugins: ItemSource {
        folder: "plugins",
        manifest: "plugins.json",
        kind: ItemKind::Folder {
            markers: &[".antigravity-plugin", ".claude-plugin"],
        },
    },
    hooks: "hooks.json",
    mcp: "mcp_config.json",
    personal: Some(PersonalFolder {
        file: ".gemini/config.json",
        key: "personal_customization_dir",
        user_var: "USER",
    }),
    own_prefix: Some(prepare::RULE_PREFIX),
    own_plugin: Some(prepare::OWN_PLUGIN),
    add_dir_options: &["--add-dir"],
};

/// Antigravity CLI, whose program is `agy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Antigravity {
    policy: VersionPolicy,
}

impl Antigravity {
    /// Makes the adapter.
    pub fn new() -> Self {
        let (major, minor, patch) = LOWER_BOUND;
        Self {
            policy: VersionPolicy::from_lower_bound(major, minor, patch),
        }
    }
}

impl Default for Antigravity {
    fn default() -> Self {
        Self::new()
    }
}

impl Adapter for Antigravity {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }

    fn releases(&self) -> Option<&dyn pandra_harness::managed::Releases> {
        Some(&crate::release::ANTIGRAVITY_RELEASES)
    }

    fn program_name(&self) -> &'static str {
        "agy"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity CLI"
    }

    /// The adapter delivers no hook event to `agy`.
    fn hook_events(&self) -> &'static [HookEvent] {
        &[]
    }

    /// `agy` has no sign-in command: it signs in to Google on its own screen when it starts without
    /// a login, and keeps the login where runs reuse it.
    fn sign_in(&self) -> SignIn {
        SignIn {
            args: &[],
            provider: SignInProvider::None,
            methods: &[SignInMethod {
                label: "Google account",
                args: &[],
            }],
            description: "start agy and sign in",
            env: &[(launch::NO_AUTO_UPDATE, "true")],
        }
    }

    fn pandra_options(&self) -> &'static [PandraOption] {
        &[]
    }

    /// `agy` expands no `${NAME}` in the MCP servers it is given.
    fn expands_dollar_brace(&self) -> bool {
        false
    }

    fn resume_keeps_instructions(&self, _mode: InstructionsMode) -> bool {
        false
    }

    /// `agy` has no flag or file that replaces its built-in instructions, and Pandra writes no
    /// custom agent in their place.
    fn replaces_instructions(&self) -> bool {
        false
    }

    fn auto_mode_needs(&self) -> Option<&'static str> {
        Some(
            "auto mode needs a personal Google account, Linux or macOS, agy's terminal sandbox, \
             and a location where Google offers it",
        )
    }

    fn client_cert_env(&self) -> Option<&'static str> {
        None
    }

    fn version_policy(&self) -> &VersionPolicy {
        &self.policy
    }

    /// Headless, ACP, and TUI runs, the Gemini provider for a target credential, and structured
    /// answers through Pandra's answer tool.
    fn capabilities(&self, _version: &HarnessVersion) -> Capabilities {
        Capabilities {
            bypass_as_root: RootRule::Allowed,
            owned_args: OWNED_ARGS,
            providers: PROVIDERS,
            structured_answers: StructuredAnswers::AnswerTool,
            interactions: &[
                InteractionMode::Headless,
                InteractionMode::Acp,
                InteractionMode::Tui,
            ],
            other_providers: false,
        }
    }

    /// None: the answer tool and the run check an answer against the whole schema.
    fn check_output_schema(&self, _schema: &Value) -> Vec<String> {
        Vec::new()
    }

    fn env_allowlist(&self) -> &'static [&'static str] {
        NAMESPACE_ALLOWLIST
    }

    fn literal_prompts(&self) -> LiteralPrompts {
        LiteralPrompts::RefuseLeadingSlash
    }

    fn rules(&self) -> HarnessRules {
        HarnessRules {
            kind: HarnessKind::Antigravity,
            reserved_env: &[launch::NO_AUTO_UPDATE],
            credential_methods: CREDENTIAL_METHODS,
            credential_removals: CREDENTIAL_REMOVALS,
            settings_reserved: SETTINGS_RESERVED,
            features: &[],
            owned_args: OWNED_ARGS,
            provider_requires_model: false,
            default_model_keys: None,
            permission_modes: PERMISSION_MODES,
            blank_headers_dropped: false,
            server_env_by_name: false,
            server_env_baseline: &[],
            server_env_whole: true,
            secret_headers_in_file: true,
            sse_servers: false,
            tilde_args_expanded: false,
            other_providers: false,
        }
    }

    fn host_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// `agy`'s `settings.json` in `~/.gemini/antigravity-cli`, and its login file there, of
    /// which only whether it exists matters: a run links to it and never reads it.
    fn host_files(&self, _env: &EnvVars, home: &Path) -> Vec<HostFile> {
        let dir = home.join(GEMINI_DIR);
        vec![
            HostFile {
                id: HOST_SETTINGS,
                path: dir.join(HOST_SETTINGS_FILE),
                max_bytes: MAX_HOST_SETTINGS_BYTES,
            },
            HostFile {
                id: HOST_TOKEN,
                path: dir.join(TOKEN_FILE),
                max_bytes: 0,
            },
        ]
    }

    /// `agy` reads the `AGENTS.md` and `GEMINI.md` of `~/.gemini` and of `~/.gemini/config`, then
    /// the rules of `~/.gemini/config/rules/`, and in each directory of a repository the rules of
    /// its `.agents`, `.agent`, `_agents`, and `_agent` folders. Of a rules folder it reads the
    /// `.md` files whose front matter sets `trigger: always_on` in every turn, in byte order of
    /// their names, and none of its subfolders (`agy` 1.5.24).
    fn instruction_files(&self, _env: &EnvVars, home: &Path) -> InstructionFiles {
        InstructionFiles {
            home: HomeFiles {
                dir: home.join(GEMINI_DIR),
                files: FileSet::Each(HOME_INSTRUCTIONS),
            },
            repo: FileSet::Each(REPO_INSTRUCTIONS),
        }
    }

    /// `agy` shows a plugin's skill as `<namespace>:<name>`, and Pandra gives the skills without
    /// a namespace in its own plugin, `pandra`.
    fn shown_skill(&self, skill: &SkillRef) -> String {
        let plugin = skill
            .namespace
            .as_ref()
            .map_or(prepare::OWN_PLUGIN, |namespace| {
                WORKSPACE.plugin_of(namespace.as_str())
            });
        format!("{plugin}:{}", skill.name)
    }

    fn home_skill_dir(&self) -> Option<&'static str> {
        Some(".agents/skills")
    }

    /// `agy` writes a folder there for each MCP server that lists its tools, empty for a server
    /// with no tools, with a file per tool, and nothing for a server that failed (`agy` 1.5.24).
    fn server_status_dir(&self) -> Option<&'static str> {
        Some(".gemini/antigravity-cli/mcp")
    }

    /// `agy` reads the user's skills from `~/.agents/skills`.
    fn user_skill_dir(&self, _env: &EnvVars, home: &Path) -> PathBuf {
        home.join(".agents/skills")
    }

    fn skill_dirs(&self) -> Vec<RoleRef> {
        crate::tools::SKILL_DIRS.to_vec()
    }

    fn prepare(&self, input: &PrepareInput<'_>) -> Result<Preparation, PrepareError> {
        prepare::prepare(input)
    }

    /// A TUI run gives its instructions as rule files, in which `agy` replaces each
    /// `@[label](path)` with the file `path` names, resolved from the rule file's folder, also
    /// after a backslash and inside a code fence; the check finds `@[` followed later by `](`,
    /// which every such form holds. Headless and ACP runs append the text, which `agy` does not
    /// expand.
    fn undeliverable_instructions(
        &self,
        text: &[u8],
        interaction: InteractionMode,
    ) -> Option<&'static str> {
        let (open, close) = INCLUDE_FORM;
        let opened = text.windows(open.len()).position(|window| window == open)?;
        let holds = text[opened + open.len()..]
            .windows(close.len())
            .any(|window| window == close);
        (holds && interaction == InteractionMode::Tui)
            .then_some("agy would replace each @[label](path) in it with the file the path names")
    }

    fn workspace_customizations(&self) -> WorkspaceCustomizations {
        WORKSPACE
    }

    fn launch(&self, input: &LaunchInput<'_>) -> Result<Launch, LaunchError> {
        launch::launch(input)
    }

    /// `agy -p /effort --output-format json`, before a TUI launch only, since a headless or ACP
    /// run reads the levels from the session.
    fn effort_query(
        &self,
        query_home: &Path,
        home: &[HomeEntry],
        user_home: &Path,
        model: Option<&str>,
        interaction: InteractionMode,
    ) -> Option<EffortQuery> {
        effort::query(query_home, home, user_home, model, interaction)
    }

    /// `agy` chooses the conversation's ID, so a launch knows no file before `agy` names it.
    fn conversation_file(&self, _native: &str) -> Option<RoleRef> {
        None
    }

    /// `.gemini/antigravity-cli/brain/<native>/.system_generated/logs/transcript_full.jsonl` in
    /// the home; `None` for an ID other than `agy`'s 36 characters of hexadecimal digits and `-`,
    /// so the ID `agy` reported is one path segment.
    fn named_conversation_file(&self, native: &str) -> Option<RoleRef> {
        let agy_id = native.len() == 36
            && native
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
        agy_id.then(|| {
            RoleRef::new(
                FileRole::Home,
                &format!(
                    ".gemini/{TRANSCRIPTS}/{native}/.system_generated/logs/transcript_full.jsonl"
                ),
            )
        })
    }

    fn record_entries(
        &self,
        line: &[u8],
        skill_dirs: &SkillDirs,
    ) -> Result<Vec<RecordEntry>, Unreadable> {
        crate::record::entries(line, skill_dirs)
    }

    /// `agy`'s Google sign-in has no form a placeholder can stand for, so a VM run needs a target
    /// credential, whatever the host holds.
    fn guest_login(
        &self,
        _input: &GuestLoginInput<'_>,
    ) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
        Err(GuestLoginUnsupported {
            reason: "Pandra cannot pass a Google sign-in to a guest",
        })
    }
}
