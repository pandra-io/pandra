//! Shared harness rules fixtures for `pandra-config` integration tests.

use pandra_protocol::{
    CredentialMethod, HarnessKind, HarnessRules, HeaderForm, LoginMethod, PermissionMode,
};

/// Claude Code's logins, by the variables that hold them (API key, subscription, gateway).
pub(crate) const CLAUDE_CREDENTIAL_METHODS: &[CredentialMethod] = &[
    CredentialMethod {
        provider: "anthropic",
        method: LoginMethod::ApiKey,
        variable: "ANTHROPIC_API_KEY",
        base_url_variable: Some("ANTHROPIC_BASE_URL"),
        header: "x-api-key",
        form: HeaderForm::Whole,
        default_origin: "https://api.anthropic.com",
    },
    CredentialMethod {
        provider: "anthropic",
        method: LoginMethod::Subscription,
        variable: "CLAUDE_CODE_OAUTH_TOKEN",
        base_url_variable: Some("ANTHROPIC_BASE_URL"),
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: "https://api.anthropic.com",
    },
    CredentialMethod {
        provider: "anthropic",
        method: LoginMethod::Gateway,
        variable: "ANTHROPIC_AUTH_TOKEN",
        base_url_variable: Some("ANTHROPIC_BASE_URL"),
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: "https://api.anthropic.com",
    },
];

/// Base Claude Code rules shared across rule-checking and resolution tests.
pub(crate) const CLAUDE_RULES_BASE: HarnessRules = HarnessRules {
    kind: HarnessKind::ClaudeCode,
    reserved_env: &[],
    credential_methods: CLAUDE_CREDENTIAL_METHODS,
    credential_removals: &[],
    settings_reserved: &[],
    features: &[],
    owned_args: &[],
    provider_requires_model: false,
    default_model_keys: None,
    permission_modes: &[PermissionMode::Auto, PermissionMode::Bypass],
    blank_headers_dropped: false,
    server_env_by_name: false,
    server_env_baseline: &[],
    server_env_whole: false,
    secret_headers_in_file: false,
    sse_servers: true,
    tilde_args_expanded: false,
    other_providers: false,
};

/// Pi's rules as the configuration checks and resolution tests need them: an `OpenAI` key, and a
/// provider requires a model.
pub(crate) const PI_RULES: HarnessRules = HarnessRules {
    kind: HarnessKind::Pi,
    reserved_env: &[],
    credential_methods: &[CredentialMethod {
        provider: "openai",
        method: LoginMethod::ApiKey,
        variable: "OPENAI_API_KEY",
        base_url_variable: None,
        header: "Authorization",
        form: HeaderForm::Bearer,
        default_origin: "https://api.openai.com",
    }],
    credential_removals: &[],
    settings_reserved: &[],
    features: &[],
    owned_args: &[],
    provider_requires_model: true,
    default_model_keys: Some(("defaultProvider", "defaultModel")),
    permission_modes: &[PermissionMode::Bypass],
    blank_headers_dropped: false,
    server_env_by_name: false,
    server_env_baseline: &[],
    server_env_whole: true,
    secret_headers_in_file: false,
    sse_servers: false,
    tilde_args_expanded: true,
    other_providers: true,
};
