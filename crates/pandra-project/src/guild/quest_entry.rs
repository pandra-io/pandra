//! The `[quests.<name>]` tables of a guild file: each names the directory of a quest file with
//! `path`, and nothing else.

use std::path::Path;

use pandra_package::{AgentName, Untrusted};

use super::quest::named;
use crate::QUEST_FILE;
use crate::definition::{Field, Walker};
use crate::location::Location;

/// The keys of a `[quests.<name>]` table. `description` and `steps` are among them so that they
/// get the message that moves them into the quest file instead of `key_unknown`.
const ENTRY_KEYS: &[&str] = &["path", "description", "steps"];

/// One `[quests.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestEntry {
    /// The quest's name, the key of its table.
    pub name: AgentName,
    /// The quest's directory as the guild file writes it: relative, without `..` segments.
    pub path: String,
    /// Where the table starts.
    pub location: Location,
}

/// Reads the `[quests]` table: every entry, in file order.
pub(super) fn quest_entries(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<QuestEntry> {
    let Some(at) = walker.table(field) else {
        return Vec::new();
    };
    walker
        .entries(&at.path, at.table)
        .iter()
        .filter_map(|entry| quest_entry(walker, entry))
        .collect()
}

/// Reads one entry, or returns `None` after reporting why it is invalid.
fn quest_entry(walker: &mut Walker<'_>, entry: &Field<'_>) -> Option<QuestEntry> {
    let name = match named("quest", entry.key.get()) {
        Ok(name) => name,
        Err(reason) => {
            // As for a member, a table under an invalid name is not walked.
            walker.invalid_key(entry, reason);
            return None;
        }
    };
    let at = walker.table(entry)?;
    let fields = walker.fields(&at.path, at.table, ENTRY_KEYS);
    let written = fields.iter().find(|field| field.key.get() == "path");
    let path = written.and_then(|field| walker.checked(field, quest_path));
    // The directory the moved keys go to: the one `path` names, or the default for a table
    // without a valid one.
    let dir = path.clone().unwrap_or_else(|| format!("quests/{name}"));
    let file = Path::new(&dir).join(QUEST_FILE);
    for field in fields.iter().filter(|field| field.key.get() != "path") {
        walker.invalid_value(
            field,
            format!(
                "belongs in the quest file: move it into `{}`, without the `quests.{name}.` prefix, and name that directory here with `path = \"{}\"`",
                Untrusted(file.display()),
                Untrusted(&dir),
            ),
        );
    }
    if written.is_none() {
        walker.missing(at.offset, &format!("{}.path", at.path));
    }
    Some(QuestEntry {
        name,
        path: path?,
        location: walker.locate(at.offset),
    })
}

/// Checks a quest's `path` as a `path` member's is checked: relative, and without `..` segments.
fn quest_path(text: &str) -> Result<String, String> {
    if text.is_empty() || text.starts_with('/') || text.split('/').any(|segment| segment == "..") {
        return Err("must be a relative path to the quest's directory, without `..`".to_owned());
    }
    Ok(text.to_owned())
}
