//! The Codex adapter: what Codex can do, how a package becomes its home, and how a run of
//! `codex app-server` starts, isolated from the user's and the project's Codex configuration but
//! with the user's login.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, ArgValue, Capabilities, Codec, ConversationStart, FileRole, FileSet, ForeignSkillDirs,
    GuestLogin, GuestLoginInput, GuestLoginUnsupported, HarnessVersion, HomeEntry, HomeFiles,
    HomeUpdate, HostFile, INSTRUCTIONS_MD, InstructionFiles, Launch, LaunchArg, LaunchDescription,
    LaunchError, LaunchInput, LaunchPlace, LinkTarget, ModelList, ModelQuery, OwnedArg,
    PandraOption, PandraSetting, Preparation, PrepareError, PrepareInput, RecordEntry, RoleRef,
    RootRule, SignIn, SignInMethod, SignInProvider, SkillDirs, StructuredAnswers, Unreadable,
    VersionError, VersionPolicy, delivered_hooks, environment_identity, generation_link,
    insert_instructions, non_empty_host_value, plugin_links, prepare_hooks,
};
use pandra_package::HookEvent;
use pandra_protocol::{
    CredentialMethod, HarnessFeature, HarnessKind, HarnessRules, HeaderForm, InstructionsMode,
    InteractionMode, LoginMethod, PermissionMode, SettingsReservation,
};
use serde_json::{Value, json};

use crate::codec::{CodecStart, CodexCodec, HookTrustCodec, TrustExchange};
use crate::config::{self, ACCOUNT_CONNECTORS, ACCOUNT_PLUGINS, LOGIN_SHELL, PROVIDER_KEY_VAR};
use crate::guest_login;
use crate::hooks;
use crate::mcp;
use crate::protocol;
use crate::relay::CodexRelay;
use crate::schema;

/// The home's configuration file, and the host's.
const CONFIG_TOML: &str = "config.toml";

/// Codex's login file in the host's configuration directory, which a run's home links to.
pub(crate) const AUTH_JSON: &str = "auth.json";

/// The ID of the host's `config.toml` in [`LaunchInput::host_files`].
const HOST_CONFIG: &str = "config";

/// The ID of the host's `auth.json`: a launch reads only whether it exists, a guest login the
/// whole file.
pub(crate) const HOST_AUTH: &str = "auth";

/// The most bytes of the host's `config.toml` the adapter takes.
const MAX_HOST_CONFIG_BYTES: u64 = 1024 * 1024;

/// `codex login`; the login it stores is the one runs reuse.
const SIGN_IN: SignIn = SignIn {
    args: &["login"],
    provider: SignInProvider::None,
    methods: &[
        SignInMethod {
            label: "ChatGPT, in the browser",
            args: &[],
        },
        SignInMethod {
            label: "ChatGPT, with a device code",
            args: &["--device-auth"],
        },
    ],
    description: "sign in to Codex",
    env: &[],
};

/// How to sign in when the host keeps Codex's login in the keyring, which a run cannot share.
const KEYRING_SIGN_IN: SignIn = SignIn {
    description: "set cli_auth_credentials_store = \"file\" in ~/.codex/config.toml, then sign in to Codex",
    ..SIGN_IN
};

/// The permission bits of the home's `config.toml`, which other users have no reason to read.
const CONFIG_MODE: u32 = 0o600;

/// The home's hooks file, which Codex reads beside `config.toml` from 0.169 on.
const HOOKS_JSON: &str = "hooks.json";

/// The hooks file of every home, which holds none, so the hooks of the home are those Pandra
/// writes in `config.toml`.
const EMPTY_HOOKS_JSON: &[u8] = br#"{"hooks":{}}"#;

/// The oldest Codex version the adapter supports: the app server's protocol, isolation, and login
/// reuse were verified on 0.167.
const LOWER_BOUND: (u64, u64, u64) = (0, 167, 0);

/// The word `codex --version` prints before the version.
const VERSION_PREFIX: &str = "codex-cli";

/// The variable that moves Codex's configuration directory, on the host and in a run.
pub(crate) const CODEX_HOME: &str = "CODEX_HOME";

/// The variable that moves Codex's state database out of `CODEX_HOME`.
const CODEX_SQLITE_HOME: &str = "CODEX_SQLITE_HOME";

/// The variable an API key goes in, in a target's `env` and in the shell's environment.
pub(crate) const API_KEY_VAR: &str = "CODEX_API_KEY";

