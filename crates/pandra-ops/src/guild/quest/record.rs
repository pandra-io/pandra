//! What a quest keeps from the point where it has its ID: its record, which names the control
//! socket `quest stop` reaches it through, its events, which a sink around the quest's own
//! appends, and the lock its process holds until the quest has ended.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use pandra_fs::{Clock, Dirs, OpenMode, Opened};
use pandra_package::{Escaped, ShownCommand};
use pandra_protocol::{
    ErrorCode, Event, EventDetail, Issue, IssueCode, QuestEvent, QuestId, RecordedQuestEvent,
    RunId, Timestamp,
};
use pandra_state::{Force, ListedQuest, LockAttempt, QuestLock, QuestRecord, Sessions};
use serde_json::json;

use super::preflight::Prepared;
use super::workspace::{self, QuestRemoved};
use crate::error::require_utf8;
use crate::remedy::pandra_command;
use crate::run::{RemoveOnExit, RunControl, RunOwner, allocate_run_id};
use crate::session::{list_sessions, quest_id};
use crate::{Context, EventSink, OpError};

/// Passes every event on to the sink it wraps and, once the quest is created, first appends the
/// line `quest run --json` prints for it, without `progress` and `activity`, to the quest's
/// events file, with the time it appends it.
#[derive(Debug)]
pub(super) struct QuestRecorder {
    inner: Arc<dyn EventSink>,
    /// The clock each line's time is read from.
    clock: Arc<dyn Clock>,
    /// The quest's events file; `None` before the quest is created, and after a line could not
    /// be appended.
    events: Mutex<Option<File>>,
}

impl QuestRecorder {
    /// A recorder that passes every event on to `inner`, and records none yet.
    pub(super) fn new(inner: Arc<dyn EventSink>, clock: Arc<dyn Clock>) -> Self {
        Self {
            inner,
            clock,
            events: Mutex::new(None),
        }
    }

    /// Appends each event from now on to `events`.
    fn record_to(&self, events: File) {
        *self.events.lock().unwrap_or_else(PoisonError::into_inner) = Some(events);
    }
}

impl EventSink for QuestRecorder {
    fn emit(&self, event: Event) {
        // The line is in the file before anyone sees the event, so a reader that saw the
        // `result` finds it there too.
        if let Some(line) = QuestEvent::project(&event, EventDetail::Default)
            .filter(|line| !matches!(line, QuestEvent::Progress { .. }))
        {
            let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(file) = events.as_mut() {
                let line = RecordedQuestEvent {
                    event: line,
                    recorded_at: Timestamp::from_system_time(self.clock.now()),
                };
                let mut bytes = serde_json::to_vec(&line).expect("an event serializes to JSON");
                bytes.push(b'\n');
                if file.write_all(&bytes).is_err() {
                    // A line not appended whole would garble those after it, so the quest stops
                    // recording and goes on: once its process is gone, a reader that finds no
                    // `result` reads it as interrupted.
                    *events = None;
                }
            }
        }
        self.inner.emit(event);
    }
}

/// What a created quest holds until it ends: its lock, and the owner whose control socket stops
/// it.
#[derive(Debug)]
pub(super) struct Created {
    /// The quest's lock.
    pub(super) lock: QuestLock,
    /// The owner of the quest's control socket, which stops the quest as a first interrupt does;
    /// held, never read.
    pub(super) owner: RunOwner,
}

/// Creates the quest `id` of `prepared`: starts an owner whose control socket cancels `cx`, then
/// writes the quest's record, which keeps `remove` for every attempt, and its request, and has
/// `recorder` append the quest's events from now on.
///
/// # Errors
///
/// `path_invalid` when the socket's path is not UTF-8 or its directory cannot be trusted, and
/// `io_error` when the socket cannot be bound or the quest's files cannot be created.
pub(super) fn create(
    cx: &Context,
    sessions: &Sessions,
    id: QuestId,
    prepared: &Prepared,
    remove: RemoveOnExit,
    fallback_root: &Path,
    recorder: &QuestRecorder,
) -> Result<Created, OpError> {
    let (owner, fields) = start_owner(cx, fallback_root)?;
    let record = QuestRecord {
        id,
        name: prepared.quest.name.clone(),
        guild: prepared.guild.clone(),
        guild_identity: prepared.identity.clone(),
        profile: prepared.profile.clone(),
        started_at: crate::run::now(cx),
        owner_pid: fields.owner_pid,
        socket: fields.socket,
        control: fields.control,
        workspace: prepared.workspace.clone(),
        definition: prepared.definition.clone(),
        remove: remove == RemoveOnExit::Remove,
    };
    let created = sessions.create_quest(&record, &prepared.request)?;
    recorder.record_to(created.events);
    Ok(Created {
        lock: created.lock,
        owner,
    })
}

