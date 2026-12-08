//! The keys `config set` writes and how it reads VALUE for each: the key's own type, inferred
//! only for harness settings, whose types are the harness's.

use std::ffi::OsString;

use pandra_net::Destination;
use pandra_package::SkillRef;
use pandra_protocol::{
    AddedSource, Backend, HarnessRules, NetworkPreset, PermissionMode, PublishSpec, overlaps,
};
use toml_edit::Value;

use crate::model::token_host;
use crate::read::{INSTRUCTION_SOURCES, SKILL_NAMES, SKILL_SOURCES};
use crate::{KeyPath, Rule, string_list};

/// How VALUE is read for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// `true` or `false`.
    Bool,
    /// A whole number from 0 to 1000.
    Integer,
    /// One of the words.
    Enum(&'static [&'static str]),
    /// Text as given.
    Str,
    /// A harness's own setting: a boolean, an integer, or else text.
    HarnessSetting,
    /// Text, or a logical secret with `--secret`: the `env.*` keys of targets and agents.
    SecretRefOrStr,
    /// A list of strings, given whole as a TOML list, which `config add` and `config remove`
    /// change a value at a time, each checked by the list's kind.
    List(ListKind),
    /// A token's table, given whole as a TOML inline table, because its two required keys
    /// cannot be set one at a time on a table the file does not have.
    Token,
}

/// What `config set` may do with a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRule {
    /// The key is set from VALUE of the kind.
    Settable(KeyKind),
    /// A record of `[allowed-servers]`, which only Pandra writes.
    AllowedServers,
    /// No key of the configuration.
    Unknown,
}

