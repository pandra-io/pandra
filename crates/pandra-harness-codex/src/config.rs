//! Codex's configuration: the home's `config.toml`, the user's harness settings with Pandra's own
//! keys set over them, which keep a run from reaching outside itself unless a target lists the
//! feature; and the `-c` overrides of a launch, which depend on the host and the workspace.

use std::fmt;
use std::path::PathBuf;

use pandra_harness::{
    DeliveredHook, INSTRUCTIONS_MD, LaunchError, LaunchPlace, PrepareInput, delivered_hooks,
};
use pandra_protocol::{Effort, InstructionsMode, PermissionMode};
use serde_json::{Map, Value as JsonValue};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value, value};

use crate::adapter::CODEX_HOME;

/// The variable the run's `pandra-openai` provider reads its API key from: the app server ignores
/// `CODEX_API_KEY`, so Pandra hands the key over through a provider of its own.
pub(crate) const PROVIDER_KEY_VAR: &str = "PANDRA_CODEX_API_KEY";

/// The connectors (apps) of the ChatGPT account and the tool suggestions that offer them.
pub(crate) const ACCOUNT_CONNECTORS: &str = "account-connectors";

/// The plugins of the ChatGPT account.
pub(crate) const ACCOUNT_PLUGINS: &str = "account-plugins";

/// Commands run in a login shell, which reads the user's shell profile.
pub(crate) const LOGIN_SHELL: &str = "login-shell";

/// The `[features]` keys Pandra sets, each with the harness feature that turns it on; a key
/// without one stays off.
const FEATURE_KEYS: &[(&str, Option<&str>)] = &[
    ("apps", Some(ACCOUNT_CONNECTORS)),
    ("tool_suggest", Some(ACCOUNT_CONNECTORS)),
    ("remote_plugin", Some(ACCOUNT_PLUGINS)),
    ("plugins", Some(ACCOUNT_PLUGINS)),
    ("plugin_discovery_prefetch", Some(ACCOUNT_PLUGINS)),
    ("skill_mcp_dependency_install", None),
    ("memories", None),
];

/// The home's `config.toml`: `[harnesses.codex.settings]` as the user wrote them, then Pandra's
/// keys: no `AGENTS.md` read from the workspace, no login shell, no update check, no history
/// file, MCP and CLI logins kept in files of the home, and the features of the ChatGPT account
/// off; the run's instructions, appended as `developer_instructions` or replacing Codex's with
/// `model_instructions_file`, which names the home's link to the generation's file; and the run's
/// hooks, the home's only ones, since the settings cannot hold `hooks`.
///
/// # Panics
///
/// Never in practice: the settings come from a TOML file, so they serialize as TOML again.
pub(crate) fn home_config(input: &PrepareInput<'_>) -> String {
    let mut doc = toml_edit::ser::to_document(input.harness_settings)
        .expect("settings read from TOML serialize as TOML");
    let enabled = |feature: &str| input.features.iter().any(|f| f == feature);
    doc["project_doc_max_bytes"] = value(0);
    doc["allow_login_shell"] = value(enabled(LOGIN_SHELL));
    doc["check_for_update_on_startup"] = value(false);
    doc["mcp_oauth_credentials_store"] = value("file");
    doc["cli_auth_credentials_store"] = value("file");
    match &input.instructions {
        Some(instructions) if instructions.mode == InstructionsMode::Append => {
            doc["developer_instructions"] =
                value(String::from_utf8_lossy(&instructions.text).into_owned());
        }
        Some(_) => doc["model_instructions_file"] = value(INSTRUCTIONS_MD),
        None => {}
    }
    table(&mut doc, "history")["persistence"] = value("none");
    let features = table(&mut doc, "features");
    for (key, feature) in FEATURE_KEYS {
        features[*key] = value(feature.is_some_and(enabled));
    }
    let hooks = delivered_hooks(input.hooks, CODEX_HOME);
    if !hooks.is_empty() {
        doc["hooks"] = Item::Table(hooks_table(&hooks));
    }
    doc.to_string()
}

/// The `[hooks]` table of `hooks`: for each event in Codex's names, its groups in order, one per
/// hook, each with its matcher and one command handler.
fn hooks_table(hooks: &[DeliveredHook]) -> Table {
    let mut events = Table::new();
    for hook in hooks {
        let mut group = Table::new();
        if let Some(matcher) = &hook.matcher {
            group["matcher"] = value(matcher.as_str());
        }
        let mut handler = InlineTable::new();
        handler.insert("type", "command".into());
        handler.insert("command", hook.command.as_str().into());
        handler.insert("timeout", i64::from(hook.timeout).into());
        group["hooks"] = value(Array::from_iter([handler]));
        events
            .entry(hook.event.as_str())
            .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
            .as_array_of_tables_mut()
            .expect("an event's groups are an array of tables")
            .push(group);
    }
    events
}

