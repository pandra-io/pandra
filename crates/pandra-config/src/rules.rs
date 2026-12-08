//! The checks that depend on what a harness adapter knows: reserved variable and settings names,
//! `harness-features` names, and the arguments the adapter passes itself.

use std::collections::BTreeMap;
use std::ffi::OsString;

use pandra_protocol::{
    DefaultModel, HarnessKind, HarnessRules, LoginMethod, REMOVED_NAMES, overlaps,
};

use crate::model::{quoted, segment};
use crate::read::{ConfigIssue, Rule};
use crate::{Configuration, Located, Target, ValueSpec};

/// The providers the specification lists for each harness: `anthropic` for Claude Code,
/// `openai` for Codex, `anthropic`, `openai`, and `openrouter` for Pi, and `gemini` for
/// Antigravity CLI.
pub fn providers_for(kind: HarnessKind) -> &'static [&'static str] {
    match kind {
        HarnessKind::ClaudeCode => &["anthropic"],
        HarnessKind::Codex => &["openai"],
        HarnessKind::Pi => &["anthropic", "openai", "openrouter"],
        HarnessKind::Antigravity => &["gemini"],
    }
}

/// [`providers_for`] as a validation message lists them.
fn providers_expected(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::ClaudeCode => "anthropic",
        HarnessKind::Codex => "openai",
        HarnessKind::Pi => "anthropic, openai, or openrouter",
        HarnessKind::Antigravity => "gemini",
    }
}

/// Why no configuration may set the variable `name`, whatever the harness: Pandra sets or
/// removes it in every run.
pub fn pandra_reserved_env(name: &str) -> Option<String> {
    if name.starts_with("PANDRA_") {
        return Some("PANDRA_* is set by Pandra".to_owned());
    }
    REMOVED_NAMES
        .contains(&name)
        .then(|| "removed by Pandra from every run".to_owned())
}

/// A `reserved_settings` issue for each reserved key `settings` holds. A key with dots is a path
/// into nested tables, written under a header or inline alike.
fn reserved_settings(
    rules: &HarnessRules,
    settings: &BTreeMap<String, Located<serde_json::Value>>,
    issues: &mut Vec<ConfigIssue>,
) {
    for reserved in rules.settings_reserved {
        let mut path = reserved.key.split('.');
        let Some(value) = path.next().and_then(|top| settings.get(top)) else {
            continue;
        };
        if path
            .try_fold(&value.value, |table, key| table.get(key))
            .is_none()
        {
            continue;
        }
        let key: Vec<String> = reserved.key.split('.').map(segment).collect();
        issues.push(ConfigIssue {
            key: format!("harnesses.{}.settings.{}", rules.kind, key.join(".")),
            line: value.at.line,
            rule: Rule::SettingsReserved {
                reason: reserved.reason.to_owned(),
                alternative: reserved.alternative.map(str::to_owned),
            },
        });
    }
}

