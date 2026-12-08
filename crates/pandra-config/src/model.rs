//! The typed model of `config.toml`, every value with the place it was written, and how a key of
//! the file is written: a name bare when it can be, an agent identity always quoted.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_net::Destination;
use pandra_package::SkillRef;
use pandra_protocol::{
    AddedSource, Backend, Effort, HarnessKind, InstructionsMode, MemorySize, NetworkPreset,
    PermissionMode, PublishSpec, SecretName, ValueOriginKind,
};
use pandra_secrets::StoreKind;

use crate::{AllowedServers, Located, Location, LogicalSecret, McpConfiguration, ValueSpec};

/// The typed model of `config.toml`, every value with its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Configuration {
    pub(crate) path: Arc<Path>,
    /// `[defaults]`.
    pub defaults: Defaults,
    /// `[targets.<name>]`, by name.
    pub targets: BTreeMap<String, Located<Target>>,
    /// `[harnesses]`.
    pub harnesses: Harnesses,
    /// `[runners]`: program name to the path as written.
    pub runners: BTreeMap<String, Located<PathBuf>>,
    /// `[console]`.
    pub console: Console,
    /// `[nested]`.
    pub nested: Nested,
    /// `[fnox]`.
    pub fnox: Fnox,
    /// `[secrets.<name>]`, by name.
    pub secrets: BTreeMap<SecretName, Located<LogicalSecret>>,
    /// `[mcp.<name>]`, by name.
    pub mcp: BTreeMap<String, Located<McpConfiguration>>,
    /// `[vm]`: the VM of every run on the VM backend.
    pub vm: VmTable,
    /// `[policy]`: what every agent's VM runs may reach.
    pub policy: Policy,
    /// `[agents."<identity>"]`, by the identity as written.
    pub agents: BTreeMap<String, Located<AgentSettings>>,
    /// `[allowed-servers."<identity>".<server>]`: identity, then server, then the record; a
    /// record that does not parse is absent.
    pub allowed_servers: AllowedServers,
    /// Every value written in the file, in file order.
    pub values: Vec<WrittenValue>,
}

impl Configuration {
    pub(crate) fn empty(path: Arc<Path>) -> Self {
        Self {
            path,
            defaults: Defaults::default(),
            targets: BTreeMap::new(),
            harnesses: Harnesses::default(),
            runners: BTreeMap::new(),
            console: Console::default(),
            nested: Nested::default(),
            fnox: Fnox::default(),
            secrets: BTreeMap::new(),
            mcp: BTreeMap::new(),
            vm: VmTable::default(),
            policy: Policy::default(),
            agents: BTreeMap::new(),
            allowed_servers: BTreeMap::new(),
            values: Vec::new(),
        }
    }

