//! Hooks (specification section 3.2): the commands a consumer runs when an event of a run happens.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::display::Untrusted;
use crate::jcs;
use crate::names::{AgentName, Namespace};
use crate::path::PackagePath;
use crate::tree::Tree;

/// The most hooks a package holds.
pub const MAX_HOOKS: usize = 1000;

/// The most bytes a matcher has.
pub const MAX_MATCHER_BYTES: usize = 1024;

/// The longest timeout a hook may set, in seconds: Claude Code turns it into milliseconds for a
/// Node timer, which fires at once past 2,147,483,647 milliseconds.
pub const MAX_TIMEOUT_SECONDS: u32 = 2_147_483;

/// The timeout of a hook that sets none, in seconds.
const DEFAULT_TIMEOUT_SECONDS: u32 = 600;

/// The directory of a package's hook files.
pub const HOOKS_DIR: &str = "hooks";

/// The directory below [`HOOKS_DIR`] of the files an agent's own hooks run.
pub(crate) const AGENTS: &str = "agents";

/// The directory below [`HOOKS_DIR`] of the plugins whose hooks a package has.
pub(crate) const PLUGINS: &str = "plugins";

/// An event a hook runs on, with the meaning Claude Code gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    /// A conversation starts or is resumed.
    SessionStart,
    /// A prompt is submitted, before the agent works on it.
    UserPromptSubmit,
    /// The agent is about to use a tool.
    PreToolUse,
    /// A tool the agent used has returned.
    PostToolUse,
    /// The agent is about to end its turn.
    Stop,
}

impl HookEvent {
    /// Every event, in the specification's order.
    pub const ALL: [HookEvent; 5] = [
        Self::SessionStart,
        Self::UserPromptSubmit,
        Self::PreToolUse,
        Self::PostToolUse,
        Self::Stop,
    ];

    /// The event's name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::Stop => "Stop",
        }
    }

    /// Reports whether a hook of the event may have a matcher.
    pub fn takes_matcher(self) -> bool {
        matches!(
            self,
            Self::SessionStart | Self::PreToolUse | Self::PostToolUse
        )
    }
}

impl fmt::Display for HookEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name that is not one of the [`HookEvent`]s.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "must be one of SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, and Stop, not {}",
    Untrusted(.0)
)]
pub struct UnknownHookEvent(pub String);

impl FromStr for HookEvent {
    type Err = UnknownHookEvent;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|event| event.as_str() == s)
            .ok_or_else(|| UnknownHookEvent(s.to_owned()))
    }
}

/// Why a matcher is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MatcherError {
    /// The matcher is longer than [`MAX_MATCHER_BYTES`].
    #[error("matcher is longer than {MAX_MATCHER_BYTES} bytes")]
    TooLong,
    /// The matcher is a regular expression that the parser of Rust's `regex` crate refuses.
    #[error(
        "matcher is not a regular expression Rust's regex crate accepts: {}",
        Untrusted(.0)
    )]
    Regex(String),
}

/// A matcher that selects some values of an event: a list of exact names separated by `|`, or an
/// unanchored regular expression. A matcher that matches every value is `None` where it is held.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Matcher(String);

impl Matcher {
    /// Reads a matcher: `None` for `""` and `"*"`, which match every value; a text of letters,
    /// digits, `_`, and `|` is a list of names; any other must be a regular expression that
    /// `regex_syntax`'s parser accepts, which builds no automaton.
    ///
    /// # Errors
    ///
    /// [`MatcherError::TooLong`] past [`MAX_MATCHER_BYTES`], and [`MatcherError::Regex`] for a
    /// regular expression the parser refuses.
    pub fn parse(text: &str) -> Result<Option<Matcher>, MatcherError> {
        let Some(matcher) = Self::unchecked(text) else {
            return Ok(None);
        };
        check_one(text)?;
        Ok(Some(matcher))
    }

    /// Reports whether `text` matches every value, as `""` and `"*"` do, the same as no matcher.
    #[must_use]
    pub fn matches_all(text: &str) -> bool {
        matches!(text, "" | "*")
    }

