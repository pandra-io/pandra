//! The guild file, `pandra-guild.toml`: the agents a repository works with, each under a short
//! name, read strictly because a repository may come from anyone.

pub(crate) mod find;
mod load;
pub(crate) mod lock;
pub(crate) mod profile;
pub(crate) mod quest;
pub(crate) mod quest_entry;
#[cfg(feature = "schema")]
pub(crate) mod schema;
pub(crate) mod template;

pub(crate) use find::{GuildEntry, GuildError};
pub(crate) use lock::GuildLock;
pub(crate) use profile::Profile;
pub(crate) use quest::{Check, Quest, QuestBudget, Step};
pub(crate) use quest_entry::QuestEntry;

use std::collections::BTreeSet;

use pandra_package::{AgentName, SkillRef};

use crate::definition::{
    DefinitionErrors, Exclusions, Field, Source, Walker, base_source, find, parse_toml,
    refuse_archive, refuse_browser_page,
};
use crate::location::{Location, Locator};

/// The top-level keys and tables of a guild file.
const ROOT_KEYS: &[&str] = &["members", "quests", "profiles"];

/// The keys of a `[members.<name>]` table. `url` and `sha256` are among them so that they get the
/// message about what a member is instead of `key_unknown`.
const MEMBER_KEYS: &[&str] = &[
    "path",
    "git",
    "oci",
    "tag",
    "branch",
    "rev",
    "url",
    "sha256",
    "preload-skills",
];

/// A valid guild file.
///
/// One from [`GuildFile::parse`] is valid: every member has a valid name and a source that
/// follows `[base]`'s rules, a `path` member's path and a quest's path have no `..` segment, and
/// every profile names only members and sets a model only with a harness. One from
/// [`GuildFile::parse_for_edit`] may lack the member it set aside, which its profiles can still
/// name. The quests' own files are read by [`Guild::find`](find::Guild::find) and
/// [`Guild::open`](find::Guild::open).
#[derive(Debug, Clone, PartialEq)]
pub struct GuildFile {
    /// The members, in file order.
    pub members: Vec<Member>,
    /// The `[quests.<name>]` tables, each naming a quest file, in file order.
    pub quests: Vec<QuestEntry>,
    /// The profiles, in file order.
    pub profiles: Vec<Profile>,
}

/// One `[members.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The member's name, the key of its table.
    pub name: AgentName,
    /// Where the member comes from: a project inside the guild's directory, a Git project, or a
    /// package.
    pub source: Source,
    /// The skills a new session of the member preloads, `preload-skills`, each once by its name.
    pub preload_skills: Option<Exclusions<SkillRef>>,
    /// Where the member's table starts.
    pub location: Location,
}

impl GuildFile {
    /// Parses and validates the text of `pandra-guild.toml`.
    ///
    /// # Errors
    ///
    /// Returns every problem in file order: text that is not TOML (that problem alone), unknown
    /// keys and tables, invalid member names, invalid sources, invalid quest tables, and invalid
    /// profiles.
    pub fn parse(text: &str) -> Result<Self, DefinitionErrors> {
        Self::parse_with(text, None).map(|(file, _)| file)
    }

    /// Parses `text` as [`GuildFile::parse`] does for a command that edits the member `name`,
    /// whose own keys it replaces or removes: when that member is a table and every problem of
    /// the file is in it, the member is set aside, left out of [`GuildFile::members`], and the file is read
    /// without its problems. Returns whether the member was set aside, which needs `name` to be a
    /// valid member's name.
    ///
    /// # Errors
    ///
    /// Those of [`GuildFile::parse`], the member's problems among them, when the file has a
    /// problem elsewhere.
    pub fn parse_for_edit(text: &str, name: &str) -> Result<(Self, bool), DefinitionErrors> {
        // A table whose key is not a member's name is no member to edit.
        let editing = name.parse::<AgentName>().is_ok().then_some(name);
        Self::parse_with(text, editing)
    }

