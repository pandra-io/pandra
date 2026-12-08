//! Editing `pandra.toml` the way `pandra add` and `pandra remove` do: the tables they add,
//! change, or remove change, and every other byte, comments and order included, stays. The
//! guild file's members are edited the same way ([`GuildEdit`]).

pub(crate) mod guild;
pub(crate) mod hooks;
mod mcp;

use hooks::set_hooks;

use std::collections::BTreeSet;

use pandra_package::{Namespace, SkillName};
use toml_edit::{
    Array, ArrayOfTables, Decor, DocumentMut, InlineTable, Item, Key, RawString, Table, TableLike,
    Value, value,
};

use crate::definition::{GitRef, SOURCE_KEYS, SkillChoice, Source};
use crate::staleness::{ComponentRef, ref_entry};

/// The keys that choose a Git reference.
const REF_KEYS: [&str; 3] = ["tag", "branch", "rev"];

/// The key of the base's table.
const BASE: &str = "base";

/// Every table a definition has, in the order a new one takes among them, as the specification
/// lists them: a new `[skills.<name>]` goes after the other skills, or before the plugins, the
/// servers, and the environment when there is no skill yet.
const SECTIONS: [&str; 8] = [
    BASE,
    "instructions",
    "prompt",
    "skills",
    "plugins",
    "mcp-servers",
    "env",
    HOOKS,
];

/// The key of the `[[hooks]]` entries.
const HOOKS: &str = "hooks";

/// The key that lists the skills a plugin's table leaves out.
const EXCLUDE_SKILLS: &str = "exclude-skills";

/// The key of a plugin's table that names the skills it takes.
const SKILLS: &str = "skills";

/// Why `pandra.toml` cannot be edited as asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    /// The text is not a TOML document.
    #[error("pandra.toml is not a TOML document: {reason}")]
    Invalid {
        /// The parser's message.
        reason: String,
    },
    /// The definition already has a prompt, which no command replaces.
    #[error("pandra.toml already has a prompt")]
    PromptExists,
}

/// An edit of `pandra.toml`, kept as a format-preserving document.
#[derive(Debug, Clone)]
pub struct DefinitionEdit {
    document: DocumentMut,
    /// The document's tables in the order a new one takes among them.
    sections: &'static [&'static str],
}

impl DefinitionEdit {
    /// Opens the text of `pandra.toml` for editing.
    ///
    /// # Errors
    ///
    /// [`EditError::Invalid`] when the text is not a TOML document.
    pub fn open(text: &str) -> Result<Self, EditError> {
        open_with(text, &SECTIONS)
    }

