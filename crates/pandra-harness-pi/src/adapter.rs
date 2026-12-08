//! The Pi adapter: what Pi can do, how a package becomes its files, and how a run of `pi` in RPC
//! mode starts, isolated from the user's and the project's Pi configuration but with the user's
//! login.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, Capabilities, FileRole, FileSet, GuestLogin, GuestLoginInput, GuestLoginUnsupported,
    HarnessVersion, HomeFiles, HostFile, InstructionFiles, Launch, LaunchError, LaunchInput,
    LiteralPrompts, PandraOption, Preparation, PrepareError, PrepareInput, RecordEntry, RoleRef,
    RootRule, SignIn, SignInMethod, SignInProvider, SkillDirs, StructuredAnswers, Unreadable,
    VersionPolicy, non_empty_host_value,
};
use pandra_package::{HookEvent, SkillRef};
use pandra_protocol::{
    DefaultModel, DefaultOrigin, HarnessKind, HarnessRules, InstructionsMode, InteractionMode,
};
use serde_json::Value;

use crate::codec;
use crate::rules::{
    AGENT_DIR, CREDENTIAL_METHODS, CREDENTIAL_REMOVALS, FEATURES, GUEST_NAMES, HOST_ENV,
    NAMESPACE_ALLOWLIST, OWNED_ARGS, PANDRA_OPTIONS, PERMISSION_MODES, PROVIDERS, RESERVED_NAMES,
    SUBSCRIPTION_TOKEN,
};
use crate::{guest_login, launch};

/// The oldest Pi version the adapter supports: the first with `pi auth login`.
const LOWER_BOUND: (u64, u64, u64) = (1, 5, 1);

/// The IDs of the host files in [`LaunchInput::host_files`]: Pi's settings, whose default
/// provider and model a run may use, and its login and model files, which a run links to.
pub(crate) const HOST_SETTINGS: &str = "settings";
pub(crate) const HOST_AUTH: &str = "auth";
pub(crate) const HOST_MODELS: &str = "models";

/// The most bytes of the host's `settings.json` the adapter takes; Pi's own settings files are a
/// few kilobytes.
const MAX_HOST_SETTINGS_BYTES: u64 = 64 * 1024;

/// The files of Pi's agent directory the adapter reads or links to.
pub(crate) const SETTINGS_JSON: &str = "settings.json";
pub(crate) const AUTH_JSON: &str = "auth.json";
pub(crate) const MODELS_JSON: &str = "models.json";

/// Pi's settings keys of its default provider and model.
const DEFAULT_MODEL_KEYS: (&str, &str) = ("defaultProvider", "defaultModel");

/// The host's `settings.json` as a JSON object, when it is one.
pub(crate) fn host_settings(
    host_files: &BTreeMap<&'static str, Vec<u8>>,
) -> Option<BTreeMap<String, Value>> {
    serde_json::from_slice(without_bom(host_files.get(HOST_SETTINGS)?)).ok()
}

/// `bytes` without a leading byte order mark, which Pi drops before it parses its settings,
/// logins, and models (`stripBom`).
pub(crate) fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes)
}

/// The directory of the home that holds the session files.
pub(crate) const SESSIONS: &str = "sessions";

/// Pi, launched as `pi --mode rpc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pi {
    policy: VersionPolicy,
}

impl Pi {
    /// Makes the adapter.
    pub fn new() -> Self {
        let (major, minor, patch) = LOWER_BOUND;
        Self {
            policy: VersionPolicy::from_lower_bound(major, minor, patch),
        }
    }
}

impl Default for Pi {
    fn default() -> Self {
        Self::new()
    }
}

/// Pi's agent directory on the host: `PI_CODING_AGENT_DIR` as the host has it, with a leading `~`
/// replaced by `home` as Pi does, or `~/.pi/agent`.
pub(crate) fn host_agent_dir(env: &EnvVars, home: &Path) -> PathBuf {
    // Pi treats an empty value as unset (`config.ts`'s `getAgentDir`).
    let Some(dir) = non_empty_host_value(env, AGENT_DIR) else {
        return home.join(".pi").join("agent");
    };
    let dir = Path::new(dir);
    match dir.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => dir.to_path_buf(),
    }
}