    /// The path of the file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file's directory, against which relative paths in it resolve.
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("/"))
    }

    /// Resolves a path written in the file: `~/` against `home`, a relative path against the
    /// file's directory, and an absolute path as it is.
    pub fn resolve_path_in(&self, written: &Path, home: &Path) -> PathBuf {
        resolve_path(self.dir(), written, home)
    }

    /// Whether `[agents]` or `[allowed-servers]` has a table for `name`.
    pub fn uses_name(&self, name: &str) -> bool {
        self.agents.contains_key(name) || self.allowed_servers.contains_key(name)
    }

    /// The settings for `name`, sorted: the dotted keys under `[agents."<name>"]`, and
    /// `allowed-servers.<server>` for each server under `[allowed-servers."<name>"]`.
    pub fn settings_for(&self, name: &str) -> Vec<String> {
        let mut settings = Vec::new();
        if let Some(agent) = self.agents.get(name) {
            let agent = &agent.value;
            if agent.target.is_some() {
                settings.push("target".to_owned());
            }
            if agent.permission.is_some() {
                settings.push("permission-mode".to_owned());
            }
            if agent.hooks.is_some() {
                settings.push("hooks".to_owned());
            }
            if agent.instructions_mode.is_some() {
                settings.push("instructions-mode".to_owned());
            }
            if agent.backend.is_some() {
                settings.push("backend".to_owned());
            }
            let vm = [
                ("vm.image", agent.vm.image.is_some()),
                ("vm.cpus", agent.vm.cpus.is_some()),
                ("vm.memory", agent.vm.memory.is_some()),
            ];
            settings.extend(
                vm.into_iter()
                    .filter(|(_, set)| *set)
                    .map(|(key, _)| key.to_owned()),
            );
            for (variable, spec) in &agent.env {
                let key = format!("env.{}", segment(variable));
                settings.push(match spec.value {
                    ValueSpec::Literal(_) => key,
                    ValueSpec::Secret { .. } => format!("{key}.secret"),
                });
            }
            settings.extend(
                agent
                    .mcp
                    .keys()
                    .map(|server| format!("mcp.{}", segment(server))),
            );
        }
        if let Some(servers) = self.allowed_servers.get(name) {
            settings.extend(
                servers
                    .keys()
                    .map(|server| format!("allowed-servers.{}", segment(server))),
            );
        }
        settings.sort_unstable();
        settings
    }

    /// The names of the logical secrets that the MCP configurations `[agents."<name>"]` names
    /// under `mcp.<server>` use, sorted and without repeats.
    pub fn mcp_secret_names(&self, name: &str) -> BTreeSet<SecretName> {
        self.agent(name)
            .into_iter()
            .flat_map(|agent| agent.value.mcp.values())
            .filter_map(|configuration| self.mcp.get(&configuration.value))
            .flat_map(|configuration| configuration.value.inputs.values())
            .filter_map(|spec| match &spec.value {
                ValueSpec::Secret { name, .. } => Some(name.clone()),
                ValueSpec::Literal(_) => None,
            })
            .collect()
    }

    /// `[harnesses.<kind>]`, when the file has it.
    pub fn harness_settings(&self, kind: HarnessKind) -> Option<&HarnessSettings> {
        self.harnesses.by_kind.get(&kind)
    }

    /// `harnesses.downloads`, else automatic downloads.
    pub fn harness_downloads(&self) -> HarnessDownloads {
        self.harnesses
            .downloads
            .as_ref()
            .map_or(HarnessDownloads::Automatic, |downloads| downloads.value)
    }

    /// `[agents."<identity>"]`.
    pub fn agent(&self, identity: &str) -> Option<&Located<AgentSettings>> {
        self.agents.get(identity)
    }

    /// `[targets.<name>]`.
    pub fn target(&self, name: &str) -> Option<&Located<Target>> {
        self.targets.get(name)
    }

    /// The target a run of the agent `identity` uses when no flag names one: the agent's
    /// `target`, else `defaults.target`, with the table that names it: `Agent` or `Defaults`.
    pub fn implicit_target(&self, identity: &str) -> Option<(&Located<String>, ValueOriginKind)> {
        self.agent(identity)
            .and_then(|agent| agent.value.target.as_ref())
            .map(|name| (name, ValueOriginKind::Agent))
            .or_else(|| {
                self.defaults
                    .target
                    .as_ref()
                    .map(|name| (name, ValueOriginKind::Defaults))
            })
    }

    /// `[secrets.<name>]`.
    pub fn secret(&self, name: &SecretName) -> Option<&Located<LogicalSecret>> {
        self.secrets.get(name)
    }

    /// The stores the file's secrets use.
    pub fn store_kinds(&self) -> BTreeSet<StoreKind> {
        self.secrets
            .values()
            .map(|secret| secret.value.source.kind())
            .collect()
    }
}

/// Resolves `written` as a path of a file in `dir`, with `~/` expanded against `home`.
pub(crate) fn resolve_path(dir: &Path, written: &Path, home: &Path) -> PathBuf {
    if let Ok(rest) = written.strip_prefix("~") {
        return home.join(rest);
    }
    dir.join(written)
}

