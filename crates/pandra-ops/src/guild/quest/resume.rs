//! `pandra quest resume`: carries out an interrupted or failed quest again, under its ID and as
//! its next attempt, from where its output shows it stopped, with a message when one is given;
//! with a message, also answers a quest that waits for the user in the same attempt, or carries a
//! completed quest out again from its first step as its next attempt.
//!
//! The quest is taken over only once its preflight has passed, so a resume refused or failed
//! before that changes nothing; its lock is taken again then, and its output read again under it,
//! so a quest another resume took over meanwhile is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_package::{AgentName, Escaped, Untrusted};
use pandra_project::{Guild, GuildError, Quest, Step};
use pandra_protocol::{
    ErrorCode, Event, FinalAnswer, Issue, IssueCode, QuestId, QuestNotice, QuestOutcome, SessionId,
    SessionState,
};
use pandra_state::{
    LockAttempt, MAX_KEPT_BYTES, QuestLock, QuestRecord, RecordProblem, SOCKET_FALLBACK_ROOT,
    SessionError, SessionRecord, Sessions, WorkspaceRecord,
};
use serde_json::json;

use super::attempt::{Asked, Attempt, AttemptLine, WaitingFor};
use super::checks::CheckState;
use super::preflight::{Prepared, Preparing, SchemaRead, prepare};
use super::progress::{FailedStep, Position, Progress, ProgressError, Replay, StepSessions};
use super::record::{QuestRecorder, take_over};
use super::runs::Runs;
use super::{QuestEnded, Stop, begin, steps_from};
use crate::guild::quests::select_in;
use crate::guild::remove::quest_sessions;
use crate::limits::exact_size;
use crate::problems::{Problems, issue};
use crate::run::{RemoveOnExit, ResumePrompt, compose_prompt, read_prompt_choice};
use crate::session::list_sessions;
use crate::{Context, OpError};

/// What `pandra quest resume` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestResumeRequest {
    /// The quest's full ID or a prefix of it.
    pub quest: String,
    /// The user's message: the answer to a quest that waits for the user, the message of an
    /// interrupted or failed quest carried on, or the message of a completed quest carried out
    /// again.
    pub prompt: Option<ResumePrompt>,
}

