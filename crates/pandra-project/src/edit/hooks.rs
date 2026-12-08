//! Writing a `[[hooks]]` entry, as `pandra add --hook` does.

use pandra_package::{HookEvent, Matcher};
use toml_edit::{Item, Table, TableLike, value};

use super::{DefinitionEdit, HOOKS};

/// What [`DefinitionEdit::add_hook`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookWrite {
    /// It added a new entry.
    Added,
    /// It changed the `timeout` of the entry with the same event, matcher, and command.
    Updated,
    /// The entry was there as asked.
    Unchanged,
}

impl DefinitionEdit {
    /// Writes the `[[hooks]]` entry that runs `command` on `event` for `matcher`: the entry with
    /// the same event, matcher, and command gets `timeout`, or loses its own without one, and any
    /// other is added after the last `[[hooks]]` entry, or after every other table. An entry whose
    /// matcher is `""` or `"*"` is the same as one without a matcher.
    pub fn add_hook(
        &mut self,
        event: HookEvent,
        matcher: Option<&Matcher>,
        command: &str,
        timeout: Option<u32>,
    ) -> HookWrite {
        self.expand_inline(HOOKS);
        let matcher = matcher.map(Matcher::as_str);
        let same = |table: &Table| {
            let text = |key| table.get(key).and_then(Item::as_str);
            text("event") == Some(event.as_str())
                && text("matcher").filter(|text| !Matcher::matches_all(text)) == matcher
                && text("command") == Some(command)
        };
        let entries = self
            .document
            .get_mut(HOOKS)
            .and_then(Item::as_array_of_tables_mut);
        if let Some(entry) = entries.and_then(|entries| entries.iter_mut().find(|t| same(t))) {
            let written = entry.get("timeout").and_then(Item::as_integer);
            if written == timeout.map(i64::from) {
                return HookWrite::Unchanged;
            }
            match timeout {
                Some(seconds) => {
                    entry.insert("timeout", value(i64::from(seconds)));
                }
                None => {
                    entry.remove("timeout");
                }
            }
            return HookWrite::Updated;
        }
        let mut table = Table::new();
        table.insert("event", value(event.as_str()));
        if let Some(matcher) = matcher {
            table.insert("matcher", value(matcher));
        }
        table.insert("command", value(command));
        if let Some(seconds) = timeout {
            table.insert("timeout", value(i64::from(seconds)));
        }
        table.decor_mut().set_prefix("\n");
        self.insert_table(HOOKS, table);
        HookWrite::Added
    }
}

/// Writes a plugin table's `hooks = false` for `Some(false)`, removes the key for `Some(true)`,
/// and leaves it for `None`.
pub(super) fn set_hooks(table: &mut dyn TableLike, hooks: Option<bool>) {
    match hooks {
        Some(false) => {
            table.insert(HOOKS, value(false));
        }
        Some(true) => {
            table.remove(HOOKS);
        }
        None => {}
    }
}
