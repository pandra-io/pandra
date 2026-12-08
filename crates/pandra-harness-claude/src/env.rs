//! The environment of a Claude Code run: the variables of Claude Code's namespace that every run
//! keeps, the variables the adapter sets, and what a run takes from the host's Claude Code
//! settings to reuse the user's login.

use std::ffi::{OsStr, OsString};

use pandra_fs::EnvVars;
use pandra_harness::{FileRole, LaunchArg, non_empty_host_value};

use crate::credential::USER_BROWSER;
use serde_json::Value;

/// The variable that moves Claude Code's configuration directory, on the host and in a run.
pub(crate) const CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

/// The name of the project directory under the home's `projects/` that keeps a run's transcript,
/// whatever the workspace's path.
pub(crate) const PROJECT_DIR_NAME: &str = "pandra";

/// The variable that names the keychain item or credentials file a run reads its login from.
const SECURE_STORAGE_DIR: &str = "CLAUDE_SECURESTORAGE_CONFIG_DIR";

/// The variable that fixes the project directory name to [`PROJECT_DIR_NAME`].
const PROJECT_DIR_NAME_VAR: &str = "CLAUDE_CODE_PROJECT_DIR_NAME";

/// The variable that turns auto memory off.
const DISABLE_AUTO_MEMORY: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";

/// The variables that turn the auto-updater off: the current name and the earlier one.
const DISABLE_AUTOUPDATER: &str = "DISABLE_AUTOUPDATER";
const DISABLE_UPDATES: &str = "DISABLE_UPDATES";

/// The variable that gives stdio MCP servers a baseline environment instead of Claude Code's
/// whole environment.
pub(crate) const MCP_ALLOWLIST_ENV: &str = "CLAUDE_CODE_MCP_ALLOWLIST_ENV";

/// The variable that sets how long Claude Code waits for its MCP servers, in milliseconds.
pub(crate) const MCP_TIMEOUT: &str = "MCP_TIMEOUT";

/// The variable that turns Claude in Chrome off, with its offers to turn it on or install it.
pub(crate) const ENABLE_CHROME: &str = "CLAUDE_CODE_ENABLE_CFC";

/// The variable that turns off Claude Code's traffic beyond the model's requests, such as its
/// telemetry, error reports, and update checks.
pub(crate) const DISABLE_NONESSENTIAL_TRAFFIC: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";

/// The variables the adapter sets only in a guest's launch, where the run's network rules would
/// refuse the traffic they turn off. An agent may declare them: on the host its value stands.
pub(crate) const GUEST_NAMES: &[&str] = &[DISABLE_NONESSENTIAL_TRAFFIC];

/// The variables the adapter sets in some runs, which an agent cannot declare either: those of a
/// run with MCP servers, and the one of a run whose target does not list `user-browser`.
pub(crate) const SOME_SET_NAMES: &[&str] = &[MCP_ALLOWLIST_ENV, MCP_TIMEOUT, ENABLE_CHROME];

/// The variables an agent cannot declare: those the adapter sets in every run and those it sets
/// in some runs.
pub(crate) const RESERVED_NAMES: &[&str] =
    &concat::<{ SET_NAMES.len() + SOME_SET_NAMES.len() }>(SET_NAMES, SOME_SET_NAMES);

/// The variables the adapter sets in every run, which an agent cannot declare. [`launch_env`]
/// sets exactly these, plus the login variables imported from the host settings.
pub(crate) const SET_NAMES: &[&str] = &[
    CONFIG_DIR,
    SECURE_STORAGE_DIR,
    PROJECT_DIR_NAME_VAR,
    DISABLE_AUTO_MEMORY,
    DISABLE_AUTOUPDATER,
    DISABLE_UPDATES,
];