/// Carries out the quest `request` names again: an interrupted or failed one as its next attempt,
/// from where it stopped, with the message when it has one; with a message, one that waits for the
/// user in the same attempt, with the answer, and a completed one as its next attempt, from its
/// first step.
///
/// Every failure, even one before the quest is taken over, is reported as an `error` event, and
/// the quest's `Ended` notice always comes last; so nothing is returned but the outcome.
pub async fn quest_resume(cx: &Context, request: QuestResumeRequest) -> QuestEnded {
    quest_resume_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Resumes the quest as [`quest_resume`] does, with each run owner's control socket falling back
/// to a directory under `fallback_root`.
pub async fn quest_resume_in(
    cx: &Context,
    request: QuestResumeRequest,
    fallback_root: &Path,
) -> QuestEnded {
    let recorder = Arc::new(QuestRecorder::new(cx.shared_events(), cx.shared_clock()));
    let cx = &cx
        .clone()
        .with_events(Arc::<QuestRecorder>::clone(&recorder));
    let mut runs = Runs::default();
    // The quest's `--rm` applies once it is taken over: a refused resume removes nothing.
    let mut remove = RemoveOnExit::Keep;
    let ended = Box::pin(resume(
        cx,
        &request,
        fallback_root,
        &recorder,
        &mut runs,
        &mut remove,
    ))
    .await;
    runs.conclude(cx, remove, ended, fallback_root).await
}

/// Selects the quest, refuses it when it runs or when it completed and has no message, runs its
/// preflight, takes it over, and runs its steps from where it stopped, from the answer, or from
/// its first step.
async fn resume(
    cx: &Context,
    request: &QuestResumeRequest,
    fallback_root: &Path,
    recorder: &QuestRecorder,
    runs: &mut Runs,
    remove: &mut RemoveOnExit,
) -> Result<FinalAnswer, Stop> {
    let sessions = cx.sessions().map_err(|error| Stop::Error(error.into()))?;
    let record = select_in(cx, &sessions, &request.quest).map_err(Stop::Error)?;
    runs.quest_id = Some(record.id);
    in_quest_guild(cx, &record).map_err(Stop::Error)?;
    // Every read of the quest's output, before the preflight and under the lock, draws from it.
    let mut budget = 3 * MAX_KEPT_BYTES;
    let max = u64::try_from(cx.limits().message_bytes).unwrap_or(u64::MAX);
    let prompt = request.prompt.as_ref();
    let (before, kept) = read_before(&sessions, &record, prompt, &mut budget, max)?;
    let waiting = before.waiting.asked();
    let was_completed = before.attempt.result == Some(QuestOutcome::Completed);
    let preparing = Preparing::Resume {
        record: &record,
        request: &kept,
        prompt,
        waiting,
    };
    let prepared = prepare(cx, preparing).await.map_err(Stop::Error)?;
    cx.emit(Event::Quest(QuestNotice::Members(prepared.members.clone())));
    let lock = lock(&sessions, &record)?;
    // A member's step whose output failed the quest goes on with the message.
    let failed = if prepared.message.is_some() {
        FailedStep::GoesOn
    } else {
        FailedStep::StartsOver
    };
    let progress = replay(&sessions, &record, &prepared.quest, failed, &mut budget)?;
    if progress.latest == Some(QuestOutcome::Completed) && !was_completed {
        return Err(Stop::Error(completed(record.id)));
    }
    // Another resume carried an attempt, or answered the quest, meanwhile.
    if progress.attempt != before.attempt.next()
        || progress.waiting.as_ref() != waiting
        || !request_unchanged(&sessions, &record, &prepared, &kept, max)?
    {
        return Err(Stop::Error(busy(record.id)));
    }
    let (own, warnings) = own_sessions(cx, &record, runs)?;
    // Without a listing, only the sessions the output names are looked up.
    let own = own.unwrap_or_else(|| named_sessions(&sessions, record.id, &progress.sessions));
    let amended = prepared.message.as_ref().map(|_| prepared.request.as_str());
    let created = take_over(
        cx,
        lock,
        &record,
        amended,
        fallback_root,
        recorder,
        &mut budget,
    )
    .map_err(Stop::Error)?;
    runs.created = Some(created);
    // Only a quest taken over has work to name.
    runs.name = Some(record.name.clone());
    runs.workspace = Some(record.workspace.clone());
    if record.remove {
        *remove = RemoveOnExit::Remove;
    }
    let mut earlier = progress.sessions;
    let position = reachable(&prepared.quest, &own, progress.position, &mut earlier);
    let (attempt, position) = match position {
        Position::Waiting { .. } => {
            runs.answering = progress.waiting;
            // An attempt that died before its `quest` event labeled nothing: the first.
            (progress.current.unwrap_or(1), position)
        }
        // Carried out again with a message, from its first step, as is a quest whose latest
        // attempt was interrupted after the step that ends it finished.
        _ if was_completed
            || (matches!(position, Position::Complete { .. }) && prepared.message.is_some()) =>
        {
            let first = Position::Fresh {
                index: 0,
                previous: None,
            };
            (progress.attempt, first)
        }
        position => (progress.attempt, position),
    };
    let resumed = match &position {
        Position::Fresh { index, .. }
        | Position::Continue { index, .. }
        | Position::Checking { index, .. }
        | Position::Waiting { index, .. }
        | Position::Told { index, .. } => Some(prepared.quest.steps[*index].name.to_string()),
        Position::Complete { .. } => None,
    };
    let dir = PathBuf::from(&record.workspace.path);
    let runner = begin(
        cx,
        record.id,
        &prepared,
        attempt,
        resumed,
        dir,
        sessions,
        earlier,
        fallback_root,
    )?;
    let ended = steps_from(&runner, position, progress.outputs, runs).await;
    for warning in warnings {
        cx.emit(Event::Warning(warning));
    }
    ended
}

/// The quest's lock; a quest that runs is refused with `quest_busy`, and one removed with
/// `quest_id_not_found`.
fn lock(sessions: &Sessions, record: &QuestRecord) -> Result<QuestLock, Stop> {
    match sessions.try_lock_quest(&record.id) {
        Ok(LockAttempt::Acquired(lock)) => Ok(lock),
        Ok(LockAttempt::Busy) => Err(Stop::Error(busy(record.id))),
        Ok(LockAttempt::Gone) => Err(Stop::Error(OpError::new(
            ErrorCode::QuestIdNotFound,
            format!("quest {} was removed", record.id),
        ))),
        Err(error) => Err(Stop::Error(error.into())),
    }
}

/// `quest_busy` for the quest `id`, which runs.
fn busy(id: QuestId) -> OpError {
    OpError::new(ErrorCode::QuestBusy, format!("quest {id} is running"))
        .with_details(json!({ "quest_id": id }))
}

/// `quest_completed` for the quest `id`, resumed without a message, or completed while the resume
/// prepared.
fn completed(id: QuestId) -> OpError {
    OpError::new(
        ErrorCode::QuestCompleted,
        format!(
            "quest {id} completed; only an interrupted or failed quest can be resumed, and --prompt carries a completed one out again with a message"
        ),
    )
    .with_details(json!({ "quest_id": id }))
}

/// What a resume reads of a quest before its preflight: its latest attempt and whether it waits
/// for the user.
#[derive(Debug, Default)]
struct Before {
    attempt: Attempt<QuestOutcome>,
    waiting: WaitingFor,
}

/// What the quest `record` is before the preflight, and the request it keeps, read together under
/// its lock: the output under `budget` and the request under `max`, so another resume's answer
/// added after them is told apart at the take-over. A completed quest resumed without `prompt` is
/// refused before the request is read.
fn read_before(
    sessions: &Sessions,
    record: &QuestRecord,
    prompt: Option<&ResumePrompt>,
    budget: &mut u64,
    max: u64,
) -> Result<(Before, String), Stop> {
    let _lock = lock(sessions, record)?;
    let before = latest_attempt(sessions, record.id, budget)?;
    let was_completed = before.attempt.result == Some(QuestOutcome::Completed);
    if prompt.is_none() && was_completed {
        return Err(Stop::Error(completed(record.id)));
    }
    let kept = sessions
        .quest_request(&record.id, max)
        .map_err(|error| Stop::Error(error.into()))?;
    Ok((before, kept))
}

/// The latest attempt the output of the quest `id` holds, and whether the quest waits for the
/// user, read under `budget`.
fn latest_attempt(sessions: &Sessions, id: QuestId, budget: &mut u64) -> Result<Before, Stop> {
    let mut before = Before::default();
    let whole = sessions
        .visit_quest_lines(&id, budget, |line: AttemptLine| {
            before.waiting.mark(line.mark());
            match line.r#type.as_str() {
                "quest" => before.attempt.start(line.attempt),
                "result" => before.attempt.end(line.outcome),
                _ => {}
            }
        })
        .map_err(|error| Stop::Error(error.into()))?;
    if !whole {
        return Err(Stop::Error(too_large(sessions, id)));
    }
    Ok(before)
}

