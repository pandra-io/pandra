//! A quest's files in the data directory, `quests/<QUEST_ID>/`: its record, written once when the
//! quest has its ID, and its events and the lines it shows, which its owner appends until the
//! quest ends while holding the quest's lock.
//!
//! As a run's files, these get no checks of who wrote them; they are opened without following a
//! link or waiting on a FIFO, and the events are read with a cap. The agents a quest runs can
//! write in the data directory, so neither `quests/` nor a quest's directory may be a link,
//! which would lead the quest's reads, appends, and removal elsewhere; each use checks again,
//! since a check expires.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{FsError, OpenMode, Opened};
use pandra_package::{AgentName, Digest};
use pandra_protocol::{QuestId, RecordedQuestEvent, RunId, Timestamp};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::run_files::{EVENTS_FILE, FILE_MODE, MAX_KEPT_BYTES, not_regular};
use super::{
    QuestLock, RecordProblem, SessionError, Sessions, WorkspaceOwner, WorkspaceRecord, from_fs,
    from_store, io_error, read_own, remove_unless_dir, sorted_ids,
};
use crate::layout::DIR_MODE;
use crate::record::write_record;

/// The file of the lines a quest shows, as its owner prints them.
const LINES_FILE: &str = "lines.log";

/// The file of the quest's request, the text of `--prompt`, kept apart from its record because
/// records keep no user text.
const REQUEST_FILE: &str = "request.txt";

/// How much of the events file a resume reads at a time, going back from its end, to find the
/// last complete event.
const SCAN_CHUNK: u64 = 64 * 1024;

/// The most bytes [`Sessions::quest_tail`] reads from the end of a quest's events.
const MAX_TAIL_BYTES: u64 = 64 * 1024;

/// The record of a quest that is being carried out, written once when the quest has its ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestRecord {
    /// The quest's ID.
    pub id: QuestId,
    /// The quest's name in its guild file.
    pub name: AgentName,
    /// The guild file, as an absolute path.
    pub guild: String,
    /// The guild file's identity: its path in the repository's main worktree when it lies in a
    /// linked worktree, otherwise the same as guild.
    pub guild_identity: String,
    /// The guild profile the quest applies, or `None`.
    pub profile: Option<AgentName>,
    /// When the quest got its ID.
    pub started_at: Timestamp,
    /// The process that carries the quest out; never signaled.
    pub owner_pid: u32,
    /// The path of the owner's control socket.
    pub socket: String,
    /// The ID the owner's control socket answers to.
    pub control: RunId,
    /// The directory every step works in: the quest's own generated workspace or worktree, at
    /// `<data>/workspaces/<short quest ID>`, or the external directory it was given.
    pub workspace: WorkspaceRecord,
    /// The digest of the quest's definition when it started, which a resume compares.
    pub definition: QuestDefinition,
    /// Whether `--rm` was given, so that every attempt removes the quest's sessions when it ends.
    pub remove: bool,
}

/// The digest of a quest's definition: its quest file as TOML reads it, and each `output-schema`
/// file it names, byte for byte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestDefinition {
    /// The digest of the quest file's top-level table.
    pub table: Digest,
    /// The digest of each schema file's bytes, by its path as the quest file writes it, relative
    /// to the quest's directory.
    pub schemas: BTreeMap<String, Digest>,
}

