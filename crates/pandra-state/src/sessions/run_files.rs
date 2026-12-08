//! The files a run keeps in its session's directory, `runs/<RUN_ID>/`, which go with the
//! session: the events that end the run, and the standard error of a detached run's owner; and
//! the preload text the session keeps beside its record.
//!
//! The data directory is the host's own, so these files get no checks of who wrote them; they
//! are read only as regular files, so a FIFO never blocks the reader, and with a cap, so a large
//! file cannot take the reader's memory.

use std::fs::File;
use std::path::{Path, PathBuf};

use pandra_fs::{OpenMode, Opened};
use pandra_protocol::{RunId, SessionId, StreamEvent};
use serde::de::DeserializeOwned;

use super::{RecordProblem, SessionError, Sessions, from_fs, io_error};

/// The file of a run's kept events, or of a quest's events, one JSON event per line.
pub(super) const EVENTS_FILE: &str = "events.jsonl";

/// The directory of a VM run's SSH files: its keys, `ssh_config`, `known_hosts`, and ssh's logs.
const SSH_DIR: &str = "ssh";

/// The file of a detached run's standard error, from its hand-over on.
const STDERR_FILE: &str = "stderr.log";

/// The mode of the files a run or a quest keeps, which only the user can read.
pub(super) const FILE_MODE: u32 = 0o600;

/// The most of a run's kept events, or of a quest's events, that is read: four times the longest
/// line Pandra reads from a harness, so an answer the harness could give fits. A quest that
/// recorded more cannot be waited on or have its events shown.
pub const MAX_KEPT_BYTES: u64 = 64 * 1024 * 1024;

impl Sessions {
    /// Keeps `events`, the events that end the run `run` of the session `session`, replacing what
    /// the run kept before.
    ///
    /// Only a live run keeps its events, so they are written ordered: on the device of the data
    /// directory, they are durable once a later [`Sessions::flush`] returns.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the run's directory or the file cannot be written.
    pub fn keep_events(
        &self,
        session: &SessionId,
        run: &RunId,
        events: &[StreamEvent],
    ) -> Result<(), SessionError> {
        let path = self.create_run_dir(session, run)?.join(EVENTS_FILE);
        let mut bytes = Vec::new();
        for event in events {
            serde_json::to_writer(&mut bytes, event)
                .map_err(|error| io_error(&path)(error.into()))?;
            bytes.push(b'\n');
        }
        pandra_fs::write_atomic_ordered(&path, &bytes, FILE_MODE).map_err(from_fs)
    }

    /// The events the run `run` of the session `session` kept, or `None` when it kept none.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the file is not a regular file, is larger than the cap, or
    /// holds a line that is not an event, and [`SessionError::Io`] when it cannot be read.
    pub fn kept_events(
        &self,
        session: &SessionId,
        run: &RunId,
    ) -> Result<Option<Vec<StreamEvent>>, SessionError> {
        let path = self.layout.run_files(session, run).join(EVENTS_FILE);
        read_capped(&path)?
            .map(|bytes| parse_lines(&path, &bytes))
            .transpose()
    }

    /// The preload text the session `session` keeps, which its record says is `bytes` long, or
    /// `None` when it keeps none. At most `bytes + 1` bytes are read, so a recorded length is
    /// what bounds the read; the text is not compared with the recorded digest, since only the
    /// user's processes write the data directory.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the file is not a regular file, or is not UTF-8 text of
    /// `bytes` bytes, and [`SessionError::Io`] when it cannot be read.
    pub fn kept_preload(
        &self,
        session: &SessionId,
        bytes: u64,
    ) -> Result<Option<String>, SessionError> {
        let path = self.layout.session_preload(session);
        let file = match pandra_fs::open_regular(&path, OpenMode::Read).map_err(from_fs)? {
            Opened::File(file) => file,
            Opened::Missing => return Ok(None),
            Opened::NotRegular => return Err(not_regular(&path)),
        };
        let read = pandra_fs::read_capped(file, bytes).map_err(io_error(&path))?;
        let text = read
            .filter(|text| u64::try_from(text.len()).is_ok_and(|len| len == bytes))
            .and_then(|text| String::from_utf8(text).ok());
        match text {
            Some(text) => Ok(Some(text)),
            None => Err(SessionError::Invalid {
                path,
                problem: RecordProblem::Inconsistent(
                    "it is not text of the length the session's record holds".to_owned(),
                ),
            }),
        }
    }

