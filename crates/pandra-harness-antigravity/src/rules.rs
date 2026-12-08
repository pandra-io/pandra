//! What the configuration's checks and the run's environment need to know about Antigravity CLI:
//! the permission modes, the variables of its namespaces that a run keeps, and how a target's
//! credential reaches `agy`. Nonsecret facts; the adapter never holds a credential's value.

use pandra_protocol::{
    ArgValue, CredentialMethod, HeaderForm, LoginMethod, OwnedArg, PermissionMode,
    SettingsReservation,
};

/// The modes `agy` runs in: it has no mode that only reads, so not `read-only`.
pub(crate) const PERMISSION_MODES: &[PermissionMode] =
    &[PermissionMode::Auto, PermissionMode::Bypass];

/// The variable that signs `agy` in with Google Cloud's application default credentials.
const ADC_AUTH: &str = "AGY_ADC_AUTH";

/// The variables of `agy`'s namespaces (`AGY_*` and `ANTIGRAVITY_*`) that every run keeps: the
/// one that chooses its login. Every other variable of the namespaces is removed.
pub(crate) const NAMESPACE_ALLOWLIST: &[&str] = &[ADC_AUTH];

/// The provider whose API key a target's credential carries.
const GEMINI: &str = "gemini";

/// The model providers a target credential binds for, by the names `--provider` takes.
pub(crate) const PROVIDERS: &[&str] = &[GEMINI];

/// The Gemini API key, which `agy` reads with `modelProvider` set to `gemini` and sends in the
/// `X-Goog-Api-Key` header, to `GOOGLE_GEMINI_BASE_URL` when that is set.
pub(crate) const CREDENTIAL_METHODS: &[CredentialMethod] = &[CredentialMethod {
    provider: GEMINI,
    method: LoginMethod::ApiKey,
    variable: "GEMINI_API_KEY",
    base_url_variable: Some("GOOGLE_GEMINI_BASE_URL"),
    header: "X-Goog-Api-Key",
    form: HeaderForm::Whole,
    default_origin: "https://generativelanguage.googleapis.com",
}];

/// The variables removed from a run whose target has a credential, so that the target's key is
/// the login `agy` uses: the other variable `agy` reads a Gemini API key from, and the one that
/// signs it in with application default credentials instead.
pub(crate) const CREDENTIAL_REMOVALS: &[&str] = &["GEMINI_API_KEY", "GOOGLE_API_KEY", ADC_AUTH];

/// The arguments Pandra sets or forbids, as `agy --help` and `agy acp --help` of 1.5.24 give them:
/// where `agy` keeps its files, the permission mode, the conversation, the model and effort,
/// which the codec sets, and the print and login modes, which a run does not use.
pub(crate) const OWNED_ARGS: &[OwnedArg] = &[
    OwnedArg::long("--gemini_dir", ArgValue::One),
    OwnedArg::long("--gemini-dir", ArgValue::One),
    OwnedArg::long("--app-data-dir", ArgValue::One),
    OwnedArg::long("--app_data_dir", ArgValue::One),
    OwnedArg::long("--cli_dir_name", ArgValue::One),
    OwnedArg::long("--dangerously-skip-permissions", ArgValue::Nothing),
    OwnedArg::long("--mode", ArgValue::One),
    OwnedArg::short("--conversation", 'r', ArgValue::One),
    OwnedArg::long("--resume", ArgValue::One),
    OwnedArg::short("--continue", 'c', ArgValue::Nothing),
    OwnedArg::long("--model", ArgValue::One),
    OwnedArg::long("--effort", ArgValue::One),
    OwnedArg::long("--agent", ArgValue::One),
    OwnedArg::short("--prompt-interactive", 'i', ArgValue::One),
    OwnedArg::short("--print", 'p', ArgValue::Optional),
    OwnedArg::long("--prompt", ArgValue::Optional),
    OwnedArg::long("--settings", ArgValue::One),
    OwnedArg::long("--input-format", ArgValue::One),
    OwnedArg::long("--output-format", ArgValue::One),
    OwnedArg::long("--json-schema", ArgValue::One),
    OwnedArg::long("--login", ArgValue::Nothing),
];

/// The settings Pandra sets in `agy`'s `settings.json`: the workspaces a TUI run trusts.
pub(crate) const SETTINGS_RESERVED: &[SettingsReservation] = &[SettingsReservation {
    key: "trustedWorkspaces",
    reason: "set by Pandra for a TUI run",
    alternative: None,
}];