impl Adapter for Pi {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Pi
    }

    fn releases(&self) -> Option<&dyn pandra_harness::managed::Releases> {
        Some(&crate::release::PI_RELEASES)
    }

    /// Pi loads the extensions in the home's `extensions/`, which run code and can replace a tool
    /// that `read-only` allows.
    fn read_only_home_dirs(&self) -> &'static [&'static str] {
        &["extensions"]
    }

    fn program_name(&self) -> &'static str {
        "pi"
    }

    fn display_name(&self) -> &'static str {
        "Pi"
    }

    fn hook_events(&self) -> &'static [HookEvent] {
        &HookEvent::ALL
    }

    /// `pi auth login PROVIDER`; the logins it stores in `auth.json` are the ones runs reuse.
    fn sign_in(&self) -> SignIn {
        SignIn {
            args: &["auth", "login"],
            provider: SignInProvider::Required,
            methods: &[
                SignInMethod {
                    label: "account",
                    args: &[],
                },
                SignInMethod {
                    label: "API key",
                    args: &["--api-key"],
                },
            ],
            description: "sign in to the model's provider in Pi",
            env: &[],
        }
    }

    fn pandra_options(&self) -> &'static [PandraOption] {
        PANDRA_OPTIONS
    }

    /// The adapter writes every MCP value with Pi's escapes, so a `${` reaches the server as
    /// written.
    fn expands_dollar_brace(&self) -> bool {
        false
    }

    fn resume_keeps_instructions(&self, _mode: InstructionsMode) -> bool {
        false
    }

    /// Pi shows every skill by its bare name.
    fn shown_skill(&self, skill: &SkillRef) -> String {
        skill.name.to_string()
    }

    /// Pi reads no variable that names a client certificate.
    fn client_cert_env(&self) -> Option<&'static str> {
        None
    }

    fn credential_placeholder_prefix(&self, variable: &str) -> &'static str {
        let (token, prefix) = SUBSCRIPTION_TOKEN;
        if variable == token { prefix } else { "" }
    }

    fn version_policy(&self) -> &VersionPolicy {
        &self.policy
    }

    /// Every supported version has the same capabilities: Pi has no permission system, so
    /// `bypass`, as root too, and `read-only` with only the tools that read; a prompt whose first
    /// word names one of Pi's commands would run it; the providers a target credential binds for,
    /// and any other with a host login; structured answers through Pandra's answer tool; headless
    /// and ACP runs over RPC, and the TUI with Pandra's extension.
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
            other_providers: true,
        }
    }

    /// None: the answer tool and the run check an answer against the whole schema.
    fn check_output_schema(&self, _schema: &Value) -> Vec<String> {
        Vec::new()
    }

    fn env_allowlist(&self) -> &'static [&'static str] {
        NAMESPACE_ALLOWLIST
    }

    fn guest_env(&self) -> &'static [&'static str] {
        GUEST_NAMES
    }

    fn literal_prompts(&self) -> LiteralPrompts {
        LiteralPrompts::RefuseListedCommands
    }

    fn rules(&self) -> HarnessRules {
        HarnessRules {
            kind: HarnessKind::Pi,
            reserved_env: RESERVED_NAMES,
            credential_methods: CREDENTIAL_METHODS,
            credential_removals: CREDENTIAL_REMOVALS,
            settings_reserved: &[],
            features: FEATURES,
            owned_args: OWNED_ARGS,
            provider_requires_model: true,
            default_model_keys: Some(DEFAULT_MODEL_KEYS),
            permission_modes: PERMISSION_MODES,
            blank_headers_dropped: false,
            server_env_by_name: false,
            server_env_baseline: &[],
            server_env_whole: true,
            secret_headers_in_file: false,
            sse_servers: false,
            tilde_args_expanded: true,
            other_providers: true,
        }
    }

    fn host_env(&self) -> &'static [&'static str] {
        HOST_ENV
    }

    /// Pi's `defaultProvider` and `defaultModel` as one pair from one source: the configuration's
    /// `[harnesses.pi.settings]` when it sets either key, else the host's `settings.json`; a
    /// source with only one of the two gives none.
    fn default_model(
        &self,
        harness_settings: &BTreeMap<String, Value>,
        env: &EnvVars,
        home: &Path,
        host_files: &BTreeMap<&'static str, Vec<u8>>,
    ) -> Option<DefaultModel> {
        let (provider_key, model_key) = DEFAULT_MODEL_KEYS;
        let configured =
            harness_settings.contains_key(provider_key) || harness_settings.contains_key(model_key);
        let (settings, origin) = if configured {
            (harness_settings.clone(), DefaultOrigin::Configuration)
        } else {
            let settings = host_settings(host_files)?;
            let path = host_agent_dir(env, home).join(SETTINGS_JSON);
            (settings, DefaultOrigin::HostSettings(path))
        };
        let text = |key: &str| settings.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(DefaultModel {
            kind: HarnessKind::Pi,
            provider: text(provider_key)?,
            model: text(model_key)?,
            origin,
        })
    }

    /// Pi's `settings.json` in the host's agent directory, and its `auth.json` and `models.json`,
    /// of which only whether they exist matters: a run links to them.
    fn host_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile> {
        let dir = host_agent_dir(env, home);
        vec![
            HostFile {
                id: HOST_SETTINGS,
                path: dir.join(SETTINGS_JSON),
                max_bytes: MAX_HOST_SETTINGS_BYTES,
            },
            HostFile {
                id: HOST_AUTH,
                path: dir.join(AUTH_JSON),
                max_bytes: 0,
            },
            HostFile {
                id: HOST_MODELS,
                path: dir.join(MODELS_JSON),
                max_bytes: 0,
            },
        ]
    }

    /// The host's `auth.json` and `models.json`, read whole.
    fn guest_login_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile> {
        guest_login::guest_login_files(env, home)
    }

    /// The run's provider's entry of the host's `auth.json`: Anthropic's subscription, or an API
    /// key of a provider Pandra knows the API of, unless the host's `models.json` configures the
    /// provider.
    fn guest_login(
        &self,
        input: &GuestLoginInput<'_>,
    ) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
        guest_login::guest_login(input)
    }

    /// The first of Pi's context file names, in its agent directory and in each directory of a
    /// repository.
    fn instruction_files(&self, env: &EnvVars, home: &Path) -> InstructionFiles {
        const FILES: FileSet = FileSet::First(&[
            "AGENTS.override.md",
            "AGENTS.md",
            "AGENTS.MD",
            "CLAUDE.md",
            "CLAUDE.MD",
        ]);
        InstructionFiles {
            home: HomeFiles {
                dir: host_agent_dir(env, home),
                files: FILES,
            },
            repo: FILES,
        }
    }

    fn home_skill_dir(&self) -> Option<&'static str> {
        Some(".agents/skills")
    }

    fn user_skill_dir(&self, _env: &EnvVars, home: &Path) -> PathBuf {
        home.join(".agents/skills")
    }

    fn skill_dirs(&self) -> Vec<RoleRef> {
        crate::launch::skill_dirs()
    }

    fn prepare(&self, input: &PrepareInput<'_>) -> Result<Preparation, PrepareError> {
        Ok(launch::prepare(input))
    }

    fn launch(&self, input: &LaunchInput<'_>) -> Result<Launch, LaunchError> {
        let native = codec::native_id(&input.conversation);
        let session = self
            .conversation_file(&native)
            .ok_or(LaunchError::InvalidConversation { native })?;
        launch::launch(input, session)
    }

    /// `sessions/<native>.jsonl` in the home, the session file the launch names with
    /// `--session`; `None` for an ID outside Pi's: letters, digits, `.`, `_`, and `-`, starting
    /// and ending with a letter or digit, so an ID is one path segment and never `.` or `..`.
    fn conversation_file(&self, native: &str) -> Option<RoleRef> {
        let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
        let pi_id = edge(native.chars().next())
            && edge(native.chars().last())
            && native
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        pi_id.then(|| RoleRef {
            role: FileRole::Home,
            path: format!("{SESSIONS}/{native}.jsonl"),
        })
    }

    fn record_entries(
        &self,
        line: &[u8],
        skill_dirs: &SkillDirs,
    ) -> Result<Vec<RecordEntry>, Unreadable> {
        crate::record::entries(line, skill_dirs)
    }
}