/// Whether the request the quest `record` keeps, read under `max`, is still `kept`, the one
/// `prepared` added its message to, as no other resume's take-over rewrote it; true when it was
/// given none.
fn request_unchanged(
    sessions: &Sessions,
    record: &QuestRecord,
    prepared: &Prepared,
    kept: &str,
    max: u64,
) -> Result<bool, Stop> {
    if prepared.message.is_none() {
        return Ok(true);
    }
    let now = sessions
        .quest_request(&record.id, max)
        .map_err(|error| Stop::Error(error.into()))?;
    Ok(now == kept)
}

/// `request` with `text` added: after an empty line, or alone after an empty request.
fn amended(request: &str, text: &str) -> String {
    if request.is_empty() {
        text.to_owned()
    } else {
        format!("{request}\n\n{text}")
    }
}

/// Where the quest `record` got to, replayed from its output under `budget`, with `failed` saying
/// what the next attempt does with a member's step whose output failed the quest.
fn replay(
    sessions: &Sessions,
    record: &QuestRecord,
    quest: &Quest,
    failed: FailedStep,
    budget: &mut u64,
) -> Result<Progress, Stop> {
    let mut replay = Replay::new(quest);
    let whole = sessions
        .visit_quest_events(&record.id, budget, |kept| replay.visit(kept.event))
        .map_err(|error| Stop::Error(error.into()))?;
    if !whole {
        return Err(Stop::Error(too_large(sessions, record.id)));
    }
    replay.finish(failed).map_err(|ProgressError(reason)| {
        Stop::Error(
            SessionError::Invalid {
                path: sessions.quest_events_file(&record.id),
                problem: RecordProblem::NotJson(reason),
            }
            .into(),
        )
    })
}

