//! Editing the members of `pandra-guild.toml` the way `guild add` and `guild remove` do, with the
//! table editing of [`DefinitionEdit`]: the member's table changes, and every other byte stays.

use pandra_package::AgentName;
use toml_edit::{Decor, InlineTable, Item, Key, Value};

use super::{
    DefinitionEdit, EditError, Segment, is_source_key, open_with, prefix_text, replace_source,
    source_table, table_at_mut, table_order,
};
use crate::definition::Source;

/// The key of the members' table.
const MEMBERS: &str = "members";

/// The guild file's tables in the order a new one takes among them: a new member goes after the
/// last member's table, or before the quests and the profiles.
const SECTIONS: [&str; 3] = [MEMBERS, "quests", "profiles"];

/// An edit of the members of a guild file, kept as a format-preserving document.
#[derive(Debug, Clone)]
pub struct GuildEdit {
    edit: DefinitionEdit,
}

impl GuildEdit {
    /// Opens the text of a guild file for editing.
    ///
    /// # Errors
    ///
    /// [`EditError::Invalid`] when the text is not a TOML document.
    pub fn open(text: &str) -> Result<Self, EditError> {
        Ok(Self {
            edit: open_with(text, &SECTIONS)?,
        })
    }

    /// Writes `source` as the source of the member `name`. A member that has a table, written as
    /// a table or inline, gets its source keys replaced where they are, its other keys kept with
    /// their comments. A new member goes where its siblings are: as another inline entry beside
    /// inline ones, and otherwise as `[members.<name>]` after the last member's table.
    pub fn set_member(&mut self, name: &AgentName, source: &Source) {
        let document = &mut self.edit.document;
        let members = document.get_mut(MEMBERS);
        if let Some(entry) = members
            .and_then(Item::as_table_like_mut)
            .and_then(|members| members.get_mut(name.as_str()))
        {
            match entry {
                Item::Value(Value::InlineTable(inline)) => replace_inline_in_place(inline, source),
                Item::Table(table) => replace_source(table, source),
                // A member that is no table is refused when the file is read.
                _ => {}
            }
            return;
        }
        let inline_siblings = match document.get(MEMBERS) {
            Some(Item::Value(Value::InlineTable(_))) => true,
            // The last member is inline when the `[members]` table, whose own entries hold the
            // inline members, comes after every member that has a table of its own.
            Some(Item::Table(members)) => {
                let own = members.position();
                members
                    .iter()
                    .any(|(_, entry)| entry.as_inline_table().is_some())
                    && members
                        .iter()
                        .filter_map(|(_, entry)| entry.as_table())
                        .filter(|table| !table.is_dotted())
                        .all(|table| table.position() < own)
            }
            _ => false,
        };
        if inline_siblings {
            let mut inline = source_table(source, "").into_inline_table();
            inline.fmt();
            let entry = Value::InlineTable(inline);
            match document.get_mut(MEMBERS) {
                Some(Item::Value(Value::InlineTable(members))) => {
                    append_inline(members, name, entry);
                }
                Some(Item::Table(members)) => {
                    members.insert(name.as_str(), Item::Value(entry));
                }
                _ => {}
            }
            return;
        }
        let mut table = source_table(source, "\n");
        // The first table of a file has no blank line above it, and a file of comments alone,
        // such as a new one's `#:schema` line, keeps them above the table rather than after it.
        if document.as_table().is_empty() {
            let comments = document.trailing().as_str().unwrap_or_default().to_owned();
            document.set_trailing("");
            let above = comments.trim_end_matches('\n');
            table.decor_mut().set_prefix(if above.trim().is_empty() {
                String::new()
            } else {
                format!("{above}\n\n")
            });
        }
        self.edit.place(MEMBERS, &mut table);
        self.edit.insert_keyed(MEMBERS, name.as_str(), table);
    }

    /// Removes the table of the member `name`, written as a table or inline, keeping the comments
    /// above it.
    pub fn remove_member(&mut self, name: &AgentName) {
        let Some(at) = self.edit.keyed(MEMBERS, name.as_str()) else {
            return;
        };
        if let Some(Item::Table(members)) = self.edit.document.get_mut(MEMBERS)
            && members
                .get(name.as_str())
                .is_some_and(Item::is_inline_table)
        {
            self.remove_inline_entry(name);
            return;
        }
        let first = table_order(&self.edit.document).first() == Some(&at.path());
        self.edit.remove_located(&at);
        // The table that becomes the first gets no blank line above it, as the removed one had
        // none.
        let document = &mut self.edit.document;
        if first
            && document.as_table().iter().all(|(_, item)| !item.is_value())
            && let Some(path) = table_order(document).first().cloned()
            && let Some(table) = table_at_mut(document, &path)
        {
            let above = prefix_text(table.decor());
            table
                .decor_mut()
                .set_prefix(above.trim_start_matches(['\r', '\n']).to_owned());
        }
    }