/// A value as written: the dotted key from the root (non-bare segments quoted), the value as JSON
/// (an inline table is one object), the value's own TOML text, and the line of its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenValue {
    /// The dotted key.
    pub key: String,
    /// The value as JSON; a date or time is its text.
    pub value: serde_json::Value,
    /// The value's TOML text, without the space and comments around it.
    pub text: String,
    /// The line of its key, from 1.
    pub line: u32,
}

/// `[defaults]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Defaults {
    /// `target`.
    pub target: Option<Located<String>>,
    /// `permission-mode`.
    pub permission: Option<Located<PermissionMode>>,
    /// `hooks`: whether the agents' hooks run.
    pub hooks: Option<Located<bool>>,
    /// `backend`.
    pub backend: Option<Located<Backend>>,
    /// `[defaults.env]`: literal values for every run.
    pub env: BTreeMap<String, Located<String>>,
    /// `instruction-sources`.
    pub instruction_sources: Option<Located<Vec<AddedSource>>>,
    /// `skill-sources`.
    pub skill_sources: Option<Located<Vec<AddedSource>>>,
    /// `preload-skills`.
    pub preload_skills: Option<Located<Vec<SkillRef>>>,
}

/// `[vm]`, or an agent's `vm` table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmTable {
    /// `image`, as written.
    pub image: Option<Located<String>>,
    /// `cpus`.
    pub cpus: Option<Located<u32>>,
    /// `memory`.
    pub memory: Option<Located<MemorySize>>,
    /// `kernel`, resolved against the file's directory and the home; only in `[vm]`.
    pub kernel: Option<Located<PathBuf>>,
    /// `guest`, resolved against the file's directory and the home; only in `[vm]`.
    pub guest: Option<Located<PathBuf>>,
    /// `ports`: the guest ports published on the host's loopback.
    pub ports: Vec<Located<PublishSpec>>,
    /// `tokens.<name>`: the tokens for named hosts, by name.
    pub tokens: BTreeMap<String, TokenSettings>,
}

/// `tokens.<name>` of a `vm` table: a token the run's proxy puts in place of its placeholder on
/// the named hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSettings {
    /// `secret`: the logical secret that holds the token.
    pub secret: Located<SecretName>,
    /// `hosts`: the host names it goes to, on port 443, as the network's rules read them (lower
    /// case, without a trailing dot).
    pub hosts: Vec<Located<String>>,
    /// `env`: the guest's variable that holds the placeholder.
    pub env: Option<Located<String>>,
}

/// What a token's host must be.
pub(crate) const TOKEN_HOST: &str = "a token's host is a host name without a port";

/// The name `host`, an entry of a token's `hosts`, stands for, as the run's network rules read
/// it (lower case, without a trailing dot): a host name without a port, never a wildcard, an
/// address, or `localhost`, since the token goes to that one name on port 443.
///
/// # Errors
///
/// [`TOKEN_HOST`], which never repeats the entry.
pub(crate) fn token_host(host: &str) -> Result<String, &'static str> {
    match host.parse::<Destination>() {
        Ok(destination) if !host.contains(':') => match destination.host() {
            pandra_net::HostPattern::Name(name) => Ok(name.clone()),
            _ => Err(TOKEN_HOST),
        },
        _ => Err(TOKEN_HOST),
    }
}

/// `[policy]`, or an agent's `policy` table: the network rules of VM runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Policy {
    /// `network-preset`: the preset.
    pub network: Option<Located<NetworkPreset>>,
    /// `allow-hosts`: destinations added to the preset.
    pub allow_hosts: Vec<Located<Destination>>,
}

/// `[targets.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `harness`.
    pub harness: Located<HarnessKind>,
    /// `provider`.
    pub provider: Option<Located<String>>,
    /// `model`.
    pub model: Option<Located<String>>,
    /// `effort`.
    pub effort: Option<Located<Effort>>,
    /// `args`.
    pub args: Option<Located<Vec<String>>>,
    /// `env.*`; a secret in one of the harness's credential variables is the target's credential.
    pub env: BTreeMap<String, Located<ValueSpec>>,
    /// `harness-features`.
    pub harness_features: Option<Located<Vec<String>>>,
}