/// `record_invalid` for the output of the quest `id`, which the resume's reads cannot hold.
fn too_large(sessions: &Sessions, id: QuestId) -> OpError {
    SessionError::Invalid {
        path: sessions.quest_events_file(&id),
        problem: RecordProblem::TooLarge {
            limit: MAX_KEPT_BYTES,
        },
    }
    .into()
}

/// Puts the sessions whose record carries the quest in `runs`, oldest first, and returns those a
/// resume can go on in, with the warnings about the records that cannot be used, which a quest
/// with `--rm` gives, since such a session may be one of its own that stays. When the records
/// cannot be listed at all, a quest with `--rm` is refused, since which sessions it would remove
/// cannot be known; one without resumes with only the attempt's own, and `None` for the sessions
/// it can go on in.
fn own_sessions(
    cx: &Context,
    record: &QuestRecord,
    runs: &mut Runs,
) -> Result<(Option<Reachable>, Vec<Issue>), Stop> {
    let listing = match list_sessions(cx) {
        Ok(listing) => listing,
        Err(error) if record.remove => return Err(Stop::Error(error)),
        Err(_) => return Ok((None, Vec::new())),
    };
    let mut own = quest_sessions(&listing.sessions, record.id);
    own.sort_by_key(|session| (session.created_at, session.id));
    runs.sessions = own.iter().map(|session| session.id).collect();
    let reachable = listing
        .sessions
        .iter()
        .filter(|session| session.state != SessionState::Unavailable)
        .filter_map(|session| made_for(session, record.id))
        .collect();
    let warnings = if record.remove {
        listing.warnings
    } else {
        Vec::new()
    };
    Ok((Some(reachable), warnings))
}

/// The sessions of the quest `id` among those `named`, each looked up once, that can be resumed,
/// for a resume whose listing of every session failed: at most one record for each step and
/// check of the quest, among those the listing reads. One whose record or state cannot be read is
/// not among them.
fn named_sessions(sessions: &Sessions, id: QuestId, named: &[StepSessions]) -> Reachable {
    let ids: BTreeSet<SessionId> = named
        .iter()
        .flat_map(|step| step.step.iter().chain(step.checks.iter().flatten()))
        .copied()
        .collect();
    ids.into_iter()
        .filter_map(|session| sessions.read(&session).ok().flatten())
        // The quest's own first, so the state of no other session is resolved.
        .filter_map(|record| Some((made_for(&record, id)?, record)))
        .filter(|(_, record)| {
            sessions
                .effective_state(record)
                .is_ok_and(|state| state != SessionState::Unavailable)
        })
        .map(|(made, _)| made)
        .collect()
}