/// Removes the input files in the quest directory `dir`, `input-<attempt>-<name>.json`,
/// which the scripts of an attempt whose owner died left there. Best effort: a file left behind
/// stays until the quest's directory goes.
fn remove_input_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("input-") && name.ends_with(".json") {
            // A link is removed itself, never followed.
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A quest's input file, created by [`Sessions::create_quest_input`]; dropping it tries to
/// remove the file, and a file it cannot remove stays until the quest is removed.
#[derive(Debug)]
#[must_use]
pub struct QuestInputFile {
    path: PathBuf,
}

impl QuestInputFile {
    /// The file's absolute path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for QuestInputFile {
    fn drop(&mut self) {
        // Best effort: a file left behind goes with the quest's directory.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A quest just created by [`Sessions::create_quest`].
#[derive(Debug)]
#[must_use = "the quest's lock is released when it is dropped"]
pub struct CreatedQuest {
    /// The quest's lock, which its owner holds until the quest ends.
    pub lock: QuestLock,
    /// The quest's events file, open for appending.
    pub events: File,
}

/// A quest record found by [`Sessions::list_quests`].
#[derive(Debug)]
pub enum ListedQuest {
    /// A valid record.
    Record(Box<QuestRecord>),
    /// A record that cannot be used.
    Invalid {
        /// The quest's ID, from its directory's name.
        id: QuestId,
        /// Its file.
        path: PathBuf,
        /// What is wrong with it.
        problem: RecordProblem,
    },
    /// A record the system could not read, such as one whose permissions forbid it, with the
    /// error of reading it.
    Unreadable(SessionError),
}

impl Sessions {
    /// Creates the quest `record.id`: takes its lock, then creates its directory with mode 0700,
    /// its record, its `request`, and its events and lines files, empty, with mode 0600.
    ///
    /// # Errors
    ///
    /// [`SessionError::LockExists`] when the quest's lock file exists, and [`SessionError::Io`]
    /// when `quests/` is a link, anything, a link included, is at the quest's directory, or a
    /// file cannot be created.
    pub fn create_quest(
        &self,
        record: &QuestRecord,
        request: &str,
    ) -> Result<CreatedQuest, SessionError> {
        let quests = self.layout.quests();
        pandra_fs::create_private_dirs(&quests).map_err(io_error(&quests))?;
        // A recursive creation accepts a link to a directory.
        pandra_fs::check_own_dir(self.layout.data(), &quests).map_err(from_fs)?;
        let lock = self.lock_new_quest(&record.id)?;
        let dir = self.layout.quest_dir(&record.id);
        // Not recursive, so whatever is at the path, a link included, is refused, not used.
        if let Err(error) = DirBuilder::new().mode(DIR_MODE).create(&dir) {
            // Best effort: the creation's error is the one to report.
            let _ = self.delete_quest_lock(lock);
            return Err(io_error(&dir)(error));
        }
        match self.create_quest_files(&dir, record, request) {
            Ok(events) => Ok(CreatedQuest { lock, events }),
            Err(error) => {
                // Best effort, as above: the directory is the one just created.
                let _ = pandra_fs::remove_tree(&dir);
                let _ = self.delete_quest_lock(lock);
                Err(error)
            }
        }
    }

    /// Writes the record and the request, and creates the two other files of a quest in its new
    /// directory `dir`, and returns its events file.
    fn create_quest_files(
        &self,
        dir: &Path,
        record: &QuestRecord,
        request: &str,
    ) -> Result<File, SessionError> {
        // Atomic, so a quest listed while it is created is never read half written; the
        // directory was just created, so nothing else is in it.
        write_record(&self.layout.quest_record(&record.id), record).map_err(from_store)?;
        pandra_fs::create_new(&dir.join(REQUEST_FILE), request.as_bytes(), FILE_MODE)
            .map_err(from_fs)?;
        let events =
            pandra_fs::create_append(&dir.join(EVENTS_FILE), FILE_MODE).map_err(from_fs)?;
        pandra_fs::create_append(&dir.join(LINES_FILE), FILE_MODE).map_err(from_fs)?;
        Ok(events)
    }

    /// The request of the quest `id`, which [`Sessions::create_quest`] kept.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the file is larger than `max` bytes, is not UTF-8, or is
    /// not a regular file, and [`SessionError::Io`] when it is missing, with
    /// [`io::ErrorKind::NotFound`], the quest's directory is a link, or it cannot be read.
    pub fn quest_request(&self, id: &QuestId, max: u64) -> Result<String, SessionError> {
        let (file, path) = self.open_quest_file(id, REQUEST_FILE)?;
        let Some(bytes) = pandra_fs::read_capped(file, max).map_err(io_error(&path))? else {
            return Err(SessionError::Invalid {
                path,
                problem: RecordProblem::TooLarge { limit: max },
            });
        };
        String::from_utf8(bytes).map_err(|_| SessionError::Invalid {
            path,
            problem: RecordProblem::NotJson("it is not UTF-8 text".to_owned()),
        })
    }

    /// Takes over the quest `lock` locks for a new attempt: rewrites its record as `record`,
    /// atomically, then its request as `request` when given, through a temporary file renamed
    /// over it, cuts its events file back to the end of its last complete event, which it
    /// finds by reading back from the end and charges to `budget`, ends its lines file with a
    /// newline when it does not end in one, removes the input files that the scripts of an
    /// earlier attempt left, and returns the events file open for appending. Every
    /// file is opened and checked before the first change, so a file that is missing, not a
    /// regular file, or too large leaves the quest as it was; a write that fails after the record
    /// was rewritten, such as on a full disk, can leave the record or the files changed.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when `record` names another quest than `lock`, the events file
    /// is larger than the cap or than what `budget` has left, or either file is not a regular
    /// file, and [`SessionError::Io`] when either is missing, the quest's directory is a link, or
    /// a file cannot be read or written.
    pub fn resume_quest(
        &self,
        lock: &QuestLock,
        record: &QuestRecord,
        request: Option<&str>,
        budget: &mut u64,
    ) -> Result<File, SessionError> {
        if record.id != *lock.id() {
            return Err(SessionError::Invalid {
                path: self.layout.quest_record(lock.id()),
                problem: RecordProblem::Mismatch,
            });
        }
        let dir = self.layout.quest_dir(&record.id);
        if self.own_quest_dir(&record.id)?.is_none() {
            return Err(io_error(&dir)(io::ErrorKind::NotFound.into()));
        }
        // Every file is opened and checked before the first change, so a refused take-over leaves
        // the quest as it was.
        let events_path = dir.join(EVENTS_FILE);
        let events = open_existing(&events_path, OpenMode::Append)?;
        let size = events.metadata().map_err(io_error(&events_path))?.len();
        if size > MAX_KEPT_BYTES {
            return Err(SessionError::Invalid {
                path: events_path,
                problem: RecordProblem::TooLarge {
                    limit: MAX_KEPT_BYTES,
                },
            });
        }
        let written = complete_length(&events_path, size, budget)?;
        let lines_path = dir.join(LINES_FILE);
        let mut lines = open_existing(&lines_path, OpenMode::Read)?;
        let ends_open = match lines.seek(SeekFrom::End(-1)) {
            Ok(_) => {
                let mut last = [0];
                lines.read_exact(&mut last).map_err(io_error(&lines_path))?;
                last != *b"\n"
            }
            // An empty file has no byte before its end.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => false,
            Err(error) => return Err(io_error(&lines_path)(error)),
        };
        let mut lines = open_existing(&lines_path, OpenMode::Append)?;
        write_record(&self.layout.quest_record(&record.id), record).map_err(from_store)?;
        if let Some(request) = request {
            pandra_fs::write_atomic(&dir.join(REQUEST_FILE), request.as_bytes(), FILE_MODE)
                .map_err(from_fs)?;
        }
        if written < size {
            events.set_len(written).map_err(io_error(&events_path))?;
        }
        if ends_open {
            lines.write_all(b"\n").map_err(io_error(&lines_path))?;
        }
        remove_input_files(&dir);
        Ok(events)
    }

    /// Lists the quests' records, valid, invalid, or unreadable, by ID; a quest whose record is
    /// gone is not listed, and one whose directory is a link or a file is invalid.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when `quests/` is a link or the quests cannot be listed.
    pub fn list_quests(&self) -> Result<Vec<ListedQuest>, SessionError> {
        let quests = self.layout.quests();
        if !pandra_fs::check_own_dir(self.layout.data(), &quests).map_err(from_fs)? {
            return Ok(Vec::new());
        }
        let mut listed = Vec::new();
        for id in sorted_ids::<QuestId>(&quests)? {
            match self.read_quest(&id) {
                Ok(Some(record)) => listed.push(ListedQuest::Record(Box::new(record))),
                Ok(None) => {}
                Err(SessionError::Invalid { path, problem }) => {
                    listed.push(ListedQuest::Invalid { id, path, problem });
                }
                Err(error) => listed.push(ListedQuest::Unreadable(error)),
            }
        }
        Ok(listed)
    }

    /// Reads the record of the quest `id`, or `None` when there is none. A member session copies
    /// its workspace from it, and removal follows it, so its workspace must be where its kind
    /// allows, as a session's must.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] for a record that cannot be used, the quest's directory being a
    /// link or a file included, and [`SessionError::Io`] when `quests/` is a link or reading
    /// fails.
    pub fn read_quest(&self, id: &QuestId) -> Result<Option<QuestRecord>, SessionError> {
        let path = self.layout.quest_record(id);
        // `quests/` itself first, as the listing checks it: a link there, or one that cannot be
        // inspected, is the store's problem, not this quest's record's.
        if !pandra_fs::check_own_dir(self.layout.data(), &self.layout.quests()).map_err(from_fs)? {
            return Ok(None);
        }
        // Then the quest's own directory: only a link or a file there is its record's problem,
        // and one that cannot be inspected stays an error of the store.
        let dir = self.layout.quest_dir(id);
        match std::fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(SessionError::Invalid {
                    path,
                    problem: RecordProblem::NotJson(
                        "its quest directory is not a directory".to_owned(),
                    ),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(&dir)(error)),
        }
        read_own(path, id, |record: &QuestRecord| {
            self.broken_workspace_rule(&record.workspace, &WorkspaceOwner::Quest(*id))
        })
    }

    /// The events the quest `id` recorded so far, each with its time, in order; none when its
    /// events file is gone.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the file is not a regular file, is larger than the cap, or
    /// holds a line that is not an event, and [`SessionError::Io`] when the quest's directory is
    /// a link or the file cannot be read.
    pub fn quest_events(&self, id: &QuestId) -> Result<Vec<RecordedQuestEvent>, SessionError> {
        let mut events = Vec::new();
        // Never short of budget: a file over the cap is refused before the budget is looked at.
        let mut budget = MAX_KEPT_BYTES;
        self.visit_quest_events(id, &mut budget, |event| events.push(event))?;
        Ok(events)
    }

    /// Reads the events the quest `id` recorded so far, as [`Sessions::quest_events`] does, under
    /// `budget`, and gives them to `visit` one at a time, in order, as
    /// [`Sessions::visit_quest_lines`] does.
    ///
    /// # Errors
    ///
    /// As for [`Sessions::visit_quest_lines`].
    pub fn visit_quest_events(
        &self,
        id: &QuestId,
        budget: &mut u64,
        visit: impl FnMut(RecordedQuestEvent),
    ) -> Result<bool, SessionError> {
        self.visit_quest_lines(id, budget, visit)
    }

    /// Reads the lines of the events the quest `id` recorded so far under `budget`, one at a time,
    /// and gives `visit` each complete line decoded as `T`, so a
    /// reader holds one line at a time and decodes only what `T` keeps. The file is opened once
    /// and read up to the size it had when it was opened, which is charged to `budget` before the
    /// read, so what a running quest appends meanwhile is neither read nor uncharged; a line
    /// without its newline at that size is an event not yet written to its end, and is not
    /// given. Returns `false`, having read and charged nothing, when that size is larger than what
    /// `budget` has left; a file that is gone reads as no line.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the file is not a regular file, is larger than the cap, or
    /// holds a line that is not a `T`, and [`SessionError::Io`] when the quest's directory is a
    /// link or the file cannot be read; a failed read keeps its charge.
    pub fn visit_quest_lines<T: DeserializeOwned>(
        &self,
        id: &QuestId,
        budget: &mut u64,
        mut visit: impl FnMut(T),
    ) -> Result<bool, SessionError> {
        let Some(dir) = self.own_quest_dir(id)? else {
            return Ok(true);
        };
        let path = dir.join(EVENTS_FILE);
        let file = match pandra_fs::open_regular(&path, OpenMode::Read).map_err(from_fs)? {
            Opened::File(file) => file,
            Opened::Missing => return Ok(true),
            Opened::NotRegular => return Err(not_regular(&path)),
        };
        let size = file.metadata().map_err(io_error(&path))?.len();
        if size > MAX_KEPT_BYTES {
            return Err(SessionError::Invalid {
                path,
                problem: RecordProblem::TooLarge {
                    limit: MAX_KEPT_BYTES,
                },
            });
        }
        let Some(left) = budget.checked_sub(size) else {
            return Ok(false);
        };
        *budget = left;
        let mut reader = BufReader::new(file.take(size));
        let mut line = Vec::new();
        let mut number = 0;
        loop {
            line.clear();
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(io_error(&path))?;
            // The owner may be appending while this reads, so what follows the last newline is an
            // event not yet written to its end.
            if read == 0 || line.last() != Some(&b'\n') {
                return Ok(true);
            }
            number += 1;
            if line.len() == 1 {
                continue;
            }
            let value = serde_json::from_slice(&line).map_err(|error| SessionError::Invalid {
                path: path.clone(),
                problem: RecordProblem::NotJson(format!("line {number} is not an event: {error}")),
            })?;
            visit(value);
        }
    }

    /// Reads the end of the events of the quest `id`: its last at most 64 KiB, from the first byte
    /// after a newline unless they start at the file's start, without what follows the last
    /// newline, an event not yet written to its end, and whether they start at the file's start.
    /// The bytes it reads are charged to `budget` before the read, so a failed read keeps its
    /// charge; returns `None`, having read and charged nothing, when `budget` has less than it
    /// would read.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the file is not a regular file, and [`SessionError::Io`]
    /// when it or the quest's directory is missing, the directory is a link, or the file cannot be
    /// read.
    pub fn quest_tail(
        &self,
        id: &QuestId,
        budget: &mut u64,
    ) -> Result<Option<(Vec<u8>, bool)>, SessionError> {
        let (mut file, path) = self.open_quest_file(id, EVENTS_FILE)?;
        let size = file.metadata().map_err(io_error(&path))?.len();
        let length = size.min(MAX_TAIL_BYTES);
        let Some(left) = budget.checked_sub(length) else {
            return Ok(None);
        };
        *budget = left;
        let start = size - length;
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(start))
            .and_then(|_| file.take(length).read_to_end(&mut bytes))
            .map_err(io_error(&path))?;
        let end = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        bytes.truncate(end);
        if start > 0 {
            // The first line starts before the tail, so it is not whole.
            let first = bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(0, |at| at + 1);
            bytes.drain(..first);
        }
        Ok(Some((bytes, start == 0)))
    }

    /// The path of the events file of the quest `id`, to name it; nothing is checked or opened.
    pub fn quest_events_file(&self, id: &QuestId) -> PathBuf {
        self.layout.quest_dir(id).join(EVENTS_FILE)
    }

    /// Opens the existing lines file of the quest `id` for appending; a missing one is not
    /// created.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when something other than a regular file is at its path, and
    /// [`SessionError::Io`] when it is missing, with [`io::ErrorKind::NotFound`], the quest's
    /// directory is a link, or it cannot be opened.
    pub fn open_quest_lines(&self, id: &QuestId) -> Result<File, SessionError> {
        let path = self.layout.quest_dir(id).join(LINES_FILE);
        let opened = match self.quest_lines_path(id)? {
            Some(path) => pandra_fs::open_regular(&path, OpenMode::Append).map_err(from_fs)?,
            None => Opened::Missing,
        };
        match opened {
            Opened::File(file) => Ok(file),
            Opened::Missing => Err(io_error(&path)(io::ErrorKind::NotFound.into())),
            Opened::NotRegular => Err(not_regular(&path)),
        }
    }

    /// The path of the lines file of the quest `id`; `None` when the quest's directory is gone.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the quest's directory, or `quests/`, is a link or a file.
    pub fn quest_lines_path(&self, id: &QuestId) -> Result<Option<PathBuf>, SessionError> {
        Ok(self.own_quest_dir(id)?.map(|dir| dir.join(LINES_FILE)))
    }

    /// Creates the input file of the script that the step or check `name` of the quest `id`
    /// runs in its attempt `attempt`, `input-<attempt>-<name>.json` in the quest's directory,
    /// new and readable only by the user, and returns its handle, whose path is absolute, with
    /// the file open for writing. Two attempts of distinct numbers give a step's script distinct
    /// paths, so a script that outlived its attempt's owner does not reach the next attempt's
    /// file. A resumed attempt whose number was never recorded shares the number of the attempt
    /// that follows it; a first attempt does not, since the one after it is always 2.
    ///
    /// The quest's directory is not looked for first: its running owner holds the quest's lock,
    /// which [`Sessions::remove_quest`] takes before it removes the directory.
    ///
    /// # Errors
    ///
    /// An error when the path cannot be made absolute or the file cannot be created: when the
    /// path is taken, a link included, or the quest's directory is missing.
    pub fn create_quest_input(
        &self,
        id: &QuestId,
        attempt: u32,
        name: &AgentName,
    ) -> Result<(QuestInputFile, File), SessionError> {
        let path = self
            .layout
            .quest_dir(id)
            .join(format!("input-{attempt}-{name}.json"));
        // A relative data directory comes from a relative HOME; the script that reads the file
        // runs in another directory, so only the absolute path names the file for it.
        let path = std::path::absolute(&path).map_err(io_error(&path))?;
        let file = pandra_fs::create_append(&path, FILE_MODE).map_err(from_fs)?;
        Ok((QuestInputFile { path }, file))
    }

    /// Opens the existing regular file `name` of the quest `id` for reading, with its path.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when something other than a regular file is at its path, and
    /// [`SessionError::Io`] when it or the quest's directory is missing, with
    /// [`io::ErrorKind::NotFound`], the directory is a link, or the file cannot be opened.
    fn open_quest_file(&self, id: &QuestId, name: &str) -> Result<(File, PathBuf), SessionError> {
        let path = self.layout.quest_dir(id).join(name);
        let opened = match self.own_quest_dir(id)? {
            Some(dir) => {
                pandra_fs::open_regular(&dir.join(name), OpenMode::Read).map_err(from_fs)?
            }
            None => Opened::Missing,
        };
        match opened {
            Opened::File(file) => Ok((file, path)),
            Opened::Missing => Err(io_error(&path)(io::ErrorKind::NotFound.into())),
            Opened::NotRegular => Err(not_regular(&path)),
        }
    }

    /// The directory of the quest `id`, when it and `quests/` are real directories; `None` when
    /// either is missing.
    fn own_quest_dir(&self, id: &QuestId) -> Result<Option<PathBuf>, SessionError> {
        let dir = self.layout.quest_dir(id);
        let own = pandra_fs::check_own_dir(self.layout.data(), &dir).map_err(from_fs)?;
        Ok(own.then_some(dir))
    }

    /// Removes the quest that `lock` locks: its directory, and then its lock file; a directory
    /// already gone is removed. A link or a file in the directory's place is deleted itself, never
    /// what a link points to.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when `quests/` is a link or a file, or either cannot be removed.
    pub fn remove_quest(&self, lock: QuestLock) -> Result<(), SessionError> {
        pandra_fs::check_own_dir(self.layout.data(), &self.layout.quests()).map_err(from_fs)?;
        let dir = self.layout.quest_dir(lock.id());
        if !remove_unless_dir(&dir)? {
            match pandra_fs::remove_tree(&dir) {
                Ok(()) => {}
                Err(FsError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(from_fs(error)),
            }
        }
        self.delete_quest_lock(lock)
    }
}

/// Opens the existing regular file at `path` with `mode`.
fn open_existing(path: &Path, mode: OpenMode) -> Result<File, SessionError> {
    match pandra_fs::open_regular(path, mode).map_err(from_fs)? {
        Opened::File(file) => Ok(file),
        Opened::Missing => Err(io_error(path)(io::ErrorKind::NotFound.into())),
        Opened::NotRegular => Err(not_regular(path)),
    }
}

/// The length of the events file at `path`, of `size` bytes, up to the end of its last complete
/// event: just past its last newline, or 0 without one. Reads back from the end, a chunk at a
/// time, charging each chunk to `budget`.
fn complete_length(path: &Path, size: u64, budget: &mut u64) -> Result<u64, SessionError> {
    let mut file = open_existing(path, OpenMode::Read)?;
    let mut end = size;
    let mut chunk = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(SCAN_CHUNK);
        let length = end - start;
        *budget = budget
            .checked_sub(length)
            .ok_or_else(|| SessionError::Invalid {
                path: path.to_owned(),
                problem: RecordProblem::TooLarge {
                    limit: MAX_KEPT_BYTES,
                },
            })?;
        chunk.clear();
        file.seek(SeekFrom::Start(start))
            .and_then(|_| (&mut file).take(length).read_to_end(&mut chunk))
            .map_err(io_error(path))?;
        if let Some(at) = chunk.iter().rposition(|byte| *byte == b'\n') {
            return Ok(start + u64::try_from(at).unwrap_or(u64::MAX) + 1);
        }
        end = start;
    }
    Ok(0)
}