/// The rows of [`rule_for`], first match wins: `*` is one segment, `**` one or more.
const RULES: &[(&str, KeyRule)] = &[
    ("allowed-servers", KeyRule::AllowedServers),
    ("allowed-servers.**", KeyRule::AllowedServers),
    (
        "targets.*.args",
        KeyRule::Settable(KeyKind::List(ListKind::Args)),
    ),
    (
        "targets.*.harness-features",
        KeyRule::Settable(KeyKind::List(ListKind::HarnessFeatures)),
    ),
    (
        "defaults.instruction-sources",
        KeyRule::Settable(KeyKind::List(ListKind::InstructionSources)),
    ),
    (
        "defaults.skill-sources",
        KeyRule::Settable(KeyKind::List(ListKind::SkillSources)),
    ),
    (
        "agents.*.instruction-sources",
        KeyRule::Settable(KeyKind::List(ListKind::InstructionSources)),
    ),
    (
        "agents.*.skill-sources",
        KeyRule::Settable(KeyKind::List(ListKind::SkillSources)),
    ),
    (
        "defaults.preload-skills",
        KeyRule::Settable(KeyKind::List(ListKind::PreloadSkills)),
    ),
    (
        "agents.*.preload-skills",
        KeyRule::Settable(KeyKind::List(ListKind::PreloadSkills)),
    ),
    (
        "policy.allow-hosts",
        KeyRule::Settable(KeyKind::List(ListKind::Destinations)),
    ),
    (
        "agents.*.policy.allow-hosts",
        KeyRule::Settable(KeyKind::List(ListKind::Destinations)),
    ),
    (
        "vm.ports",
        KeyRule::Settable(KeyKind::List(ListKind::Ports)),
    ),
    (
        "agents.*.vm.ports",
        KeyRule::Settable(KeyKind::List(ListKind::Ports)),
    ),
    (
        "vm.tokens.*.hosts",
        KeyRule::Settable(KeyKind::List(ListKind::TokenHosts)),
    ),
    (
        "agents.*.vm.tokens.*.hosts",
        KeyRule::Settable(KeyKind::List(ListKind::TokenHosts)),
    ),
    ("vm.tokens.*", KeyRule::Settable(KeyKind::Token)),
    ("agents.*.vm.tokens.*", KeyRule::Settable(KeyKind::Token)),
    (
        "policy.network-preset",
        KeyRule::Settable(KeyKind::Enum(PRESETS)),
    ),
    (
        "agents.*.policy.network-preset",
        KeyRule::Settable(KeyKind::Enum(PRESETS)),
    ),
    ("harnesses.*.secret-proxy", KeyRule::Settable(KeyKind::Bool)),
    (
        "harnesses.*.permission-mode",
        KeyRule::Settable(KeyKind::Enum(PERMISSIONS)),
    ),
    ("nested.max-depth", KeyRule::Settable(KeyKind::Integer)),
    ("console.mouse", KeyRule::Settable(KeyKind::Bool)),
    // The reader refuses 0 CPUs, so a saved file holds what a read takes.
    ("vm.cpus", KeyRule::Settable(KeyKind::Integer)),
    ("agents.*.vm.cpus", KeyRule::Settable(KeyKind::Integer)),
    (
        "defaults.backend",
        KeyRule::Settable(KeyKind::Enum(BACKENDS)),
    ),
    (
        "agents.*.backend",
        KeyRule::Settable(KeyKind::Enum(BACKENDS)),
    ),
    (
        "defaults.permission-mode",
        KeyRule::Settable(KeyKind::Enum(PERMISSIONS)),
    ),
    (
        "agents.*.permission-mode",
        KeyRule::Settable(KeyKind::Enum(PERMISSIONS)),
    ),
    ("defaults.hooks", KeyRule::Settable(KeyKind::Bool)),
    ("agents.*.hooks", KeyRule::Settable(KeyKind::Bool)),
    (
        "agents.*.instructions-mode",
        KeyRule::Settable(KeyKind::Enum(&["append", "replace"])),
    ),
    (
        "harnesses.downloads",
        KeyRule::Settable(KeyKind::Enum(&["automatic", "manual"])),
    ),
    (
        "targets.*.harness",
        KeyRule::Settable(KeyKind::Enum(&[
            "claude-code",
            "codex",
            "pi",
            "antigravity",
        ])),
    ),
    (
        "targets.*.effort",
        KeyRule::Settable(KeyKind::Enum(&["low", "medium", "high", "xhigh", "max"])),
    ),
    (
        "harnesses.*.settings.**",
        KeyRule::Settable(KeyKind::HarnessSetting),
    ),
    (
        "targets.*.env.*",
        KeyRule::Settable(KeyKind::SecretRefOrStr),
    ),
    ("agents.*.env.*", KeyRule::Settable(KeyKind::SecretRefOrStr)),
    ("defaults.target", KeyRule::Settable(KeyKind::Str)),
    ("defaults.env.*", KeyRule::Settable(KeyKind::Str)),
    ("targets.*.provider", KeyRule::Settable(KeyKind::Str)),
    ("targets.*.model", KeyRule::Settable(KeyKind::Str)),
    ("harnesses.*.version", KeyRule::Settable(KeyKind::Str)),
    ("harnesses.*.path", KeyRule::Settable(KeyKind::Str)),
    ("harnesses.*.env.*", KeyRule::Settable(KeyKind::Str)),
    ("runners.*", KeyRule::Settable(KeyKind::Str)),
    ("fnox.path", KeyRule::Settable(KeyKind::Str)),
    ("agents.*.target", KeyRule::Settable(KeyKind::Str)),
    ("agents.*.mcp.*", KeyRule::Settable(KeyKind::Str)),
    // The reader checks an image as written, a memory size, and a path.
    ("vm.image", KeyRule::Settable(KeyKind::Str)),
    ("vm.memory", KeyRule::Settable(KeyKind::Str)),
    ("vm.kernel", KeyRule::Settable(KeyKind::Str)),
    ("vm.guest", KeyRule::Settable(KeyKind::Str)),
    ("agents.*.vm.image", KeyRule::Settable(KeyKind::Str)),
    ("agents.*.vm.memory", KeyRule::Settable(KeyKind::Str)),
    // The reader checks that the secret is defined and that the variable may be set.
    ("vm.tokens.*.secret", KeyRule::Settable(KeyKind::Str)),
    ("vm.tokens.*.env", KeyRule::Settable(KeyKind::Str)),
    (
        "agents.*.vm.tokens.*.secret",
        KeyRule::Settable(KeyKind::Str),
    ),
    ("agents.*.vm.tokens.*.env", KeyRule::Settable(KeyKind::Str)),
    // Every source key is a string; a misspelled one is refused when the whole file is checked.
    ("secrets.*.**", KeyRule::Settable(KeyKind::Str)),
    ("mcp.**", KeyRule::Settable(KeyKind::Str)),
];

/// The network presets.
const PRESETS: &[&str] = &[
    NetworkPreset::Strict.as_str(),
    NetworkPreset::Minimal.as_str(),
    NetworkPreset::Balanced.as_str(),
    NetworkPreset::Open.as_str(),
];