/// The session `record` with the step it was created for and the step that step checks, when its
/// label names the quest `id`.
fn made_for(
    record: &SessionRecord,
    id: QuestId,
) -> Option<(SessionId, (AgentName, Option<AgentName>))> {
    let quest = record.guild.as_ref()?.quest.as_ref()?;
    (quest.id == id).then(|| (record.id, (quest.step.clone(), quest.check_of.clone())))
}

/// The sessions of a quest a resume can go on in, each with the step it was created for and the
/// step that step checks when it is a check, as its record's label names them; a session of
/// another quest, a session that cannot be resumed, and one whose record cannot be read are not
/// among them.
type Reachable = BTreeMap<SessionId, (AgentName, Option<AgentName>)>;

/// `position` with each session it resumes checked against `own`, and `earlier`, the sessions of
/// the earlier attempts, without those that `own` does not hold for the same step or check of
/// `quest`: a step whose session cannot be resumed starts over, with its checks, a step that
/// waits for an answer answers in a new session, and a check whose session cannot be resumed
/// starts in a new session.
fn reachable(
    quest: &Quest,
    own: &Reachable,
    mut position: Position,
    earlier: &mut [StepSessions],
) -> Position {
    let usable = |id: SessionId, step: &AgentName, check_of: Option<&AgentName>| {
        own.get(&id)
            .is_some_and(|(made_for, of)| made_for == step && of.as_ref() == check_of)
    };
    for (step, sessions) in quest.steps.iter().zip(&mut *earlier) {
        if sessions
            .step
            .is_some_and(|id| !usable(id, &step.name, None))
        {
            sessions.step = None;
        }
        for (check, session) in step.checks.iter().zip(&mut sessions.checks) {
            if session.is_some_and(|id| !usable(id, &check.name, Some(&step.name))) {
                *session = None;
            }
        }
    }
    let step_of = |index: usize| &quest.steps[index];
    match &mut position {
        Position::Continue {
            index,
            previous,
            session,
            ..
        }
        | Position::Checking {
            index,
            previous,
            session,
            ..
        }
        | Position::Told {
            index,
            previous,
            session,
            ..
        } if !usable(*session, &step_of(*index).name, None) => {
            // Its checks start over with it.
            if let Some(step) = earlier.get_mut(*index) {
                *step = StepSessions::default();
            }
            return Position::Fresh {
                index: *index,
                previous: previous.take(),
            };
        }
        Position::Waiting {
            index,
            session,
            checks,
            ..
        } => {
            let step = step_of(*index);
            if session.is_some_and(|id| !usable(id, &step.name, None)) {
                *session = None;
            }
            drop_unusable(step, checks, usable);
        }
        Position::Continue { index, checks, .. }
        | Position::Checking { index, checks, .. }
        | Position::Told { index, checks, .. } => {
            drop_unusable(step_of(*index), checks, usable);
        }
        Position::Fresh { .. } | Position::Complete { .. } => {}
    }
    position
}

/// Forgets each session of `checks`, those of `step`'s checks, that `usable` refuses for its
/// check, so the check starts in a new session.
fn drop_unusable(
    step: &Step,
    checks: &mut [CheckState],
    usable: impl Fn(SessionId, &AgentName, Option<&AgentName>) -> bool,
) {
    for (check, state) in step.checks.iter().zip(checks) {
        if state
            .session
            .is_some_and(|id| !usable(id, &check.name, Some(&step.name)))
        {
            state.session = None;
        }
    }
}