    fn parse_with(text: &str, editing: Option<&str>) -> Result<(Self, bool), DefinitionErrors> {
        let document = parse_toml(text)?;
        let mut walker = Walker::new(Locator::new(text), ROOT_KEYS);
        let fields = walker.fields("", document.as_table(), ROOT_KEYS);
        let mut members = Vec::new();
        // The names under `[members]`, valid or not, against which a profile's members are
        // checked: a member whose table is invalid is reported once, there.
        let mut declared = BTreeSet::new();
        // The problems in the table of the member being edited.
        let mut edited = 0;
        // Members first, wherever they are written, so that a profile's members can be checked.
        for field in fields.iter().filter(|field| field.key.get() == "members") {
            if let Some(at) = walker.table(field) {
                let entries = walker.entries(&at.path, at.table);
                declared.extend(entries.iter().map(|entry| entry.key.get().to_owned()));
                members = entries
                    .iter()
                    .filter_map(|entry| {
                        let before = walker.problem_count();
                        let read = member(&mut walker, entry);
                        // A member that is not a table has no keys for the edit to replace.
                        if editing == Some(entry.key.get()) && entry.item.is_table_like() {
                            edited = walker.problem_count() - before;
                            // An unknown key leaves the member readable, but it is set aside
                            // whole, as the edit replaces or removes its keys.
                            if edited > 0 {
                                return None;
                            }
                        }
                        read
                    })
                    .collect();
            }
        }
        let mut quests = Vec::new();
        for field in fields.iter().filter(|field| field.key.get() == "quests") {
            quests = quest_entry::quest_entries(&mut walker, field);
        }
        let mut profiles = Vec::new();
        for field in fields.iter().filter(|field| field.key.get() == "profiles") {
            profiles = profile::profiles(&mut walker, field, &declared);
        }
        // Problems are kept in the order they are found, so the member's are the only ones when
        // they are all there are.
        let set_aside = edited > 0 && walker.problem_count() == edited && walker.clear_problems();
        if walker.problem_count() == 0 {
            Ok((
                Self {
                    members,
                    quests,
                    profiles,
                },
                set_aside,
            ))
        } else {
            Err(walker.into_errors())
        }
    }

    /// Returns the profile named `name`, compared exactly.
    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles
            .iter()
            .find(|profile| profile.name.as_str() == name)
    }

    /// Returns the member named `name`, compared exactly.
    pub fn member(&self, name: &str) -> Option<&Member> {
        self.members
            .iter()
            .find(|member| member.name.as_str() == name)
    }
}

/// Validates one member: its name, the key of `entry`, and its table, the value.
fn member(walker: &mut Walker<'_>, entry: &Field<'_>) -> Option<Member> {
    // An invalid name may be as long as the file, so its table is not walked: every key of it
    // would copy the name into its dotted key.
    let name = walker.key_name::<AgentName>(entry)?;
    let at = walker.table(entry)?;
    let fields = walker.fields(&at.path, at.table, MEMBER_KEYS);
    let before = walker.problem_count();
    refuse_archive(walker, &fields, "a member");
    if walker.problem_count() != before || refuse_browser_page(walker, &fields) {
        return None;
    }
    let source = base_source(walker, &at, &fields, "needs `path`, `git`, or `oci`");
    // A skill's name is used once in an agent, so its bare and its qualified form are one skill.
    let preload_skills = find(&fields, "preload-skills")
        .map(|field| walker.exclusions(field, |skill: &SkillRef| skill.name.clone()));
    let source = source?;
    let preload_skills = match preload_skills {
        Some(None) => return None,
        read => read.flatten(),
    };
    if let Source::Local { path } = &source
        && path.split('/').any(|segment| segment == "..")
        && let Some(field) = find(&fields, "path")
    {
        walker.invalid_value(
            field,
            "a `path` member stays inside the guild file's directory",
        );
        return None;
    }
    Some(Member {
        name,
        source,
        preload_skills,
        location: walker.locate(at.offset),
    })
}