/// Takes over the quest `record`, whose `lock` the caller holds, for a new attempt or an answer:
/// starts an owner whose control socket cancels `cx`, rewrites the record to name it, writes
/// `request` as the quest's request when it is given, and has `recorder` append the attempt's
/// events after those of the earlier attempts, whose output it reads back under `budget` to drop
/// an event its last owner did not finish writing.
///
/// # Errors
///
/// As for [`create`], and `record_invalid` for an output larger than `budget` allows.
pub(super) fn take_over(
    cx: &Context,
    lock: QuestLock,
    record: &QuestRecord,
    request: Option<&str>,
    fallback_root: &Path,
    recorder: &QuestRecorder,
    budget: &mut u64,
) -> Result<Created, OpError> {
    let (owner, fields) = start_owner(cx, fallback_root)?;
    let record = QuestRecord {
        owner_pid: fields.owner_pid,
        socket: fields.socket,
        control: fields.control,
        ..record.clone()
    };
    let events = Sessions::open(cx.dirs())?.resume_quest(&lock, &record, request, budget)?;
    recorder.record_to(events);
    Ok(Created { lock, owner })
}

/// What a quest's record says of the process that carries it out.
struct OwnerFields {
    owner_pid: u32,
    socket: String,
    control: RunId,
}

/// Starts an owner whose control socket cancels `cx`, and returns what the record names of it.
fn start_owner(cx: &Context, fallback_root: &Path) -> Result<(RunOwner, OwnerFields), OpError> {
    let owner = RunOwner::start_in(cx, fallback_root)?;
    let control = allocate_run_id()?;
    owner
        .registry()
        .insert(Arc::new(RunControl::new(control, cx.cancel().clone())));
    let fields = OwnerFields {
        owner_pid: std::process::id(),
        socket: require_utf8(owner.socket_path())?.to_owned(),
        control,
    };
    Ok((owner, fields))
}

/// Opens the lines file of the quest `id` for appending; a missing one is not created.
///
/// # Errors
///
/// `io_error` when the file is missing or cannot be opened, and `record_invalid` when something
/// other than a regular file is at its path.
pub fn open_quest_lines(dirs: &Dirs, id: &QuestId) -> Result<File, OpError> {
    Ok(Sessions::read_only(dirs)?.open_quest_lines(id)?)
}

/// Opens the lines file of the quest `id` for reading, as a regular file only.
///
/// # Errors
///
/// `io_error` when the file is missing or cannot be opened, and `record_invalid` when something
/// other than a regular file is at its path.
pub fn read_quest_lines(dirs: &Dirs, id: &QuestId) -> Result<File, OpError> {
    let sessions = Sessions::read_only(dirs)?;
    let path = sessions
        .quest_lines_path(id)?
        .ok_or_else(|| OpError::new(ErrorCode::IoError, format!("quest {id} has no lines file")))?;
    match pandra_fs::open_regular(&path, OpenMode::Read)? {
        Opened::File(file) => Ok(file),
        Opened::Missing => Err(OpError::new(
            ErrorCode::IoError,
            format!("{}: the file is missing", Escaped(path.display())),
        )),
        Opened::NotRegular => Err(OpError::new(
            ErrorCode::RecordInvalid,
            format!("the lines of quest {id} are not a regular file"),
        )),
    }
}

/// The mark before a line of a quest's lines file that only one form of `quest logs` shows; a
/// line without one is shown by both.
///
/// A script's lines reach the file escaped, every control character included, so no line a
/// script wrote starts with a mark otherwise. Only the lines file gets marks, never what
/// `quest run` prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestLineMark {
    /// A line a command's script wrote, which only `--full` shows.
    CommandOutput,
    /// One of the last lines under a failed command check's verdict, which `--full` leaves out.
    VerdictTail,
}

impl QuestLineMark {
    /// The character written before a line with this mark.
    pub const fn mark(self) -> char {
        match self {
            Self::CommandOutput => '\u{1e}',
            Self::VerdictTail => '\u{1f}',
        }
    }

    /// The mark `line` starts with, if any, and the line without it.
    pub(crate) fn split(line: &[u8]) -> (Option<Self>, &[u8]) {
        match line.split_first() {
            Some((0x1e, rest)) => (Some(Self::CommandOutput), rest),
            Some((0x1f, rest)) => (Some(Self::VerdictTail), rest),
            _ => (None, line),
        }
    }
}

/// What [`sweep_quests`] did.
#[derive(Debug, Default)]
pub(crate) struct Swept {
    /// A `quest_kept` warning for each quest that stays and could not be removed, and one when
    /// none could be looked at.
    pub(crate) warnings: Vec<Issue>,
    /// The quests whose workspace went with their record.
    pub(crate) workspaces_removed: BTreeSet<QuestId>,
    /// The quests whose record was removed, with or without a workspace.
    pub(crate) removed: BTreeSet<QuestId>,
}

