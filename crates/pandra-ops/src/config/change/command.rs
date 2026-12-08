//! The commands that make the same change as a [`ConfigChange`], which a frontend shows before
//! it saves, so the user can do the same from the command line.

use pandra_config::{
    ConfigEditor, Configuration, KeyPath, McpConfiguration, Replacement, Scope, ServerChange,
    ValueSpec,
};
use pandra_mcp::PackageKind;
use pandra_protocol::{CommandLine, HarnessKind};

use super::{ConfigChange, PartKind, Staged};
use crate::config::mcp::{
    McpSetRequest, McpUseRequest, ReplacementRequest, ServerChangeRequest, accepts, users_of,
};
use crate::config::secret::{SecretSetRequest, StoreChoice};
use crate::config::set::SetValue;
use crate::config::target::{TargetSetRequest, other_keys};
use crate::config::users::References;
use crate::harness::adapter_for;
use crate::harness::pin::UseRequest;
use crate::remedy::{config_command, pandra_command};
use crate::{Context, Force};

impl ConfigChange {
    /// The commands that make this change, `--config-file` repeated as every step repeats it. A
    /// typed value is never among them: its command asks for it. A copy is rebuilt from the source
    /// part as `staged`, the file as the earlier changes left it, holds it; an MCP configuration's
    /// copy that the first of the `later` changes to use it sets is left to that change's command,
    /// which writes the copy merged with its values in one `config mcp set`, so no command allows
    /// the values between; one that `McpUseWhenAccepted` uses first is written by `config set`,
    /// which allows nothing, since that change decides the allowance itself.
    pub(crate) fn command(
        &self,
        cx: &Context,
        own: &Staged,
        staged: &ConfigEditor,
        later: &[ConfigChange],
    ) -> Vec<CommandLine> {
        let words: Vec<Vec<String>> = match self {
            // The harness's own commands, not `config` ones.
            Self::HarnessUse(request) => return vec![harness_use(cx, request)],
            Self::HarnessUnuse(harness) => {
                return vec![pandra_command(cx, ["harness", "unuse", harness.as_str()])];
            }
            Self::SecretSet(request) => vec![secret_set(request)],
            Self::SecretRemove(name, force) => vec![forced(
                words(["secret", "remove", name.as_str()]),
                *force,
                staged,
                self,
            )],
            Self::TargetSet(request) => vec![target_set(request)],
            Self::TargetUse(request) => {
                let mut words = words(["target", "use", request.name.as_str()]);
                if let Some(agent) = &request.agent {
                    words.extend(["--agent".to_owned(), agent.clone()]);
                }
                vec![words]
            }
            Self::TargetRemove(request) => vec![forced(
                words(["target", "remove", &request.name]),
                request.force,
                staged,
                self,
            )],
            Self::McpSet(request) => {
                let existing = staged.validate().ok();
                let existing = existing
                    .as_ref()
                    .and_then(|config| config.mcp.get(&request.name));
                vec![mcp_set(&merged(request, existing.map(|e| &e.value)))]
            }
            Self::McpUse(request) => vec![mcp_use(request)],
            // The check its edit makes, on the file as the edit will read it.
            Self::McpUseWhenAccepted(request) => match own {
                Staged::Mcp(mcp) if accepts(cx, staged, request, mcp).unwrap_or_default() => {
                    vec![mcp_use(request)]
                }
                _ => vec![words([
                    "set",
                    "--agent",
                    &request.agent,
                    &KeyPath::new(["mcp", request.server.as_str()]).to_string(),
                    &request.name,
                ])],
            },
            Self::McpRemove(name, force) => {
                vec![forced(words(["mcp", "remove", name]), *force, staged, self)]
            }
            Self::Set(request) => {
                let mut words = words(["set"]);
                words.extend(scope(&request.scope));
                match &request.value {
                    SetValue::Text(value) => {
                        words.push(request.key.clone());
                        // A value such as `--json` would read as an option.
                        if value.starts_with('-') {
                            words.push("--".to_owned());
                        }
                        words.push(value.clone());
                    }
                    SetValue::Secret(name) => words.extend([
                        "--secret".to_owned(),
                        name.as_str().to_owned(),
                        request.key.clone(),
                    ]),
                }
                vec![words]
            }
            Self::Unset(request) => {
                let mut words = words(["unset"]);
                words.extend(scope(&request.scope));
                words.push(request.key.clone());
                vec![words]
            }
            Self::Copy { part, from, to } => copy_commands(staged, later, part, from, to),
        };
        words
            .into_iter()
            .map(|words| config_command(cx, words))
            .collect()
    }
}

