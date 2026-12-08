//! Reading the quest files a guild file names, each confined to the guild's directory and all of
//! them bounded together.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::find::{LeadsOut, confined, read_confined};
use super::{GuildEntry, GuildError, GuildFile, Quest, QuestBudget};
use crate::project::ProjectError;
use crate::{MAX_PROJECT_FILE_BYTES, QUEST_FILE};

/// Reads and parses the quest file of every quest `file` names, in its order, from `dir`, the
/// guild's canonical directory, whose guild file is `guild_path`. A step or a check may name the
/// members of `file` and `set_aside`, a member left out of `file` while it is edited.
///
/// Each file is read as a schema file is, bounded to [`MAX_PROJECT_FILE_BYTES`]; the files read
/// are then counted together, once for every quest that names one, against the same bound. The
/// `when` tables of every file share one [`QuestBudget`].
///
/// # Errors
///
/// The first of: [`GuildError::Escapes`] for a quest whose directory or quest file leads out of
/// `dir`; [`GuildError::Unreadable`] for a quest file that cannot be read, also under a `path`
/// that names a file, named by its path as the guild file writes it; [`GuildError::QuestFilesTooLarge`] for the quest whose file takes
/// the total past the bound; and [`GuildError::Invalid`] for an invalid quest file.
pub(super) fn read_quests(
    dir: &Path,
    guild_path: &Path,
    file: &GuildFile,
    set_aside: Option<&str>,
) -> Result<Vec<Quest>, GuildError> {
    let members: BTreeSet<String> = file
        .members
        .iter()
        .map(|member| member.name.to_string())
        .chain(set_aside.map(str::to_owned))
        .collect();
    let mut budget = QuestBudget::default();
    let mut total: u64 = 0;
    let mut quests = Vec::with_capacity(file.quests.len());
    for entry in &file.quests {
        let escapes = || GuildError::Escapes {
            path: guild_path.to_owned(),
            entry: GuildEntry::Quest(entry.name.clone()),
            location: entry.location,
        };
        // The directory is checked on its own: a `quest.toml` that links back inside does not make
        // a directory outside the guild's a quest's. Its components drop a trailing `/` or `/.`,
        // after which a `path` naming a file no longer fails to resolve as a link would.
        let spelled: PathBuf = Path::new(&entry.path).components().collect();
        let quest_dir = confined(dir, &spelled).map_err(|LeadsOut| escapes())?;
        let logical = dir.join(&entry.path).join(QUEST_FILE);
        // A `path` that names a file, such as the quest file itself, has no quest file in it.
        if fs::metadata(&quest_dir).is_ok_and(|meta| !meta.is_dir()) {
            return Err(GuildError::Unreadable {
                path: logical.clone(),
                error: ProjectError::Io {
                    path: logical,
                    source: io::ErrorKind::NotADirectory.into(),
                },
            });
        }
        let relative = Path::new(&entry.path).join(QUEST_FILE);
        let (_, text) = read_confined(dir, &relative, escapes)
            .map_err(|error| named_as_written(error, &logical))?;
        total = total.saturating_add(u64::try_from(text.len()).unwrap_or(u64::MAX));
        if total > MAX_PROJECT_FILE_BYTES {
            return Err(GuildError::QuestFilesTooLarge {
                path: guild_path.to_owned(),
                quest: entry.name.clone(),
                file: logical,
                location: entry.location,
            });
        }
        let quest = Quest::parse(entry, &text, &members, &mut budget).map_err(|errors| {
            GuildError::Invalid {
                path: logical,
                errors,
            }
        })?;
        quests.push(quest);
    }
    Ok(quests)
}

/// Names a quest file that cannot be read by `logical`, its path as the guild file writes it, in
/// place of the canonical path a link resolves to, so that the error is the quest file's whatever
/// the link's target is called.
fn named_as_written(error: GuildError, logical: &Path) -> GuildError {
    let GuildError::Unreadable { error, .. } = error else {
        return error;
    };
    let path = logical.to_owned();
    let error = match error {
        ProjectError::Io { source, .. } => ProjectError::Io {
            path: path.clone(),
            source,
        },
        ProjectError::NotRegularFile { .. } => ProjectError::NotRegularFile { path: path.clone() },
        ProjectError::TooLarge { .. } => ProjectError::TooLarge { path: path.clone() },
        other => other,
    };
    GuildError::Unreadable { path, error }
}