/// The permission modes.
const PERMISSIONS: &[&str] = &[
    PermissionMode::Auto.as_str(),
    PermissionMode::Bypass.as_str(),
    PermissionMode::ReadOnly.as_str(),
];

/// The backends.
const BACKENDS: &[&str] = &[Backend::Host.as_str(), Backend::Vm.as_str()];

/// The largest integer a key takes.
const MAX_INTEGER: i64 = 1000;

/// What `config set` may do with `key`, a dotted key from the root of the file.
pub fn rule_for(key: &KeyPath) -> KeyRule {
    RULES
        .iter()
        .find(|(pattern, _)| matches(pattern, key.segments()))
        .map_or(KeyRule::Unknown, |(_, rule)| rule.clone())
}

/// Whether some rule knows `key`: a rule's pattern names it, or names a key under it, as
/// `targets.NAME` holds `targets.NAME.model`. `config unset` removes such a key, a whole part
/// included, and refuses any other as a typo.
#[must_use]
pub fn is_known_key(key: &KeyPath) -> bool {
    let segments = key.segments();
    RULES.iter().any(|(pattern, _)| {
        let parts: Vec<&str> = pattern.split('.').collect();
        matches(pattern, segments)
            || (parts.len() > segments.len() && segments_match(&parts[..segments.len()], segments))
    })
}

/// Whether `segments` match the dotted `pattern`.
fn matches(pattern: &str, segments: &[String]) -> bool {
    let parts: Vec<&str> = pattern.split('.').collect();
    match parts.split_last() {
        Some((&"**", fixed)) => {
            segments.len() > fixed.len() && segments_match(fixed, &segments[..fixed.len()])
        }
        _ => parts.len() == segments.len() && segments_match(&parts, segments),
    }
}

fn segments_match(parts: &[&str], segments: &[String]) -> bool {
    parts
        .iter()
        .zip(segments)
        .all(|(part, segment)| *part == "*" || part == segment)
}

/// Reads VALUE for a key of `kind`.
///
/// # Errors
///
/// The text of what the kind takes, such as `true or false`.
pub fn parse_value(kind: KeyKind, text: &str) -> Result<Value, String> {
    match kind {
        KeyKind::Bool => match text {
            "true" => Ok(Value::from(true)),
            "false" => Ok(Value::from(false)),
            _ => Err("true or false".to_owned()),
        },
        KeyKind::Integer => text
            .parse::<i64>()
            .ok()
            .filter(|number| (0..=MAX_INTEGER).contains(number))
            .map(Value::from)
            .ok_or_else(|| "a whole number from 0 to 1000".to_owned()),
        KeyKind::Enum(words) => {
            if words.contains(&text) {
                Ok(Value::from(text))
            } else {
                Err(format!("one of {}", words.join(", ")))
            }
        }
        KeyKind::Str | KeyKind::SecretRefOrStr => Ok(Value::from(text)),
        // Written as `config target set` writes a list, so the user's spacing and line breaks
        // between elements do not reach the file.
        KeyKind::List(_) => match text.parse::<Value>() {
            Ok(Value::Array(array)) => array
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()
                .map(|items| string_list(&items))
                .ok_or_else(|| LIST.to_owned()),
            _ => Err(LIST.to_owned()),
        },
        // Written with the writer's separators; the keys are checked with the whole file.
        KeyKind::Token => match text.parse::<Value>() {
            Ok(Value::InlineTable(mut table)) => {
                table.fmt();
                Ok(Value::InlineTable(table))
            }
            _ => Err(TOKEN.to_owned()),
        },
        // As `jj config set` reads a value: TOML when it parses, else the text itself, unless it
        // looks like a string, a list, or a table that does not parse.
        KeyKind::HarnessSetting => text.parse::<Value>().or_else(|_| {
            if looks_like_toml(text) {
                Err(HARNESS_SETTING.to_owned())
            } else {
                Ok(Value::from(text))
            }
        }),
    }
}

/// What a harness setting takes, in the error of a value that is neither TOML nor plain text.
const HARNESS_SETTING: &str =
    "a TOML value, or text that neither begins nor ends with a quote, a bracket, or a brace";

/// What a list key takes.
const LIST: &str = "a TOML list of strings, such as '[\"a\", \"b\"]'";