/// Removes the quests among `among` that have ended and whose ID no session carries: each one's
/// record, and its workspace when no session works in it, by [`workspace::remove`] with the
/// force `among` gives it. A worktree that holds work keeps both, with a `quest_kept` warning.
pub(crate) async fn sweep_quests(cx: &Context, among: &BTreeMap<QuestId, Force>) -> Swept {
    let mut swept = Swept::default();
    if among.is_empty() {
        return swept;
    }
    let listed = cx.sessions().map_err(OpError::from).and_then(|sessions| {
        let quests = sessions.list_quests()?;
        Ok((sessions, quests))
    });
    let listed = listed
        .map_err(|error| unlisted(&error))
        .and_then(|(sessions, quests)| Ok((sessions, readable(quests)?)));
    let (sessions, quests) = match listed {
        Ok(listed) => listed,
        Err(issue) => {
            swept.warnings.push(issue);
            return swept;
        }
    };
    // This listing only keeps the quests a session names from being locked; when it fails, each
    // quest is tried, and the listing below decides and warns once a quest has ended.
    let named = named_quests(cx).unwrap_or_default();
    // A quest that still runs holds its lock. The locks taken are held until the sessions are
    // listed again, so a session a quest started after the first listing is seen.
    let mut ended = Vec::new();
    for listed in quests {
        let ListedQuest::Record(record) = listed else {
            continue;
        };
        let Some(&force) = among.get(&record.id) else {
            continue;
        };
        if named.contains(&record.id) {
            continue;
        }
        match sessions.try_lock_quest(&record.id) {
            Ok(LockAttempt::Acquired(lock)) => ended.push((record, lock, force)),
            Ok(LockAttempt::Busy | LockAttempt::Gone) => {}
            Err(error) => swept.warnings.push(not_removed(record.id, &error.into())),
        }
    }
    if ended.is_empty() {
        return swept;
    }
    let named = match named_quests(cx) {
        Ok(named) => named,
        Err(issue) => {
            swept.warnings.push(issue);
            return swept;
        }
    };
    for (record, lock, force) in ended {
        if named.contains(&record.id) {
            continue;
        }
        remove_ended(cx, &sessions, lock, &record, force, &mut swept).await;
    }
    swept
}

/// Removes the quest whose `lock` the caller holds, having found it ended, as [`sweep_quests`]
/// removes an ended quest it locked, with the force `force`, unless a session carries its ID;
/// nothing is locked or read of its output again.
pub(crate) async fn sweep_held_quest(cx: &Context, lock: QuestLock, force: Force) -> Swept {
    let mut swept = Swept::default();
    let id = *lock.id();
    let sessions = match cx.sessions() {
        Ok(sessions) => sessions,
        Err(error) => {
            swept.warnings.push(not_removed(id, &error.into()));
            return swept;
        }
    };
    let record = match sessions.read_quest(&id) {
        Ok(Some(record)) => record,
        Ok(None) => return swept,
        Err(error) => {
            swept.warnings.push(not_removed(id, &error.into()));
            return swept;
        }
    };
    match named_quests(cx) {
        Ok(named) if named.contains(&id) => {}
        Ok(_) => remove_ended(cx, &sessions, lock, &record, force, &mut swept).await,
        Err(issue) => swept.warnings.push(issue),
    }
    swept
}

/// Removes the ended quest `record`, whose `lock` the caller took, by [`workspace::remove`] with
/// `force`, and notes in `swept` what it did.
async fn remove_ended(
    cx: &Context,
    sessions: &Sessions,
    lock: QuestLock,
    record: &QuestRecord,
    force: Force,
    swept: &mut Swept,
) {
    match workspace::remove(cx, sessions, lock, record, force).await {
        Ok(QuestRemoved::Removed {
            workspace_removed, ..
        }) => {
            swept.removed.insert(record.id);
            if workspace_removed {
                swept.workspaces_removed.insert(record.id);
            }
        }
        Ok(QuestRemoved::Protected { reasons, .. }) => {
            swept.warnings.push(kept_for_work(cx, record, &reasons));
        }
        Err(error) => swept.warnings.push(not_removed(record.id, &error)),
    }
}