/// The issues the adapters' rules add to a configuration that is otherwise valid: reserved
/// variable names in every layer, reserved settings keys, unknown `harness-features` names, and
/// target arguments that repeat the adapter's own. `rules` has one entry per harness with an
/// adapter; a target of another harness is left unchecked.
///
/// `defaults` holds the default provider and model of each harness that has them, from its
/// configured settings or the host's: a target whose harness needs a model with a provider and
/// that names a provider, or holds a credential, without a model is valid only when its
/// harness's default model is of that provider.
pub fn check_rules(
    config: &Configuration,
    rules: &[HarnessRules],
    defaults: &[DefaultModel],
) -> Vec<ConfigIssue> {
    let mut issues = Vec::new();
    let mut layers: Vec<Layer<'_>> = Vec::new();
    layers.push(("defaults.env".to_owned(), None, names(&config.defaults.env)));
    for (kind, settings) in &config.harnesses.by_kind {
        layers.push((
            format!("harnesses.{kind}.env"),
            Some(*kind),
            names(&settings.env),
        ));
    }
    for (name, target) in &config.targets {
        let kind = target.value.harness.value;
        // A credential variable of the target's own harness is its credential, which only a
        // target may hold.
        let credential = credential_variables(rules, kind);
        layers.push((
            format!("targets.{}.env", segment(name)),
            Some(kind),
            names(&target.value.env)
                .into_iter()
                .filter(|(variable, _)| !credential.contains(variable))
                .collect(),
        ));
        target_provider(name, &target.value, rules, &mut issues);
        target_credential(name, &target.value, &credential, &mut issues);
        gateway_base_url(name, &target.value, rules, &mut issues);
    }
    for (identity, agent) in &config.agents {
        layers.push((
            format!("agents.{}.env", quoted(identity)),
            None,
            names(&agent.value.env),
        ));
    }
    for (prefix, harness, variables) in layers {
        for (variable, line) in variables {
            check_reserved(
                &format!("{prefix}.{}", segment(variable)),
                (variable, line),
                harness,
                rules,
                &mut issues,
            );
        }
    }
    token_variables(config, rules, &mut issues);
    for rules in rules {
        if let Some(settings) = config.harness_settings(rules.kind) {
            reserved_settings(rules, &settings.settings, &mut issues);
        }
        for (name, target) in &config.targets {
            let target_line = target.at.line;
            let target = &target.value;
            if target.harness.value != rules.kind {
                continue;
            }
            let prefix = format!("targets.{}", segment(name));
            if let Some(rule) = model_required(target, rules, defaults) {
                issues.push(ConfigIssue {
                    key: prefix.clone(),
                    line: target_line,
                    rule,
                });
            }
            if let Some(features) = &target.harness_features {
                for feature in &features.value {
                    if !rules.features.iter().any(|known| known.name == feature) {
                        issues.push(ConfigIssue {
                            key: format!("{prefix}.harness-features"),
                            line: features.at.line,
                            rule: Rule::FeatureUnknown {
                                harness: rules.kind,
                                feature: feature.clone(),
                                supported: rules.features.to_vec(),
                            },
                        });
                    }
                }
            }
            if let Some(args) = &target.args {
                let written: Vec<OsString> = args.value.iter().map(OsString::from).collect();
                let found = overlaps(&written, rules.owned_args);
                if !found.is_empty() {
                    issues.push(ConfigIssue {
                        key: format!("{prefix}.args"),
                        line: args.at.line,
                        rule: Rule::ArgsOverlap { overlaps: found },
                    });
                }
            }
        }
    }
    issues.sort_by_key(|issue| issue.line);
    issues
}

/// A target's `provider` outside its harness's own ones, unless the harness reaches other
/// providers with its own login; a harness without an adapter takes only its own.
fn target_provider(
    name: &str,
    target: &Target,
    rules: &[HarnessRules],
    issues: &mut Vec<ConfigIssue>,
) {
    let kind = target.harness.value;
    let Some(provider) = &target.provider else {
        return;
    };
    let open = rules
        .iter()
        .any(|rules| rules.kind == kind && rules.other_providers);
    if open || providers_for(kind).contains(&provider.value.as_str()) {
        return;
    }
    issues.push(ConfigIssue {
        key: format!("targets.{}.provider", segment(name)),
        line: provider.at.line,
        rule: Rule::InvalidValue {
            expected: providers_expected(kind),
        },
    });
}

/// The rule a target of `rules`' harness breaks when it names a provider, or holds a credential,
/// without a model, and `defaults` has no default model of that provider for the harness.
fn model_required(
    target: &Target,
    rules: &HarnessRules,
    defaults: &[DefaultModel],
) -> Option<Rule> {
    if !rules.provider_requires_model || target.model.is_some() {
        return None;
    }
    // The credential's variable decides the provider, as at the launch.
    let (provider, credential) = match credential_provider(target, rules) {
        Some(provider) => (provider.to_owned(), true),
        None => (target.provider.as_ref()?.value.clone(), false),
    };
    let default = defaults.iter().find(|default| default.kind == rules.kind);
    if default.is_some_and(|default| default.provider == provider) {
        return None;
    }
    Some(Rule::ModelRequired {
        harness: rules.kind,
        provider,
        credential,
        keys: rules.default_model_keys,
    })
}

/// The provider of the credential `target` holds, by its variable.
fn credential_provider(target: &Target, rules: &HarnessRules) -> Option<&'static str> {
    rules
        .credential_methods
        .iter()
        .find(|method| target.env.contains_key(method.variable))
        .map(|method| method.provider)
}

/// An `env` layer: its key prefix, the harness it applies to (`None` for every one), and its
/// variable names with their lines.
type Layer<'c> = (String, Option<HarnessKind>, Vec<(&'c str, u32)>);

/// The credential variables of `kind`'s rules; none for a harness without an adapter.
fn credential_variables(rules: &[HarnessRules], kind: HarnessKind) -> Vec<&'static str> {
    rules
        .iter()
        .find(|rules| rules.kind == kind)
        .map_or_else(Vec::new, |rules| {
            rules
                .credential_methods
                .iter()
                .map(|method| method.variable)
                .collect()
        })
}