/// `harness use` of a version or a path.
fn harness_use(cx: &Context, request: &UseRequest) -> CommandLine {
    let words = match request {
        UseRequest::Version { harness, version } => {
            vec![format!("{harness}@{}", version.as_str())]
        }
        UseRequest::Path { harness, path } => vec![
            harness.to_string(),
            "--path".to_owned(),
            path.to_string_lossy().into_owned(),
        ],
    };
    pandra_command(
        cx,
        ["harness".to_owned(), "use".to_owned()]
            .into_iter()
            .chain(words),
    )
}

/// The first of `changes` that sets or assigns the MCP configuration `name`.
fn first_use<'a>(changes: &'a [ConfigChange], name: &str) -> Option<&'a ConfigChange> {
    changes.iter().find(|change| match change {
        ConfigChange::McpSet(request) => request.name == name,
        ConfigChange::McpUse(request) | ConfigChange::McpUseWhenAccepted(request) => {
            request.name == name
        }
        _ => false,
    })
}

/// `config mcp use NAME --agent AGENT --server SERVER`.
fn mcp_use(request: &McpUseRequest) -> Vec<String> {
    words([
        "mcp",
        "use",
        &request.name,
        "--agent",
        &request.agent,
        "--server",
        &request.server,
    ])
}

/// Owned words.
fn words<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    words.into_iter().map(str::to_owned).collect()
}

/// `--agent REF` or `--target NAME`, or nothing for the root.
fn scope(scope: &Scope) -> Vec<String> {
    match scope {
        Scope::Root => Vec::new(),
        Scope::Agent(reference) => vec!["--agent".to_owned(), reference.clone()],
        Scope::Target(name) => vec!["--target".to_owned(), name.clone()],
    }
}

/// `secret set NAME` with the store's flags; a value given or piped is asked for again.
fn secret_set(request: &SecretSetRequest) -> Vec<String> {
    let mut words = words(["secret", "set", request.name.as_str()]);
    let mut flag = |name: &str, value: &str| {
        words.extend([format!("--{name}"), value.to_owned()]);
    };
    match &request.store {
        None => {}
        // A value given or piped is never in a command: `--keychain` asks for it again.
        Some(StoreChoice::Keychain) if request.replace.replaces() => {
            words.extend(["--keychain".to_owned(), "--replace".to_owned()]);
        }
        Some(StoreChoice::Keychain) => words.push("--keychain".to_owned()),
        Some(StoreChoice::AwsSecretsManager {
            reference,
            json_key,
            region,
            profile,
        }) => {
            flag("aws-secrets-manager", reference);
            for (name, value) in [
                ("json-key", json_key),
                ("region", region),
                ("profile", profile),
            ] {
                if let Some(value) = value {
                    flag(name, value);
                }
            }
        }
        Some(StoreChoice::OnePassword { reference, account }) => {
            flag("1password", reference);
            if let Some(account) = account {
                flag("account", account);
            }
        }
        Some(StoreChoice::Bitwarden { item }) => flag("bitwarden", item),
        Some(StoreChoice::Env { var }) => flag("env", var),
        Some(StoreChoice::File { path }) => flag("file", &path.to_string_lossy()),
        Some(StoreChoice::Command { command }) => flag("command", command),
    }
    words
}

/// `target set NAME` with the request's keys and credential.
fn target_set(request: &TargetSetRequest) -> Vec<String> {
    let mut words = other_keys(request, request.harness.map(HarnessKind::as_str))
        .unwrap_or_else(|| words(["target", "set", request.name.as_str()]));
    if let Some(login) = request.login {
        words.extend(["--login".to_owned(), login.as_str().to_owned()]);
    }
    if let Some(url) = &request.base_url {
        words.extend(["--base-url".to_owned(), url.clone()]);
    }
    if let Some(secret) = &request.secret {
        words.extend(["--secret".to_owned(), secret.as_str().to_owned()]);
    }
    words
}

/// `mcp set NAME --agent AGENT --server SERVER` with the request's values and change.
pub(crate) fn mcp_set(request: &McpSetRequest) -> Vec<String> {
    let mut words = words([
        "mcp",
        "set",
        &request.name,
        "--agent",
        &request.agent,
        "--server",
        &request.server,
    ]);
    let pair = |flag: &str, key: &str, value: &str| [format!("--{flag}"), format!("{key}={value}")];
    for (input, secret) in &request.secrets {
        words.extend(pair("secret", input, secret.as_str()));
    }
    for (input, format) in &request.formats {
        words.extend(pair("format", input, format.as_str()));
    }
    for (input, value) in &request.values {
        words.extend(pair("value", input, value));
    }
    match &request.change {
        None => {}
        Some(ServerChangeRequest::Method(method)) => {
            words.extend(["--method".to_owned(), method.clone()]);
        }
        Some(ServerChangeRequest::Replace(replacement)) => match replacement {
            ReplacementRequest::Package {
                kind,
                name,
                version,
                env,
                args,
            } => {
                words.extend([
                    "--package".to_owned(),
                    package(*kind, name, version.as_deref()),
                ]);
                runs(&mut words, env, args);
            }
            ReplacementRequest::Url {
                url,
                transport,
                headers,
            } => {
                words.extend([
                    "--url".to_owned(),
                    url.clone(),
                    "--transport".to_owned(),
                    transport.as_str().to_owned(),
                ]);
                for (name, value) in headers {
                    words.extend(pair("header", name, value));
                }
            }
            ReplacementRequest::Command { program, env, args } => {
                words.extend(["--command".to_owned(), program.clone()]);
                runs(&mut words, env, args);
            }
        },
    }
    words
}