    /// The matcher `text` without its checks, which [`check_matchers`] runs on a whole list.
    fn unchecked(text: &str) -> Option<Matcher> {
        (!Self::matches_all(text)).then(|| Self(text.to_owned()))
    }

    /// The matcher as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Reports whether `text` is a list of exact names, which is not parsed as a regular expression.
fn is_name_list(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'|')
}

/// Checks one matcher's length and, when it is a regular expression, its syntax.
fn check_one(text: &str) -> Result<(), MatcherError> {
    if text.len() > MAX_MATCHER_BYTES {
        return Err(MatcherError::TooLong);
    }
    if is_name_list(text) {
        return Ok(());
    }
    // The kind, not the whole error, whose text repeats the matcher.
    regex_syntax::Parser::new()
        .parse(text)
        .map(drop)
        .map_err(|error| {
            MatcherError::Regex(match &error {
                regex_syntax::Error::Parse(error) => error.kind().to_string(),
                regex_syntax::Error::Translate(error) => error.kind().to_string(),
                _ => error.to_string(),
            })
        })
}

/// Checks every matcher of a list, parsing each distinct text once; `""` and `"*"` match every
/// value and pass.
///
/// # Errors
///
/// The index of the first matcher refused, with the reason.
pub fn check_matchers<'a>(
    matchers: impl IntoIterator<Item = &'a str>,
) -> Result<(), (usize, MatcherError)> {
    let mut checked = BTreeSet::new();
    for (index, text) in matchers.into_iter().enumerate() {
        if !Matcher::matches_all(text) && checked.insert(text) {
            check_one(text).map_err(|error| (index, error))?;
        }
    }
    Ok(())
}

/// What a hook runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookRun {
    /// An agent's own hook: the package path of the file it runs, under `hooks/agents/<name>/`.
    File(PackagePath),
    /// A plugin's hook: the command it runs with `/bin/sh -c`, in the plugin's directory
    /// `hooks/plugins/<plugin>/`.
    Plugin {
        /// The plugin's name.
        plugin: Namespace,
        /// The command.
        command: String,
    },
}

/// A hook of a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "HookObject", into = "HookObject")]
pub struct Hook {
    /// The event it runs on.
    pub event: HookEvent,
    /// The values of the event it runs for, or `None` for every value.
    pub matcher: Option<Matcher>,
    /// What it runs.
    pub run: HookRun,
    /// The longest it runs, in seconds, when it sets a limit.
    pub timeout: Option<u32>,
}

impl Hook {
    /// The longest the hook runs, in seconds: its timeout, or 600 without one.
    pub fn timeout_seconds(&self) -> u32 {
        self.timeout.unwrap_or(DEFAULT_TIMEOUT_SECONDS)
    }

    /// The SHA-256 of the hook's canonical JSON, by which an approval remembers it.
    ///
    /// # Panics
    ///
    /// Never in practice: a hook object has string keys, which always serialize.
    pub fn digest(&self) -> Digest {
        let bytes = jcs::to_canonical_vec(self).expect("a hook has string keys");
        Digest::sha256(&bytes)
    }

    /// Checks the rules the shape alone does not; the matcher's syntax is checked over the whole
    /// list by [`check_matchers`].
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.matcher.is_some() && !self.event.takes_matcher() {
            return Err(format!(
                "has a matcher, which {} does not take: only SessionStart, PreToolUse, and PostToolUse do",
                self.event
            ));
        }
        if self
            .timeout
            .is_some_and(|t| t == 0 || t > MAX_TIMEOUT_SECONDS)
        {
            return Err(format!(
                "has a timeout outside 1 to {MAX_TIMEOUT_SECONDS} seconds"
            ));
        }
        match &self.run {
            HookRun::File(path) => {
                if agent_dir(path).is_none() {
                    return Err(format!(
                        "path must be a file below {HOOKS_DIR}/{AGENTS}/<name>/"
                    ));
                }
            }
            HookRun::Plugin { command, .. } => {
                if command.is_empty() || command.contains('\0') {
                    return Err("command must be a non-empty string without NUL".into());
                }
            }
        }
        Ok(())
    }
}