/// The `quest_kept` warning of the ended quest `record`, whose worktree holds work for
/// `reasons`, with the step that removes it anyway.
pub(crate) fn kept_for_work(cx: &Context, record: &QuestRecord, reasons: &[String]) -> Issue {
    let id = record.id.to_string();
    let command = pandra_command(cx, ["quest", "remove", "--force", id.as_str()]);
    Issue {
        code: IssueCode::QuestKept,
        message: format!(
            "quest {id} keeps its record and its worktree {}, which holds work: {}. To remove both anyway:\n  {}",
            Escaped(&record.workspace.path),
            reasons
                .iter()
                .map(|reason| Escaped(reason).to_string())
                .collect::<Vec<_>>()
                .join("; "),
            ShownCommand(command.render()),
        ),
        details: Some(json!({ "quest_id": record.id, "path": record.workspace.path })),
    }
}

/// The IDs of the quests some session carries; the warning to give instead when the sessions
/// cannot be listed or a session record cannot be read, since that record could carry any.
fn named_quests(cx: &Context) -> Result<BTreeSet<QuestId>, Issue> {
    let listing = list_sessions(cx).map_err(|error| {
        left(format!(
            "the ended quests stay because the sessions cannot be listed: {error}"
        ))
    })?;
    if !listing.warnings.is_empty() {
        return Err(left(
            "the ended quests stay while a session record cannot be read".to_owned(),
        ));
    }
    Ok(listing.sessions.iter().filter_map(quest_id).collect())
}

/// `listed`, or the `quest_kept` warning that keeps every ended quest when one of its records
/// cannot be read: the record could name an ended quest, so a sweep removes no quest then, as when
/// the quests cannot be listed at all.
pub(crate) fn readable(mut listed: Vec<ListedQuest>) -> Result<Vec<ListedQuest>, Issue> {
    if let Some(at) = listed
        .iter()
        .position(|listed| matches!(listed, ListedQuest::Unreadable(_)))
        && let ListedQuest::Unreadable(error) = listed.swap_remove(at)
    {
        return Err(unlisted(&error.into()));
    }
    Ok(listed)
}

/// The `quest_kept` warning that keeps every ended quest because the quests cannot be listed.
pub(crate) fn unlisted(error: &OpError) -> Issue {
    left(format!(
        "the ended quests stay because they cannot be listed: {error}"
    ))
}

/// A `quest_kept` warning about the ended quests together.
fn left(message: String) -> Issue {
    Issue {
        code: IssueCode::QuestKept,
        message,
        details: None,
    }
}

/// A `quest_kept` warning about the quest `id`, whose files could not be removed.
fn not_removed(id: QuestId, error: &OpError) -> Issue {
    Issue {
        code: IssueCode::QuestKept,
        message: format!(
            "quest {id} keeps its record and output because they cannot be removed: {error}"
        ),
        details: Some(json!({ "quest_id": id })),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use pandra_protocol::{FinalAnswer, Tagged};
    use pandra_test_support::TempDir;

    use super::*;
    use crate::events::DiscardEvents;

    /// A clock the test sets.
    #[derive(Debug)]
    struct SetClock(Mutex<SystemTime>);

    impl SetClock {
        fn set(&self, time: &str) {
            let time: Timestamp = time.parse().expect("a time");
            *self.0.lock().expect("lock poisoned") = time.to_system_time();
        }
    }

    impl Clock for SetClock {
        fn now(&self) -> SystemTime {
            *self.0.lock().expect("lock poisoned")
        }
    }

    fn answer(text: &str) -> QuestEvent {
        QuestEvent::Answer(Tagged {
            step: None,
            event: FinalAnswer {
                text: Some(text.to_owned()),
                data: None,
            },
        })
    }

    #[test]
    fn each_kept_event_has_the_time_it_was_written() {
        let temp = TempDir::new();
        let path = temp.path().join("events.jsonl");
        let clock = Arc::new(SetClock(Mutex::new(SystemTime::UNIX_EPOCH)));
        let recorder = QuestRecorder::new(Arc::new(DiscardEvents), Arc::<SetClock>::clone(&clock));
        recorder.record_to(File::create(&path).expect("create the events file"));

        clock.set("2026-11-19T06:10:09Z");
        recorder.emit(Event::Answer(FinalAnswer {
            text: Some("first".to_owned()),
            data: None,
        }));
        // An earlier time later: the lines keep the order they were written in.
        clock.set("2026-11-19T06:10:03Z");
        recorder.emit(Event::Answer(FinalAnswer {
            text: Some("second".to_owned()),
            data: None,
        }));

        let kept: Vec<RecordedQuestEvent> = fs::read_to_string(&path)
            .expect("read the events")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a kept event"))
            .collect();
        assert_eq!(
            kept,
            [
                RecordedQuestEvent {
                    event: answer("first"),
                    recorded_at: "2026-11-19T06:10:09Z".parse().expect("a time"),
                },
                RecordedQuestEvent {
                    event: answer("second"),
                    recorded_at: "2026-11-19T06:10:03Z".parse().expect("a time"),
                },
            ]
        );
    }
}
