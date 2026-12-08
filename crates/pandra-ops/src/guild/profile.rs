//! The guild a command opens with its options, and the guild profile it applies: chosen by
//! `--profile`, else by `PANDRA_GUILD_PROFILE`, and turned into each member's layer of a run's
//! settings.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use pandra_config::{Located, Location, MemberPreload, MemberProfile};
use pandra_package::{AgentName, Escaped, Untrusted};
use pandra_project::{Guild, Member, Profile, ProfileValue, closest};
use pandra_protocol::{ErrorCode, ProfileInUse};
use serde_json::json;

use super::open_guild;
use crate::{Context, OpError};

/// The options of every guild command that applies a profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuildOptions {
    /// `--profile`, the guild profile to apply; without it, `PANDRA_GUILD_PROFILE` may name one.
    pub profile: Option<String>,
}

/// A guild a command opened, with the options the command was given.
#[derive(Debug)]
pub(crate) struct OpenedGuild<'o> {
    pub(crate) guild: Guild,
    options: &'o GuildOptions,
}

impl<'o> OpenedGuild<'o> {
    /// Finds the guild of the current directory for a command given `options`.
    ///
    /// # Errors
    ///
    /// The errors of [`open_guild`].
    pub(crate) fn open(cx: &Context, options: &'o GuildOptions) -> Result<Self, OpError> {
        Ok(Self {
            guild: open_guild(cx)?,
            options,
        })
    }

    /// The profile the command's options choose, as [`choose_profile`] does.
    ///
    /// # Errors
    ///
    /// `profile_not_found`.
    pub(crate) fn profile(&self, cx: &Context) -> Result<AppliedProfile, OpError> {
        let chosen = choose_profile(cx, &self.guild, self.options.profile.as_deref())?;
        Ok(AppliedProfile::new(&self.guild, chosen))
    }
}

/// The guild profile a command applies, with each member's values of it.
#[derive(Debug)]
pub(crate) struct AppliedProfile {
    /// The profile's name; `None` without a profile.
    pub(crate) name: Option<AgentName>,
    /// Each member's values of the profile, by member; empty without a profile.
    pub(crate) members: BTreeMap<AgentName, MemberProfile>,
}

impl AppliedProfile {
    /// The `chosen` profile of `guild`.
    pub(crate) fn new(guild: &Guild, chosen: Option<&Profile>) -> Self {
        Self {
            name: chosen.map(|chosen| chosen.name.clone()),
            members: member_profiles(guild, chosen),
        }
    }

    /// The profile's values for the member `name`, if the profile has an entry for it.
    pub(crate) fn of(&self, name: &AgentName) -> Option<&MemberProfile> {
        self.members.get(name)
    }

    /// What the first line of `guild run` and `quest run` says of the profile of `guild`.
    pub(crate) fn in_use(&self, guild: &Guild) -> ProfileInUse {
        match &self.name {
            Some(name) => ProfileInUse::Named(name.to_string()),
            None if guild.file().profiles.is_empty() => ProfileInUse::Undeclared,
            None => ProfileInUse::NoProfile,
        }
    }
}

/// The variable that chooses a profile when `--profile` does not.
pub(crate) const GUILD_PROFILE_ENV: &str = "PANDRA_GUILD_PROFILE";

/// The profile of `guild` that `flag` names, else the one `PANDRA_GUILD_PROFILE` names when it is
/// not empty, else none.
///
/// # Errors
///
/// `profile_not_found` for a name that is not a profile of `guild`, saying where it came from,
/// listing the profiles, and suggesting one within two edits.
fn choose_profile<'g>(
    cx: &Context,
    guild: &'g Guild,
    flag: Option<&str>,
) -> Result<Option<&'g Profile>, OpError> {
    // Where the name came from, as the error names it.
    let (name, source) = match flag {
        Some(name) => (name.to_owned(), "--profile"),
        None => match cx.env_vars().get(GUILD_PROFILE_ENV) {
            Some(value) if !value.is_empty() => {
                (value.to_string_lossy().into_owned(), GUILD_PROFILE_ENV)
            }
            _ => return Ok(None),
        },
    };
    match guild.file().profile(&name) {
        Some(profile) => Ok(Some(profile)),
        None => Err(not_found(guild, &name, source)),
    }
}

/// `profile_not_found` for `name`, which the option or variable `source` gave.
fn not_found(guild: &Guild, name: &str, source: &str) -> OpError {
    let names: Vec<&str> = guild
        .file()
        .profiles
        .iter()
        .map(|profile| profile.name.as_str())
        .collect();
    let listed = if names.is_empty() {
        "it has no profiles".to_owned()
    } else {
        format!("its profiles are {}", names.join(", "))
    };
    let suggestion =
        closest(name, &names).map_or_default(|near| format!("; did you mean `{near}`?"));
    OpError::new(
        ErrorCode::ProfileNotFound,
        format!(
            "{source} {} names no profile of {}; {listed}{suggestion}",
            Untrusted(name),
            Escaped(guild.path().display())
        ),
    )
    .with_details(json!({ "name": name, "source": source, "profiles": names }))
}

/// Each member's values of the `chosen` profile, by member; empty without a profile.
fn member_profiles(guild: &Guild, chosen: Option<&Profile>) -> BTreeMap<AgentName, MemberProfile> {
    let Some(chosen) = chosen else {
        return BTreeMap::new();
    };
    let file: Arc<Path> = Arc::from(guild.path().as_path());
    chosen
        .members
        .iter()
        .map(|entry| {
            let profile = MemberProfile {
                name: chosen.name.to_string(),
                member: entry.member.to_string(),
                harness: entry.harness.as_ref().map(|value| located(&file, value)),
                model: entry.model.as_ref().map(|value| located(&file, value)),
                effort: entry.effort.as_ref().map(|value| located(&file, value)),
            };
            (entry.member.clone(), profile)
        })
        .collect()
}

/// The `preload-skills` of `member` of `guild`, the entries as read, at the key's line.
pub(crate) fn member_preload(guild: &Guild, member: &Member) -> Option<MemberPreload> {
    let preload = member.preload_skills.as_ref()?;
    Some(MemberPreload {
        member: member.name.clone(),
        skills: Located {
            value: preload.names.clone(),
            at: Location {
                file: Arc::from(guild.path().as_path()),
                line: preload.location.line,
            },
        },
    })
}

/// A profile's `value` in the guild `file`, at its key's line.
fn located<T: Clone>(file: &Arc<Path>, value: &ProfileValue<T>) -> Located<T> {
    Located {
        value: value.value.clone(),
        at: Location {
            file: Arc::clone(file),
            line: value.location.line,
        },
    }
}