/// The table `key` of `doc`, made when the settings have none.
fn table<'a>(doc: &'a mut DocumentMut, key: &str) -> &'a mut Table {
    let item = doc.entry(key).or_insert_with(|| Item::Table(Table::new()));
    if let Some(inline) = item.as_inline_table().cloned() {
        *item = Item::Table(inline.into_table());
    }
    // A value that is not a table cannot hold Pandra's keys, and Codex would refuse it anyway.
    if !item.is_table() {
        *item = Item::Table(Table::new());
    }
    item.as_table_mut().expect("made a table above")
}

/// What the launch adds for the host's and the workspace's settings: the `-c` overrides in their
/// order, the variables that carry secrets out of the arguments, and the thread's configuration,
/// which reaches only the app server's standard input.
#[derive(Default)]
pub(crate) struct Overrides {
    /// The `key=value` texts, each passed after a `-c`.
    pub(crate) args: Vec<String>,
    /// Variables of the launch, by name, with their values.
    pub(crate) env: Vec<(String, String)>,
    /// The thread's configuration, by dotted key.
    pub(crate) thread_config: Map<String, JsonValue>,
}

/// Shows the variables and the thread's configuration by name only: they hold secrets.
impl fmt::Debug for Overrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&String> = self.env.iter().map(|(name, _)| name).collect();
        let config: Vec<&String> = self.thread_config.keys().collect();
        f.debug_struct("Overrides")
            .field("args", &self.args)
            .field("env", &env)
            .field("thread_config", &config)
            .finish()
    }
}

/// The longest skills argument the adapter passes: Linux takes at most 128 KiB in one argument.
pub(crate) const MAX_SKILLS_ARGUMENT_BYTES: usize = 120 * 1024;

/// The provider Pandra defines for an API key, which reads it from [`PROVIDER_KEY_VAR`].
pub(crate) const PANDRA_PROVIDER: &str = "pandra-openai";

/// OpenAI's API, which the run's own provider reaches.
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// The provider Pandra defines for the host's ChatGPT login in a guest.
const CHATGPT_PROVIDER: &str = "pandra-chatgpt";

/// ChatGPT's backend for Codex, as Codex's own login reaches it.
const CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";

/// The provider keys whose values are moved into variables.
const BEARER_TOKEN: &str = "experimental_bearer_token";
const HTTP_HEADERS: &str = "http_headers";

/// The provider keys whose values are moved into the thread's configuration: `query_params`, since
/// Codex has no variable for them, and the keys Codex treats as able to hold a credential
/// (`RedactedString` in its provider schema): a catalog URL whose query can carry a key, and the
/// tables of the commands that fetch a token, whose arguments can carry one.
const THREAD_KEYS: &[&str] = &[
    "query_params",
    "model_catalog_url",
    "auth",
    "aws",
    "gateway_oauth",
];

/// `projects={"<root>"={trust_level="untrusted"}, ...}`: every project root of the workspace is
/// untrusted, so its `.codex/config.toml`, hooks, and rules do not load. One table, because Codex
/// splits an override's key at every dot, which a path can hold.
pub(crate) fn trust(roots: &[PathBuf]) -> Result<String, LaunchError> {
    let mut projects = InlineTable::new();
    for root in roots {
        let root = root.to_str().ok_or(LaunchError::Unsupported {
            feature: "a workspace whose path is not UTF-8",
        })?;
        let mut entry = InlineTable::new();
        entry.insert("trust_level", "untrusted".into());
        projects.insert(root, entry.into());
    }
    Ok(format!("projects={}", Value::InlineTable(projects)))
}

