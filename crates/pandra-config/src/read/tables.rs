//! Reading the tables of the file into the model: the defaults, targets, harnesses, nesting, and
//! agents, and the checks of the names they refer to.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use pandra_package::EnvVarName;
use pandra_protocol::{Backend, Effort, HarnessKind, MemorySize, SecretName};
use toml_edit::{Item, TableLike};

use super::{
    INSTRUCTION_SOURCES, NAME_GRAMMAR, Rule, SKILL_SOURCES, VARIABLE_NAME, Walk, item_json,
};
use crate::Located;
use crate::model::{
    AgentSettings, Configuration, Defaults, HarnessDownloads, HarnessSettings, Target,
    TokenSettings, VmTable, quoted, resolve_path, segment, token_host,
};
use crate::sources::ValueSpec;

impl Walk<'_> {
    pub(super) fn defaults(&mut self, table: &dyn TableLike) -> Defaults {
        let mut defaults = Defaults::default();
        for (name, item, line) in self.entries(table) {
            let key = format!("defaults.{}", segment(name));
            match name {
                "target" => {
                    defaults.target = self.string(&key, line, item).map(|t| self.located(t, line));
                }
                "permission-mode" => defaults.permission = self.permission(&key, line, item),
                "hooks" => {
                    defaults.hooks = self
                        .boolean(&key, line, item)
                        .map(|b| self.located(b, line));
                }
                "backend" => defaults.backend = self.backend(&key, line, item),
                "env" => defaults.env = self.literal_env(&key, line, item),
                "instruction-sources" => {
                    defaults.instruction_sources =
                        self.sources(&key, line, item, INSTRUCTION_SOURCES);
                }
                "skill-sources" => {
                    defaults.skill_sources = self.sources(&key, line, item, SKILL_SOURCES);
                }
                "preload-skills" => defaults.preload_skills = self.skill_names(&key, line, item),
                _ => self.issue(key, line, Rule::UnknownKey),
            }
        }
        defaults
    }

    /// A layer that takes literal values only.
    fn literal_env(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
    ) -> BTreeMap<String, Located<String>> {
        let mut env = BTreeMap::new();
        let Some(table) = self.table(key, line, item) else {
            return env;
        };
        for (name, item, line) in self.entries(table) {
            let variable_key = format!("{key}.{}", segment(name));
            if EnvVarName::from_str(name).is_err() {
                self.issue(variable_key, line, VARIABLE_NAME);
                continue;
            }
            match item.as_str() {
                Some(value) => {
                    env.insert(name.to_owned(), self.located(value.to_owned(), line));
                }
                None => self.shape(
                    variable_key,
                    line,
                    "a string (this layer takes literal values only)",
                ),
            }
        }
        env
    }

    /// A layer whose values are literals or `{ secret = NAME }`.
    fn env_specs(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
    ) -> BTreeMap<String, Located<ValueSpec>> {
        let mut env = BTreeMap::new();
        let Some(table) = self.table(key, line, item) else {
            return env;
        };
        for (name, item, line) in self.entries(table) {
            let variable_key = format!("{key}.{}", segment(name));
            if EnvVarName::from_str(name).is_err() {
                self.issue(variable_key, line, VARIABLE_NAME);
                continue;
            }
            let spec = match item.as_str() {
                Some(value) => Some(ValueSpec::Literal(value.to_owned())),
                None => self
                    .secret_ref(
                        &variable_key,
                        line,
                        item,
                        "a string or a table { secret = NAME }",
                    )
                    .map(|name| ValueSpec::Secret { name, format: None }),
            };
            if let Some(spec) = spec {
                env.insert(name.to_owned(), self.located(spec, line));
            }
        }
        env
    }

    /// `{ secret = NAME }`.
    fn secret_ref(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        expected: &'static str,
    ) -> Option<SecretName> {
        let Some(table) = item.as_table_like() else {
            self.shape(key, line, expected);
            return None;
        };
        let [name] = self.fields(key, line, table, ["secret"], 1);
        let name = name?;
        let parsed = SecretName::try_new(&name).ok();
        if parsed.is_none() {
            self.issue(format!("{key}.secret"), line, NAME_GRAMMAR);
        }
        parsed
    }

    pub(super) fn target(
        &mut self,
        name: &str,
        table: &dyn TableLike,
        table_line: u32,
    ) -> Option<Target> {
        let prefix = format!("targets.{}", segment(name));
        let mut harness = None;
        let mut target = Target {
            harness: self.located(HarnessKind::ClaudeCode, table_line),
            provider: None,
            model: None,
            effort: None,
            args: None,
            env: BTreeMap::new(),
            harness_features: None,
        };
        for (field, item, line) in self.entries(table) {
            let key = format!("{prefix}.{}", segment(field));
            match field {
                "harness" => {
                    harness = Some(self.parsed(
                        &key,
                        line,
                        item,
                        "claude-code, codex, pi, or antigravity",
                    ));
                }
                "provider" => {
                    target.provider = self.string(&key, line, item).map(|p| self.located(p, line));
                }
                "model" => {
                    target.model = self.string(&key, line, item).map(|m| self.located(m, line));
                }
                "effort" => {
                    target.effort =
                        self.parsed::<Effort>(&key, line, item, "low, medium, high, xhigh, or max");
                }
                "args" => {
                    target.args = self
                        .strings(&key, line, item)
                        .map(|a| self.located(a, line));
                }
                "harness-features" => {
                    target.harness_features = self
                        .strings(&key, line, item)
                        .map(|f| self.located(f, line));
                }
                "env" => target.env = self.env_specs(&key, line, item),
                _ => self.issue(key, line, Rule::UnknownKey),
            }
        }
        let Some(harness) = harness else {
            self.issue(format!("{prefix}.harness"), table_line, Rule::MissingKey);
            return None;
        };
        target.harness = harness?;
        Some(target)
    }

    pub(super) fn harnesses(&mut self, table: &dyn TableLike, config: &mut Configuration) {
        for (name, item, line) in self.entries(table) {
            let key = format!("harnesses.{}", segment(name));
            if name == "downloads" {
                let choices = [
                    ("automatic", HarnessDownloads::Automatic),
                    ("manual", HarnessDownloads::Manual),
                ];
                let downloads = self.choice(&key, line, item, &choices, "automatic or manual");
                config.harnesses.downloads = downloads.map(|d| self.located(d, line));
                continue;
            }
            let Ok(kind) = name.parse::<HarnessKind>() else {
                self.invalid(key, line, "claude-code, codex, pi, or antigravity");
                continue;
            };
            let Some(table) = self.table(&key, line, item) else {
                continue;
            };
            let mut settings = HarnessSettings {
                at: Some(self.at(line)),
                ..HarnessSettings::default()
            };
            for (field, item, field_line) in self.entries(table) {
                let field_key = format!("{key}.{}", segment(field));
                match field {
                    "version" => {
                        settings.version = self
                            .string(&field_key, field_line, item)
                            .map(|v| self.located(v, field_line));
                    }
                    "path" => {
                        settings.path = self
                            .string(&field_key, field_line, item)
                            .map(|p| self.located(PathBuf::from(p), field_line));
                    }
                    "env" => settings.env = self.literal_env(&field_key, field_line, item),
                    "settings" => {
                        if let Some(table) = self.table(&field_key, field_line, item) {
                            for (setting, item, setting_line) in self.entries(table) {
                                if let Some(value) = item_json(item) {
                                    settings.settings.insert(
                                        setting.to_owned(),
                                        self.located(value, setting_line),
                                    );
                                }
                            }
                        }
                    }
                    "permission-mode" => {
                        settings.permission = self.permission(&field_key, field_line, item);
                    }
                    "secret-proxy" => {
                        settings.secret_proxy = self
                            .boolean(&field_key, field_line, item)
                            .map(|b| self.located(b, field_line));
                    }
                    _ => self.issue(field_key, field_line, Rule::UnknownKey),
                }
            }
            if settings.version.is_some() && settings.path.is_some() {
                self.invalid(key, line, "version or path, not both");
            }
            config.harnesses.by_kind.insert(kind, settings);
        }
    }

    pub(super) fn console(&mut self, table: &dyn TableLike, config: &mut Configuration) {
        for (name, item, line) in self.entries(table) {
            let key = format!("console.{}", segment(name));
            match name {
                "mouse" => {
                    config.console.mouse = self
                        .boolean(&key, line, item)
                        .map(|mouse| self.located(mouse, line));
                }
                _ => self.issue(key, line, Rule::UnknownKey),
            }
        }
    }

    pub(super) fn nested(&mut self, table: &dyn TableLike, config: &mut Configuration) {
        for (name, item, line) in self.entries(table) {
            let key = format!("nested.{}", segment(name));
            match name {
                "max-depth" => {
                    match item
                        .as_integer()
                        .and_then(|depth| u32::try_from(depth).ok())
                    {
                        None => self.shape(key, line, "an integer from 0 to 1000"),
                        Some(depth) if depth > MAX_DEPTH => {
                            self.invalid(key, line, "0 to 1000");
                        }
                        Some(depth) => config.nested.max_depth = Some(self.located(depth, line)),
                    }
                }
                _ => self.issue(key, line, Rule::UnknownKey),
            }
        }
    }

    pub(super) fn agent(&mut self, identity: &str, table: &dyn TableLike) -> AgentSettings {
        let prefix = format!("agents.{}", quoted(identity));
        let mut agent = AgentSettings::default();
        for (name, item, line) in self.entries(table) {
            let key = format!("{prefix}.{}", segment(name));
            match name {
                "target" => {
                    agent.target = self.string(&key, line, item).map(|t| self.located(t, line));
                }
                "permission-mode" => agent.permission = self.permission(&key, line, item),
                "hooks" => {
                    agent.hooks = self
                        .boolean(&key, line, item)
                        .map(|b| self.located(b, line));
                }
                "instructions-mode" => {
                    agent.instructions_mode = self.instructions_mode(&key, line, item);
                }
                "backend" => agent.backend = self.backend(&key, line, item),
                "vm" => {
                    if let Some(table) = self.table(&key, line, item) {
                        agent.vm = self.vm(&key, table, None);
                    }
                }
                "policy" => {
                    if let Some(table) = self.table(&key, line, item) {
                        agent.policy = self.policy(&key, table);
                    }
                }
                "env" => agent.env = self.env_specs(&key, line, item),
                "instruction-sources" => {
                    agent.instruction_sources = self.sources(&key, line, item, INSTRUCTION_SOURCES);
                }
                "skill-sources" => {
                    agent.skill_sources = self.sources(&key, line, item, SKILL_SOURCES);
                }
                "preload-skills" => agent.preload_skills = self.skill_names(&key, line, item),
                "mcp" => {
                    let Some(servers) = self.table(&key, line, item) else {
                        continue;
                    };
                    for (server, item, server_line) in self.entries(servers) {
                        let server_key = format!("{key}.{}", segment(server));
                        if let Some(name) = self.string(&server_key, server_line, item) {
                            agent
                                .mcp
                                .insert(server.to_owned(), self.located(name, server_line));
                        }
                    }
                }
                _ => self.issue(key, line, Rule::UnknownKey),
            }
        }
        agent
    }

    fn backend(&mut self, key: &str, line: u32, item: &Item) -> Option<Located<Backend>> {
        let choices = Backend::ALL.map(|backend| (backend.as_str(), backend));
        let backend = self.choice(key, line, item, &choices, "host or vm")?;
        Some(self.located(backend, line))
    }

    /// The `vm` table at `key`; `paths`, the file's directory and the home, resolve `kernel` and
    /// `guest`, which only `[vm]` takes.
    pub(super) fn vm(
        &mut self,
        key: &str,
        table: &dyn TableLike,
        paths: Option<(&Path, &Path)>,
    ) -> VmTable {
        let mut vm = VmTable::default();
        for (name, item, line) in self.entries(table) {
            let field_key = format!("{key}.{}", segment(name));
            match (name, paths) {
                ("image", _) => {
                    vm.image = self
                        .string(&field_key, line, item)
                        .map(|image| self.located(image, line));
                }
                ("cpus", _) => match item.as_integer().and_then(|cpus| u32::try_from(cpus).ok()) {
                    None => self.shape(field_key, line, "an integer from 1 to 1000"),
                    Some(cpus) if !(1..=MAX_CPUS).contains(&cpus) => {
                        self.invalid(field_key, line, "1 to 1000");
                    }
                    Some(cpus) => vm.cpus = Some(self.located(cpus, line)),
                },
                ("memory", _) => {
                    vm.memory = self.parsed::<MemorySize>(
                        &field_key,
                        line,
                        item,
                        "a size in MiB or GiB, such as \"512MiB\" or \"8GiB\"",
                    );
                }
                ("ports", _) => {
                    vm.ports = self.parsed_list(&field_key, line, item, "published port");
                }
                ("tokens", _) => vm.tokens = self.tokens(&field_key, line, item),
                ("kernel" | "guest", Some((dir, home))) => {
                    let Some(path) = self.string(&field_key, line, item) else {
                        continue;
                    };
                    let path = Some(self.located(resolve_path(dir, Path::new(&path), home), line));
                    if name == "kernel" {
                        vm.kernel = path;
                    } else {
                        vm.guest = path;
                    }
                }
                _ => self.issue(field_key, line, Rule::UnknownKey),
            }
        }
        vm
    }

    /// The `tokens` table at `key`, each token written under a header or inline: `secret` and a
    /// `hosts` list that is not empty are required, each host a name without a port, and `env` a
    /// variable's name.
    fn tokens(&mut self, key: &str, line: u32, item: &Item) -> BTreeMap<String, TokenSettings> {
        let mut tokens = BTreeMap::new();
        let Some(table) = self.table(key, line, item) else {
            return tokens;
        };
        for (name, item, line) in self.entries(table) {
            let token_key = format!("{key}.{}", segment(name));
            let Some(fields) = self.table(&token_key, line, item) else {
                continue;
            };
            let (mut secret, mut hosts, mut env) = (None, None, None);
            for (field, item, field_line) in self.entries(fields) {
                let field_key = format!("{token_key}.{}", segment(field));
                match field {
                    "secret" => {
                        let Some(text) = self.string(&field_key, field_line, item) else {
                            continue;
                        };
                        match SecretName::try_new(&text) {
                            Ok(name) => secret = Some(self.located(name, field_line)),
                            Err(_) => self.issue(field_key, field_line, NAME_GRAMMAR),
                        }
                    }
                    "hosts" => hosts = self.token_hosts(&field_key, field_line, item),
                    "env" => {
                        let Some(text) = self.string(&field_key, field_line, item) else {
                            continue;
                        };
                        if EnvVarName::from_str(&text).is_ok() {
                            env = Some(self.located(text, field_line));
                        } else {
                            self.issue(field_key, field_line, VARIABLE_NAME);
                        }
                    }
                    _ => self.issue(field_key, field_line, Rule::UnknownKey),
                }
            }
            for (field, present) in [
                ("secret", fields.contains_key("secret")),
                ("hosts", fields.contains_key("hosts")),
            ] {
                if !present {
                    self.issue(format!("{token_key}.{field}"), line, Rule::MissingKey);
                }
            }
            if let (Some(secret), Some(hosts)) = (secret, hosts) {
                tokens.insert(name.to_owned(), TokenSettings { secret, hosts, env });
            }
        }
        tokens
    }

    /// A token's `hosts` at `key`: a list that is not empty, each entry a host name without a
    /// port, kept as the network's rules read it, or one issue at `key`.
    fn token_hosts(&mut self, key: &str, line: u32, item: &Item) -> Option<Vec<Located<String>>> {
        let texts = self.strings(key, line, item)?;
        if texts.is_empty() {
            self.invalid(key, line, "a list of at least one host name");
            return None;
        }
        match texts
            .iter()
            .map(|host| token_host(host))
            .collect::<Result<Vec<String>, _>>()
        {
            Ok(hosts) => Some(
                hosts
                    .into_iter()
                    .map(|host| self.located(host, line))
                    .collect(),
            ),
            Err(reason) => {
                self.issue(
                    key,
                    line,
                    Rule::Unparsed {
                        what: "token host",
                        reason: reason.to_owned(),
                    },
                );
                None
            }
        }
    }

    /// The references between parts: targets named by `target` keys and secrets named by
    /// `{ secret = }`.
    pub(super) fn references(&mut self, config: &Configuration) {
        let mut target_refs = Vec::new();
        if let Some(target) = &config.defaults.target {
            target_refs.push(("defaults.target".to_owned(), target));
        }
        let mut secret_refs: Vec<(String, u32, &SecretName)> = Vec::new();
        for (name, target) in &config.targets {
            let prefix = format!("targets.{}", segment(name));
            env_refs(&prefix, &target.value.env, &mut secret_refs);
        }
        for (name, mcp) in &config.mcp {
            let prefix = format!("mcp.{}.inputs", segment(name));
            for (input, spec) in &mcp.value.inputs {
                if let ValueSpec::Secret { name, .. } = &spec.value {
                    let key = format!("{prefix}.{}", segment(input));
                    secret_refs.push((key, spec.at.line, name));
                }
            }
        }
        token_refs("vm", &config.vm, &mut secret_refs);
        let mut mcp_refs = Vec::new();
        for (identity, agent) in &config.agents {
            let prefix = format!("agents.{}", quoted(identity));
            if let Some(target) = &agent.value.target {
                target_refs.push((format!("{prefix}.target"), target));
            }
            env_refs(&prefix, &agent.value.env, &mut secret_refs);
            token_refs(&format!("{prefix}.vm"), &agent.value.vm, &mut secret_refs);
            for (server, name) in &agent.value.mcp {
                mcp_refs.push((format!("{prefix}.mcp.{}", segment(server)), name));
            }
        }
        for (key, name) in mcp_refs {
            if !self
                .declared
                .contains(&("mcp configuration", name.value.clone()))
            {
                self.issue(
                    key,
                    name.at.line,
                    Rule::UndefinedReference {
                        kind: "mcp configuration",
                        name: name.value.clone(),
                    },
                );
            }
        }
        for (key, target) in target_refs {
            if !self.declared.contains(&("target", target.value.clone())) {
                self.issue(
                    key,
                    target.at.line,
                    Rule::UndefinedReference {
                        kind: "target",
                        name: target.value.clone(),
                    },
                );
            }
        }
        for (key, line, name) in secret_refs {
            if config.secrets.contains_key(name)
                || self
                    .declared
                    .contains(&("secret", name.as_str().to_owned()))
            {
                continue;
            }
            self.issue(
                key,
                line,
                Rule::UndefinedReference {
                    kind: "secret",
                    name: name.as_str().to_owned(),
                },
            );
        }
    }
}

/// The deepest `nested.max-depth` the file may set.
const MAX_DEPTH: u32 = 1000;

/// The most `cpus` a `vm` table may set.
const MAX_CPUS: u32 = 1000;

/// The secrets the tokens of the `vm` table at `prefix` name, for the reference checks.
fn token_refs<'c>(prefix: &str, vm: &'c VmTable, out: &mut Vec<(String, u32, &'c SecretName)>) {
    for (name, token) in &vm.tokens {
        out.push((
            format!("{prefix}.tokens.{}.secret", segment(name)),
            token.secret.at.line,
            &token.secret.value,
        ));
    }
}

/// The `{ secret = }` values of an `env` layer, for the reference checks.
fn env_refs<'c>(
    prefix: &str,
    env: &'c BTreeMap<String, Located<ValueSpec>>,
    out: &mut Vec<(String, u32, &'c SecretName)>,
) {
    for (variable, spec) in env {
        if let ValueSpec::Secret { name, .. } = &spec.value {
            out.push((
                format!("{prefix}.env.{}", segment(variable)),
                spec.at.line,
                name,
            ));
        }
    }
}