/// The variable a ChatGPT access token goes in.
const ACCESS_TOKEN_VAR: &str = "CODEX_ACCESS_TOKEN";

/// The variable of the certificate bundle Codex trusts for its own HTTPS connections.
const CA_CERTIFICATE_VAR: &str = "CODEX_CA_CERTIFICATE";

/// OpenAI's API, where an API key goes.
const OPENAI_ORIGIN: &str = "https://api.openai.com";

/// The provider every method logs in to, and the only one `--provider` may select.
const OPENAI: &str = "openai";

/// The user's skill directory, relative to the home, which a run disables unless it gets the
/// user's skills.
const USER_SKILL_DIR: &str = ".agents/skills";

/// The owned flags a Pandra option sets.
pub(crate) const PANDRA_OPTIONS: &[PandraOption] = &[
    PandraOption {
        owned: "--model",
        sets: PandraSetting::Model,
    },
    PandraOption {
        owned: "--dangerously-bypass-approvals-and-sandbox",
        sets: PandraSetting::SkipPermissions,
    },
    PandraOption {
        owned: "--yolo",
        sets: PandraSetting::SkipPermissions,
    },
];

/// Every flag of `codex app-server` and Codex's TUI that the adapter passes or keeps for itself, in
/// each spelling and with the value it takes, so that a user's harness arguments cannot repeat or
/// contradict one.
pub const OWNED_ARGS: &[OwnedArg] = &[
    OwnedArg::short("--config", 'c', ArgValue::One),
    OwnedArg::long("--enable", ArgValue::One),
    OwnedArg::long("--disable", ArgValue::One),
    OwnedArg::long("--strict-config", ArgValue::Nothing),
    OwnedArg::long("--listen", ArgValue::One),
    // The TUI's flags that would contradict the run's settings or move it elsewhere.
    OwnedArg::short("--model", 'm', ArgValue::One),
    OwnedArg::short("--profile", 'p', ArgValue::One),
    OwnedArg::short("--sandbox", 's', ArgValue::One),
    OwnedArg::short("--ask-for-approval", 'a', ArgValue::One),
    OwnedArg::long("--approve-for-me", ArgValue::Nothing),
    OwnedArg::long("--not-so-yolo", ArgValue::Nothing),
    OwnedArg::long(
        "--dangerously-bypass-approvals-and-sandbox",
        ArgValue::Nothing,
    ),
    OwnedArg::long("--yolo", ArgValue::Nothing),
    OwnedArg::long("--dangerously-bypass-hook-trust", ArgValue::Nothing),
    OwnedArg::short("--cd", 'C', ArgValue::One),
    OwnedArg::long("--worktree", ArgValue::Nothing),
    OwnedArg::long("--remote", ArgValue::One),
    OwnedArg::long("--remote-auth-token-env", ArgValue::One),
    OwnedArg::long("--no-daemon", ArgValue::Nothing),
    OwnedArg::long("--oss", ArgValue::Nothing),
    OwnedArg::long("--local-provider", ArgValue::One),
];

/// The variables Codex copies from its own environment into every local MCP server: its default
/// set (rmcp-client `DEFAULT_ENV_VARS`, on Unix) and the certificate variables
/// (network-proxy `CUSTOM_CA_ENV_KEYS`).
const SERVER_ENV_BASELINE: &[&str] = &[
    "HOME",
    "LOGNAME",
    "PATH",
    "SHELL",
    "USER",
    "__CF_USER_TEXT_ENCODING",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "TZ",
    "CODEX_CA_CERTIFICATE",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "CARGO_HTTP_CAINFO",
    "PIP_CERT",
    "BUNDLE_SSL_CA_CERT",
    "npm_config_cafile",
    "NPM_CONFIG_CAFILE",
];

/// The variables the adapter sets in every run, which an agent cannot declare: the home, the state
/// database, and the run provider's key; and the access token, which a target cannot carry yet.
const RESERVED_NAMES: &[&str] = &[
    CODEX_HOME,
    CODEX_SQLITE_HOME,
    PROVIDER_KEY_VAR,
    ACCESS_TOKEN_VAR,
];

/// The variables of Codex's namespace (`CODEX_*`) that every run keeps.
const NAMESPACE_ALLOWLIST: &[&str] = &[ACCESS_TOKEN_VAR, CA_CERTIFICATE_VAR];

