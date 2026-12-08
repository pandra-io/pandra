//! How a target's credential reaches Claude Code, what competes with it, and the names of what a
//! run may reach outside itself: nonsecret facts that `pandra-ops` and the configuration's checks
//! use. The adapter never holds a credential's value.

use pandra_protocol::{
    CredentialMethod, HarnessFeature, HeaderForm, LoginMethod, SettingsReservation,
};

/// The variable an API key goes in.
pub(crate) const API_KEY_VAR: &str = "ANTHROPIC_API_KEY";
/// The variable that names the client certificate Claude Code presents.
pub(crate) const CLIENT_CERT_VAR: &str = "CLAUDE_CODE_CLIENT_CERT";
/// The variable a subscription's OAuth token goes in, from `claude setup-token`.
const TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// The variable a gateway's token goes in.
const GATEWAY_TOKEN_VAR: &str = "ANTHROPIC_AUTH_TOKEN";
/// The variable that moves Claude Code's API to another origin, such as a gateway.
pub(crate) const BASE_URL_VAR: &str = "ANTHROPIC_BASE_URL";
/// Anthropic's API, where a credential goes when the base URL is not changed.
const DEFAULT_ORIGIN: &str = "https://api.anthropic.com";
/// The provider every method logs in to.
const ANTHROPIC: &str = "anthropic";
/// Claude Code's logins: an API key in `ANTHROPIC_API_KEY`, sent as `x-api-key`; a subscription's
/// OAuth token in `CLAUDE_CODE_OAUTH_TOKEN` and a gateway's token in `ANTHROPIC_AUTH_TOKEN`, both
/// sent as `Authorization: Bearer`; all to Anthropic's API or the changed `ANTHROPIC_BASE_URL`.
pub(crate) const CREDENTIAL_METHODS: &[CredentialMethod] = &[
    CredentialMethod {
        provider: ANTHROPIC,
        method: LoginMethod::ApiKey,
        variable: API_KEY_VAR,
        base_url_variable: Some(BASE_URL_VAR),
        header: "x-api-key",
        form: HeaderForm::Whole,
        default_origin: DEFAULT_ORIGIN,
    },
    CredentialMethod {
        provider: ANTHROPIC,
        method: LoginMethod::Subscription,
        variable: TOKEN_VAR,
        base_url_variable: Some(BASE_URL_VAR),
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: DEFAULT_ORIGIN,
    },
    CredentialMethod {
        provider: ANTHROPIC,
        method: LoginMethod::Gateway,
        variable: GATEWAY_TOKEN_VAR,
        base_url_variable: Some(BASE_URL_VAR),
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: DEFAULT_ORIGIN,
    },
];
/// The variables removed from a run whose target has a credential: every other credential and
/// provider switch Claude Code reads, so that the target's credential is the one it uses.
pub(crate) const CREDENTIAL_REMOVALS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
];
/// Other sessions on this machine: `--disallowedTools ListAgents,SendMessage` is left out.
pub(crate) const OTHER_SESSIONS: &str = "other-sessions";
/// The connectors of the claude.ai account: `--strict-mcp-config` is left out.
pub(crate) const ACCOUNT_CONNECTORS: &str = "account-connectors";
/// The skills of the claude.ai account: `"syncClaudeAiSkills": true` in the home's settings.
pub(crate) const ACCOUNT_SKILLS: &str = "account-skills";
/// The user's Chrome through Claude in Chrome: `--chrome` instead of `CLAUDE_CODE_ENABLE_CFC=0`.
pub(crate) const USER_BROWSER: &str = "user-browser";
/// Pandra's names for what a run reaches outside itself; an error lists them in this order.
pub(crate) const FEATURES: &[HarnessFeature] = &[
    HarnessFeature {
        name: OTHER_SESSIONS,
        description: "other sessions on this machine (ListAgents, SendMessage)",
    },
    HarnessFeature {
        name: ACCOUNT_CONNECTORS,
        description: "connectors of your claude.ai account",
    },
    HarnessFeature {
        name: ACCOUNT_SKILLS,
        description: "skills synchronized from your claude.ai account",
    },
    HarnessFeature {
        name: USER_BROWSER,
        description: "your Chrome browser (Claude in Chrome)",
    },
];
/// The `settings.json` keys Pandra sets itself, with why and what to use instead.
pub(crate) const SETTINGS_RESERVED: &[SettingsReservation] = &[
    SettingsReservation {
        key: "autoMemoryEnabled",
        reason: "set by Pandra to keep runs apart",
        alternative: None,
    },
    SettingsReservation {
        key: "cleanupPeriodDays",
        reason: "Pandra decides retention",
        alternative: Some("use `pandra session prune`"),
    },
    SettingsReservation {
        key: "syncClaudeAiSkills",
        reason: "set by Pandra to keep runs isolated",
        alternative: Some("list account-skills in the target's harness-features"),
    },
    SettingsReservation {
        key: "apiKeyHelper",
        reason: "credentials belong to a target",
        alternative: Some("use `pandra config target set NAME --login api-key --secret SECRET`"),
    },
    SettingsReservation {
        key: "env",
        reason: "variables belong to [harnesses.claude-code.env]",
        alternative: Some("use `pandra config set harnesses.claude-code.env.NAME VALUE`"),
    },
    SettingsReservation {
        key: "mcpServers",
        reason: "MCP servers come from the agent",
        alternative: None,
    },
    SettingsReservation::for_permission("permissions.defaultMode"),
];
