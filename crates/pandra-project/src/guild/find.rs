//! Finding the nearest guild file and reading its quest files, reading its lockfile when a command
//! needs pins, and keeping `path` members, quest files, and schemas inside their directories.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::{RepositoryRoot, repository_root};
use pandra_package::{AgentName, Escaped};

use super::load::read_quests;
use super::{Check, GuildFile, GuildLock, Member, Quest, Step};
use crate::definition::{DefinitionErrors, Source};
use crate::location::Location;
use crate::project::{ProjectError, read_file};
use crate::{GUILD_FILE, GUILD_LOCKFILE, MAX_PROJECT_FILE_BYTES, PANDRA_GUILD_TOML_SCHEMA_URL};

/// A guild file found from a directory, with the directory it was found in and the quests read
/// from the quest files it names.
#[derive(Debug, Clone)]
pub struct Guild {
    dir: PathBuf,
    file: GuildFile,
    quests: Vec<Quest>,
}

/// A table of the guild file whose `path` names a directory: a member's or a quest's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuildEntry {
    /// A `[members.<name>]` table.
    Member(AgentName),
    /// A `[quests.<name>]` table.
    Quest(AgentName),
}

impl GuildEntry {
    /// The key of the table's `path`, as the guild file's problems name keys.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Member(name) => format!("members.{name}.path"),
            Self::Quest(name) => format!("quests.{name}.path"),
        }
    }
}

impl fmt::Display for GuildEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Member(name) => write!(f, "the member `{name}`"),
            Self::Quest(name) => write!(f, "the quest `{name}`"),
        }
    }
}

/// Why a guild could not be found, read, or used.
#[derive(Debug, thiserror::Error)]
pub enum GuildError {
    /// No directory searched has a guild file.
    #[error("no {GUILD_FILE} found")]
    NotFound {
        /// The directories searched, nearest first.
        searched: Vec<PathBuf>,
    },
    /// The guild file, or a quest file it names, is invalid.
    #[error("invalid {}: {errors}", Escaped(path.display()))]
    Invalid {
        /// The guild file, or the quest file from the guild's directory as the guild file names
        /// it.
        path: PathBuf,
        /// Every problem in it.
        errors: DefinitionErrors,
    },
    /// The guild's lockfile is invalid.
    #[error("invalid {}: {errors}", Escaped(path.display()))]
    Lockfile {
        /// The lockfile.
        path: PathBuf,
        /// Every problem in it.
        errors: DefinitionErrors,
    },
    /// A `path` member's directory, or a quest's directory or quest file, leads out of the guild's
    /// directory through a link.
    #[error(
        "{}:{location}: {entry} leads out of the guild's directory",
        Escaped(path.display())
    )]
    Escapes {
        /// The guild file.
        path: PathBuf,
        /// The member or the quest.
        entry: GuildEntry,
        /// Where its table starts.
        location: Location,
    },
    /// The quest files read so far take the guild's quest files past
    /// [`MAX_PROJECT_FILE_BYTES`] in all.
    #[error(
        "{}:{location}: {}, the file of quest `{quest}`, takes the guild's quest files past {MAX_PROJECT_FILE_BYTES} bytes in all",
        Escaped(path.display()),
        Escaped(file.display())
    )]
    QuestFilesTooLarge {
        /// The guild file.
        path: PathBuf,
        /// The quest whose file took the total past the bound.
        quest: AgentName,
        /// The quest file, from the guild's directory as the guild file names it.
        file: PathBuf,
        /// Where the quest's table starts.
        location: Location,
    },
    /// The `output-schema` of a step or a check leads out of the quest's directory through a link.
    #[error("{0}")]
    SchemaEscapes(Box<SchemaEscape>),
    /// The guild file, its lockfile, a quest file, or a schema file could not be read: missing,
    /// not a regular file, too large, or an error of the operating system.
    #[error("{error}")]
    Unreadable {
        /// The file.
        path: PathBuf,
        /// Why.
        error: ProjectError,
    },
}