/// The host variables that place Codex's own configuration.
const HOST_ENV: &[&str] = &[CODEX_HOME];

/// Codex's logins a target can carry: an API key in `CODEX_API_KEY`, sent as
/// `Authorization: Bearer` to OpenAI's API through the run's `pandra-openai` provider.
pub(crate) const CREDENTIAL_METHODS: &[CredentialMethod] = &[CredentialMethod {
    provider: OPENAI,
    method: LoginMethod::ApiKey,
    variable: API_KEY_VAR,
    base_url_variable: None,
    header: "Authorization",
    form: HeaderForm::Bearer,
    default_origin: OPENAI_ORIGIN,
}];

/// The variables removed from a run whose target has a credential: every other credential Codex
/// reads, so that the target's is the one it uses.
const CREDENTIAL_REMOVALS: &[&str] = &[ACCESS_TOKEN_VAR, API_KEY_VAR, "OPENAI_API_KEY"];

/// Pandra's names for what a run reaches outside itself; an error lists them in this order.
const FEATURES: &[HarnessFeature] = &[
    HarnessFeature {
        name: ACCOUNT_CONNECTORS,
        description: "connectors (apps) of your ChatGPT account and suggestions to install them",
    },
    HarnessFeature {
        name: ACCOUNT_PLUGINS,
        description: "plugins of your ChatGPT account",
    },
    HarnessFeature {
        name: LOGIN_SHELL,
        description: "commands run in a login shell, which reads your shell profile",
    },
];

/// Why the keys that keep runs isolated are reserved.
const ISOLATION: &str = "set by Pandra to keep runs isolated";

/// The `config.toml` keys Pandra sets itself, with why and what to use instead.
const SETTINGS_RESERVED: &[SettingsReservation] = &[
    SettingsReservation {
        key: "project_doc_max_bytes",
        reason: "set by Pandra so the workspace's AGENTS.md does not shape a run",
        alternative: None,
    },
    SettingsReservation {
        key: "allow_login_shell",
        reason: ISOLATION,
        alternative: Some("list login-shell in the target's harness-features"),
    },
    SettingsReservation {
        key: "hooks",
        reason: "set by Pandra from the agent's hooks",
        alternative: Some("declare the hook in the agent's pandra.toml with `pandra add --hook`"),
    },
    SettingsReservation {
        key: "check_for_update_on_startup",
        reason: "Pandra manages Codex's installations",
        alternative: Some("use `pandra harness install codex`"),
    },
    SettingsReservation {
        key: "history.persistence",
        reason: ISOLATION,
        alternative: None,
    },
    SettingsReservation {
        key: "mcp_oauth_credentials_store",
        reason: "set by Pandra to keep MCP logins in the session's home",
        alternative: None,
    },
    SettingsReservation {
        key: "cli_auth_credentials_store",
        reason: "set by Pandra to reuse your login",
        alternative: None,
    },
    SettingsReservation::for_permission("sandbox_mode"),
    SettingsReservation::for_permission("approval_policy"),
    SettingsReservation::for_permission("approvals_reviewer"),
    SettingsReservation::for_permission("default_permissions"),
    SettingsReservation::for_permission("permissions"),
    SettingsReservation::for_permission("sandbox_workspace_write"),
    SettingsReservation {
        key: "features.apps",
        reason: ISOLATION,
        alternative: Some("list account-connectors in the target's harness-features"),
    },
    SettingsReservation {
        key: "features.tool_suggest",
        reason: ISOLATION,
        alternative: Some("list account-connectors in the target's harness-features"),
    },
    SettingsReservation {
        key: "features.remote_plugin",
        reason: ISOLATION,
        alternative: Some("list account-plugins in the target's harness-features"),
    },
    SettingsReservation {
        key: "features.plugins",
        reason: ISOLATION,
        alternative: Some("list account-plugins in the target's harness-features"),
    },
    SettingsReservation {
        key: "features.plugin_discovery_prefetch",
        reason: ISOLATION,
        alternative: Some("list account-plugins in the target's harness-features"),
    },
    // Codex reads `connectors` as an older name of `apps`.
    SettingsReservation {
        key: "features.connectors",
        reason: ISOLATION,
        alternative: Some("list account-connectors in the target's harness-features"),
    },
    SettingsReservation {
        key: "features.skill_mcp_dependency_install",
        reason: "MCP servers come from the agent",
        alternative: None,
    },
    SettingsReservation {
        key: "features.memories",
        reason: ISOLATION,
        alternative: None,
    },
    // Codex reads `memory_tool` as an older name of `memories`.
    SettingsReservation {
        key: "features.memory_tool",
        reason: ISOLATION,
        alternative: None,
    },
    SettingsReservation {
        key: "developer_instructions",
        reason: "instructions come from the agent",
        alternative: None,
    },
    SettingsReservation {
        key: "model_instructions_file",
        reason: "instructions come from the agent",
        alternative: None,
    },
    SettingsReservation {
        key: "mcp_servers",
        reason: "MCP servers come from the agent",
        alternative: None,
    },
    // Another thread store keeps no transcript in the home, which Pandra resumes from and which
    // tells the TUI's hook a conversation it must check from one it may let through.
    SettingsReservation {
        key: "experimental_thread_store",
        reason: "Pandra keeps each session's transcripts in its home",
        alternative: None,
    },
    SettingsReservation {
        key: "experimental_thread_store_endpoint",
        reason: "Pandra keeps each session's transcripts in its home",
        alternative: None,
    },
];

