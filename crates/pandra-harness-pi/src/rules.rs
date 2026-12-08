//! What the configuration's checks and the run's environment need to know about Pi: the flags the
//! adapter owns, the variables it sets and keeps, how a target's credential reaches Pi, and the
//! names of what a run may reach outside itself. Nonsecret facts; the adapter never holds a
//! credential's value.

use pandra_harness::{PandraOption, PandraSetting};
use pandra_protocol::{
    ArgValue, CredentialMethod, HarnessFeature, HeaderForm, LoginMethod, OwnedArg, PermissionMode,
};

/// The variable that places Pi's agent directory (its settings, logins, and sessions), on the
/// host and in a run.
pub(crate) const AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// The modes Pi runs in: it has no permission checks, so not `auto`.
pub(crate) const PERMISSION_MODES: &[PermissionMode] =
    &[PermissionMode::Bypass, PermissionMode::ReadOnly];

/// The variable that turns off Pi's check for a newer version.
pub(crate) const SKIP_VERSION_CHECK: &str = "PI_SKIP_VERSION_CHECK";

/// The variables an agent cannot declare: those the adapter sets and those its flags set inside
/// Pi (`--offline` sets `PI_OFFLINE`), the session directory, which `--session-dir` overrides,
/// and Pi's package directory, whose `package.json` names the variable of the agent directory
/// and the configuration directory (`config.ts`), so another one would leave the run's home.
pub(crate) const RESERVED_NAMES: &[&str] = &[
    AGENT_DIR,
    "PI_CODING_AGENT_SESSION_DIR",
    SKIP_VERSION_CHECK,
    "PI_OFFLINE",
    "PI_PACKAGE_DIR",
    PROMPT_FILE_VAR,
    HOOKS_FILE_VAR,
];

/// The variable that names a TUI run's first prompt to Pandra's extension, set in every TUI run.
pub(crate) const PROMPT_FILE_VAR: &str = "PANDRA_PI_PROMPT_FILE";

/// The variable that names the hooks' file to Pandra's hooks extension, set in every run with
/// hooks.
pub(crate) const HOOKS_FILE_VAR: &str = "PANDRA_PI_HOOKS";

/// The variables of Pi's namespace (`PI_*`) that every run keeps: they tune or place a model
/// provider's requests, or carry the user's telemetry choice. Every other variable of the
/// namespace is removed.
pub(crate) const NAMESPACE_ALLOWLIST: &[&str] =
    &["PI_CACHE_RETENTION", "PI_RADIUS_GATEWAY", TELEMETRY];

/// The variable that turns Pi's telemetry on or off.
pub(crate) const TELEMETRY: &str = "PI_TELEMETRY";

/// The variables the adapter sets only in a guest's launch, where the run's network rules would
/// refuse the traffic they turn off. An agent may declare them: on the host its value stands.
pub(crate) const GUEST_NAMES: &[&str] = &[TELEMETRY];

/// The variables of the host that place Pi's own configuration.
pub(crate) const HOST_ENV: &[&str] = &[AGENT_DIR];

/// The variable of the Anthropic subscription token, and the start Pi reads such a token by: Pi
/// sends a key as `Authorization: Bearer` only when it holds `sk-ant-oat`
/// (`anthropic-messages.ts`), and as `x-api-key` otherwise.
pub(crate) const SUBSCRIPTION_TOKEN: (&str, &str) = ("ANTHROPIC_OAUTH_TOKEN", "sk-ant-oat01-");

/// The providers whose API key or token a target's credential carries.
pub(crate) const ANTHROPIC: &str = "anthropic";
const OPENAI: &str = "openai";
const OPENROUTER: &str = "openrouter";

/// The model providers a target credential binds for, by the names `--provider` takes; Pi takes
/// any other provider it knows with a login of the host.
pub(crate) const PROVIDERS: &[&str] = &[ANTHROPIC, OPENAI, OPENROUTER];

