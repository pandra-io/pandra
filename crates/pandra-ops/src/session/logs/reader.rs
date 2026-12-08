//! The harness's record of a session's conversation, read line by line as untrusted input, for
//! the log and for the skills a run loaded.

use std::fs::File;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::PathBuf;

use pandra_backend::FileLocations;
use pandra_harness::{Adapter, RecordEntry, SkillDirOrigin, SkillDirs, SkippingFramer};
use pandra_protocol::{AddedSource, ErrorCode, Issue};
use pandra_state::{EnvironmentRef, Environments, RunRecord, SessionRecord, launch_dir};

use super::record::open_record;
use crate::harness::adapter_for;
use crate::run::skill_dirs;
use crate::{Context, OpError};

/// The longest line of the record that is read; a longer one is skipped.
pub(crate) const MAX_LINE: usize = 16 << 20;

/// The size of each read of the record.
const CHUNK: usize = 64 << 10;

/// A line of the record, as the reader gives it.
pub(crate) enum RecordLine {
    /// An entry the adapter read from a line.
    Entry(RecordEntry),
    /// A line the adapter cannot read.
    Unreadable,
}

/// Where a read of the record stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadEnd {
    /// The visitor asked to stop.
    Stopped,
    /// At the end of what the harness has written, or nothing to read.
    AtEnd,
    /// The budget was spent before the end of the record.
    BudgetSpent,
}

/// The harness's record of the conversation, read as far as it has been written.
pub(crate) struct ConversationReader {
    file: Option<File>,
    /// How far the file has been read.
    offset: u64,
    framer: SkippingFramer,
    adapter: Option<&'static dyn Adapter>,
    /// The directories of every run of the session, below which a read of a `SKILL.md` is a
    /// skill load.
    skill_dirs: SkillDirs,
}

impl ConversationReader {
    /// A reader of the record of the session of `record`, by the adapter of its harness, whose
    /// skill loads are those below `skill_dirs`, the directories of the session's runs that
    /// [`run_skill_dirs`] gives.
    pub(crate) fn new(record: &SessionRecord, skill_dirs: Vec<(PathBuf, SkillDirOrigin)>) -> Self {
        Self {
            file: None,
            offset: 0,
            framer: SkippingFramer::new(MAX_LINE),
            adapter: adapter_for(record.harness),
            skill_dirs: SkillDirs::new(skill_dirs),
        }
    }

    /// Opens the record of the session of `record` when it is not open yet; the warning when it
    /// cannot be.
    pub(crate) fn open(
        &mut self,
        environments: &Environments,
        record: &SessionRecord,
    ) -> Option<Issue> {
        if self.file.is_none() {
            match open_record(environments, record) {
                Ok(file) => self.file = file,
                Err(issue) => return Some(issue),
            }
        }
        None
    }

    /// Reads the record on to its end, or until `budget` is spent, giving `visit` each whole line
    /// within [`MAX_LINE`] in the record's order. Each read takes at most what is left of
    /// `budget` and is charged to it as it is read; a record whose end lies exactly at the budget
    /// is read to its end.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be read.
    pub(crate) fn read(
        &mut self,
        budget: &mut usize,
        visit: &mut dyn FnMut(RecordLine) -> ControlFlow<()>,
    ) -> Result<ReadEnd, OpError> {
        let (Some(file), Some(adapter)) = (&mut self.file, self.adapter) else {
            return Ok(ReadEnd::AtEnd);
        };
        let mut chunk = vec![0; CHUNK];
        loop {
            let want = CHUNK.min(*budget);
            if want == 0 {
                // Whether the record ends here is known from its length, without reading on.
                let length = file.metadata().map_err(|error| read_failed(&error))?.len();
                return Ok(if length <= self.offset {
                    ReadEnd::AtEnd
                } else {
                    ReadEnd::BudgetSpent
                });
            }
            let read = match file.read(&mut chunk[..want]) {
                Ok(0) => return Ok(ReadEnd::AtEnd),
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(read_failed(&error)),
            };
            *budget -= read;
            self.offset += u64::try_from(read).expect("a read fits in 64 bits");
            for line in self.framer.push(&chunk[..read]) {
                let flow = match adapter.record_entries(&line, &self.skill_dirs) {
                    Ok(entries) => entries
                        .into_iter()
                        .try_for_each(|entry| visit(RecordLine::Entry(entry))),
                    Err(_) => visit(RecordLine::Unreadable),
                };
                if flow.is_break() {
                    return Ok(ReadEnd::Stopped);
                }
            }
        }
    }

    /// How many lines past [`MAX_LINE`] were skipped.
    pub(crate) fn skipped(&self) -> u64 {
        self.framer.skipped()
    }
}

/// The `io_error` of a record that cannot be read.
fn read_failed(error: &std::io::Error) -> OpError {
    OpError::new(
        ErrorCode::IoError,
        format!("cannot read the harness's record of the conversation: {error}"),
    )
}

/// The directories the run `run` of the session of `record` gave its harness to load skills from:
/// in the session's harness home, in the generation the run launched from, and the user's when
/// the run got them. None for a harness without an adapter, and none in a generation for a run
/// whose record names no generation that parses.
pub(crate) fn run_skill_dirs(
    cx: &Context,
    environments: &Environments,
    record: &SessionRecord,
    run: &RunRecord,
) -> Vec<(PathBuf, SkillDirOrigin)> {
    let Some(adapter) = adapter_for(record.harness) else {
        return Vec::new();
    };
    // Placed as the launch placed them.
    let locations = FileLocations {
        generation: EnvironmentRef::from_record_fields(
            run.effective.environment.as_deref(),
            run.effective.generation.as_deref(),
        )
        .ok()
        .flatten()
        .map(|reference| environments.generation(&reference).dir),
        home: environments.home_dir(record.home_id()),
        workspace: PathBuf::from(&record.workspace.path),
        pandra_bin: cx.pandra_bin().to_owned(),
        run: launch_dir(cx.dirs().data_dir(), &run.id),
        socket: None,
    };
    let user_home = run
        .added
        .skill_sources
        .contains(&AddedSource::Home)
        .then(|| cx.dirs().home());
    skill_dirs(adapter, user_home, |reference| {
        locations.place(reference).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_line_is_read_up_to_the_specified_size() {
        assert_eq!(MAX_LINE, 16 * 1024 * 1024);
    }
}