/// A step's or a check's `output-schema` that leads out of the quest's directory, boxed in
/// [`GuildError::SchemaEscapes`] to keep the error small.
#[derive(Debug, thiserror::Error)]
#[error(
    "{}:{location}: the `output-schema` of {} of quest `{quest}` leads out of the quest's directory",
    Escaped(path.display()),
    self.owner()
)]
pub struct SchemaEscape {
    /// The quest file, from the guild's directory as the guild file names it.
    pub path: PathBuf,
    /// The quest.
    pub quest: AgentName,
    /// The step, or the step of the check.
    pub step: AgentName,
    /// The check whose `output-schema` it is, or `None` for the step's.
    pub check: Option<AgentName>,
    /// The `output-schema` key, as the quest file's problems name keys.
    pub key: String,
    /// Where the step's or the check's table starts.
    pub location: Location,
}

impl SchemaEscape {
    /// Names the step, or the check of the step, whose `output-schema` it is.
    #[must_use]
    pub fn owner(&self) -> String {
        let step = &self.step;
        match &self.check {
            Some(check) => format!("check `{check}` of step `{step}`"),
            None => format!("step `{step}`"),
        }
    }
}

impl Guild {
    /// Finds the nearest guild file from `start`: in `start` or the nearest parent directory that
    /// has one, searching no higher than the root of the repository `start` is in, as
    /// [`repository_root`] finds it with `GIT_CEILING_DIRECTORIES` and `SUDO_UID` from `env`, and
    /// only in `start` when it is in no repository the current user owns.
    ///
    /// # Errors
    ///
    /// [`GuildError::NotFound`] naming the directories searched, and the errors of
    /// [`Guild::open`] for the guild file found.
    pub fn find(start: &Path, env: &EnvVars) -> Result<Self, GuildError> {
        search(start, env, |dir, path| {
            let Some(text) = read(&path)? else {
                return Ok(None);
            };
            load(dir.to_owned(), &path, &text).map(Some)
        })
    }

    /// [`Guild::find`] for a command that edits the member `name`, with the text of the guild
    /// file it read, so that an edit starts from the bytes that were validated rather than from
    /// a second read. A member whose own table holds every problem of the file is set aside, as
    /// [`GuildFile::parse_for_edit`] sets it aside, and the returned flag says so; the quest files
    /// may still name it.
    ///
    /// # Errors
    ///
    /// Those of [`Guild::find`].
    pub fn find_for_edit(
        start: &Path,
        env: &EnvVars,
        name: &str,
    ) -> Result<(Self, String, bool), GuildError> {
        search(start, env, |dir, path| {
            let Some(text) = read(&path)? else {
                return Ok(None);
            };
            let (file, set_aside) =
                GuildFile::parse_for_edit(&text, name).map_err(|errors| GuildError::Invalid {
                    path: path.clone(),
                    errors,
                })?;
            let guild = with_quests(dir.to_owned(), &path, file, set_aside.then_some(name))?;
            Ok(Some((guild, text, set_aside)))
        })
    }

    /// The guild a new guild file in the canonical directory `dir` makes, written nowhere, with
    /// its text: the `#:schema` line. A command that creates the guild file takes `dir` from the
    /// [`GuildError::NotFound`] of its search, the last directory searched, which is where the
    /// next search stops.
    ///
    /// # Errors
    ///
    /// None that the text can cause; the errors of loading a guild file.
    pub fn new_in(dir: PathBuf) -> Result<(Self, String), GuildError> {
        let text = format!("#:schema {PANDRA_GUILD_TOML_SCHEMA_URL}\n");
        let path = dir.join(GUILD_FILE);
        load(dir, &path, &text).map(|guild| (guild, text))
    }

    /// The guild as the edited guild file `text` makes it, with the quests of `self`, not read
    /// again: an edit of the members leaves the `[quests]` entries as they were, though it can
    /// move their lines.
    ///
    /// # Errors
    ///
    /// [`GuildError::Invalid`], naming the guild file, when `text` is not a valid guild file.
    pub fn with_file(&self, text: &str) -> Result<Self, GuildError> {
        let file = GuildFile::parse(text).map_err(|errors| GuildError::Invalid {
            path: self.path(),
            errors,
        })?;
        debug_assert!(
            file.quests
                .iter()
                .map(|entry| (&entry.name, &entry.path))
                .eq(self
                    .file
                    .quests
                    .iter()
                    .map(|entry| (&entry.name, &entry.path))),
            "an edit of the members changed the quests"
        );
        Ok(Self {
            dir: self.dir.clone(),
            file,
            quests: self.quests.clone(),
        })
    }