/// Pi's logins that a target can hold: Anthropic's API key (sent as `x-api-key`) and
/// subscription token, `OpenAI`'s API key, and `OpenRouter`'s API key. Pi changes a provider's base
/// URL only in `models.json`, so no variable moves where they go.
pub(crate) const CREDENTIAL_METHODS: &[CredentialMethod] = &[
    CredentialMethod {
        provider: ANTHROPIC,
        method: LoginMethod::ApiKey,
        variable: "ANTHROPIC_API_KEY",
        base_url_variable: None,
        header: "x-api-key",
        form: HeaderForm::Whole,
        default_origin: "https://api.anthropic.com",
    },
    CredentialMethod {
        provider: ANTHROPIC,
        method: LoginMethod::Subscription,
        variable: SUBSCRIPTION_TOKEN.0,
        base_url_variable: None,
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: "https://api.anthropic.com",
    },
    CredentialMethod {
        provider: OPENAI,
        method: LoginMethod::ApiKey,
        variable: "OPENAI_API_KEY",
        base_url_variable: None,
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: "https://api.openai.com",
    },
    CredentialMethod {
        provider: OPENROUTER,
        method: LoginMethod::ApiKey,
        variable: "OPENROUTER_API_KEY",
        base_url_variable: None,
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: "https://openrouter.ai",
    },
];

/// The variables removed from a run whose target has a credential: Pi's other keys for the three
/// providers, so that the target's credential is the one Pi reads.
pub(crate) const CREDENTIAL_REMOVALS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_OAUTH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
];

/// Pi's model catalog from pi.dev: `--offline` is left out.
pub(crate) const MODEL_CATALOG: &str = "model-catalog";
/// Pandra's names for what a run reaches outside itself; an error lists them in this order.
pub(crate) const FEATURES: &[HarnessFeature] = &[HarnessFeature {
    name: MODEL_CATALOG,
    description: "Pi's model catalog from pi.dev",
}];

/// The owned flags a Pandra option sets.
pub(crate) const PANDRA_OPTIONS: &[PandraOption] = &[
    PandraOption {
        owned: "--model",
        sets: PandraSetting::Model,
    },
    PandraOption {
        owned: "--provider",
        sets: PandraSetting::Provider,
    },
    PandraOption {
        owned: "--thinking",
        sets: PandraSetting::Effort,
    },
];

/// Every flag the adapter passes to `pi` or keeps for itself, in each spelling and with the value
/// it takes, so that a user's harness arguments cannot repeat or contradict one. Pi reads a short
/// form as a whole token, so its two-letter forms are entries of their own.
pub(crate) const OWNED_ARGS: &[OwnedArg] = &[
    OwnedArg::long("--mode", ArgValue::One),
    OwnedArg::long("--session", ArgValue::One),
    OwnedArg::long("--session-id", ArgValue::One),
    OwnedArg::long("--session-dir", ArgValue::One),
    OwnedArg::long("--no-session", ArgValue::Nothing),
    OwnedArg::short("--continue", 'c', ArgValue::Nothing),
    OwnedArg::short("--resume", 'r', ArgValue::Nothing),
    OwnedArg::long("--fork", ArgValue::One),
    OwnedArg::long("--offline", ArgValue::Nothing),
    OwnedArg::short("--print", 'p', ArgValue::Optional),
    OwnedArg::long("--no-context-files", ArgValue::Nothing),
    OwnedArg::long("-nc", ArgValue::Nothing),
    OwnedArg::long("--no-approve", ArgValue::Nothing),
    OwnedArg::long("-na", ArgValue::Nothing),
    // After `-na` it would win and load the workspace's `.pi/` files.
    OwnedArg::short("--approve", 'a', ArgValue::Nothing),
    OwnedArg::long("--no-skills", ArgValue::Nothing),
    OwnedArg::long("-ns", ArgValue::Nothing),
    OwnedArg::long("--no-prompt-templates", ArgValue::Nothing),
    OwnedArg::long("-np", ArgValue::Nothing),
    OwnedArg::long("--no-extensions", ArgValue::Nothing),
    OwnedArg::long("-ne", ArgValue::Nothing),
    OwnedArg::short("--extension", 'e', ArgValue::One),
    OwnedArg::long("--skill", ArgValue::One),
    OwnedArg::long("--append-system-prompt", ArgValue::One),
    OwnedArg::long("--system-prompt", ArgValue::One),
    OwnedArg::long("--thinking", ArgValue::One),
    OwnedArg::long("--provider", ArgValue::One),
    OwnedArg::long("--model", ArgValue::One),
    OwnedArg::long("--models", ArgValue::One),
    OwnedArg::long("--api-key", ArgValue::One),
    OwnedArg::long("--no-mcp", ArgValue::Nothing),
];
