//! A plugin's hooks: read from its `hooks/hooks.json` and what its manifest's `hooks` names, in
//! Claude Code's format, and split into the hooks an agent takes and those it does not.

use std::collections::BTreeSet;

use pandra_package::{
    HookEvent, MAX_HOOKS, MAX_MATCHER_BYTES, MAX_TIMEOUT_SECONDS, MatcherError, Node, Tree,
    check_matchers,
};
use serde_json::Value;

use super::{MAX_MANIFEST_BYTES, Object, Plugin, PluginError, PluginFormat};

/// The file a plugin's hooks are in when its manifest names none.
pub(super) const HOOKS_FILE: &str = "hooks/hooks.json";

/// Why a plugin's hooks files are refused once they, and what is read from them, pass 1 MiB.
const PAST_BOUND: &str = "is past the 1 MiB a plugin's hooks files hold together";

/// The keys of a hooks file that are read; any other is not taken.
const FILE_KEYS: [&str; 2] = ["description", "hooks"];

/// The keys of a handler an agent takes; a handler with any other is not taken.
const HANDLER_KEYS: [&str; 4] = ["type", "command", "timeout", "statusMessage"];

/// A plugin's hooks, those an agent takes and those it does not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginHooks {
    /// The hooks taken, in the order the files list them, up to the first past [`MAX_HOOKS`],
    /// which [`PluginHooks::check`] refuses.
    pub taken: Vec<PluginHook>,
    /// What is not taken, each once, in the order the files list them.
    pub not_taken: Vec<NotTaken>,
}

/// A hook of a plugin that an agent takes: a `command` handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHook {
    /// The event it runs on.
    pub event: HookEvent,
    /// Its group's matcher as written, `""` when the group has none. A matcher past
    /// [`MAX_MATCHER_BYTES`] is whole only in its group's first hook and the one past
    /// [`MAX_HOOKS`], and cut just past the bound in the others.
    pub matcher: String,
    /// The command it runs.
    pub command: String,
    /// Its `timeout` in seconds, when it has one.
    pub timeout: Option<u32>,
}

/// Something of a plugin's hooks files that an agent does not take.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NotTaken {
    /// The event, or for [`NotTakenReason::FileKey`] the key.
    pub event: String,
    /// Why it is not taken.
    pub reason: NotTakenReason,
}

/// Why part of a plugin's hooks is not taken.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NotTakenReason {
    /// An event Pandra does not deliver.
    Event,
    /// A key of the hooks file at this path other than `description` and `hooks`.
    FileKey(String),
    /// A handler of this type, which is not `command`.
    HandlerType(String),
    /// A `command` handler with this key, which Pandra cannot pass on to every harness.
    HandlerKey(String),
}

/// Why a taken hook of a plugin cannot be in a package.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PluginHookProblem {
    /// It is past the [`MAX_HOOKS`] a package holds.
    #[error("is past the {MAX_HOOKS} hooks a package holds")]
    TooMany,
    /// Its matcher is refused.
    #[error(transparent)]
    Matcher(MatcherError),
    /// Its timeout is past [`MAX_TIMEOUT_SECONDS`].
    #[error("has a timeout past {MAX_TIMEOUT_SECONDS} seconds")]
    Timeout,
}

impl PluginHooks {
    /// Checks that a package can hold the taken hooks.
    ///
    /// # Errors
    ///
    /// [`PluginError::Hook`] for the first hook past [`MAX_HOOKS`], with a matcher
    /// [`check_matchers`] refuses, or with a timeout past [`MAX_TIMEOUT_SECONDS`].
    pub fn check(&self) -> Result<(), PluginError> {
        let refused = |hook: &PluginHook, problem| PluginError::Hook {
            event: hook.event,
            matcher: hook.matcher.clone(),
            problem,
        };
        if let Some(hook) = self.taken.get(MAX_HOOKS) {
            return Err(refused(hook, PluginHookProblem::TooMany));
        }
        check_matchers(self.taken.iter().map(|hook| hook.matcher.as_str())).map_err(
            |(index, error)| refused(&self.taken[index], PluginHookProblem::Matcher(error)),
        )?;
        if let Some(hook) = self.taken.iter().find(|hook| {
            hook.timeout
                .is_some_and(|timeout| timeout > MAX_TIMEOUT_SECONDS)
        }) {
            return Err(refused(hook, PluginHookProblem::Timeout));
        }
        Ok(())
    }
}