/// Refuses a resume run where the current directory does not find the guild file the quest
/// `record` was carried out from, in its directory or a directory below it, so the steps its
/// errors print, such as `pandra guild lock`, act on the quest's guild.
///
/// # Errors
///
/// `guild_not_found` naming the guild file's directory.
fn in_quest_guild(cx: &Context, record: &QuestRecord) -> Result<(), OpError> {
    let Some(dir) = guild_elsewhere(cx, record) else {
        return Ok(());
    };
    Err(OpError::new(
        ErrorCode::GuildNotFound,
        format!(
            "quest {} was carried out from the guild file {}; resume it in {} or a directory below it",
            record.id,
            Untrusted(&record.guild),
            Untrusted(&dir.display().to_string())
        ),
    )
    .with_details(json!({ "quest_id": record.id, "path": dir })))
}

/// The directory of the guild file the quest `record` was carried out from, when the current
/// directory does not find that guild file; `None` when it does, in that directory or a
/// directory below it, where a resume runs.
pub(crate) fn guild_elsewhere(cx: &Context, record: &QuestRecord) -> Option<PathBuf> {
    let dir = Path::new(&record.guild).parent().unwrap_or(Path::new(""));
    let found = Guild::locate(cx.current_dir(), cx.env_vars()).ok();
    (found.as_deref() != Some(dir)).then(|| dir.to_owned())
}

/// The guild file the quest `record` was carried out from, at the path the record names, with
/// every quest file it names.
///
/// # Errors
///
/// `guild_not_found` when no guild file is at that path, and the errors of an invalid guild file
/// or quest file.
pub(super) fn recorded_guild(record: &QuestRecord) -> Result<Guild, OpError> {
    let path = Path::new(&record.guild);
    let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return Err(GuildError::NotFound {
            searched: vec![path.to_owned()],
        }
        .into());
    };
    Ok(Guild::open(dir)?)
}

/// The quest `record` names in `guild`.
///
/// # Errors
///
/// `quest_changed` when the guild file no longer declares it.
pub(super) fn recorded_quest(guild: &Guild, record: &QuestRecord) -> Result<Quest, OpError> {
    guild.quest(record.name.as_str()).cloned().ok_or_else(|| {
        changed(
            record,
            &[format!(
                "the guild file {} no longer declares it",
                Untrusted(&record.guild)
            )],
        )
    })
}

/// Compares `quest` and what reading its schema files gave, `reads` when they could be read,
/// with the definition the quest `record` recorded when it started.
///
/// # Errors
///
/// `quest_changed` naming the quest file when it changed; each schema file the quest names that
/// changed, appeared, or is gone, by its path as the quest file writes it, after the quest's
/// directory once; and each one the record holds that the quest no longer names, by its path
/// relative to the quest's directory then.
pub(super) fn compare_definition(
    record: &QuestRecord,
    quest: &Quest,
    reads: Option<&BTreeMap<PathBuf, SchemaRead>>,
) -> Result<(), OpError> {
    let recorded = &record.definition;
    let mut changes = Vec::new();
    if quest.digest != recorded.table {
        let dir = Path::new(&record.guild).parent().unwrap_or(Path::new(""));
        changes.push(format!(
            "its quest file {} changed",
            Escaped(dir.join(quest.file()).display())
        ));
    }
    if let Some(reads) = reads {
        let mut schemas = Vec::new();
        for (path, read) in reads {
            let change = match (recorded.schemas.get(path.to_string_lossy().as_ref()), read) {
                (Some(was), SchemaRead::Bytes(now)) if was == now => continue,
                (Some(_), SchemaRead::Missing) => "is gone",
                (Some(_), SchemaRead::Bytes(_) | SchemaRead::Unreadable) => "changed",
                (None, _) => "appeared",
            };
            // Escaped but never cut, since a cut would drop the file's name at the end.
            schemas.push(format!(
                "the schema file {} {change}",
                Escaped(path.display())
            ));
        }
        // The directory once, so a long `path` is not repeated for each schema.
        if let Some(first) = schemas.first_mut() {
            *first = format!("in its directory {}, {first}", Escaped(&quest.path));
        }
        changes.extend(schemas);
        for path in recorded.schemas.keys() {
            if !reads.contains_key(Path::new(path)) {
                changes.push(format!(
                    "the quest no longer names the schema file {}",
                    Escaped(path)
                ));
            }
        }
    }
    if changes.is_empty() {
        Ok(())
    } else {
        Err(changed(record, &changes))
    }
}