/// The variables of Claude Code's namespace (`CLAUDE_*`) that every run keeps: they select a model
/// provider, carry a credential for one, or tune how a credential is obtained. Every other
/// variable of the namespace is removed.
pub(crate) const NAMESPACE_ALLOWLIST: &[&str] = &[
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
    "CLAUDE_CODE_AWS_CHAIN_RESOLVE_TIMEOUT_MS",
    "CLAUDE_CODE_SKIP_AWS_CRED_CACHE",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
    "CLAUDE_CODE_CLIENT_CERT",
    "CLAUDE_CODE_CLIENT_KEY",
    "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
];

/// The variables outside Claude Code's namespace that a run imports from the host settings: those
/// that select an endpoint, a region, a project, workspace, or resource, a credential, or a model
/// ID for the Anthropic API, a gateway, Amazon Bedrock, Claude Platform on AWS, Google Vertex AI,
/// or Microsoft Foundry.
const PROVIDER_VARIABLES: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "ANTHROPIC_ORGANIZATION_ID",
    "ANTHROPIC_WORKSPACE_ID",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_BEDROCK_MANTLE_BASE_URL",
    "ANTHROPIC_BEDROCK_REGION_PREFIX",
    "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_PROFILE",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_AWS_BASE_URL",
    "ANTHROPIC_AWS_WORKSPACE_ID",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "CLOUD_ML_REGION",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "VERTEX_REGION_*",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
];

/// The variables of the host settings' `env` that a run imports, because they decide whether a run
/// reaches a model at all: the namespace variables every run keeps, and the provider variables.
///
/// An entry ending in `*` stands for every name that starts with the text before it and goes on
/// with one or more uppercase ASCII letters, digits, and `_`, such as
/// `VERTEX_REGION_CLAUDE_HAIKU_4_5` for `VERTEX_REGION_*`. Nothing else in the host settings is
/// imported but `apiKeyHelper`: proxies, certificates, and privacy opt-outs that a run needs
/// belong in Pandra's configuration.
pub const PROVIDER_SETTINGS_ENV: &[&str] = &concat::<
    { NAMESPACE_ALLOWLIST.len() + PROVIDER_VARIABLES.len() },
>(NAMESPACE_ALLOWLIST, PROVIDER_VARIABLES);

/// Joins two lists of names into one array of length `N`, their total length.
const fn concat<const N: usize>(
    first: &[&'static str],
    second: &[&'static str],
) -> [&'static str; N] {
    let mut joined = [""; N];
    let mut i = 0;
    while i < first.len() {
        joined[i] = first[i];
        i += 1;
    }
    let mut j = 0;
    while j < second.len() {
        joined[i + j] = second[j];
        j += 1;
    }
    joined
}

/// Reports whether a variable named `name` in the host settings' `env` is imported.
fn is_imported(name: &str) -> bool {
    PROVIDER_SETTINGS_ENV
        .iter()
        .any(|entry| match entry.strip_suffix('*') {
            Some(prefix) => name.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty()
                    && rest.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            }),
            None => name == *entry,
        })
}

/// The variables of the host settings' `env` that Claude Code takes before its stored login, each
/// one of [`PROVIDER_SETTINGS_ENV`]: a key or token with any value, and a provider switch.
const LOGIN_SETTINGS_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_MANTLE",
];

/// Whether the host settings' variable `name` holding `value` logs Claude Code in before its
/// stored login: a provider switch only with a value Claude Code reads as true (`1`, `true`,
/// `yes`, or `on`, in any letter case, around blanks).
pub(crate) fn takes_login(name: &str, value: &str) -> bool {
    if !LOGIN_SETTINGS_ENV.contains(&name) {
        return false;
    }
    !name.starts_with("CLAUDE_CODE_USE_") || reads_true(value)
}

/// Whether Claude Code reads a provider switch's `value` as true: `1`, `true`, `yes`, or `on`, in
/// any letter case, around blanks.
pub(crate) fn reads_true(value: &str) -> bool {
    ["1", "true", "yes", "on"]
        .iter()
        .any(|word| value.trim().eq_ignore_ascii_case(word))
}