/// What a token's table takes.
const TOKEN: &str = "a TOML inline table, such as '{ secret = \"gh\", hosts = [\"github.com\"] }'";

/// Whether `text` begins or ends as a TOML string, list, or table does.
fn looks_like_toml(text: &str) -> bool {
    let text = text.trim_ascii();
    text.starts_with(['"', '\'', '[', '{']) || text.ends_with(['"', '\'', ']', '}'])
}

/// Where `config set --agent` and `--target` put a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The key is a path from the root of the file.
    Root,
    /// Under `[agents."<identity>"]`; the CLI gives a reference, which `config set` replaces
    /// with its identity.
    Agent(String),
    /// Under `[targets.<name>]`.
    Target(String),
}

/// The key from the root of the file that `key` names in `scope`.
pub fn scoped(scope: &Scope, key: &KeyPath) -> KeyPath {
    match scope {
        Scope::Root => key.clone(),
        Scope::Agent(identity) => KeyPath::new(["agents", identity.as_str()]).join(key),
        Scope::Target(name) => KeyPath::new(["targets", name.as_str()]).join(key),
    }
}

/// What a list key holds, by which `config add` and `config remove` check each value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// `policy.allow-hosts`: destinations.
    Destinations,
    /// `vm.ports`: published ports.
    Ports,
    /// `vm.tokens.<name>.hosts`: host names without a port.
    TokenHosts,
    /// A target's `harness-features`: names the target's harness has.
    HarnessFeatures,
    /// A target's `args`: arguments the adapter does not pass itself.
    Args,
    /// `instruction-sources`.
    InstructionSources,
    /// `skill-sources`.
    SkillSources,
    /// `preload-skills`: skill names.
    PreloadSkills,
}

impl ListKind {
    /// Whether an agent's table without the key gets the list in `[defaults]`.
    #[must_use]
    pub fn inherits_in_agent(self) -> bool {
        matches!(
            self,
            Self::InstructionSources | Self::SkillSources | Self::PreloadSkills
        )
    }
}

/// Checks one `value` of a list of `kind` by the rule the reader checks the list's entries with;
/// `harness` holds the rules of the target's harness, which `HarnessFeatures` and `Args` need.
/// A whole list's rules, such as a source named twice, stay the validation's.
///
/// # Errors
///
/// Why the key cannot hold the value; the text never repeats the value.
pub fn check_list_value(
    kind: ListKind,
    value: &str,
    harness: Option<&HarnessRules>,
) -> Result<(), String> {
    let source = |(allowed, rule): (&[AddedSource], Rule)| {
        if allowed.iter().any(|source| source.as_str() == value) {
            Ok(())
        } else {
            Err(expected_text(&rule))
        }
    };
    match kind {
        ListKind::Destinations => value
            .parse::<Destination>()
            .map(drop)
            .map_err(|error| error.to_string()),
        ListKind::Ports => value
            .parse::<PublishSpec>()
            .map(drop)
            .map_err(|error| error.to_string()),
        ListKind::TokenHosts => token_host(value).map(drop).map_err(str::to_owned),
        ListKind::InstructionSources => source(INSTRUCTION_SOURCES),
        ListKind::SkillSources => source(SKILL_SOURCES),
        ListKind::PreloadSkills => value
            .parse::<SkillRef>()
            .map(drop)
            .map_err(|_| expected_text(&SKILL_NAMES)),
        ListKind::HarnessFeatures => {
            let rules = harness.ok_or("the target has no harness")?;
            if rules.features.iter().any(|known| known.name == value) {
                return Ok(());
            }
            let names: Vec<&str> = rules.features.iter().map(|known| known.name).collect();
            Err(format!(
                "{} has no such feature; its features are {}",
                rules.kind,
                if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                }
            ))
        }
        ListKind::Args => {
            let rules = harness.ok_or("the target has no harness")?;
            if overlaps(&[OsString::from(value)], rules.owned_args).is_empty() {
                Ok(())
            } else {
                Err(format!("Pandra passes it to {} itself", rules.kind))
            }
        }
    }
}

/// What an `InvalidValue` rule says the key takes.
fn expected_text(rule: &Rule) -> String {
    match rule {
        Rule::InvalidValue { expected } => format!("it takes {expected}"),
        _ => "it is not a value the key takes".to_owned(),
    }
}