    /// Rewrites `instructions = [{ ... }]` as `[[instructions]]` tables, `hooks = [{ ... }]` as
    /// `[[hooks]]` tables, or `prompt = { ... }` as a `[prompt]` table, where a new one would go,
    /// so that they can be
    /// edited like the header form. Comments go with them: those above the key and above an entry
    /// above its table, those at the end of an entry's line on its table's header line, those on
    /// their own lines after the last entry above the last table, and one after the value on the
    /// first table's header line. Only the edits of that key call it, so other edits leave
    /// the inline form as written.
    fn expand_inline(&mut self, key: &str) {
        let Some(Item::Value(written)) = self.document.get(key) else {
            return;
        };
        let text = |raw: Option<&toml_edit::RawString>| {
            raw.and_then(toml_edit::RawString::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        // Each table: the table, the comment lines above it, and the comments of its header line.
        let mut entries: Vec<(Table, String, Vec<String>)> = Vec::new();
        match written {
            Value::Array(array) => {
                for entry in array {
                    // A value of another type is not a definition's, which reading reports.
                    let Some(inline) = entry.as_inline_table() else {
                        return;
                    };
                    // A comment on the line of the comma before this entry is the previous one's.
                    let prefix = prefix_text(entry.decor());
                    let (same_line, rest) = prefix.split_once('\n').unwrap_or((&prefix, ""));
                    let mut above = comment_lines(rest);
                    match entries.last_mut() {
                        Some((_, _, line)) => line.extend(comment_list(same_line)),
                        None => above.insert_str(0, &comment_lines(same_line)),
                    }
                    let line = comment_list(&text(entry.decor().suffix()));
                    entries.push((inline.clone().into_table(), above, line));
                }
                let trailing = array.trailing().as_str().unwrap_or_default();
                let (same_line, rest) = trailing.split_once('\n').unwrap_or((trailing, ""));
                if let Some((_, above, line)) = entries.last_mut() {
                    line.extend(comment_list(same_line));
                    above.push_str(&comment_lines(rest));
                }
            }
            Value::InlineTable(inline) => {
                entries.push((inline.clone().into_table(), String::new(), Vec::new()));
            }
            _ => return,
        }
        let after = comment_list(&text(written.decor().suffix()));
        let above = text(
            self.document
                .key(key)
                .and_then(|written| written.leaf_decor().prefix()),
        );
        if let Some((_, comments, line)) = entries.first_mut() {
            // The blank lines before the key are the new table's own one.
            comments.insert_str(0, above.trim_start_matches(['\r', '\n']));
            line.extend(after);
        }
        self.document.remove(key);
        let position = self.position_for(key);
        let mut detached = self.detached_comments(position);
        let mut tables = entries.into_iter().map(|(mut table, comments, line)| {
            let above = detached.take().unwrap_or_else(|| "\n".to_owned());
            table.decor_mut().set_prefix(format!("{above}{comments}"));
            if !line.is_empty() {
                table.decor_mut().set_suffix(format!(" {}", line.join(" ")));
            }
            table.set_position(Some(position));
            table
        });
        if key == "instructions" || key == HOOKS {
            self.document
                .insert(key, Item::ArrayOfTables(tables.collect()));
        } else if let Some(table) = tables.next() {
            self.document.insert(key, Item::Table(table));
        }
    }

    /// Adds the table `[skills.<name>]` for `source` after the other skills, or as the first
    /// one where the sections' fixed order puts it.
    pub fn add_skill(&mut self, name: &SkillName, source: &Source) {
        let mut table = source_table(source, "\n");
        self.place("skills", &mut table);
        self.insert_keyed("skills", name.as_str(), table);
    }

    /// Adds `[plugins.<name>]` for `source`, with the key `choice` is written as and
    /// `hooks = false` when `hooks` is `Some(false)`, after the other plugins, or as the first one
    /// where the sections' fixed order puts it.
    pub fn add_plugin(
        &mut self,
        name: &Namespace,
        source: &Source,
        choice: &SkillChoice,
        hooks: Option<bool>,
    ) {
        let mut table = source_table(source, "\n");
        set_choice(&mut table, choice);
        set_hooks(&mut table, hooks);
        self.place("plugins", &mut table);
        self.insert_keyed("plugins", name.as_str(), table);
    }

    /// Replaces the source keys of `[plugins.<name>]` with `source`, where they were, keeps
    /// its other keys and comments, writes `choice` as its `skills` or `exclude-skills`, and
    /// writes `hooks = false` for `Some(false)`, removes `hooks` for `Some(true)`, and keeps it as
    /// it is for `None`.
    pub fn update_plugin(
        &mut self,
        name: &Namespace,
        source: &Source,
        choice: &SkillChoice,
        hooks: Option<bool>,
    ) {
        let component = ComponentRef::Plugin { name: name.clone() };
        let Some(table) = self.table_mut(&component) else {
            // An inline table changes in place, as `update_git_ref` changes one: its source keys
            // go, and the new source's follow its other keys.
            if let Some(inline) = self.inline_mut(&component) {
                replace_inline_source(inline, source);
                set_choice(inline, choice);
                set_hooks(inline, hooks);
                inline.fmt();
            }
            return;
        };
        replace_source(table, source);
        set_choice(table, choice);
        set_hooks(table, hooks);
    }

    /// Adds `[base]` for `source` before every other table, or replaces the source keys of the
    /// `[base]` the definition has, keeping its other keys and comments.
    pub fn set_base(&mut self, source: &Source) {
        // An inline table changes in place, as `update_plugin` changes one: its source keys go,
        // and the new source's follow its other keys.
        if let Some(inline) = self
            .document
            .get_mut(BASE)
            .and_then(Item::as_inline_table_mut)
        {
            replace_inline_source(inline, source);
            inline.fmt();
            return;
        }
        if let Some(table) = self.table_mut(&ComponentRef::Base) {
            replace_source(table, source);
            return;
        }
        let mut table = source_table(source, "\n");
        self.place(BASE, &mut table);
        self.document.insert(BASE, Item::Table(table));
    }

    /// Adds an `[[instructions]]` table for `source` after the last one.
    pub fn add_instructions(&mut self, source: &Source) {
        self.expand_inline("instructions");
        let table = source_table(source, "\n");
        self.insert_table("instructions", table);
    }

    /// Adds the `[prompt]` table for `source` after the `[[instructions]]` tables.
    ///
    /// # Errors
    ///
    /// [`EditError::PromptExists`] when the definition has a prompt.
    pub fn add_prompt(&mut self, source: &Source) -> Result<(), EditError> {
        if self.document.contains_key("prompt") {
            return Err(EditError::PromptExists);
        }
        let mut table = source_table(source, "\n");
        self.place("prompt", &mut table);
        self.document.insert("prompt", Item::Table(table));
        Ok(())
    }

    /// Replaces the `tag`, `branch`, or `rev` of `component`'s table with `git_ref`, where the
    /// old key was, or after `path` or `git` when it had none.
    pub fn update_git_ref(&mut self, component: &ComponentRef, git_ref: Option<&GitRef>) {
        self.expand_inline_of(component);
        let Some(table) = self.table_mut(component) else {
            // An inline table changes in place, with the new ref as its last key.
            if let Some(inline) = self.inline_mut(component) {
                for key in REF_KEYS {
                    inline.remove(key);
                }
                if let Some((key, text)) = git_ref.map(ref_entry) {
                    inline.insert(key, text.into());
                }
                // The spacing the removed key carried would stay inside the braces otherwise.
                inline.fmt();
            }
            return;
        };
        let entries = take_entries(table);
        let had_ref = entries.iter().any(|(key, _)| REF_KEYS.contains(&key.get()));
        let anchor = if entries.iter().any(|(key, _)| key.get() == "path") {
            "path"
        } else {
            "git"
        };
        let mut new_entry = git_ref.map(ref_entry);
        for (key, item) in entries {
            let name = key.get().to_owned();
            if REF_KEYS.contains(&name.as_str()) {
                // The new ref takes the old one's place, comments around it included.
                if let Some((new_key, text)) = new_entry.take() {
                    let mut new_key = Key::new(new_key);
                    *new_key.leaf_decor_mut() = key.leaf_decor().clone();
                    *new_key.dotted_decor_mut() = key.dotted_decor().clone();
                    let mut new_value = value(text);
                    if let (Some(new), Some(old)) = (new_value.as_value_mut(), item.as_value()) {
                        *new.decor_mut() = old.decor().clone();
                    }
                    table.insert_formatted(&new_key, new_value);
                }
                continue;
            }
            table.insert_formatted(&key, item);
            if !had_ref
                && name == anchor
                && let Some((new_key, text)) = new_entry.take()
            {
                table.insert(new_key, value(text));
            }
        }
    }

    /// Removes `component`'s table; comments above it stay, above the table that follows.
    pub fn remove(&mut self, component: &ComponentRef) {
        self.expand_inline_of(component);
        if let Some(at) = self.locate(component) {
            self.remove_located(&at);
        }
    }

    /// Removes the table at `at`, keeping the comments above it above the table that follows.
    fn remove_located(&mut self, at: &Located) {
        let order = table_order(&self.document);
        let removed = match at {
            Located::Array(key, index) => {
                let Some(array) = self
                    .document
                    .get_mut(key)
                    .and_then(Item::as_array_of_tables_mut)
                else {
                    return;
                };
                let table = array.get(*index).cloned();
                array.remove(*index);
                if array.is_empty() {
                    self.document.remove(key);
                }
                table
            }
            Located::Table(key) => self
                .document
                .remove(key)
                .and_then(|item| item.into_table().ok()),
            Located::Keyed(parent, key) => self
                .take_keyed(parent, key)
                .and_then(|item| item.into_table().ok()),
        };
        let Some(removed) = removed else {
            return;
        };
        let kept = prefix_text(removed.decor());
        if !kept.lines().any(|line| line.trim_start().starts_with('#')) {
            return;
        }
        let path = at.path();
        let next = order
            .iter()
            .skip_while(|other| **other != path)
            .nth(1)
            .map(|next| shifted(next, &path));
        let target = next.and_then(|next| table_at_mut(&mut self.document, &next));
        let kept = format!("{}\n", kept.trim_end_matches('\n'));
        if let Some(table) = target {
            let rest = prefix_text(table.decor());
            table.decor_mut().set_prefix(format!("{kept}{rest}"));
        } else {
            let trailing = self
                .document
                .trailing()
                .as_str()
                .unwrap_or_default()
                .to_owned();
            self.document.set_trailing(format!("{kept}{trailing}"));
        }
    }

    /// Inserts `table` as `[<parent>.<key>]`, creating `parent` as an implicit table, which has
    /// no header of its own, when there is none.
    fn insert_keyed(&mut self, parent: &str, key: &str, table: Table) {
        let item = self.document.entry(parent).or_insert_with(|| {
            let mut parent = Table::new();
            parent.set_implicit(true);
            Item::Table(parent)
        });
        // An inline `parent = { ... }` cannot hold a table header, so it becomes one.
        let converted = item.as_inline_table().cloned().map(|inline| {
            let mut converted = inline.into_table();
            converted.set_implicit(true);
            *item = Item::Table(converted);
        });
        if converted.is_some()
            && let Some(mut written) = self.document.key_mut(parent)
        {
            // The key no longer stands before ` = `, so it loses the spacing it had there.
            written.leaf_decor_mut().clear();
        }
        if let Some(parent) = self.document.get_mut(parent).and_then(Item::as_table_mut) {
            parent.insert(key, Item::Table(table));
        }
    }

    /// Removes the table `key` under `parent`, or its inline table, and `parent` when it is left
    /// empty and was not written itself.
    fn take_keyed(&mut self, parent: &str, key: &str) -> Option<Item> {
        let removed = self
            .document
            .get_mut(parent)
            .and_then(Item::as_table_like_mut)?
            .remove(key)?;
        if self
            .document
            .get(parent)
            .and_then(Item::as_table)
            .is_some_and(|table| table.is_empty() && table.is_implicit())
        {
            self.document.remove(parent);
        }
        Some(removed)
    }

    /// The edited text.
    pub fn to_text(&self) -> String {
        self.document.to_string()
    }

    /// Inserts `table` into the array of tables `key`, where the sections put it.
    fn insert_table(&mut self, key: &str, mut table: Table) {
        self.place(key, &mut table);
        let item = self
            .document
            .entry(key)
            .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
        if let Some(array) = item.as_array_of_tables_mut() {
            array.push(table);
        }
    }

    /// Gives `table` the position [`Self::position_for`] finds for `key`, and the comments
    /// [`Self::detached_comments`] leaves above it.
    fn place(&mut self, key: &str, table: &mut Table) {
        let position = self.position_for(key);
        table.set_position(Some(position));
        if let Some(comments) = self.detached_comments(position) {
            table.decor_mut().set_prefix(comments);
        }
    }

    /// Takes from the table after `position` the comments above it up to their last blank
    /// line, which stay above a new table at `position`, as `config.toml` keeps them: a note
    /// that a blank line keeps apart from the header stays where it is, and only the block
    /// that touches the header stays with it.
    fn detached_comments(&mut self, position: isize) -> Option<String> {
        let next = table_order(&self.document).into_iter().find(|path| {
            table_at_mut(&mut self.document, path)
                .is_some_and(|table| table.position() == Some(position + 1))
        })?;
        let table = table_at_mut(&mut self.document, &next)?;
        let prefix = prefix_text(table.decor());
        let lines: Vec<&str> = prefix.split_inclusive('\n').collect();
        let blank = lines.iter().rposition(|line| line.trim().is_empty())?;
        let kept = lines[..=blank].concat();
        if !kept.lines().any(|line| line.trim_start().starts_with('#')) {
            return None;
        }
        table
            .decor_mut()
            .set_prefix(format!("\n{}", &prefix[kept.len()..]));
        Some(kept)
    }

    /// Renumbers the tables with gaps and returns the position after the last table of `key`,
    /// else before the first table of a section the sections put after it, else after every
    /// table.
    fn position_for(&mut self, key: &str) -> isize {
        let sections = self.sections;
        let before = sections
            .iter()
            .position(|section| *section == key)
            .map_or(&[][..], |index| &sections[index + 1..]);
        let order = table_order(&self.document);
        for (index, path) in order.iter().enumerate() {
            if let Some(table) = table_at_mut(&mut self.document, path) {
                table.set_position(Some(gap(index)));
            }
        }
        let first_key = |path: &Vec<Segment>| match path.first() {
            Some(Segment::Key(first)) => Some(first.clone()),
            _ => None,
        };
        if let Some(last) = order
            .iter()
            .rposition(|path| first_key(path).as_deref() == Some(key))
        {
            return gap(last) + 1;
        }
        if let Some(first) = order
            .iter()
            .position(|path| first_key(path).is_some_and(|first| before.contains(&first.as_str())))
        {
            return gap(first) - 1;
        }
        gap(order.len())
    }

    /// [`Self::expand_inline`] for the key of `component`, when it is the instructions or the
    /// prompt.
    fn expand_inline_of(&mut self, component: &ComponentRef) {
        match component {
            ComponentRef::Instructions { .. } => self.expand_inline("instructions"),
            ComponentRef::Prompt => self.expand_inline("prompt"),
            ComponentRef::Hook { .. } => self.expand_inline(HOOKS),
            ComponentRef::Skill { .. }
            | ComponentRef::McpServer { .. }
            | ComponentRef::Plugin { .. }
            | ComponentRef::Base => {}
        }
    }

    /// Where `component`'s table is.
    fn locate(&self, component: &ComponentRef) -> Option<Located> {
        match component {
            ComponentRef::Skill { name } => self.keyed("skills", name.as_str()),
            ComponentRef::Instructions { index } => {
                let index = usize::try_from(*index).ok()?;
                let array = self.document.get("instructions")?.as_array_of_tables()?;
                (index < array.len()).then(|| Located::Array("instructions".to_owned(), index))
            }
            ComponentRef::Prompt => self
                .document
                .contains_key("prompt")
                .then(|| Located::Table("prompt".to_owned())),
            ComponentRef::McpServer { name } => self.keyed("mcp-servers", name.as_str()),
            ComponentRef::Base => self
                .document
                .contains_key(BASE)
                .then(|| Located::Table(BASE.to_owned())),
            ComponentRef::Plugin { name } => self.keyed("plugins", name.as_str()),
            ComponentRef::Hook { index } => {
                let index = usize::try_from(*index).ok()?;
                let array = self.document.get(HOOKS)?.as_array_of_tables()?;
                (index < array.len()).then(|| Located::Array(HOOKS.to_owned(), index))
            }
        }
    }

    /// The table `key` under `parent`, written as a table or inline.
    fn keyed(&self, parent: &str, key: &str) -> Option<Located> {
        self.document
            .get(parent)?
            .as_table_like()?
            .get(key)?
            .is_table_like()
            .then(|| Located::Keyed(parent.to_owned(), key.to_owned()))
    }

    /// `component`'s inline table, such as `review = { path = "..." }` under `[skills]`.
    fn inline_mut(&mut self, component: &ComponentRef) -> Option<&mut InlineTable> {
        let Located::Keyed(parent, key) = self.locate(component)? else {
            return None;
        };
        self.document
            .get_mut(&parent)?
            .as_table_like_mut()?
            .get_mut(&key)?
            .as_inline_table_mut()
    }

    fn table_mut(&mut self, component: &ComponentRef) -> Option<&mut Table> {
        let at = self.locate(component)?;
        table_at_mut(&mut self.document, &at.path())
    }
}

/// Opens `text` for editing as a document whose tables take the order of `sections`.
fn open_with(text: &str, sections: &'static [&'static str]) -> Result<DefinitionEdit, EditError> {
    let document = text
        .parse::<DocumentMut>()
        .map_err(|error| EditError::Invalid {
            reason: error.message().to_owned(),
        })?;
    Ok(DefinitionEdit { document, sections })
}

/// The comments of `text`, each without its indentation.
fn comment_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// The comment lines of `text`, each without its indentation and ending in a newline.
fn comment_lines(text: &str) -> String {
    text.lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('#'))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// Where a component's table is in the document.
enum Located {
    /// The table at this index of the array of tables under this key.
    Array(String, usize),
    /// The table under this key.
    Table(String),
    /// The table under the second key, inside the table under the first.
    Keyed(String, String),
}

impl Located {
    fn path(&self) -> Vec<Segment> {
        match self {
            Self::Array(key, index) => vec![Segment::Key(key.clone()), Segment::Index(*index)],
            Self::Table(key) => vec![Segment::Key(key.clone())],
            Self::Keyed(parent, key) => {
                vec![Segment::Key(parent.clone()), Segment::Key(key.clone())]
            }
        }
    }
}

/// A step from a table to one inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// The table or array of tables under a key.
    Key(String),
    /// A table of an array of tables.
    Index(usize),
}

