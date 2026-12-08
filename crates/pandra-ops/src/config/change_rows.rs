//! A save's changes in the words of the parts: the configuration before and after the changes,
//! compared part by part, as a diff that a frontend shows before it saves, such as `Target work
//! (new)` with `+ harness  claude-code`, instead of the file's lines. Each part is projected into
//! its fields as text, so a table written inline and the same table under a header compare equal.
//! The groups hold raw names and values, which the frontend escapes.

mod allowances;

use std::collections::BTreeMap;

use pandra_config::{
    AgentSettings, Configuration, Defaults, HarnessSettings, KeyPath, Located, McpConfiguration,
    Policy, ServerChange, Target, ValueSpec, VmTable,
};
use pandra_protocol::AddedSource;
use pandra_secrets::{StoreKind, ValueSource};

pub(crate) use self::allowances::{Allowance, allowances};
use super::change::PartKind;
use super::mcp::list::replacement_summary;
use super::target::shown;
use crate::run::secrets::store_word;

/// A thing a save changes, as a heading, with each field it adds, changes, or removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeGroup {
    /// What it is: `Secret`, `Target`, `MCP configuration`, `Agent`, `Defaults`, or `Harness`.
    pub kind: &'static str,
    /// Its name, which a frontend may cut on its own; empty for `Defaults`.
    pub name: String,
    /// `(new)`, `(removed)`, or `(copy of FROM)` after a part the save creates, removes, or
    /// copies; `None` otherwise.
    pub mark: Option<String>,
    /// Its fields that differ, in the order of their names.
    pub fields: Vec<FieldChange>,
}

/// A field of a [`ChangeGroup`] that a save adds, changes, or removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
    /// The field, such as `model` or `MCP server slack`.
    pub field: String,
    /// What it held before the save, a literal in double quotes; `None` for a field the save adds.
    pub old: Option<String>,
    /// What it holds after the save, as `old` is written; `None` for a field the save removes.
    pub new: Option<String>,
}

/// A part's fields, by name, each as text.
type Fields = BTreeMap<String, String>;

/// The kinds of heading, in the order a diff lists them.
const KINDS: [&str; 6] = [
    "Secret",
    "Target",
    "MCP configuration",
    "Agent",
    "Defaults",
    "Harness",
];

/// A part a save copies: its kind, the name it is copied from, and the name of the copy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Copied<'a> {
    pub(crate) part: &'a PartKind,
    pub(crate) from: &'a str,
    pub(crate) to: &'a str,
}

impl Copied<'_> {
    /// The kind of heading the copy's group has.
    fn kind(&self) -> &'static str {
        match self.part {
            PartKind::Target => KINDS[1],
            PartKind::Mcp { .. } => KINDS[2],
        }
    }
}

/// Whether a kind of heading is a part that a save can create or remove, and so marks.
fn is_part(kind: &str) -> bool {
    matches!(kind, "Secret" | "Target" | "MCP configuration")
}

/// Which side of a save a configuration is.
#[derive(Debug, Clone, Copy)]
enum Side {
    Before,
    After,
}