    /// Reads the guild file in `dir` only, searching no other directory, as a command does that
    /// was told which guild file to read.
    ///
    /// # Errors
    ///
    /// [`GuildError::NotFound`] naming `dir` when it has no guild file or is gone;
    /// [`GuildError::Invalid`] for an invalid guild file, or else for the first invalid quest file;
    /// [`GuildError::Escapes`] for a quest whose directory or file leads out of the guild's
    /// directory; [`GuildError::QuestFilesTooLarge`] when the quest files take more than
    /// [`MAX_PROJECT_FILE_BYTES`] in all; and [`GuildError::Unreadable`] for a guild file or a
    /// quest file that cannot be read or for a `dir` that cannot be resolved.
    pub fn open(dir: &Path) -> Result<Self, GuildError> {
        let not_found = || GuildError::NotFound {
            searched: vec![dir.to_owned()],
        };
        let canonical = match fs::canonicalize(dir) {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(not_found()),
            Err(source) => return Err(unresolvable(dir, source)),
        };
        let path = canonical.join(GUILD_FILE);
        let Some(text) = read(&path)? else {
            return Err(not_found());
        };
        load(canonical, &path, &text)
    }

    /// The canonical directory of the guild file [`Guild::find`] finds from `start`, without
    /// opening the file: a file that is invalid, not UTF-8, or too large is located all the same.
    ///
    /// # Errors
    ///
    /// [`GuildError::NotFound`] naming the directories searched, and [`GuildError::Unreadable`]
    /// for something other than a regular file at a guild file's path, a path whose metadata
    /// cannot be read, or a `start` that cannot be resolved.
    pub fn locate(start: &Path, env: &EnvVars) -> Result<PathBuf, GuildError> {
        search(start, env, |dir, path| {
            // Metadata opens nothing, so a FIFO cannot block the search.
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => Ok(Some(dir.to_owned())),
                Ok(_) => Err(GuildError::Unreadable {
                    error: ProjectError::NotRegularFile { path: path.clone() },
                    path,
                }),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(source) => Err(GuildError::Unreadable {
                    error: ProjectError::Io {
                        path: path.clone(),
                        source,
                    },
                    path,
                }),
            }
        })
    }

    /// The canonical directory where the guild file was found, also when the file is a link.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The guild file.
    pub fn path(&self) -> PathBuf {
        self.dir.join(GUILD_FILE)
    }

    /// The guild's lockfile, beside the guild file.
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(GUILD_LOCKFILE)
    }

    /// The parsed guild file.
    pub fn file(&self) -> &GuildFile {
        &self.file
    }

    /// The quests, in the order the guild file names them.
    pub fn quests(&self) -> &[Quest] {
        &self.quests
    }

    /// Returns the quest named `name`, compared exactly.
    pub fn quest(&self, name: &str) -> Option<&Quest> {
        self.quests.iter().find(|quest| quest.name.as_str() == name)
    }

    /// Reads the guild's lockfile, or returns `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`GuildError::Lockfile`] for an invalid lockfile and [`GuildError::Unreadable`] for one
    /// that cannot be read.
    pub fn read_lock(&self) -> Result<Option<GuildLock>, GuildError> {
        let path = self.lock_path();
        read(&path)?
            .map(|text| {
                GuildLock::parse(&text).map_err(|errors| GuildError::Lockfile { path, errors })
            })
            .transpose()
    }

    /// The project directory of `member` when it is a `path` member: the guild's directory joined
    /// with the member's path, canonical when it exists, and passed on as written when it does
    /// not, so that opening it reports the missing project. A remote member has none.
    ///
    /// # Errors
    ///
    /// [`GuildError::Escapes`] when the canonical directory, with links resolved, is outside the
    /// guild's directory, or a link on its way cannot be resolved or leads out.
    pub fn project_dir(&self, member: &Member) -> Result<Option<PathBuf>, GuildError> {
        let Source::Local { path } = &member.source else {
            return Ok(None);
        };
        confined(&self.dir, Path::new(path))
            .map(Some)
            .map_err(|LeadsOut| GuildError::Escapes {
                path: self.path(),
                entry: GuildEntry::Member(member.name.clone()),
                location: member.location,
            })
    }

    /// Reads the `output-schema` of `step` of `quest`: its canonical path inside the quest's
    /// directory and its text, or `None` for a step without one.
    ///
    /// # Errors
    ///
    /// [`GuildError::SchemaEscapes`] when the path, with links resolved, is outside the quest's
    /// directory, or a link on its way cannot be resolved or leads out; and
    /// [`GuildError::Unreadable`] for a file that is missing, not a regular file, or larger than
    /// [`MAX_PROJECT_FILE_BYTES`](crate::MAX_PROJECT_FILE_BYTES).
    pub fn read_schema(
        &self,
        quest: &Quest,
        step: &Step,
    ) -> Result<Option<(PathBuf, String)>, GuildError> {
        self.read_output_schema(quest, step, None)
    }

    /// Reads the `output-schema` of `check` of `step` of `quest`, as
    /// [`read_schema`](Self::read_schema) reads a step's, or `None` for a check without one.
    ///
    /// # Errors
    ///
    /// As [`read_schema`](Self::read_schema), with [`GuildError::SchemaEscapes`] naming the check.
    pub fn read_check_schema(
        &self,
        quest: &Quest,
        step: &Step,
        check: &Check,
    ) -> Result<Option<(PathBuf, String)>, GuildError> {
        self.read_output_schema(quest, step, Some(check))
    }

    /// Reads the `output-schema` of `check`, or of `step` without one, as
    /// [`read_schema`](Self::read_schema) says.
    fn read_output_schema(
        &self,
        quest: &Quest,
        step: &Step,
        check: Option<&Check>,
    ) -> Result<Option<(PathBuf, String)>, GuildError> {
        let written = check.map_or(&step.output_schema, |check| &check.output_schema);
        let Some(relative) = written else {
            return Ok(None);
        };
        let index = quest.step(step.name.as_str()).unwrap_or_default();
        self.read_in_quest(quest, relative, || {
            let (at, location) = match check {
                None => (String::new(), step.location),
                Some(check) => {
                    let position = step
                        .checks
                        .iter()
                        .position(|other| other.name == check.name)
                        .unwrap_or_default();
                    (format!(".checks[{position}]"), check.location)
                }
            };
            GuildError::SchemaEscapes(Box::new(SchemaEscape {
                path: self.dir.join(quest.file()),
                quest: quest.name.clone(),
                step: step.name.clone(),
                check: check.map(|check| check.name.clone()),
                key: format!("steps[{index}]{at}.output-schema"),
                location,
            }))
        })
        .map(Some)
    }

    /// Reads the file at `relative` inside the directory of `quest`, resolved again for this
    /// read, or returns the error of `leads_out` when the directory or the file leads out.
    fn read_in_quest(
        &self,
        quest: &Quest,
        relative: &Path,
        leads_out: impl FnOnce() -> GuildError,
    ) -> Result<(PathBuf, String), GuildError> {
        let Ok(base) = confined(&self.dir, Path::new(&quest.path)) else {
            return Err(leads_out());
        };
        read_confined(&base, relative, leads_out)
    }
}