/// The agent's directory a hook file lies in, `hooks/agents/<name>`, when `path` is a file below
/// one whose name follows the agent name grammar.
fn agent_dir(path: &PackagePath) -> Option<&str> {
    let rest = path.as_str().strip_prefix(HOOKS_DIR)?.strip_prefix('/')?;
    let rest = rest.strip_prefix(AGENTS)?.strip_prefix('/')?;
    let (name, file) = rest.split_once('/')?;
    if file.is_empty() || AgentName::from_str(name).is_err() {
        return None;
    }
    let len = HOOKS_DIR.len() + AGENTS.len() + name.len() + 2;
    Some(&path.as_str()[..len])
}

/// The directory a hook's files lie in: `hooks/agents/<name>` for an agent's own hook, and
/// `hooks/plugins/<plugin>` for a plugin's.
pub fn hook_dir(hook: &Hook) -> String {
    match &hook.run {
        HookRun::File(path) => {
            agent_dir(path).map_or_else(|| format!("{HOOKS_DIR}/{AGENTS}"), ToOwned::to_owned)
        }
        HookRun::Plugin { plugin, .. } => format!("{HOOKS_DIR}/{PLUGINS}/{plugin}"),
    }
}

/// The digest of each directory of `hooks/agents/` and `hooks/plugins/` of `tree`, by its package
/// path: [`Tree::digest`] of a tree that holds the directory's entries with the directory as its
/// root, so a plugin's directory has the digest of the plugin's own tree.
///
/// # Panics
///
/// Never in practice: the entries below one directory of a tree are package paths that do not
/// collide.
pub fn hook_dir_digests(tree: &Tree) -> BTreeMap<String, Digest> {
    let mut dirs: BTreeMap<String, Tree> = BTreeMap::new();
    for (path, node) in tree.iter() {
        let mut segments = path.as_str().splitn(4, '/');
        let (Some(HOOKS_DIR), Some(kind @ (AGENTS | PLUGINS)), Some(name)) =
            (segments.next(), segments.next(), segments.next())
        else {
            continue;
        };
        let sub = dirs
            .entry(format!("{HOOKS_DIR}/{kind}/{name}"))
            .or_default();
        if let Some(rest) = segments.next() {
            let rest = PackagePath::try_new(rest).expect("a suffix of a package path is one");
            sub.insert_node(rest, node)
                .expect("entries of one tree do not collide");
        }
    }
    dirs.into_iter()
        .map(|(path, sub)| (path, sub.digest()))
        .collect()
}

/// A hook as the manifest writes it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HookObject {
    event: HookEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    matcher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout: Option<u32>,
}

impl TryFrom<HookObject> for Hook {
    type Error = String;

    fn try_from(object: HookObject) -> Result<Self, String> {
        let run = match (object.path, object.command, object.plugin) {
            (Some(path), None, None) => {
                HookRun::File(PackagePath::try_new(&path).map_err(|e| e.to_string())?)
            }
            (None, Some(command), Some(plugin)) => HookRun::Plugin {
                plugin: Namespace::try_from(plugin).map_err(|e| e.to_string())?,
                command,
            },
            _ => {
                return Err(
                    "a hook has either `path`, or `command` with `plugin`, and nothing else of them"
                        .into(),
                );
            }
        };
        Ok(Self {
            event: object.event,
            matcher: object.matcher.as_deref().and_then(Matcher::unchecked),
            run,
            timeout: object.timeout,
        })
    }
}

impl From<Hook> for HookObject {
    fn from(hook: Hook) -> Self {
        let (path, command, plugin) = match hook.run {
            HookRun::File(path) => (Some(path.to_string()), None, None),
            HookRun::Plugin { plugin, command } => (None, Some(command), Some(plugin.to_string())),
        };
        Self {
            event: hook.event,
            matcher: hook.matcher.map(|m| m.0),
            path,
            command,
            plugin,
            timeout: hook.timeout,
        }
    }
}