/// The only model provider a run may select by name.
const PROVIDERS: &[&str] = &[OPENAI];

/// The versions the adapter supports.
static POLICY: LazyLock<VersionPolicy> = LazyLock::new(|| {
    let (major, minor, patch) = LOWER_BOUND;
    VersionPolicy::from_lower_bound(major, minor, patch)
});

/// Codex, launched as `codex app-server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Codex;

/// The Codex adapter.
pub static CODEX: Codex = Codex;

impl Adapter for Codex {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Codex
    }

    fn program_name(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn hook_events(&self) -> &'static [HookEvent] {
        &HookEvent::ALL
    }

    fn sign_in(&self) -> SignIn {
        SIGN_IN
    }

    fn pandra_options(&self) -> &'static [PandraOption] {
        PANDRA_OPTIONS
    }

    /// Codex passes MCP values as they are: it expands no reference in them.
    fn expands_dollar_brace(&self) -> bool {
        false
    }

    /// In append mode the developer instructions are a message of the thread, which a resume
    /// rebuilds from the rollout; in replace mode `model_instructions_file` is read from the
    /// configuration at every request, so a resume's own file is the only one in effect.
    fn resume_keeps_instructions(&self, mode: InstructionsMode) -> bool {
        mode == InstructionsMode::Append
    }

    /// Codex's skill list comes with guidance to read a matching skill before acting, a fragment
    /// apart from the base instructions that `model_instructions_file` replaces, so it holds in
    /// either instructions mode.
    fn guides_skill_loading(&self) -> bool {
        true
    }

    /// Codex reads no client-certificate variable for model or MCP traffic.
    fn client_cert_env(&self) -> Option<&'static str> {
        None
    }

    /// Reads `codex-cli X.Y.Z`; a bare version is not Codex's output.
    fn parse_version(&self, output: &[u8]) -> Result<HarnessVersion, VersionError> {
        let text = String::from_utf8_lossy(output);
        let line = text.lines().next().unwrap_or_default();
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            [VERSION_PREFIX, version] => version.parse(),
            _ => Err(VersionError {
                text: line.to_owned(),
            }),
        }
    }

    fn version_policy(&self) -> &VersionPolicy {
        &POLICY
    }

    /// Every supported version has the same capabilities: `auto` and `bypass`, also as root;
    /// prompts as text, since the app server reads no command in a turn's input; OpenAI as the
    /// only provider by name; structured answers; and headless, ACP, and TUI runs.
    fn capabilities(&self, _version: &HarnessVersion) -> Capabilities {
        Capabilities {
            bypass_as_root: RootRule::Allowed,
            owned_args: OWNED_ARGS,
            providers: PROVIDERS,
            structured_answers: StructuredAnswers::Native,
            interactions: &[
                InteractionMode::Headless,
                InteractionMode::Acp,
                InteractionMode::Tui,
            ],
            other_providers: false,
        }
    }

    /// The rules of OpenAI's strict mode that `schema` breaks, each with where.
    fn check_output_schema(&self, schema: &Value) -> Vec<String> {
        schema::strict_mode_violations(schema)
    }

    fn env_allowlist(&self) -> &'static [&'static str] {
        NAMESPACE_ALLOWLIST
    }

    fn rules(&self) -> HarnessRules {
        HarnessRules {
            kind: HarnessKind::Codex,
            reserved_env: RESERVED_NAMES,
            credential_methods: CREDENTIAL_METHODS,
            credential_removals: CREDENTIAL_REMOVALS,
            settings_reserved: SETTINGS_RESERVED,
            features: FEATURES,
            owned_args: OWNED_ARGS,
            provider_requires_model: false,
            default_model_keys: None,
            permission_modes: &PermissionMode::ALL,
            blank_headers_dropped: true,
            server_env_by_name: true,
            server_env_baseline: SERVER_ENV_BASELINE,
            server_env_whole: false,
            secret_headers_in_file: false,
            // Codex speaks only stdio and streamable HTTP to a server.
            sse_servers: false,
            // A local server's arguments reach it as written: Codex starts it without a shell.
            tilde_args_expanded: false,
            other_providers: false,
        }
    }

    fn host_env(&self) -> &'static [&'static str] {
        HOST_ENV
    }

    /// The host's `config.toml`, for its model providers and its login store, and `auth.json`,
    /// read only for whether it exists: in `$CODEX_HOME` as the host has it, or `~/.codex`.
    fn host_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile> {
        let dir = host_dir(env, home);
        vec![
            HostFile {
                id: HOST_CONFIG,
                path: dir.join(CONFIG_TOML),
                max_bytes: MAX_HOST_CONFIG_BYTES,
            },
            HostFile {
                id: HOST_AUTH,
                path: dir.join(AUTH_JSON),
                max_bytes: 0,
            },
        ]
    }

    /// The host's ChatGPT login in `auth.json`; the shell's `CODEX_API_KEY`, a provider of the
    /// host's `config.toml`, and a login of another kind are refused.
    fn guest_login(
        &self,
        input: &GuestLoginInput<'_>,
    ) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
        guest_login::guest_login(input)
    }

    fn guest_login_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile> {
        guest_login::guest_login_files(env, home)
    }

    /// The first of `AGENTS.override.md` and `AGENTS.md`, in Codex's home directory and in each
    /// directory of a repository.
    fn instruction_files(&self, env: &EnvVars, home: &Path) -> InstructionFiles {
        const FILES: FileSet = FileSet::First(&["AGENTS.override.md", "AGENTS.md"]);
        InstructionFiles {
            home: HomeFiles {
                dir: host_dir(env, home),
                files: FILES,
            },
            repo: FILES,
        }
    }

    fn home_skill_dir(&self) -> Option<&'static str> {
        Some(USER_SKILL_DIR)
    }

    fn user_skill_dir(&self, _env: &EnvVars, home: &Path) -> PathBuf {
        home.join(USER_SKILL_DIR)
    }

    fn skill_dirs(&self) -> Vec<RoleRef> {
        crate::tools::SKILL_DIRS.to_vec()
    }

    /// The generation holds the prepared skills under `skills/`, and `instructions.md` when the
    /// run's instructions replace Codex's; the home gets its `config.toml`, an empty `hooks.json`,
    /// a link `skills/<name>` into the generation for each skill (beside the `skills/.system` Codex
    /// writes there), and for replaced instructions the link `instructions.md` that `config.toml`
    /// names.
    /// Codex reads a folder of its skills directory that has `.claude-plugin/plugin.json` as a
    /// plugin, when the folder has no `.codex-plugin`, and presents the skills below it as
    /// `<plugin name>:<skill name>`; the folder is linked whole, because Codex looks for the
    /// manifest above a skill's resolved path. The run's hooks add their files and wrappers under
    /// `hooks/` and the home's link `pandra-hooks` to them.
    fn prepare(&self, input: &PrepareInput<'_>) -> Result<Preparation, PrepareError> {
        let mut generation = input.skills.tree.clone();
        let mut home = vec![
            HomeEntry::File {
                path: CONFIG_TOML.to_owned(),
                contents: config::home_config(input).into_bytes(),
                mode: CONFIG_MODE,
            },
            HomeEntry::File {
                path: HOOKS_JSON.to_owned(),
                contents: EMPTY_HOOKS_JSON.to_vec(),
                mode: CONFIG_MODE,
            },
        ];
        let replaced = input
            .instructions
            .as_ref()
            .filter(|instructions| instructions.mode == InstructionsMode::Replace);
        if let Some(instructions) = replaced {
            insert_instructions(&mut generation, &instructions.text);
            home.push(generation_link(INSTRUCTIONS_MD.to_owned()));
        }
        home.extend(
            input
                .skills
                .names
                .iter()
                .map(|skill| generation_link(format!("skills/{skill}"))),
        );
        home.extend(plugin_links(input.package.manifest()));
        prepare_hooks(
            input.hooks,
            input.package,
            CODEX_HOME,
            &mut generation,
            &mut home,
        );
        // Only a run with settings, features, or replaced instructions changes the environment's
        // identity.
        let mut identity = environment_identity(input);
        if replaced.is_some() {
            identity.insert(
                "instructions_mode".to_owned(),
                json!(InstructionsMode::Replace.as_str()),
            );
        }
        Ok(Preparation {
            settings: identity,
            generation,
            home,
        })
    }

    /// `codex app-server` in `home`, asked `model/list` once.
    fn models(&self, home: &Path) -> ModelList {
        ModelList::Query(ModelQuery {
            args: vec!["app-server".into()],
            env: vec![(CODEX_HOME.to_owned(), home.as_os_str().to_owned())],
            input: protocol::model_list_input(),
            answered: protocol::model_list_answered,
            parse: protocol::parse_model_list,
        })
    }

    /// Launches `codex app-server`, which the codec drives for a headless run and for ACP alike.
    /// A TUI run's app server carries Pandra's trusted hooks too, and Codex's TUI attaches to it
    /// on the terminal through the run's socket (`codex --remote unix://<socket>`, or
    /// `codex resume --remote ...` with the thread after `--`), with the first prompt after `--`
    /// and only its model and effort as overrides. The app server's overrides keep the workspace's
    /// projects untrusted, disable other tools' skills, and select the model provider: the
    /// target's API key or the shell's `CODEX_API_KEY` through the run's `pandra-openai` provider,
    /// or else the host's own providers with their secrets in variables, beside a link to the
    /// host's `auth.json`. No API key, bearer token, header value, or query parameter is an
    /// argument; a provider's other keys are copied as the host has them.
    ///
    /// A run with hooks turns Codex's hooks on and trusts them before the conversation starts: the
    /// codec does it in its handshake, and a TUI's setup, a short app server of the run's, before
    /// the terminal interface starts.
    ///
    /// # Panics
    ///
    /// When the run has hooks and `input` names no home, which every launch from Pandra names.
    fn launch(&self, input: &LaunchInput<'_>) -> Result<Launch, LaunchError> {
        let host = host_config(input.host_files);
        let mut overrides = config::Overrides::default();
        overrides.args.push(config::trust(input.project_roots)?);
        if let Some(skills) = config::skills(input.foreign_skills)? {
            overrides.args.push(skills);
        }
        let login = login(input, host.as_ref(), &mut overrides);
        let servers = mcp::servers(input)?;
        let tui = input.interaction == InteractionMode::Tui;
        let delivered = delivered_hooks(input.hooks, CODEX_HOME);
        // Hooks on: the run's settings, in the home's `config.toml`, could turn them off.
        if tui || !delivered.is_empty() {
            overrides.args.push("features.hooks=true".to_owned());
        }
        if tui {
            overrides.args.push(hooks::TRUSTED_HOOKS.to_owned());
        }
        let config = if delivered.is_empty() {
            PathBuf::new()
        } else {
            input
                .home
                .expect("a launch with hooks names the home")
                .join(CONFIG_TOML)
        };

        // The user's arguments are the TUI's when it runs, the app server's otherwise.
        let server_args = if tui { &[][..] } else { input.harness_args };
        let args = app_server(&overrides.args, server_args);
        let mut env = vec![codex_home()];
        env.extend(
            overrides
                .env
                .into_iter()
                .map(|(name, value)| (name.into(), LaunchArg::Text(value.into()))),
        );
        let description = LaunchDescription {
            args,
            env,
            files: Vec::new(),
            cwd: FileRole::Workspace,
            home_updates: login.home_updates,
            sign_in: login.sign_in,
            credential_variable: login.credential_variable,
        };
        if tui {
            let client = LaunchDescription {
                args: attached_tui(input, &config::terminal(input.model, input.effort)),
                env: vec![codex_home()],
                files: Vec::new(),
                cwd: FileRole::Workspace,
                home_updates: Vec::new(),
                sign_in: None,
                credential_variable: None,
            };
            // The TUI opens every thread itself, so the relay adds the run's thread settings.
            let relay = CodexRelay::new(
                input.permission,
                overrides.thread_config,
                servers,
                input.place,
            );
            let setup = if delivered.is_empty() {
                None
            } else {
                let exchange = TrustExchange::new(delivered, config);
                let codec: Box<dyn Codec> = Box::new(HookTrustCodec::new(exchange));
                Some(codec)
            };
            return Ok(Launch::Attached {
                server: description,
                relay: Box::new(relay),
                client,
                setup,
            });
        }
        if let Some(servers) = servers {
            overrides
                .thread_config
                .insert(mcp::MCP_SERVERS.to_owned(), servers);
        }
        Ok(Launch::Driven {
            description,
            codec: Box::new(CodexCodec::new(CodecStart {
                conversation: input.conversation.clone(),
                permission: input.permission,
                place: input.place,
                model: input.model.map(str::to_owned),
                effort: input.effort,
                output_schema: input.output_schema.cloned(),
                thread_config: overrides.thread_config,
                skill_dirs: input.skill_dirs.clone(),
                hooks: delivered,
                config,
            })),
        })
    }

    /// A first prompt whose first non-blank character is `!`, which Codex's TUI runs in the
    /// shell, firing no hook; a `/` is text there, as the first prompt bypasses the composer.
    fn terminal_command(&self, prompt: &str) -> Option<String> {
        let word = prompt.split_whitespace().next()?;
        word.starts_with('!').then(|| word.to_owned())
    }

    /// The variables the host's model providers name for their key and their headers
    /// (`env_key`, `env_http_headers`), which Codex reads from its own environment.
    fn host_env_names(&self, host_files: &BTreeMap<&'static str, Vec<u8>>) -> Vec<String> {
        config::provider_env_names(host_config(host_files).as_ref())
    }

    /// The skills Codex finds besides the package's: the workspace's and its parents' up to the
    /// project root, and the user's, which a run disables unless it gets the user's skills.
    fn foreign_skill_dirs(&self) -> ForeignSkillDirs {
        ForeignSkillDirs {
            workspace: &[".agents/skills", ".codex/skills"],
            home: &[USER_SKILL_DIR],
        }
    }

    /// Codex's rules in the home's `rules/` run a command they allow outside the sandbox, under
    /// `never` too, and the app server has no switch that ignores them.
    fn read_only_home_dirs(&self) -> &'static [&'static str] {
        &["rules"]
    }

    fn releases(&self) -> Option<&dyn pandra_harness::managed::Releases> {
        Some(&crate::release::CodexReleases)
    }

    /// Codex reports the thread's file itself.
    fn conversation_file(&self, _native: &str) -> Option<RoleRef> {
        None
    }

    fn record_entries(
        &self,
        line: &[u8],
        skill_dirs: &SkillDirs,
    ) -> Result<Vec<RecordEntry>, Unreadable> {
        crate::record::entries(line, skill_dirs)
    }
}