/// Parses the guild file `text` found at `path` in the canonical directory `dir`, then reads the
/// quest files it names.
fn load(dir: PathBuf, path: &Path, text: &str) -> Result<Guild, GuildError> {
    let file = GuildFile::parse(text).map_err(|errors| GuildError::Invalid {
        path: path.to_owned(),
        errors,
    })?;
    with_quests(dir, path, file, None)
}

/// The guild of `file`, found at `path` in the canonical directory `dir`, with the quest files it
/// names, which may also name `set_aside`, a member left out of `file` while it is edited.
fn with_quests(
    dir: PathBuf,
    path: &Path,
    file: GuildFile,
    set_aside: Option<&str>,
) -> Result<Guild, GuildError> {
    let quests = read_quests(&dir, path, &file, set_aside)?;
    Ok(Guild { dir, file, quests })
}

/// Reads the file at `relative` inside the canonical directory `base`: its canonical path and
/// its text, or the error of `leads_out` when it leads out.
pub(super) fn read_confined(
    base: &Path,
    relative: &Path,
    leads_out: impl FnOnce() -> GuildError,
) -> Result<(PathBuf, String), GuildError> {
    let path = confined(base, relative).map_err(|LeadsOut| leads_out())?;
    match read(&path)? {
        Some(text) => Ok((path, text)),
        None => Err(unresolvable(&path, io::ErrorKind::NotFound.into())),
    }
}