/// `--server-env NAME=VALUE` for each of `env`, then `-- ARGS`.
fn runs(words: &mut Vec<String>, env: &[(String, String)], args: &[String]) {
    for (name, value) in env {
        words.extend(["--server-env".to_owned(), format!("{name}={value}")]);
    }
    if !args.is_empty() {
        words.push("--".to_owned());
        words.extend(args.iter().cloned());
    }
}

/// `--package`'s value: `npm:NAME@VERSION`, `pypi:NAME@VERSION`, or `oci:IMAGE:TAG`, a digest
/// after `@`.
fn package(kind: PackageKind, name: &str, version: Option<&str>) -> String {
    match (kind, version) {
        (PackageKind::Oci, Some(digest)) if digest.contains(':') => format!("oci:{name}@{digest}"),
        (PackageKind::Oci, Some(tag)) => format!("oci:{name}:{tag}"),
        (kind, Some(version)) => format!("{}:{name}@{version}", kind.as_str()),
        (kind, None) => format!("{}:{name}", kind.as_str()),
    }
}

/// The commands that rebuild part `from` of `config` under the name `to`: the part's own command
/// for the keys it writes, then one `config set` for each other key.
fn copy(config: &Configuration, part: &PartKind, from: &str, to: &str) -> Vec<Vec<String>> {
    match part {
        PartKind::Target => {
            let Some(source) = config.targets.get(from) else {
                return Vec::new();
            };
            let source = &source.value;
            let request = TargetSetRequest {
                name: to.to_owned(),
                harness: Some(source.harness.value),
                provider: source.provider.as_ref().map(|p| p.value.clone()),
                model: source.model.as_ref().map(|m| m.value.clone()),
                effort: source.effort.as_ref().map(|e| e.value),
                args: source.args.as_ref().map(|a| a.value.clone()),
                harness_features: source.harness_features.as_ref().map(|f| f.value.clone()),
                ..TargetSetRequest::default()
            };
            let mut commands = vec![target_set(&request)];
            // A gateway's base URL first, from a secret or not: its token needs the URL beside it
            // in each command's file.
            let base_urls: Vec<&str> = adapter_for(source.harness.value)
                .map_or_default(|adapter| adapter.rules().credential_methods)
                .iter()
                .filter_map(|method| method.base_url_variable)
                .collect();
            let mut env: Vec<_> = source.env.iter().collect();
            env.sort_by_key(|(variable, _)| !base_urls.contains(&variable.as_str()));
            for (variable, spec) in env {
                let key = format!("env.{variable}");
                let mut words = words(["set", "--target", to]);
                match &spec.value {
                    ValueSpec::Literal(text) => words.extend([key, text.clone()]),
                    ValueSpec::Secret { name, .. } => {
                        words.extend(["--secret".to_owned(), name.as_str().to_owned(), key]);
                    }
                }
                commands.push(words);
            }
            commands
        }
        PartKind::Mcp { agent, server } => {
            let Some(source) = config.mcp.get(from) else {
                return Vec::new();
            };
            let request = McpSetRequest {
                name: to.to_owned(),
                agent: agent.clone(),
                server: server.clone(),
                secrets: Vec::new(),
                formats: Vec::new(),
                values: Vec::new(),
                change: None,
            };
            vec![mcp_set(&merged(&request, Some(&source.value)))]
        }
    }
}

/// The commands of a copy of `from` as `to`, from the file as `staged` holds it: none for an MCP
/// configuration that the first of the `later` changes to use it sets, which writes it with its
/// values in one `config mcp set`; `config set` writes for one that `McpUseWhenAccepted` uses
/// first, which decides the allowance itself; otherwise the commands that rebuild the part.
fn copy_commands(
    staged: &ConfigEditor,
    later: &[ConfigChange],
    part: &PartKind,
    from: &str,
    to: &str,
) -> Vec<Vec<String>> {
    let first = match part {
        PartKind::Mcp { .. } => first_use(later, to),
        PartKind::Target => None,
    };
    if matches!(first, Some(ConfigChange::McpSet(_))) {
        return Vec::new();
    }
    // The edit refuses a file that breaks a rule before any command is shown.
    let Ok(config) = staged.validate() else {
        return Vec::new();
    };
    if matches!(first, Some(ConfigChange::McpUseWhenAccepted(_)))
        && let Some(commands) = copy_in_file(&config, from, to)
    {
        return commands;
    }
    copy(&config, part, from, to)
}