/// Leaves room between neighbouring tables for one inserted table.
fn gap(index: usize) -> isize {
    isize::try_from(index).unwrap_or(isize::MAX / 2 - 1) * 2 + 2
}

/// The paths of the document's tables, the root left out, in the order the document shows them:
/// by position, a table without one taking the position of the table before it.
fn table_order(document: &DocumentMut) -> Vec<Vec<Segment>> {
    fn visit(
        table: &Table,
        path: &mut Vec<Segment>,
        last: &mut isize,
        found: &mut Vec<(isize, Vec<Segment>)>,
    ) {
        if !table.is_dotted() {
            if let Some(position) = table.position() {
                *last = position;
            }
            // Implicit tables, such as `[env]` above `[env.TOKEN]`, are not shown.
            if !path.is_empty() && !table.is_implicit() {
                found.push((*last, path.clone()));
            }
        }
        for (key, item) in table {
            match item {
                Item::Table(inner) => {
                    path.push(Segment::Key(key.to_owned()));
                    visit(inner, path, last, found);
                    path.pop();
                }
                Item::ArrayOfTables(array) => {
                    for (index, inner) in array.iter().enumerate() {
                        path.push(Segment::Key(key.to_owned()));
                        path.push(Segment::Index(index));
                        visit(inner, path, last, found);
                        path.pop();
                        path.pop();
                    }
                }
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    visit(document.as_table(), &mut Vec::new(), &mut 0, &mut found);
    found.sort_by_key(|(position, _)| *position);
    found.into_iter().map(|(_, path)| path).collect()
}

/// The table at `path`.
fn table_at_mut<'d>(document: &'d mut DocumentMut, path: &[Segment]) -> Option<&'d mut Table> {
    let mut table = document.as_table_mut();
    let mut segments = path.iter().peekable();
    while let Some(segment) = segments.next() {
        let Segment::Key(key) = segment else {
            return None;
        };
        let item = table.get_mut(key)?;
        table = match segments.peek() {
            Some(Segment::Index(index)) => {
                segments.next();
                item.as_array_of_tables_mut()?.get_mut(*index)?
            }
            _ => item.as_table_mut()?,
        };
    }
    Some(table)
}

/// The path `next` had before the table at `removed` was removed: a later table of the same
/// array moves down by one.
fn shifted(next: &[Segment], removed: &[Segment]) -> Vec<Segment> {
    let mut next = next.to_vec();
    if let (
        Some(Segment::Key(a)),
        Some(Segment::Index(i)),
        Some(Segment::Key(b)),
        Some(Segment::Index(j)),
    ) = (next.first(), next.get(1), removed.first(), removed.get(1))
        && a == b
        && i > j
    {
        let index = *i - 1;
        next[1] = Segment::Index(index);
    }
    next
}

/// A multi-line table that writes `source`, with `prefix` above its header.
fn source_table(source: &Source, prefix: &str) -> Table {
    let mut table = Table::new();
    match source {
        Source::Local { path } => {
            table.insert("path", value(path.as_str()));
        }
        Source::Git { url, path, git_ref } => {
            table.insert("git", value(url.as_written()));
            if let Some(path) = path {
                table.insert("path", value(path.as_str()));
            }
            if let Some(git_ref) = git_ref {
                let (key, text) = ref_entry(git_ref);
                table.insert(key, value(text));
            }
        }
        Source::Https { url, path, sha256 } => {
            table.insert("url", value(url.as_str()));
            if let Some(path) = path {
                table.insert("path", value(path.as_str()));
            }
            if let Some(sha256) = sha256 {
                table.insert("sha256", value(sha256.as_str()));
            }
        }
        Source::Oci { written, .. } => {
            table.insert("oci", value(written.as_str()));
        }
    }
    table.decor_mut().set_prefix(prefix);
    table
}

/// Whether `key` writes a table's source; `oci` is one only in `[base]`, and no other table
/// holds it.
fn is_source_key(key: &str) -> bool {
    SOURCE_KEYS.contains(&key) || key == "oci"
}

/// Replaces the source keys of the inline `table` with those of `source`, which follow its other
/// keys.
fn replace_inline_source(table: &mut InlineTable, source: &Source) {
    table.retain(|key, _| !is_source_key(key));
    for (key, item) in &source_table(source, "") {
        if let Some(written) = item.as_value() {
            table.insert(key, written.clone());
        }
    }
}

/// Replaces the source keys of `table` with those of `source`, where the first of them was,
/// and keeps the table's other keys with their comments. A key that the new source also
/// writes keeps the comments around it and after its value.
fn replace_source(table: &mut Table, source: &Source) {
    let mut new = take_entries(&mut source_table(source, ""));
    let entries = take_entries(table);
    // The table's keys in three runs: before its first source key, its source keys, and the
    // other keys from there on.
    let mut before: Vec<(Key, Item)> = Vec::new();
    let mut old_source: Vec<(Key, Item)> = Vec::new();
    let mut rest: Vec<(Key, Item)> = Vec::new();
    for (key, item) in entries {
        if is_source_key(key.get()) {
            old_source.push((key, item));
        } else if old_source.is_empty() {
            before.push((key, item));
        } else {
            rest.push((key, item));
        }
    }
    for (key, item) in &mut new {
        // The same key keeps the comments around it and after its value.
        if let Some((old_key, old_item)) = old_source.iter().find(|(old, _)| old.get() == key.get())
        {
            *key.leaf_decor_mut() = old_key.leaf_decor().clone();
            if let (Some(new_value), Some(old_value)) = (item.as_value_mut(), old_item.as_value()) {
                *new_value.decor_mut() = old_value.decor().clone();
            }
        }
    }
    // A table that had no source key gets the new ones first.
    let (first, second) = if old_source.is_empty() {
        (new, before)
    } else {
        (before, new)
    };
    for (key, item) in first.into_iter().chain(second).chain(rest) {
        table.insert_formatted(&key, item);
    }
}

/// Writes `choice` as `table`'s `skills` or `exclude-skills`, and drops the other key. An
/// empty `exclude-skills` goes with its key, as every skill is then taken; an empty `skills`
/// stays, as it takes none.
fn set_choice(table: &mut dyn TableLike, choice: &SkillChoice) {
    let (key, other, names) = match choice {
        SkillChoice::Except(names) => (EXCLUDE_SKILLS, SKILLS, names),
        SkillChoice::Only(names) => (SKILLS, EXCLUDE_SKILLS, names),
    };
    table.remove(other);
    if names.is_empty() && key == EXCLUDE_SKILLS {
        table.remove(key);
        return;
    }
    set_names(table, key, names);
}

/// Takes every entry out of `table`, in order, each key with its comments.
fn take_entries(table: &mut Table) -> Vec<(Key, Item)> {
    let names: Vec<String> = table.iter().map(|(key, _)| key.to_owned()).collect();
    names
        .iter()
        .filter_map(|name| table.remove_entry(name))
        .collect()
}

/// The text written before an item: its comments and blank lines.
fn prefix_text(decor: &Decor) -> String {
    decor
        .prefix()
        .and_then(RawString::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Makes `table`'s `key` the list of `names`: the names it keeps stay where they were, with
/// their comments, and the others follow.
fn set_names(table: &mut dyn TableLike, key: &str, names: &[SkillName]) {
    let Some(listed) = table.get_mut(key).and_then(Item::as_array_mut) else {
        let names: Array = names.iter().map(SkillName::as_str).collect();
        table.insert(key, value(names));
        return;
    };
    // Sets, as a hand-written list can be long, and this runs under the project's lock.
    let wanted: BTreeSet<&str> = names.iter().map(SkillName::as_str).collect();
    // The first name keeps the list's opening space, whichever name is first now.
    let opening = listed
        .get(0)
        .and_then(|first| first.decor().prefix())
        .cloned();
    listed.retain(|item| item.as_str().is_some_and(|name| wanted.contains(name)));
    if let (Some(first), Some(opening)) = (listed.get_mut(0), opening) {
        first.decor_mut().set_prefix(opening);
    }
    let known: BTreeSet<String> = listed
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    for name in names {
        if !known.contains(name.as_str()) {
            listed.push(name.as_str());
        }
    }
}