/// The diff between `before` and `after`: a group for each part whose fields differ, by kind and
/// then by name. A part on the after side only is `(new)`, on the before side only `(removed)`,
/// and the `to` of each of `copies` `(copy of FROM)`, compared with what `FROM` held before; such
/// a group stays without fields. An agent's server reads `, allowed` as `allowed` says for the
/// side, or, for a server `allowed` does not hold, where the side holds its record.
pub(crate) fn config_diff(
    before: &Configuration,
    after: &Configuration,
    copies: &[Copied<'_>],
    allowed: &BTreeMap<(String, String), Allowance>,
) -> Vec<ChangeGroup> {
    let old = projected(before, Side::Before, allowed);
    let new = projected(after, Side::After, allowed);
    let mut keys: Vec<&(usize, String)> = old.keys().chain(new.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut groups = Vec::new();
    for key in keys {
        let (kind, name) = (KINDS[key.0], &key.1);
        let copy = copies
            .iter()
            .find(|copied| copied.kind() == kind && copied.to == name)
            .map(|copied| copied.from);
        let (earlier, mark) = match (copy, old.get(key), new.get(key)) {
            (Some(from), _, _) => (
                old.get(&(key.0, from.to_owned())),
                Some(format!("(copy of {from})")),
            ),
            (None, Some(fields), Some(_)) => (Some(fields), None),
            (None, None, _) => (None, is_part(kind).then(|| "(new)".to_owned())),
            (None, Some(fields), None) => {
                (Some(fields), is_part(kind).then(|| "(removed)".to_owned()))
            }
        };
        let fields = field_changes(earlier, new.get(key));
        if fields.is_empty() && mark.is_none() {
            continue;
        }
        groups.push(ChangeGroup {
            kind,
            name: name.clone(),
            mark,
            fields,
        });
    }
    groups
}

/// The fields of `new` that differ from `old`, a side that lacks one `None`.
fn field_changes(old: Option<&Fields>, new: Option<&Fields>) -> Vec<FieldChange> {
    let empty = Fields::new();
    let (old, new) = (old.unwrap_or(&empty), new.unwrap_or(&empty));
    let mut names: Vec<&String> = old.keys().chain(new.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter(|name| old.get(*name) != new.get(*name))
        .map(|name| FieldChange {
            field: name.clone(),
            old: old.get(name).cloned(),
            new: new.get(name).cloned(),
        })
        .collect()
}

/// Every part of `config` as fields, by its kind's place in [`KINDS`] and its name.
fn projected(
    config: &Configuration,
    side: Side,
    allowed: &BTreeMap<(String, String), Allowance>,
) -> BTreeMap<(usize, String), Fields> {
    let mut parts = BTreeMap::new();
    for (name, secret) in &config.secrets {
        let fields = Fields::from([("store".to_owned(), store(&secret.value.source))]);
        parts.insert((0, name.as_str().to_owned()), fields);
    }
    for (name, target) in &config.targets {
        parts.insert((1, name.clone()), target_fields(name, target));
    }
    for (name, configuration) in &config.mcp {
        parts.insert((2, name.clone()), mcp_fields(&configuration.value));
    }
    let empty = AgentSettings::default();
    let identities = config.agents.keys().chain(config.allowed_servers.keys());
    for identity in identities {
        let settings = config
            .agents
            .get(identity)
            .map_or(&empty, |agent| &agent.value);
        let mut fields = agent_fields(settings);
        let records = config.allowed_servers.get(identity);
        let mut servers: Vec<&String> = settings
            .mcp
            .keys()
            .chain(records.into_iter().flat_map(|records| records.keys()))
            .collect();
        servers.sort();
        servers.dedup();
        for server in servers {
            let holds_record = records.is_some_and(|records| records.contains_key(server));
            let allows = allowed.get(&(identity.clone(), server.clone())).map_or(
                holds_record,
                |allowance| match side {
                    Side::Before => allowance.before,
                    Side::After => allowance.after,
                },
            );
            let text = match (settings.mcp.get(server), allows) {
                (Some(name), true) => format!("uses {}, allowed", name.value),
                (Some(name), false) => format!("uses {}", name.value),
                (None, _) => "allowed".to_owned(),
            };
            fields.insert(format!("MCP server {server}"), text);
        }
        parts.insert((3, identity.clone()), fields);
    }
    parts.insert((4, String::new()), defaults_fields(&config.defaults));
    for (kind, settings) in &config.harnesses.by_kind {
        parts.insert((5, kind.to_string()), harness_fields(settings));
    }
    parts
}

/// A secret's store: `OS keychain`, or the store as people name it and its reference, such as
/// `env WORK_KEY` or `1Password op://Work/Slack Bot/token`.
fn store(source: &ValueSource) -> String {
    match source.kind() {
        StoreKind::Keychain => "OS keychain".to_owned(),
        kind => format!("{} {}", store_word(kind), source.reference()),
    }
}

/// A literal in double quotes, raw between them, which a frontend escapes within the quotes.
fn quoted(text: &str) -> String {
    format!("\"{text}\"")
}

/// A value: a literal quoted, or `secret NAME`, with the header template it is sent with.
fn spec(value: &ValueSpec) -> String {
    match value {
        ValueSpec::Literal(text) => quoted(text),
        ValueSpec::Secret { name, format } => match format {
            Some(format) => format!("secret {name}, format {}", format.as_str()),
            None => format!("secret {name}"),
        },
    }
}

/// `items` joined with `, `.
fn listed<T: ToString>(items: impl IntoIterator<Item = T>) -> String {
    items
        .into_iter()
        .map(|item| item.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Inserts `field` with `value` when the file holds it.
fn put(fields: &mut Fields, field: &str, value: Option<String>) {
    if let Some(value) = value {
        fields.insert(field.to_owned(), value);
    }
}

/// A list of added sources, by their names.
fn sources(list: Option<&Located<Vec<AddedSource>>>) -> Option<String> {
    list.map(|list| listed(list.value.iter().map(|source| source.as_str())))
}

/// A target's fields: its keys as written, its credential as `login`, and each other variable.
fn target_fields(name: &str, target: &Located<Target>) -> Fields {
    let value = &target.value;
    let credential = shown(name, target).credential;
    let mut fields = Fields::new();
    put(
        &mut fields,
        "harness",
        Some(value.harness.value.to_string()),
    );
    put(
        &mut fields,
        "provider",
        value.provider.as_ref().map(|p| p.value.clone()),
    );
    put(
        &mut fields,
        "model",
        value.model.as_ref().map(|m| m.value.clone()),
    );
    put(
        &mut fields,
        "effort",
        value.effort.as_ref().map(|e| e.value.to_string()),
    );
    put(
        &mut fields,
        "args",
        value.args.as_ref().map(|args| listed(&args.value)),
    );
    put(
        &mut fields,
        "harness-features",
        value.harness_features.as_ref().map(|f| listed(&f.value)),
    );
    put(
        &mut fields,
        "login",
        credential.as_ref().map(|credential| {
            format!(
                "{}, secret {}",
                credential.login.as_str(),
                credential.secret
            )
        }),
    );
    for (variable, spec_of) in &value.env {
        if credential
            .as_ref()
            .is_some_and(|credential| credential.variable == *variable)
        {
            continue;
        }
        fields.insert(format!("variable {variable}"), spec(&spec_of.value));
    }
    fields
}

/// An MCP configuration's fields: each input by its name, or by its key, such as `inputs.method`
/// or `inputs."inputs.method"`, when the name holds a `.` or is `method` or `replaced by`, and
/// what it changes of the server as `method` or `replaced by`. No two of them share a field,
/// since every key holds a `.` that no name shown as it is holds.
fn mcp_fields(configuration: &McpConfiguration) -> Fields {
    let mut fields: Fields = configuration
        .inputs
        .iter()
        .map(|(input, value)| {
            let field =
                if !input.contains('.') && !["method", "replaced by"].contains(&input.as_str()) {
                    input.clone()
                } else {
                    KeyPath::new(["inputs", input.as_str()]).to_string()
                };
            (field, spec(&value.value))
        })
        .collect();
    match configuration.change.as_ref().map(|change| &change.value) {
        Some(ServerChange::Method(method)) => {
            fields.insert("method".to_owned(), method.clone());
        }
        Some(ServerChange::Replace(replacement)) => {
            fields.insert("replaced by".to_owned(), replacement_summary(replacement));
        }
        None => {}
    }
    fields
}

/// An agent's settings as fields, by their keys within its table; its servers are the caller's.
fn agent_fields(agent: &AgentSettings) -> Fields {
    let mut fields = Fields::new();
    put(
        &mut fields,
        "target",
        agent.target.as_ref().map(|t| t.value.clone()),
    );
    put(
        &mut fields,
        "permission-mode",
        agent
            .permission
            .as_ref()
            .map(|p| p.value.as_str().to_owned()),
    );
    put(
        &mut fields,
        "hooks",
        agent.hooks.as_ref().map(|h| h.value.to_string()),
    );
    put(
        &mut fields,
        "instructions-mode",
        agent
            .instructions_mode
            .as_ref()
            .map(|m| m.value.as_str().to_owned()),
    );
    put(
        &mut fields,
        "backend",
        agent.backend.as_ref().map(|b| b.value.to_string()),
    );
    for (variable, value) in &agent.env {
        fields.insert(format!("variable {variable}"), spec(&value.value));
    }
    put(
        &mut fields,
        "instruction-sources",
        sources(agent.instruction_sources.as_ref()),
    );
    put(
        &mut fields,
        "skill-sources",
        sources(agent.skill_sources.as_ref()),
    );
    put(
        &mut fields,
        "preload-skills",
        agent
            .preload_skills
            .as_ref()
            .map(|skills| listed(&skills.value)),
    );
    vm_fields(&mut fields, &agent.vm);
    policy_fields(&mut fields, &agent.policy);
    fields
}

/// An agent's `vm` table, each key by its name within the agent's table, such as `vm.cpus`.
fn vm_fields(fields: &mut Fields, vm: &VmTable) {
    put(
        fields,
        "vm.image",
        vm.image.as_ref().map(|image| image.value.clone()),
    );
    put(
        fields,
        "vm.cpus",
        vm.cpus.as_ref().map(|cpus| cpus.value.to_string()),
    );
    put(
        fields,
        "vm.memory",
        vm.memory.as_ref().map(|memory| memory.value.to_string()),
    );
    if !vm.ports.is_empty() {
        fields.insert(
            "vm.ports".to_owned(),
            listed(vm.ports.iter().map(|port| &port.value)),
        );
    }
    for (name, token) in &vm.tokens {
        let key = |field: &str| format!("vm.tokens.{name}.{field}");
        fields.insert(key("secret"), token.secret.value.to_string());
        if !token.hosts.is_empty() {
            fields.insert(
                key("hosts"),
                listed(token.hosts.iter().map(|host| &host.value)),
            );
        }
        put(
            fields,
            &key("env"),
            token.env.as_ref().map(|env| env.value.clone()),
        );
    }
}

/// An agent's `policy` table, each key by its name within the agent's table.
fn policy_fields(fields: &mut Fields, policy: &Policy) {
    put(
        fields,
        "policy.network-preset",
        policy
            .network
            .as_ref()
            .map(|preset| preset.value.to_string()),
    );
    if !policy.allow_hosts.is_empty() {
        fields.insert(
            "policy.allow-hosts".to_owned(),
            listed(policy.allow_hosts.iter().map(|host| &host.value)),
        );
    }
}

/// `[defaults]` as fields, by their keys.
fn defaults_fields(defaults: &Defaults) -> Fields {
    let mut fields = Fields::new();
    put(
        &mut fields,
        "target",
        defaults.target.as_ref().map(|t| t.value.clone()),
    );
    put(
        &mut fields,
        "permission-mode",
        defaults
            .permission
            .as_ref()
            .map(|p| p.value.as_str().to_owned()),
    );
    put(
        &mut fields,
        "hooks",
        defaults.hooks.as_ref().map(|h| h.value.to_string()),
    );
    put(
        &mut fields,
        "backend",
        defaults.backend.as_ref().map(|b| b.value.to_string()),
    );
    for (variable, value) in &defaults.env {
        fields.insert(format!("variable {variable}"), quoted(&value.value));
    }
    put(
        &mut fields,
        "instruction-sources",
        sources(defaults.instruction_sources.as_ref()),
    );
    put(
        &mut fields,
        "skill-sources",
        sources(defaults.skill_sources.as_ref()),
    );
    put(
        &mut fields,
        "preload-skills",
        defaults
            .preload_skills
            .as_ref()
            .map(|skills| listed(&skills.value)),
    );
    fields
}

/// A harness's settings as fields: its pin as `pinned`, and each other key.
fn harness_fields(settings: &HarnessSettings) -> Fields {
    let mut fields = Fields::new();
    let pinned = match (&settings.version, &settings.path) {
        (Some(version), _) => Some(version.value.clone()),
        (None, Some(path)) => Some(path.value.display().to_string()),
        (None, None) => None,
    };
    put(&mut fields, "pinned", pinned);
    put(
        &mut fields,
        "permission-mode",
        settings
            .permission
            .as_ref()
            .map(|p| p.value.as_str().to_owned()),
    );
    put(
        &mut fields,
        "secret-proxy",
        settings
            .secret_proxy
            .as_ref()
            .map(|proxy| proxy.value.to_string()),
    );
    for (variable, value) in &settings.env {
        fields.insert(format!("variable {variable}"), quoted(&value.value));
    }
    for (setting, value) in &settings.settings {
        fields.insert(format!("setting {setting}"), value.value.to_string());
    }
    fields
}
