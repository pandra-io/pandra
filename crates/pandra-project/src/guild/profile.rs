//! The profiles of a guild file: `[profiles.<name>.members.<member>]` tables, each a choice of the
//! harness, model, and effort of one member, applied only when a command names the profile.

use std::collections::BTreeSet;
use std::str::FromStr;

use pandra_package::AgentName;
use pandra_protocol::{Effort, HarnessKind};

use crate::definition::{Field, Walker};
use crate::location::Location;

/// The keys of a `[profiles.<name>]` table.
const PROFILE_KEYS: &[&str] = &["members"];

/// The keys of a `[profiles.<name>.members.<member>]` table.
const MEMBER_KEYS: &[&str] = &["harness", "model", "effort"];

/// One `[profiles.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// The profile's name, the key of its table, with a member name's grammar.
    pub name: AgentName,
    /// The members it chooses for, in file order, each a member of the guild.
    pub members: Vec<ProfileMember>,
}

/// One `[profiles.<name>.members.<member>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMember {
    /// The member, a name in `[members]`.
    pub member: AgentName,
    /// The harness the member runs on.
    pub harness: Option<ProfileValue<HarnessKind>>,
    /// The model, in the harness's own naming; set only with `harness`.
    pub model: Option<ProfileValue<String>>,
    /// The effort, on whichever harness the member runs.
    pub effort: Option<ProfileValue<Effort>>,
}

/// A value of a profile, with where its key is written, which a dry run names as its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileValue<T> {
    /// The value.
    pub value: T,
    /// Where its key is written.
    pub location: Location,
}

/// Reads the `[profiles]` table `field`, whose entries may name only the members in `members`.
pub(super) fn profiles(
    walker: &mut Walker<'_>,
    field: &Field<'_>,
    members: &BTreeSet<String>,
) -> Vec<Profile> {
    let Some(at) = walker.table(field) else {
        return Vec::new();
    };
    walker
        .entries(&at.path, at.table)
        .iter()
        .filter_map(|entry| profile(walker, entry, members))
        .collect()
}

/// Reads one profile, or returns `None` after reporting why it is invalid.
fn profile(
    walker: &mut Walker<'_>,
    entry: &Field<'_>,
    members: &BTreeSet<String>,
) -> Option<Profile> {
    // As for a member, a table under an invalid name is not walked: every key of it would copy
    // the name into its dotted key.
    let name = walker.key_name::<AgentName>(entry)?;
    let at = walker.table(entry)?;
    let mut entries = Vec::new();
    for field in walker.fields(&at.path, at.table, PROFILE_KEYS) {
        let Some(members_at) = walker.table(&field) else {
            continue;
        };
        for entry in walker.entries(&members_at.path, members_at.table) {
            entries.extend(profile_member(walker, &entry, members));
        }
    }
    Some(Profile {
        name,
        members: entries,
    })
}

/// Reads one member's entry of a profile, or returns `None` when it names no member or is invalid.
fn profile_member(
    walker: &mut Walker<'_>,
    entry: &Field<'_>,
    members: &BTreeSet<String>,
) -> Option<ProfileMember> {
    if !members.contains(entry.key.get()) {
        walker.invalid(
            entry.key_offset(),
            &entry.path,
            "names no member of the guild",
        );
        return None;
    }
    // An invalid name in `[members]` was reported where it is declared, and its table is not
    // walked here either, since the name may be as long as the file.
    let member = AgentName::from_str(entry.key.get()).ok()?;
    let at = walker.table(entry)?;
    let before = walker.problem_count();
    let mut found = ProfileMember {
        member,
        harness: None,
        model: None,
        effort: None,
    };
    let mut model_field = None;
    for field in walker.fields(&at.path, at.table, MEMBER_KEYS) {
        let location = walker.locate(field.key_offset());
        match field.key.get() {
            "harness" => {
                found.harness = walker
                    .checked(&field, |text| {
                        HarnessKind::from_str(text).map_err(|error| error.to_string())
                    })
                    .map(|value| ProfileValue { value, location });
            }
            "model" => {
                found.model = walker.string(&field).map(|value| ProfileValue {
                    value: value.to_owned(),
                    location,
                });
                model_field = Some(field);
            }
            // `fields` returns only the keys of `MEMBER_KEYS`.
            _ => {
                found.effort = walker
                    .checked(&field, |text| {
                        Effort::from_str(text).map_err(|error| error.to_string())
                    })
                    .map(|value| ProfileValue { value, location });
            }
        }
    }
    if let Some(field) = model_field
        && !at.table.contains_key("harness")
    {
        walker.invalid_value(
            &field,
            "needs `harness` in the same table, since a model name means something only on its harness",
        );
    }
    (walker.problem_count() == before).then_some(found)
}