/// The `config set` commands that write the MCP configuration `from` again as `to`, in the file
/// alone: each input, a secret's name and template, and the execution method. `None` for one
/// with a replacement, whose lists `config set` cannot write.
fn copy_in_file(config: &Configuration, from: &str, to: &str) -> Option<Vec<Vec<String>>> {
    let source = &config.mcp.get(from)?.value;
    let key = |segments: &[&str]| {
        let mut path = vec!["mcp", to];
        path.extend_from_slice(segments);
        KeyPath::new(path).to_string()
    };
    let mut commands = Vec::new();
    for (input, spec) in &source.inputs {
        match &spec.value {
            ValueSpec::Literal(text) => {
                commands.push(words(["set", &key(&["inputs", input]), text]));
            }
            ValueSpec::Secret { name, format } => {
                let secret = key(&["inputs", input, "secret"]);
                commands.push(words(["set", &secret, name.as_str()]));
                if let Some(format) = format {
                    let template = key(&["inputs", input, "format"]);
                    commands.push(words(["set", &template, format.as_str()]));
                }
            }
        }
    }
    match source.change.as_ref().map(|change| &change.value) {
        None => {}
        Some(ServerChange::Method(method)) => {
            commands.push(words(["set", &key(&["method"]), method]));
        }
        Some(ServerChange::Replace(_)) => return None,
    }
    Some(commands)
}

/// `request` with the inputs and the change of `existing` it does not give itself, as
/// `config mcp set` merges them into the configuration it writes.
fn merged(request: &McpSetRequest, existing: Option<&McpConfiguration>) -> McpSetRequest {
    let mut merged = request.clone();
    let Some(existing) = existing else {
        return merged;
    };
    let given = |input: &str| {
        request.secrets.iter().any(|(name, _)| name == input)
            || request.values.iter().any(|(name, _)| name == input)
    };
    for (input, spec) in existing.inputs.iter().filter(|(input, _)| !given(input)) {
        match &spec.value {
            ValueSpec::Literal(text) => merged.values.push((input.clone(), text.clone())),
            ValueSpec::Secret { name, format } => {
                merged.secrets.push((input.clone(), name.clone()));
                if let Some(format) = format {
                    merged.formats.push((input.clone(), format.clone()));
                }
            }
        }
    }
    if merged.change.is_none() {
        merged.change = existing.change.as_ref().map(|change| match &change.value {
            ServerChange::Method(method) => ServerChangeRequest::Method(method.clone()),
            ServerChange::Replace(replacement) => {
                ServerChangeRequest::Replace(replacement_request(replacement))
            }
        });
    }
    merged
}

/// The request that writes `replacement` again.
fn replacement_request(replacement: &Replacement) -> ReplacementRequest {
    match replacement {
        Replacement::Package {
            kind,
            name,
            version,
            args,
            env,
        } => ReplacementRequest::Package {
            kind: *kind,
            name: name.clone(),
            version: Some(version.clone()),
            env: env
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect(),
            args: args.clone(),
        },
        Replacement::Remote {
            url,
            transport,
            headers,
        } => ReplacementRequest::Url {
            url: url.clone(),
            transport: *transport,
            headers: headers.clone(),
        },
        Replacement::Command(command) => ReplacementRequest::Command {
            program: command.program.clone(),
            env: command.env.clone(),
            args: command.args.clone(),
        },
    }
}

/// `words` with `--force` when `force` is [`Force::Yes`] and the part `removal` takes is in use in
/// `staged`: a part nothing names is removed without it, as the user would type it.
fn forced(
    mut words: Vec<String>,
    force: Force,
    staged: &ConfigEditor,
    removal: &ConfigChange,
) -> Vec<String> {
    if force == Force::Yes && in_use(staged, removal) {
        words.push("--force".to_owned());
    }
    words
}

/// Whether another key of `staged`, the file as the earlier changes left it, names the part
/// `removal` takes. A file that breaks a rule counts as naming none: the edit refuses it before
/// any command is shown.
fn in_use(staged: &ConfigEditor, removal: &ConfigChange) -> bool {
    let Ok(config) = staged.validate() else {
        return false;
    };
    let references = References::of(&config);
    match removal {
        ConfigChange::SecretRemove(name, _) => !references.secret(name).is_empty(),
        ConfigChange::TargetRemove(request) => !references.target(&request.name).is_empty(),
        ConfigChange::McpRemove(name, _) => !users_of(&config, name).is_empty(),
        _ => false,
    }
}