/// `skills.config=[{path="<SKILL.md>", enabled=false}, ...]` for every skill of another tool that
/// Codex would load; `None` when there is none.
pub(crate) fn skills(foreign: &[PathBuf]) -> Result<Option<String>, LaunchError> {
    let mut entries = Array::new();
    for path in foreign {
        let path = path.to_str().ok_or(LaunchError::Unsupported {
            feature: "a skill whose path is not UTF-8",
        })?;
        let mut entry = InlineTable::new();
        entry.insert("path", path.into());
        entry.insert("enabled", false.into());
        entries.push(entry);
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let argument = format!("skills.config={}", Value::Array(entries));
    if argument.len() > MAX_SKILLS_ARGUMENT_BYTES {
        return Err(LaunchError::SkillsArgumentTooLong);
    }
    Ok(Some(argument))
}

/// Sets the approval policy, the approvals reviewer, and the sandbox of `permission` in the
/// parameters `params` of a request that opens a thread: `auto` is approvals on request reviewed
/// automatically in a workspace-write sandbox, `bypass` no approvals, no reviewer, and no sandbox,
/// and `read-only` no approvals and no reviewer in a read-only sandbox.
/// A named permissions profile, which would replace the sandbox, goes. In a guest, `auto`'s
/// sandbox also lets commands reach the network, which the VM's own rules bound; on the host it
/// keeps Codex's default, no network.
pub(crate) fn set_permission(
    permission: PermissionMode,
    place: LaunchPlace,
    params: &mut Map<String, JsonValue>,
) {
    let (policy, reviewer, sandbox) = match permission {
        PermissionMode::Auto => ("on-request", Some("auto_review"), "workspace-write"),
        PermissionMode::Bypass => ("never", None, "danger-full-access"),
        PermissionMode::ReadOnly => ("never", None, "read-only"),
    };
    params.insert("approvalPolicy".into(), policy.into());
    match reviewer {
        Some(reviewer) => params.insert("approvalsReviewer".into(), reviewer.into()),
        None => params.remove("approvalsReviewer"),
    };
    params.insert("sandbox".into(), sandbox.into());
    params.remove("permissions");
    if permission == PermissionMode::Auto && place == LaunchPlace::Guest {
        let config = params.entry("config").or_insert(JsonValue::Null);
        if !config.is_object() {
            *config = JsonValue::Object(Map::new());
        }
        if let Some(config) = config.as_object_mut() {
            config.insert(WORKSPACE_WRITE_NETWORK.into(), true.into());
        }
    }
}

/// The thread configuration's key that lets the commands of a workspace-write sandbox reach the
/// network.
const WORKSPACE_WRITE_NETWORK: &str = "sandbox_workspace_write.network_access";

/// Keeps a turn the TUI starts, or a thread settings update it sends, in `permission`'s mode, in
/// the parameters `params`: in `read-only` the approval policy becomes `never`, and the reviewer,
/// the sandbox, and a named permissions profile go, which the TUI's own configuration and its
/// `/permissions` would set for this turn and later ones. The other modes leave `params` alone.
pub(crate) fn keep_turn_permission(
    permission: PermissionMode,
    params: &mut Map<String, JsonValue>,
) {
    if permission != PermissionMode::ReadOnly {
        return;
    }
    params.insert("approvalPolicy".into(), "never".into());
    for key in ["approvalsReviewer", "sandboxPolicy", "permissions"] {
        params.remove(key);
    }
}

/// The TUI's own overrides: the model and the effort, which it shows and sends with each thread
/// it opens; everything else is the app server's.
pub(crate) fn terminal(model: Option<&str>, effort: Option<Effort>) -> Vec<String> {
    [
        ("model", model),
        ("model_reasoning_effort", effort.map(Effort::as_str)),
    ]
    .into_iter()
    .filter_map(|(key, text)| Some(format!("{key}={}", Value::from(text?))))
    .collect()
}

/// The run's own provider for an API key: OpenAI's API, with the key in [`PROVIDER_KEY_VAR`].
pub(crate) fn pandra_provider() -> [String; 2] {
    let mut provider = InlineTable::new();
    provider.insert("name", "OpenAI".into());
    provider.insert("base_url", OPENAI_BASE_URL.into());
    provider.insert("env_key", PROVIDER_KEY_VAR.into());
    provider.insert("wire_api", "responses".into());
    selected(PANDRA_PROVIDER, provider)
}

/// The run's provider for the host's ChatGPT login in a guest: ChatGPT's backend over HTTP, with
/// the login's placeholder in [`PROVIDER_KEY_VAR`] and no OpenAI login of Codex's own.
pub(crate) fn chatgpt_provider() -> [String; 2] {
    let mut provider = InlineTable::new();
    provider.insert("name", "ChatGPT".into());
    provider.insert("base_url", CHATGPT_BASE_URL.into());
    provider.insert("env_key", PROVIDER_KEY_VAR.into());
    provider.insert("wire_api", "responses".into());
    provider.insert("requires_openai_auth", false.into());
    selected(CHATGPT_PROVIDER, provider)
}

/// The overrides that define the provider `id` as `provider` and select it.
fn selected(id: &str, provider: InlineTable) -> [String; 2] {
    [
        format!("model_providers.{id}={}", Value::InlineTable(provider)),
        format!("model_provider={}", Value::from(id)),
    ]
}

/// The host `config.toml`'s model providers, as overrides that hold no secret: a provider's
/// `experimental_bearer_token` becomes its `env_key`, `PANDRA_CODEX_P<n>`, and each of its
/// `http_headers` an `env_http_headers` entry, `PANDRA_CODEX_P<n>H<m>`, with the values in those
/// variables; its [`THREAD_KEYS`] go into the thread's configuration; every other key is copied.
/// The host's `model_provider` selects one as it does there.
pub(crate) fn imported_providers(host: &JsonValue, overrides: &mut Overrides) {
    if let Some(providers) = host.get("model_providers").and_then(JsonValue::as_object) {
        provider_table(providers, overrides);
    }
    // Also a provider Codex has built in, such as `ollama`, which no table defines.
    if let Some(selected) = host.get("model_provider").and_then(JsonValue::as_str) {
        overrides
            .args
            .push(format!("model_provider={}", Value::from(selected)));
    }
}

/// The variables the host's model providers read their key and their headers from.
pub(crate) fn provider_env_names(host: Option<&JsonValue>) -> Vec<String> {
    let providers = host
        .and_then(|host| host.get("model_providers"))
        .and_then(JsonValue::as_object);
    providers
        .into_iter()
        .flat_map(|providers| providers.values())
        .flat_map(|provider| {
            let key = provider.get("env_key").and_then(JsonValue::as_str);
            let headers = provider
                .get("env_http_headers")
                .and_then(JsonValue::as_object)
                .into_iter()
                .flat_map(|headers| headers.values().filter_map(JsonValue::as_str));
            key.into_iter().chain(headers)
        })
        .map(str::to_owned)
        .collect()
}

/// `model_providers={...}` from the host's table, with the secrets moved out.
fn provider_table(providers: &Map<String, JsonValue>, overrides: &mut Overrides) {
    let mut table = InlineTable::new();
    for (n, (id, provider)) in providers.iter().enumerate() {
        let Some(mut provider) = provider.as_object().cloned() else {
            continue;
        };
        let prefix = format!("PANDRA_CODEX_P{}", n + 1);
        // Codex reads a provider's `env_key` before its token, so a provider with both keeps its
        // variable and the token goes nowhere.
        if let Some(token) = provider.remove(BEARER_TOKEN)
            && !provider.contains_key("env_key")
        {
            provider.insert("env_key".to_owned(), prefix.clone().into());
            overrides.env.push((prefix.clone(), text_of(&token)));
        }
        if let Some(JsonValue::Object(headers)) = provider.remove(HTTP_HEADERS) {
            let mut by_variable = match provider.remove("env_http_headers") {
                Some(JsonValue::Object(existing)) => existing,
                _ => Map::new(),
            };
            for (m, (header, value)) in headers.iter().enumerate() {
                let variable = format!("{prefix}H{}", m + 1);
                by_variable.insert(header.clone(), variable.clone().into());
                overrides.env.push((variable, text_of(value)));
            }
            provider.insert(
                "env_http_headers".to_owned(),
                JsonValue::Object(by_variable),
            );
        }
        for key in THREAD_KEYS {
            if let Some(value) = provider.remove(*key) {
                overrides
                    .thread_config
                    .insert(format!("model_providers.{id}.{key}"), value);
            }
        }
        table.insert(id, toml_value(&JsonValue::Object(provider)));
    }
    overrides
        .args
        .push(format!("model_providers={}", Value::InlineTable(table)));
}

/// A JSON value's text: a string as it is, anything else as JSON.
fn text_of(value: &JsonValue) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// `value` as a TOML value; a JSON `null`, which TOML lacks, as an empty string.
fn toml_value(value: &JsonValue) -> Value {
    match value {
        JsonValue::Null => "".into(),
        JsonValue::Bool(flag) => (*flag).into(),
        JsonValue::Number(number) => number
            .as_i64()
            .map_or_else(|| number.as_f64().unwrap_or_default().into(), Value::from),
        JsonValue::String(text) => text.as_str().into(),
        JsonValue::Array(items) => Value::Array(items.iter().map(toml_value).collect()),
        JsonValue::Object(fields) => {
            let mut table = InlineTable::new();
            for (key, field) in fields {
                table.insert(key, toml_value(field));
            }
            Value::InlineTable(table)
        }
    }
}