/// `CODEX_HOME`, the session's harness home, which every launch sets.
fn codex_home() -> (OsString, LaunchArg) {
    (
        OsString::from(CODEX_HOME),
        LaunchArg::path(FileRole::Home, ""),
    )
}

/// The app server's arguments: the overrides `overrides`, each after a `-c`, and `harness_args`.
fn app_server(overrides: &[String], harness_args: &[OsString]) -> Vec<LaunchArg> {
    iter::once(LaunchArg::text("app-server"))
        .chain(
            overrides
                .iter()
                .flat_map(|value| [LaunchArg::text("-c"), LaunchArg::text(value)]),
        )
        .chain(harness_args.iter().cloned().map(LaunchArg::Text))
        .collect()
}

/// The arguments of the TUI attached to the run's socket, with the overrides `overrides` and the
/// user's harness arguments; it takes the thread it resumes and the first prompt after `--`, so
/// they are positionals whatever they hold. A prompt that would run the shell is refused before.
fn attached_tui(input: &LaunchInput<'_>, overrides: &[String]) -> Vec<LaunchArg> {
    let (leading, thread) = match &input.conversation {
        ConversationStart::New { .. } => (None, None),
        ConversationStart::Resume { native, .. } => (Some("resume"), Some(native.as_str())),
    };
    let positionals: Vec<&str> = thread.into_iter().chain(input.prompt).collect();
    let separator = (!positionals.is_empty()).then_some("--");
    let socket = LaunchArg::Prefixed {
        prefix: "unix://".into(),
        path: RoleRef::new(FileRole::Socket, ""),
    };
    leading
        .into_iter()
        .map(LaunchArg::text)
        .chain([LaunchArg::text("--remote"), socket])
        .chain(
            overrides
                .iter()
                .flat_map(|value| [LaunchArg::text("-c"), LaunchArg::text(value)]),
        )
        .chain(input.harness_args.iter().cloned().map(LaunchArg::Text))
        .chain(
            separator
                .into_iter()
                .chain(positionals)
                .map(LaunchArg::text),
        )
        .collect()
}