    /// Creates the file of the standard error of the run `run` of the session `session`, which
    /// its owner writes from its hand-over on, new and with mode 0600, and opens it for appending.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the run's directory or the file cannot be created, with
    /// [`std::io::ErrorKind::AlreadyExists`] when anything, a link included, is at its path.
    pub fn create_owner_stderr(
        &self,
        session: &SessionId,
        run: &RunId,
    ) -> Result<File, SessionError> {
        let path = self.create_run_dir(session, run)?.join(STDERR_FILE);
        pandra_fs::create_append(&path, FILE_MODE).map_err(from_fs)
    }

    /// The directory of the SSH files of the run `run` of the VM session `session`: `ssh` in the
    /// run's directory, which this creates with mode 0700, so the files go with the session and
    /// no share of the VM reaches them. The caller makes `ssh` itself.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the run's directory cannot be created.
    pub fn ssh_dir(&self, session: &SessionId, run: &RunId) -> Result<PathBuf, SessionError> {
        Ok(self.create_run_dir(session, run)?.join(SSH_DIR))
    }

    /// Creates the directory of the run `run`'s files in the session `session`'s directory, with
    /// mode 0700.
    fn create_run_dir(&self, session: &SessionId, run: &RunId) -> Result<PathBuf, SessionError> {
        let dir = self.layout.run_files(session, run);
        pandra_fs::create_private_dirs(&dir).map_err(io_error(&dir))?;
        Ok(dir)
    }
}

/// The bytes of the regular file at `path`, or `None` when it is missing.
///
/// # Errors
///
/// [`SessionError::Invalid`] when the file is not a regular file or is larger than the cap, and
/// [`SessionError::Io`] when it cannot be read.
fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, SessionError> {
    let file = match pandra_fs::open_regular(path, OpenMode::Read).map_err(from_fs)? {
        Opened::File(file) => file,
        Opened::Missing => return Ok(None),
        Opened::NotRegular => return Err(not_regular(path)),
    };
    match pandra_fs::read_capped(file, MAX_KEPT_BYTES).map_err(io_error(path))? {
        Some(bytes) => Ok(Some(bytes)),
        None => Err(SessionError::Invalid {
            path: path.to_path_buf(),
            problem: RecordProblem::TooLarge {
                limit: MAX_KEPT_BYTES,
            },
        }),
    }
}

/// The events in `bytes`, read from the file at `path`, one JSON event per line.
///
/// # Errors
///
/// [`SessionError::Invalid`] when a line is not an event.
fn parse_lines<T: DeserializeOwned>(path: &Path, bytes: &[u8]) -> Result<Vec<T>, SessionError> {
    let mut events = Vec::new();
    parse_each(path, bytes, |event| events.push(event))?;
    Ok(events)
}

/// Parses the events in `bytes`, read from the file at `path`, one JSON event per line, and gives
/// each to `visit` in order.
///
/// # Errors
///
/// [`SessionError::Invalid`] when a line is not an event.
pub(super) fn parse_each<T: DeserializeOwned>(
    path: &Path,
    bytes: &[u8],
    mut visit: impl FnMut(T),
) -> Result<(), SessionError> {
    let lines = bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty());
    for (index, line) in lines.enumerate() {
        let event = serde_json::from_slice(line).map_err(|error| SessionError::Invalid {
            path: path.to_path_buf(),
            problem: RecordProblem::NotJson(format!("line {} is not an event: {error}", index + 1)),
        })?;
        visit(event);
    }
    Ok(())
}

/// The error for something other than a regular file at `path`, which is neither followed nor
/// waited on.
pub(super) fn not_regular(path: &Path) -> SessionError {
    SessionError::Invalid {
        path: path.to_path_buf(),
        problem: RecordProblem::NotJson("it is not a regular file".to_owned()),
    }
}