/// Reads the hooks of `plugin`, which [`super::read_plugin`] read from `tree`: `hooks/hooks.json`,
/// then what the manifest's `hooks` names (a path, an object, or an array of either), each file
/// read once. The files, and the text of the items not taken, together may hold at most 1 MiB.
///
/// # Errors
///
/// [`PluginError::Manifest`] for a file past what is left of the 1 MiB, whose items not taken
/// pass it, not JSON, not an object, or not in Claude Code's hooks format, and for a `hooks` key
/// that names no file inside the plugin.
pub fn read_plugin_hooks(tree: &Tree, plugin: &Plugin) -> Result<PluginHooks, PluginError> {
    let mut reader = Reader {
        left: MAX_MANIFEST_BYTES,
        read: BTreeSet::new(),
        seen: BTreeSet::new(),
        hooks: PluginHooks::default(),
    };
    if tree.file(HOOKS_FILE).is_some() {
        reader.file(tree, HOOKS_FILE)?;
    }
    let manifest = PluginFormat::ClaudeCode.manifest_path();
    let named: &[Value] = match &plugin.hooks_key {
        None => &[],
        Some(Value::Array(entries)) => entries,
        Some(one) => std::slice::from_ref(one),
    };
    for entry in named {
        match entry {
            Value::String(written) => {
                let path = inner_file(tree, written).ok_or_else(|| PluginError::Manifest {
                    path: written.clone(),
                    reason: "is not a file inside the plugin written as `./<path>`",
                })?;
                reader.file(tree, path)?;
            }
            Value::Object(object) => reader.object(manifest, object)?,
            _ => {
                return Err(PluginError::Manifest {
                    path: manifest.to_owned(),
                    reason: "has a `hooks` that is not a path, an object, or an array of them",
                });
            }
        }
    }
    Ok(reader.hooks)
}

/// The path inside the plugin that `written`, a `./<path>` of the manifest, names, when it is a
/// file of `tree`.
fn inner_file<'w>(tree: &Tree, written: &'w str) -> Option<&'w str> {
    let inner = written.strip_prefix("./")?;
    let clean = !inner
        .split('/')
        .any(|segment| matches!(segment, "" | "." | ".."));
    (clean && matches!(tree.get(inner), Some(Node::File(_)))).then_some(inner)
}

/// `matcher` cut to the first character boundary past [`MAX_MATCHER_BYTES`] when it is longer,
/// which [`check_matchers`] still refuses.
fn cut_matcher(matcher: &str) -> &str {
    if matcher.len() <= MAX_MATCHER_BYTES {
        return matcher;
    }
    &matcher[..matcher.ceil_char_boundary(MAX_MATCHER_BYTES + 1)]
}

/// The state of one read of a plugin's hooks files.
struct Reader {
    /// The bytes the files not read yet may still hold together.
    left: usize,
    /// The files read, each read once.
    read: BTreeSet<String>,
    /// What is not taken so far, each listed once.
    seen: BTreeSet<NotTaken>,
    /// The hooks so far.
    hooks: PluginHooks,
}

impl Reader {
    /// Reads the hooks file at `path`, charging its bytes to what is left.
    fn file(&mut self, tree: &Tree, path: &str) -> Result<(), PluginError> {
        if !self.read.insert(path.to_owned()) {
            return Ok(());
        }
        let invalid = |reason| PluginError::Manifest {
            path: path.to_owned(),
            reason,
        };
        let contents = tree
            .file(path)
            .expect("the caller found the file")
            .contents();
        self.left = self
            .left
            .checked_sub(contents.len())
            .ok_or_else(|| invalid(PAST_BOUND))?;
        match serde_json::from_slice::<Value>(contents) {
            Ok(Value::Object(object)) => self.object(path, &object),
            Ok(_) => Err(invalid("is not a JSON object")),
            Err(_) => Err(invalid("is not valid JSON")),
        }
    }