/// The shell's `CODEX_API_KEY`, trimmed, when it is set and not blank.
pub(crate) fn shell_key(env: &EnvVars) -> Option<&str> {
    env.get(API_KEY_VAR)
        .and_then(|key| key.to_str())
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

/// The host's `config.toml`, or `None` when it is not TOML, which Codex would refuse too.
pub(crate) fn host_config(host_files: &BTreeMap<&'static str, Vec<u8>>) -> Option<Value> {
    host_files
        .get(HOST_CONFIG)
        .and_then(|contents| toml_edit::de::from_slice(contents).ok())
}

/// The host's Codex configuration directory: `$CODEX_HOME` as the host has it, or `~/.codex`
/// when it is unset or empty, as Codex reads it.
pub(crate) fn host_dir(env: &EnvVars, home: &Path) -> PathBuf {
    non_empty_host_value(env, CODEX_HOME).map_or_else(|| home.join(".codex"), PathBuf::from)
}

/// Whether the host keeps Codex's login in the keyring, which a run cannot share: its
/// `config.toml` says `keyring`, or `auto` with no `auth.json` among `host_files`.
pub(crate) fn in_keyring(
    host: Option<&Value>,
    host_files: &BTreeMap<&'static str, Vec<u8>>,
) -> bool {
    let login_store = host
        .and_then(|host| host.get("cli_auth_credentials_store"))
        .and_then(Value::as_str);
    match login_store {
        Some("keyring") => true,
        Some("auto") => !host_files.contains_key(HOST_AUTH),
        _ => false,
    }
}

/// How a launch logs Codex in.
#[derive(Default)]
struct Login {
    /// The link to the host's `auth.json`, when the run reuses it.
    home_updates: Vec<HomeUpdate>,
    /// How to sign in when the host's login cannot be reused.
    sign_in: Option<SignIn>,
    /// The variable the target's credential goes in.
    credential_variable: Option<&'static str>,
}

/// The run's model provider and login, with the overrides and variables they need: the target's
/// API key, or the shell's `CODEX_API_KEY`, through the run's `pandra-openai` provider; in a
/// guest, the host's ChatGPT login through the run's `pandra-chatgpt` provider; else the host's
/// providers and its `auth.json`, linked into the home, whether it exists or not, unless the host
/// keeps the login in the keyring (or `auto` with no `auth.json`), which a run cannot share.
fn login(
    input: &LaunchInput<'_>,
    host: Option<&Value>,
    overrides: &mut config::Overrides,
) -> Login {
    let mut login = Login::default();
    if input.credential.is_some() {
        overrides.args.extend(config::pandra_provider());
        login.credential_variable = Some(PROVIDER_KEY_VAR);
        return login;
    }
    // A guest takes nothing of the host's login: its own login, if any, is a placeholder that
    // the run's environment already holds, in the variable of the provider selected here.
    let on_host = input.place == LaunchPlace::Host;
    if !on_host && input.guest_login {
        overrides.args.extend(config::chatgpt_provider());
        return login;
    }
    if on_host && let Some(key) = shell_key(input.env) {
        overrides.args.extend(config::pandra_provider());
        overrides
            .env
            .push((PROVIDER_KEY_VAR.to_owned(), key.to_owned()));
        return login;
    }
    if on_host && let Some(host) = host {
        config::imported_providers(host, overrides);
    }
    if in_keyring(host, input.host_files) {
        login.sign_in = Some(KEYRING_SIGN_IN);
    } else if on_host && let Some(home) = input.env.get("HOME") {
        // Also before the file exists, so a first sign-in inside the run writes the user's file.
        let dir = host_dir(input.env, Path::new(home));
        login.home_updates.push(HomeUpdate::Link {
            path: AUTH_JSON.to_owned(),
            target: LinkTarget::Host(dir.join(AUTH_JSON)),
        });
    }
    login
}