/// `quest_changed` for the quest `record`, whose profile `name` the guild file no longer declares.
pub(super) fn profile_gone(record: &QuestRecord, name: &AgentName) -> OpError {
    changed(
        record,
        &[format!(
            "the guild file no longer declares its profile {name}"
        )],
    )
}

/// `quest_changed` for the quest `record`, with each of `changes`.
fn changed(record: &QuestRecord, changes: &[String]) -> OpError {
    OpError::new(
        ErrorCode::QuestChanged,
        format!(
            "quest {} changed since it started: {}",
            record.name,
            changes.join(", ")
        ),
    )
    .with_details(json!({ "quest_id": record.id }))
}

/// `request`, the request the quest `record` kept, with the message `prompt` gives added, and the
/// quest's workspace.
///
/// # Errors
///
/// `workspace_missing` when the workspace's directory is gone.
pub(super) fn recorded_request_and_workspace(
    cx: &Context,
    record: &QuestRecord,
    request: &str,
    prompt: Option<&ResumePrompt>,
    waiting: Option<&Asked>,
    problems: &mut Problems,
) -> Result<(String, Option<String>, Option<WorkspaceRecord>), OpError> {
    let max = cx.limits().message_bytes;
    let message = prompt.and_then(|prompt| read_message(record, prompt, problems));
    if prompt.is_none()
        && let Some(waiting) = waiting
    {
        let message = format!(
            "quest {} waits for the user to answer step {}; pass the answer with --prompt TEXT",
            record.id,
            Untrusted(&waiting.step)
        );
        let details = json!({ "quest_id": record.id, "step": waiting.step });
        problems.add(issue(IssueCode::PromptMissing, message, details), []);
    }
    let request = match &message {
        Some(text) => amended(request, text),
        None => request.to_owned(),
    };
    if request.len() > max {
        let message = format!(
            "the quest's request with the message would be larger than the {} allowed",
            exact_size(max)
        );
        let details = json!({ "quest_id": record.id, "max_bytes": max });
        problems.add(issue(IssueCode::PromptInputInvalid, message, details), []);
    }
    let path = Path::new(&record.workspace.path);
    if !fs::metadata(path).is_ok_and(|found| found.is_dir()) {
        return Err(OpError::new(
            ErrorCode::WorkspaceMissing,
            format!(
                "the workspace {} of quest {} no longer exists",
                Untrusted(&record.workspace.path),
                record.id
            ),
        )
        .with_details(json!({ "quest_id": record.id, "path": record.workspace.path })));
    }
    Ok((request, message, Some(record.workspace.clone())))
}

/// The message `prompt` gives the quest `record`, read as `pandra resume` reads its prompt and
/// kept as given; `None` after adding to `problems` why there is none, as for an empty text.
fn read_message(
    record: &QuestRecord,
    prompt: &ResumePrompt,
    problems: &mut Problems,
) -> Option<String> {
    let text = match read_prompt_choice(&prompt.clone().into(), None) {
        Ok(text) => text,
        Err(issue) => {
            problems.add(issue, []);
            return None;
        }
    };
    // Empty as `pandra resume` judges a prompt, and kept as given, as `quest run` keeps its
    // request.
    if compose_prompt(text.as_deref(), &[]).is_none() {
        let details = json!({ "quest_id": record.id });
        let text = "a resume with --prompt needs a message; the text is empty";
        problems.add(
            issue(IssueCode::PromptMissing, text.to_owned(), details),
            [],
        );
        return None;
    }
    text
}