    /// Reads the hooks of `object`, a hooks file's contents found in the file at `path`.
    fn object(&mut self, path: &str, object: &Object) -> Result<(), PluginError> {
        let format = || PluginError::Manifest {
            path: path.to_owned(),
            reason: "is not in Claude Code's hooks format",
        };
        let events = match object.get("hooks") {
            None => &Object::new(),
            Some(events) => events.as_object().ok_or_else(format)?,
        };
        for (name, groups) in events {
            let groups = groups.as_array().ok_or_else(format)?;
            let Ok(event) = name.parse::<HookEvent>() else {
                self.not_taken(path, name, NotTakenReason::Event)?;
                continue;
            };
            for group in groups {
                let group = group.as_object().ok_or_else(format)?;
                let matcher = match group.get("matcher") {
                    None => "",
                    Some(matcher) => matcher.as_str().ok_or_else(format)?,
                };
                let handlers = group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .ok_or_else(format)?;
                let mut first = true;
                for handler in handlers {
                    let handler = handler.as_object().ok_or_else(format)?;
                    let kind = handler
                        .get("type")
                        .and_then(Value::as_str)
                        .ok_or_else(format)?;
                    if kind != "command" {
                        self.not_taken(path, name, NotTakenReason::HandlerType(kind.to_owned()))?;
                        continue;
                    }
                    if let Some(key) = handler
                        .keys()
                        .find(|key| !HANDLER_KEYS.contains(&key.as_str()))
                    {
                        self.not_taken(path, name, NotTakenReason::HandlerKey(key.clone()))?;
                        continue;
                    }
                    let command = handler
                        .get("command")
                        .and_then(Value::as_str)
                        .ok_or_else(format)?;
                    let timeout = match handler.get("timeout") {
                        None => None,
                        // Past `u32`, the timeout is past the limit `check` refuses.
                        Some(timeout) => Some(
                            timeout
                                .as_u64()
                                .filter(|seconds| *seconds > 0)
                                .ok_or_else(format)?
                                .try_into()
                                .unwrap_or(u32::MAX),
                        ),
                    };
                    // `check` refuses every hook past the one at `MAX_HOOKS`, and names a long
                    // matcher by the group's first hook, so copying it whole into every handler
                    // would cost the matcher's length times the handlers before any refusal.
                    let taken = self.hooks.taken.len();
                    if taken > MAX_HOOKS {
                        continue;
                    }
                    let matcher = if first || taken == MAX_HOOKS {
                        matcher
                    } else {
                        cut_matcher(matcher)
                    };
                    first = false;
                    self.hooks.taken.push(PluginHook {
                        event,
                        matcher: matcher.to_owned(),
                        command: command.to_owned(),
                        timeout,
                    });
                }
            }
        }
        for key in object
            .keys()
            .filter(|key| !FILE_KEYS.contains(&key.as_str()))
        {
            self.not_taken(path, key, NotTakenReason::FileKey(path.to_owned()))?;
        }
        Ok(())
    }

    /// Lists what is not taken, once, charging each new item's text to what is left, since an
    /// item copies text, such as a file's path for each of its unknown keys, that the files hold
    /// only once; `path` is the file the item comes from.
    ///
    /// # Errors
    ///
    /// [`PluginError::Manifest`] when the items would pass what is left of the 1 MiB.
    fn not_taken(
        &mut self,
        path: &str,
        event: &str,
        reason: NotTakenReason,
    ) -> Result<(), PluginError> {
        let item = NotTaken {
            event: event.to_owned(),
            reason,
        };
        if self.seen.contains(&item) {
            return Ok(());
        }
        let text = match &item.reason {
            NotTakenReason::Event => "",
            NotTakenReason::FileKey(text)
            | NotTakenReason::HandlerType(text)
            | NotTakenReason::HandlerKey(text) => text,
        };
        self.left = self
            .left
            .checked_sub(item.event.len() + text.len())
            .ok_or_else(|| PluginError::Manifest {
                path: path.to_owned(),
                reason: PAST_BOUND,
            })?;
        self.seen.insert(item.clone());
        self.hooks.not_taken.push(item);
        Ok(())
    }
}