/// `[harnesses]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Harnesses {
    /// `downloads`.
    pub downloads: Option<Located<HarnessDownloads>>,
    /// `[harnesses.<kind>]`, by kind.
    pub by_kind: BTreeMap<HarnessKind, HarnessSettings>,
}

/// Whether missing harness versions are downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessDownloads {
    /// When a run needs one.
    Automatic,
    /// Only by `pandra harness install`.
    Manual,
}

/// `[harnesses.<kind>]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HarnessSettings {
    /// Where the table starts.
    pub at: Option<Location>,
    /// `version`.
    pub version: Option<Located<String>>,
    /// `path`, as written.
    pub path: Option<Located<PathBuf>>,
    /// `[harnesses.<kind>.env]`: literal values for every run of the harness.
    pub env: BTreeMap<String, Located<String>>,
    /// `[harnesses.<kind>.settings]`, by top-level key.
    pub settings: BTreeMap<String, Located<serde_json::Value>>,
    /// `secret-proxy`.
    pub secret_proxy: Option<Located<bool>>,
    /// `permission-mode`: the mode of the harness's runs, under the agent's and over the defaults'.
    pub permission: Option<Located<PermissionMode>>,
}

/// `[console]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Console {
    /// `mouse`: whether the console reads the mouse.
    pub mouse: Option<Located<bool>>,
}

/// `[nested]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Nested {
    /// `max-depth`.
    pub max_depth: Option<Located<u32>>,
}

/// `[fnox]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fnox {
    /// `path`, resolved against the file's directory and the home.
    pub path: Option<Located<PathBuf>>,
}

/// `[agents."<identity>"]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentSettings {
    /// `target`.
    pub target: Option<Located<String>>,
    /// `permission-mode`.
    pub permission: Option<Located<PermissionMode>>,
    /// `hooks`: whether the agent's hooks run.
    pub hooks: Option<Located<bool>>,
    /// Whether the agent's instructions replace the harness's built-in instructions.
    pub instructions_mode: Option<Located<InstructionsMode>>,
    /// `backend`.
    pub backend: Option<Located<Backend>>,
    /// `[agents."<identity>".vm]`, which has no `kernel` or `guest`.
    pub vm: VmTable,
    /// `[agents."<identity>".policy]`.
    pub policy: Policy,
    /// `env.*`.
    pub env: BTreeMap<String, Located<ValueSpec>>,
    /// `mcp.<server>`: the MCP configuration each server uses.
    pub mcp: BTreeMap<String, Located<String>>,
    /// `instruction-sources`.
    pub instruction_sources: Option<Located<Vec<AddedSource>>>,
    /// `skill-sources`.
    pub skill_sources: Option<Located<Vec<AddedSource>>>,
    /// `preload-skills`.
    pub preload_skills: Option<Located<Vec<SkillRef>>>,
}

/// Returns an agent identity as a segment of a dotted key, always quoted, as the file writes it: a
/// TOML basic string, where the backslash, the double quote, and control characters are escaped.
pub(crate) fn quoted(identity: &str) -> String {
    let mut text = String::from("\"");
    for c in identity.chars() {
        match c {
            '\\' => text.push_str("\\\\"),
            '"' => text.push_str("\\\""),
            // TOML takes no raw control character but tab in a basic string. Tab and the C1
            // controls are escaped too, since the key is also shown to people; all of them are
            // below U+00A0, so four digits suffice.
            c if c.is_control() => {
                write!(text, "\\u{:04X}", u32::from(c)).expect("writing to a String cannot fail");
            }
            c => text.push(c),
        }
    }
    text.push('"');
    text
}

/// Returns `name` as a segment of a dotted key: bare when it can be, quoted otherwise.
pub(crate) fn segment(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if bare { name.to_owned() } else { quoted(name) }
}