    /// Removes the inline entry `name` of the `[members]` table. Comments above it stay: above
    /// the next entry, or above the table after `[members]`, or at the end of the file.
    fn remove_inline_entry(&mut self, name: &AgentName) {
        let document = &mut self.edit.document;
        let Some(Item::Table(members)) = document.get_mut(MEMBERS) else {
            return;
        };
        let above = members
            .key(name.as_str())
            .map_or_else(String::new, |key| prefix_text(key.leaf_decor()));
        let next = members
            .iter()
            .map(|(key, _)| key.to_owned())
            .skip_while(|key| key != name.as_str())
            .nth(1);
        members.remove(name.as_str());
        if !above.lines().any(|line| line.trim_start().starts_with('#')) {
            return;
        }
        if let Some(next) = next {
            // A dotted member, `two.path = ...`, is written from its first key's decor.
            let dotted = members
                .get_mut(&next)
                .and_then(Item::as_table_mut)
                .filter(|table| table.is_dotted());
            let key = match dotted {
                Some(table) => {
                    let first = table.iter().next().map(|(key, _)| key.to_owned());
                    first.and_then(|first| table.key_mut(&first))
                }
                None => members.key_mut(&next),
            };
            if let Some(mut key) = key {
                let rest = prefix_text(key.leaf_decor());
                key.leaf_decor_mut().set_prefix(format!("{above}{rest}"));
                return;
            }
        }
        // The first table after `[members]` and its own tables, or else the end of the file.
        let order = table_order(document);
        let after = order
            .iter()
            .skip_while(|path| path.first() != Some(&Segment::Key(MEMBERS.to_owned())))
            .find(|path| path.first() != Some(&Segment::Key(MEMBERS.to_owned())))
            .cloned();
        if let Some(table) = after.and_then(|path| table_at_mut(document, &path)) {
            let rest = prefix_text(table.decor());
            table.decor_mut().set_prefix(format!("{above}{rest}"));
        } else {
            let trailing = document.trailing().as_str().unwrap_or_default().to_owned();
            document.set_trailing(format!("{above}{trailing}"));
        }
    }

    /// The edited text.
    #[must_use]
    pub fn to_text(&self) -> String {
        self.edit.to_text()
    }
}

/// Adds `entry` as `name` after the last entry of the inline `members`, leaving the entries
/// already there as they are written: the spacing before the closing brace moves after the new
/// entry.
fn append_inline(members: &mut InlineTable, name: &AgentName, mut entry: Value) {
    let closing = members.iter_mut().last().and_then(|(_, value)| {
        let suffix = value.decor().suffix().cloned();
        value.decor_mut().set_suffix("");
        suffix
    });
    let mut key = Key::new(name.as_str());
    key.leaf_decor_mut().set_prefix(" ");
    key.leaf_decor_mut().set_suffix(" ");
    entry.decor_mut().set_prefix(" ");
    entry
        .decor_mut()
        .set_suffix(closing.unwrap_or_else(|| " ".into()));
    members.insert_formatted(&key, entry);
}

/// Replaces the source keys of the inline `table` with those of `source` where the first of them
/// was, keeping every other key, and the spacing of each key the new source also writes.
fn replace_inline_in_place(table: &mut InlineTable, source: &Source) {
    // Cleared rather than replaced, so the braces keep their own spacing and trailing comma.
    let old = table.clone();
    table.clear();
    let written = |key: &str| {
        old.key(key)
            .cloned()
            .zip(old.get(key).map(|value| value.decor().clone()))
    };
    let mut new: Option<Vec<(Key, Value)>> = Some(
        source_table(source, "")
            .into_inline_table()
            .into_iter()
            .map(|(key, mut value)| {
                let (key, decor) = written(&key).unwrap_or_else(|| {
                    let mut fresh = Key::new(key);
                    fresh.leaf_decor_mut().set_prefix(" ");
                    fresh.leaf_decor_mut().set_suffix(" ");
                    (fresh, Decor::new(" ", ""))
                });
                *value.decor_mut() = decor;
                (key, value)
            })
            .collect(),
    );
    for (key, value) in &old {
        let written = old.key(key).cloned().unwrap_or_else(|| Key::new(key));
        if is_source_key(key) {
            for (new_key, new_value) in new.take().into_iter().flatten() {
                table.insert_formatted(&new_key, new_value);
            }
            continue;
        }
        table.insert_formatted(&written, value.clone());
    }
    for (new_key, new_value) in new.into_iter().flatten() {
        table.insert_formatted(&new_key, new_value);
    }
    // The spacing before the closing brace is the last value's: it moves to the value now last.
    let closing = old
        .iter()
        .last()
        .map(|(key, value)| (key.to_owned(), value.decor().suffix().cloned()));
    let count = table.len();
    for (index, (key, value)) in table.iter_mut().enumerate() {
        match &closing {
            Some((_, suffix)) if index + 1 == count => {
                value
                    .decor_mut()
                    .set_suffix(suffix.clone().unwrap_or_else(|| " ".into()));
            }
            Some((last, _)) if key.get() == last => value.decor_mut().set_suffix(""),
            _ => {}
        }
    }
}