/// The issues of a target's credential: one written as text instead of naming a secret, and more
/// than one credential variable.
fn target_credential(
    name: &str,
    target: &Target,
    credential: &[&str],
    issues: &mut Vec<ConfigIssue>,
) {
    let prefix = format!("targets.{}", segment(name));
    let found: Vec<(&String, &Located<ValueSpec>)> = target
        .env
        .iter()
        .filter(|(variable, _)| credential.contains(&variable.as_str()))
        .collect();
    for (variable, value) in &found {
        if matches!(value.value, ValueSpec::Literal(_)) {
            issues.push(ConfigIssue {
                key: format!("{prefix}.env.{}", segment(variable)),
                line: value.at.line,
                rule: Rule::LiteralCredential,
            });
        }
    }
    if let [_, (_, second), ..] = found.as_slice() {
        issues.push(ConfigIssue {
            key: format!("{prefix}.env"),
            line: second.at.line,
            rule: Rule::OneCredential,
        });
    }
}

/// The issue of a target whose credential is a gateway's token without the gateway's URL, which
/// would send the token to the provider's own API instead.
fn gateway_base_url(
    name: &str,
    target: &Target,
    rules: &[HarnessRules],
    issues: &mut Vec<ConfigIssue>,
) {
    let Some(rules) = rules
        .iter()
        .find(|rules| rules.kind == target.harness.value)
    else {
        return;
    };
    for method in rules
        .credential_methods
        .iter()
        .filter(|method| method.method == LoginMethod::Gateway)
    {
        let (Some(token), Some(url)) = (target.env.get(method.variable), method.base_url_variable)
        else {
            continue;
        };
        // An empty URL is no URL: the harness and the proxy fall back to the provider's API.
        if target
            .env
            .get(url)
            .is_none_or(|spec| matches!(&spec.value, ValueSpec::Literal(text) if text.is_empty()))
        {
            issues.push(ConfigIssue {
                key: format!("targets.{}.env.{}", segment(name), segment(method.variable)),
                line: token.at.line,
                rule: Rule::GatewayBaseUrlMissing { variable: url },
            });
        }
    }
}

/// Adds the `reserved_env_name` issue of each token's variable that is reserved: the guest gets
/// it as it gets a layer's, with any harness.
fn token_variables(config: &Configuration, rules: &[HarnessRules], issues: &mut Vec<ConfigIssue>) {
    let agents = config
        .agents
        .iter()
        .map(|(identity, agent)| (format!("agents.{}.vm", quoted(identity)), &agent.value.vm));
    for (prefix, vm) in std::iter::once(("vm".to_owned(), &config.vm)).chain(agents) {
        for (name, token) in &vm.tokens {
            if let Some(env) = &token.env {
                let key = format!("{prefix}.tokens.{}.env", segment(name));
                check_reserved(&key, (&env.value, env.at.line), None, rules, issues);
            }
        }
    }
}

/// Adds the `reserved_env_name` issue at `key` when `variable`, at `line`, is a name Pandra, or
/// the adapter of `harness` (any harness for `None`), sets or removes.
fn check_reserved(
    key: &str,
    (variable, line): (&str, u32),
    harness: Option<HarnessKind>,
    rules: &[HarnessRules],
    issues: &mut Vec<ConfigIssue>,
) {
    if let Some(why) = reserved_reason(variable, harness, rules) {
        issues.push(ConfigIssue {
            key: key.to_owned(),
            line,
            rule: Rule::ReservedEnvName { why },
        });
    }
}

/// Why `variable` is reserved: a name Pandra, or the adapter of `harness` (any harness for
/// `None`), sets or removes.
fn reserved_reason(
    variable: &str,
    harness: Option<HarnessKind>,
    rules: &[HarnessRules],
) -> Option<String> {
    pandra_reserved_env(variable).or_else(|| {
        rules
            .iter()
            .filter(|rules| harness.is_none_or(|kind| kind == rules.kind))
            .find_map(|rules| adapter_reserved(rules, variable))
    })
}

/// Why a token's `env`, `variable`, is reserved, as [`check_rules`] finds it, if it is.
#[must_use]
pub fn token_env_reserved(variable: &str, rules: &[HarnessRules]) -> Option<String> {
    reserved_reason(variable, None, rules)
}

/// Why the adapter reserves `variable`, if it does.
fn adapter_reserved(rules: &HarnessRules, variable: &str) -> Option<String> {
    if rules.reserved_env.contains(&variable) {
        return Some(format!("set by Pandra for {}", rules.kind));
    }
    rules
        .is_credential_variable(variable)
        .then(|| "a target's credential; set it with `pandra config target set --login`".to_owned())
}

/// The names of a layer with their lines.
fn names<T>(layer: &BTreeMap<String, Located<T>>) -> Vec<(&str, u32)> {
    layer
        .iter()
        .map(|(name, value)| (name.as_str(), value.at.line))
        .collect()
}