/// What a run takes from the host's Claude Code settings for reusing the user's login.
///
/// It holds credentials, so it has no `Debug`.
#[derive(Default)]
pub(crate) struct HostLogin {
    /// The `apiKeyHelper` command, which prints the API key.
    pub(crate) api_key_helper: Option<String>,
    /// The imported variables of `env`, ordered by name.
    pub(crate) env: Vec<(String, String)>,
}

impl HostLogin {
    /// Reads the host settings file `settings`: its `apiKeyHelper` and the variables of its `env`
    /// that [`PROVIDER_SETTINGS_ENV`] names, when they are strings. Settings that are not a JSON
    /// object give nothing, as Claude Code would not read them either.
    pub(crate) fn from_settings(settings: &[u8]) -> Self {
        let Ok(Value::Object(settings)) = serde_json::from_slice(settings) else {
            return Self::default();
        };
        let api_key_helper = settings
            .get("apiKeyHelper")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let env = match settings.get("env") {
            Some(Value::Object(env)) => env
                .iter()
                .filter(|(name, _)| is_imported(name))
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect(),
            _ => Vec::new(),
        };
        Self {
            api_key_helper,
            env,
        }
    }
}

/// The variables of the host environment the adapter replaces: the configuration directory, read
/// from the host to find the login and set to the home in every run.
pub(crate) const HOST_ENV: &[&str] = &[CONFIG_DIR];

/// The host's Claude Code configuration directory when the host environment moves it; an empty
/// value moves nothing. In a nested invocation the snapshot's own `CLAUDE_CONFIG_DIR` is the
/// parent run's home, so the host's value comes through `PANDRA_HOST_CLAUDE_CONFIG_DIR`.
pub(crate) fn host_config_dir(env: &EnvVars) -> Option<&OsStr> {
    non_empty_host_value(env, CONFIG_DIR)
}

/// The variables the adapter sets for a run, on top of the run's environment: the home as the
/// configuration directory; the host's secure storage, so the run uses the user's login; the fixed
/// project directory; auto memory and updates off; Claude in Chrome off unless the target lists
/// `user-browser`; and the login variables imported from the host settings.
pub(crate) fn launch_env(
    snapshot: &EnvVars,
    login: &HostLogin,
    features: &[String],
) -> Vec<(OsString, LaunchArg)> {
    // Claude Code picks the keychain item or credentials file from this directory: the host's
    // configuration directory names the item the user's own Claude Code uses, and an empty value
    // the default one.
    let secure_storage = host_config_dir(snapshot).unwrap_or_default().to_owned();
    let mut env = vec![
        (CONFIG_DIR.into(), LaunchArg::path(FileRole::Home, "")),
        (SECURE_STORAGE_DIR.into(), LaunchArg::Text(secure_storage)),
        (
            PROJECT_DIR_NAME_VAR.into(),
            LaunchArg::text(PROJECT_DIR_NAME),
        ),
        (DISABLE_AUTO_MEMORY.into(), LaunchArg::text("1")),
        (DISABLE_AUTOUPDATER.into(), LaunchArg::text("1")),
        (DISABLE_UPDATES.into(), LaunchArg::text("1")),
    ];
    // Without it a TUI asks to turn Claude in Chrome on from the second start of every new home,
    // once the home has recorded that the extension is installed.
    if !features.iter().any(|f| f == USER_BROWSER) {
        env.push((ENABLE_CHROME.into(), LaunchArg::text("0")));
    }
    // None of the imported names is one of the variables above, so they never override them.
    env.extend(
        login
            .env
            .iter()
            .map(|(name, value)| (name.into(), LaunchArg::text(value))),
    );
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A variable the adapter starts setting must become reserved at the same time, or an agent
    /// could declare one that silently never receives a value.
    #[test]
    fn every_variable_the_adapter_sets_is_reserved() {
        let snapshot = EnvVars::from_vars(Vec::<(OsString, OsString)>::new());
        let set: Vec<String> =
            launch_env(&snapshot, &HostLogin::default(), &[USER_BROWSER.to_owned()])
                .into_iter()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect();
        assert_eq!(set, SET_NAMES);
    }
}