/// Returns where `relative` leads inside the canonical directory `base`: the canonical path when
/// it exists, and the joined path as written when it is missing or too long, so that opening it
/// reports the read error.
///
/// # Errors
///
/// [`LeadsOut`] when the canonical path, with links resolved, is outside `base`, or a link on its
/// way cannot be resolved or leads out.
pub(super) fn confined(base: &Path, relative: &Path) -> Result<PathBuf, LeadsOut> {
    let joined = base.join(relative);
    let inside = |path: &Path| fs::canonicalize(path).is_ok_and(|c| c.starts_with(base));
    match fs::canonicalize(&joined) {
        Ok(canonical) if canonical.starts_with(base) => Ok(canonical),
        // A missing or overlong path is passed on, unless a link on its way leads out or
        // nowhere: its target may appear before it is opened.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidFilename
            ) =>
        {
            let Ok(rest) = joined.strip_prefix(base) else {
                return Err(LeadsOut);
            };
            // Forward from `base`, up to the first component that cannot be read: nothing past it
            // exists, so no link is there. The system refuses a path
            // longer than its limit, so the walk stats a bounded number of bounded prefixes
            // however long the path is.
            let mut prefix = base.to_path_buf();
            for component in rest.components() {
                prefix.push(component);
                match prefix.symlink_metadata() {
                    Ok(meta) if meta.is_symlink() && !inside(&prefix) => return Err(LeadsOut),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            Ok(joined)
        }
        // A path outside, or links that cannot be resolved and may still be followed.
        Ok(_) | Err(_) => Err(LeadsOut),
    }
}

/// A path that leads out of the directory it is confined to.
pub(super) struct LeadsOut;

/// Reads the guild file, its lockfile, a quest file, or a schema file at `path` with
/// [`read_file`].
fn read(path: &Path) -> Result<Option<String>, GuildError> {
    read_file(path).map_err(|error| GuildError::Unreadable {
        path: path.to_owned(),
        error,
    })
}

/// The first guild file `found` takes, from `start` up: in `start` or the nearest parent directory
/// that has one, searching no higher than the root of the repository the current user owns that
/// `start` is in, and only in `start` when there is none. `found` is given each directory and the
/// guild file's path in it, and returns `None` when there is none.
fn search<T>(
    start: &Path,
    env: &EnvVars,
    mut found: impl FnMut(&Path, PathBuf) -> Result<Option<T>, GuildError>,
) -> Result<T, GuildError> {
    let start = fs::canonicalize(start).map_err(|source| unresolvable(start, source))?;
    let root = repository_root(&start, env).and_then(RepositoryRoot::owned);
    let searched: Vec<PathBuf> = match root {
        Some(root) => start
            .ancestors()
            .take_while(|dir| dir.starts_with(&root))
            .map(Path::to_owned)
            .collect(),
        None => vec![start],
    };
    for dir in &searched {
        if let Some(guild) = found(dir, dir.join(GUILD_FILE))? {
            return Ok(guild);
        }
    }
    Err(GuildError::NotFound { searched })
}

/// The [`GuildError::Unreadable`] for a `path` whose links cannot be resolved, or that is missing.
fn unresolvable(path: &Path, source: io::Error) -> GuildError {
    GuildError::Unreadable {
        path: path.to_owned(),
        error: ProjectError::Io {
            path: path.to_owned(),
            source,
        },
    }
}
