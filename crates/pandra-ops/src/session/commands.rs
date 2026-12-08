//! The session commands: `ps`, `session inspect`, and `session remove`.
//!
//! Each reads records the way listing does (with the derived state, and unusable records reported
//! as warnings) and shows them as the documents of the JSON output.

use std::collections::BTreeMap;

use pandra_package::{Digest, Provenance};
use pandra_protocol::{
    AncestryDetail, ChildDetail, CommandLine, EffectiveDetail, ErrorCode, Identity, IdentityDetail,
    IdentityKind, Issue, IssueCode, LineageDetail, LineageRelation, Outcome, QuestId,
    RemovalDetail, RemovedSession, RunDetail, RunId, SCHEMA_VERSION, SessionBackendDetail,
    SessionDetail, SessionId, SessionInspectDocument, SessionListDocument, SessionRemoveDocument,
    SessionSelector, SessionState, SessionSummary, SessionWorkspaceKind, WorktreeDetail,
};
use pandra_state::{
    EffectiveConfig, Environments, Force, LineageKind, RunRecord, SessionRecord, SessionRun,
    Sessions, Store, VmStore, WorkspaceKind,
};
use serde_json::json;

use super::ancestry::{calling_session, run_session};
use super::list::{SessionListing, find_session, list_sessions};
use super::remove::{RemoveRefusal, Removed, remove_session};
use super::select::ps_step;
use crate::guild::sweep_quests;
use crate::unreadable::{Reached, read_package};
use crate::{Context, OpError, Remediation};

/// Which sessions `ps` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListScope {
    /// The sessions a run owns: `creating` and `active`.
    Active,
    /// Every session.
    All,
}

impl ListScope {
    /// Whether the scope lists a session in `state`.
    pub(crate) fn includes(self, state: SessionState) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(state, SessionState::Creating | SessionState::Active),
        }
    }
}

/// What `ps` is asked for.
#[derive(Debug, Clone, Copy)]
pub struct ListRequest {
    /// Which sessions to list.
    pub all: ListScope,
}

/// What `session inspect` is asked for.
#[derive(Debug, Clone)]
pub struct InspectSessionsRequest {
    /// The sessions, each a session ID, a name, or a unique ID prefix, in the order to show them;
    /// none means the session that the run the command was started in has active now.
    pub sessions: Vec<String>,
    /// The run whose session to show, instead of `sessions`.
    pub run: Option<RunId>,
}

/// What `session remove` is asked for.
#[derive(Debug, Clone)]
pub struct RemoveSessionsRequest {
    /// The sessions, each an ID, a name, or an ID prefix, in the order to remove them.
    pub sessions: Vec<String>,
    /// Whether to stop the runs that own the sessions and skip workspace protection.
    pub force: Force,
}

/// Lists the sessions, the most recently active first.
///
/// # Errors
///
/// The errors of [`list_sessions`], and `record_invalid` or `io_error` when a run record cannot
/// be read.
pub async fn session_ls(
    cx: &Context,
    request: ListRequest,
) -> Result<SessionListDocument, OpError> {
    let listing = list_sessions(cx)?;
    let mut summaries = Vec::new();
    // No record was listed without a data directory, so nothing reads the store then.
    let Some(sessions) = super::list::read_only_sessions(cx)? else {
        return Ok(SessionListDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            sessions: summaries,
            warnings: listing.warnings,
        });
    };
    for record in &listing.sessions {
        if !request.all.includes(record.state) {
            continue;
        }
        summaries.push(summarize(&sessions, record)?);
    }
    Ok(SessionListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        sessions: summaries,
        warnings: listing.warnings,
    })
}

/// The sessions whose ancestry names `parent` as the session that started them, newest first:
/// derived from their records, so nothing is stored twice.
fn children(parent: &SessionId, listed: &[SessionRecord]) -> Vec<ChildDetail> {
    let mut children: Vec<ChildDetail> = listed
        .iter()
        .filter_map(|record| {
            let ancestry = record.ancestry.as_ref()?;
            (ancestry.parent_session.as_ref() == Some(parent)).then(|| ChildDetail {
                session_id: record.id,
                name: record.name.clone(),
                agent: record.agent.identity.to_string(),
                state: record.state,
                parent_run: ancestry.parent_run,
                created_at: record.created_at,
            })
        })
        .collect();
    children.sort_by_key(|child| std::cmp::Reverse((child.created_at, child.session_id)));
    children
}

/// Shows every recorded fact of the named sessions, in the order given, with their packages'
/// provenance; with a run named, of that run's active session; with neither, of the calling
/// run's active session.
///
/// # Errors
///
/// `usage_error` for an argument that is no session selector, or for none outside a run;
/// `session_not_found` or `session_ambiguous` when arguments name no session or several (all of
/// them are listed in the message and the issues), or when the named or calling run has no usable
/// record, no session yet, or a session that was removed; `store_corrupt` or `io_error` when a stored package cannot be read; and the
/// errors of [`list_sessions`].
pub async fn session_inspect(
    cx: &Context,
    request: InspectSessionsRequest,
) -> Result<SessionInspectDocument, OpError> {
    // Inside a run, no session means the one the run works on now.
    let arguments = if let Some(run) = &request.run {
        vec![run_session(&cx.sessions()?, run)?.to_string()]
    } else if request.sessions.is_empty() {
        vec![calling_session(cx)?.to_string()]
    } else {
        request.sessions
    };
    let selectors = parse_selectors(&arguments)?;
    let listing = list_sessions(cx)?;
    let mut records = Vec::new();
    let mut failures = Vec::new();
    for (argument, selector) in arguments.iter().zip(&selectors) {
        match find_session(&listing, selector) {
            Ok(record) => records.push(record),
            Err(error) => failures.push(Failure::of_error(argument, &error)),
        }
    }
    if !failures.is_empty() {
        // The run's record names a session that was removed since, which the user never named.
        return Err(match &request.run {
            Some(run) => OpError::new(
                ErrorCode::SessionNotFound,
                format!("session {} of run {run} was removed", arguments[0]),
            )
            .with_remediation(ps_step()),
            None => unresolved(failures),
        });
    }
    let sessions = Sessions::open(cx.dirs())?;
    let environments = Environments::open(cx.dirs())?;
    let store = Store::read_only(cx.dirs());
    let details = records
        .into_iter()
        .map(|record| {
            let provenance = provenance_of(cx, &store, &record.agent.package_digest)?;
            let mut detail = detail(
                &sessions,
                &environments,
                record,
                &listing.sessions,
                provenance,
            )?;
            if let Some(disk) = record.vm_disk() {
                let policy =
                    VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION).read_policy(disk)?;
                detail.backend.approved_hosts = policy.allowed_hosts.into_iter().collect();
                detail.backend.recorded_network = policy.network;
            }
            Ok(detail)
        })
        .collect::<Result<_, OpError>>()?;
    Ok(SessionInspectDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        sessions: details,
        warnings: listing.warnings,
    })
}

/// Removes the named sessions: every argument is handled, and the ones that stay are reported
/// together.
///
/// # Errors
///
/// `usage_error` for an argument that is no session selector, before anything is removed. When
/// some session stays, the code of the first failure (`session_not_found`, `session_busy`,
/// `workspace_protected`, or `removal_incomplete` for a removal that stopped part way), with one
/// issue for each session that stays, saying why, and `details.removed` with the sessions that
/// were removed. The code never tells a caller to try again unless trying again helps.
pub async fn session_rm(
    cx: &Context,
    request: RemoveSessionsRequest,
) -> Result<SessionRemoveDocument, OpError> {
    let selectors = parse_selectors(&request.sessions)?;
    let mut listing: Option<SessionListing> = None;
    let mut removed = Vec::new();
    let mut warnings = Vec::new();
    let mut failures = Vec::new();
    let mut quests = BTreeMap::new();
    // For each quest's workspace, the last removed session that worked in it.
    let mut last_in = BTreeMap::new();
    for (argument, selector) in request.sessions.iter().zip(selectors) {
        cx.cancel().check()?;
        let id = match lookup(cx, &mut listing, argument, &selector)? {
            Ok(id) => id,
            Err(failure) => {
                failures.push(failure);
                continue;
            }
        };
        match remove_session(cx, &id, request.force).await {
            Ok(done) => {
                swept_with(&mut quests, &done);
                removed.push(RemovedSession {
                    session_id: done.session_id,
                    name: done.name,
                    workspace_removed: done.workspace_removed,
                });
                warnings.extend(done.warnings);
                if let Some(quest) = done.workspace_quest {
                    last_in.insert(quest, removed.len() - 1);
                }
            }
            Err(refusal) => {
                // A forced removal that stopped part way warns of what it left, as one that
                // finished would.
                if let RemoveRefusal::Unreadable(error) = &refusal {
                    warnings.extend(error.to_error_object().issues);
                }
                failures.push(Failure::of_refusal(argument, refusal));
            }
        }
    }
    let swept = sweep_quests(cx, &quests).await;
    warnings.extend(swept.warnings);
    // The sweep took a quest's workspace with the last of these sessions that worked in it.
    for quest in swept.workspaces_removed {
        if let Some(&at) = last_in.get(&quest) {
            removed[at].workspace_removed = true;
        }
    }
    if failures.is_empty() {
        return Ok(SessionRemoveDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            removed,
            warnings,
        });
    }
    let forced: Vec<String> = failures
        .iter()
        .filter(|failure| failure.force_removes)
        .map(|failure| failure.session.clone())
        .collect();
    let error = not_done("removed", failures, warnings, json!({ "removed": removed }));
    if forced.is_empty() {
        return Err(error);
    }
    Err(error.with_remediation(Remediation {
        command: CommandLine::new(
            ["pandra", "session", "remove", "--force"]
                .into_iter()
                .map(str::to_owned)
                .chain(forced),
        ),
        needs_user: true,
        description: "remove the sessions anyway".to_owned(),
    }))
}

/// The ID of the session that `selector`, the argument `argument`, names: a full ID as it is, and
/// anything else found in the listing, which is made the first time it is needed. The outer error
/// ends the command; the inner one is the argument's failure.
pub(super) fn lookup(
    cx: &Context,
    listing: &mut Option<SessionListing>,
    argument: &str,
    selector: &SessionSelector,
) -> Result<Result<SessionId, Failure>, OpError> {
    // A full ID needs no listing.
    if let SessionSelector::Id(id) = selector {
        return Ok(Ok(*id));
    }
    let listing = match listing {
        Some(listing) => listing,
        none => none.insert(list_sessions(cx)?),
    };
    Ok(find_session(listing, selector)
        .map(|record| record.id)
        .map_err(|error| Failure::of_error(argument, &error)))
}

/// The error of a command that did not do what `verb` says to the sessions of `failures`, of
/// which there is one at least: the first failure's code, one issue for each failure, then
/// `warnings`, and `details`.
pub(super) fn not_done(
    verb: &str,
    failures: Vec<Failure>,
    warnings: Vec<Issue>,
    details: serde_json::Value,
) -> OpError {
    // One failure says why inline; several are named, each reason once as its issue, and a
    // failure with no issue keeps its reason after its name.
    let left: Vec<String> = failures
        .iter()
        .map(|failure| {
            if failure.issue.is_some() && failures.len() > 1 {
                failure.session.clone()
            } else {
                format!("{}: {}", failure.session, failure.message)
            }
        })
        .collect();
    OpError::new(
        failures[0].code,
        format!("{} not {verb}: {}", plural(failures.len()), left.join(", ")),
    )
    .with_issues(failures.into_iter().filter_map(|failure| failure.issue))
    .with_issues(warnings)
    .with_details(details)
}

/// Reads every argument as a session selector, so a wrong one is found before anything happens.
pub(super) fn parse_selectors(arguments: &[String]) -> Result<Vec<SessionSelector>, OpError> {
    arguments
        .iter()
        .map(|argument| SessionSelector::parse(argument).map_err(OpError::from))
        .collect()
}

/// A session a command did not act on, and why.
pub(super) struct Failure {
    /// The argument that named it, or its full ID.
    session: String,
    /// The error code of the reason, which the command's error takes from its first failure.
    code: ErrorCode,
    /// What went wrong, for the message.
    message: String,
    /// The issue for it, when there is an issue code for the reason.
    issue: Option<Issue>,
    /// Whether `--force` removes it: a run owns it, its workspace may hold work, or its record is of
    /// an older form.
    force_removes: bool,
}

impl Failure {
    /// The failure of an argument that selects no one session, or whose removal failed with
    /// `error`. Its issue keeps the session names the error suggests.
    pub(super) fn of_error(argument: &str, error: &OpError) -> Self {
        let code = match error.code() {
            ErrorCode::SessionNotFound => Some(IssueCode::SessionNotFound),
            ErrorCode::SessionAmbiguous => Some(IssueCode::SessionAmbiguous),
            ErrorCode::RecordInvalid => Some(IssueCode::RecordInvalid),
            _ => None,
        };
        let mut details = json!({ "session": argument });
        if let Some(closest) = error.details().and_then(|details| details.get("closest")) {
            details["closest"] = closest.clone();
        }
        Self::new(argument, error.code(), code, error.to_string(), details)
    }

    /// The failure of a refused removal of the argument `argument`.
    pub(super) fn of_refusal(argument: &str, refusal: RemoveRefusal) -> Self {
        let details = json!({ "session": argument });
        match refusal {
            RemoveRefusal::Busy { run } => {
                let owned = run.is_some();
                let message = match run {
                    Some(run) => format!("a run owns it ({run}); `--force` stops the run first"),
                    None => {
                        "another process uses it; `--force` is for sessions a run owns".to_owned()
                    }
                };
                Self {
                    force_removes: owned,
                    ..Self::new(
                        argument,
                        ErrorCode::SessionBusy,
                        Some(IssueCode::SessionBusy),
                        message,
                        json!({ "session": argument, "run": run }),
                    )
                }
            }
            RemoveRefusal::Protected { reasons } => Self {
                force_removes: true,
                ..Self::new(
                    argument,
                    ErrorCode::WorkspaceProtected,
                    Some(IssueCode::WorkspaceProtected),
                    format!("its workspace may hold work: {}", reasons.join("; ")),
                    json!({ "session": argument, "reasons": reasons }),
                )
            },
            RemoveRefusal::NotFound => Self::new(
                argument,
                ErrorCode::SessionNotFound,
                Some(IssueCode::SessionNotFound),
                "no such session".to_owned(),
                details,
            ),
            RemoveRefusal::Failed(error) => Self::of_error(argument, &error),
            RemoveRefusal::Unreadable(error) => Self {
                force_removes: true,
                ..Self::of_error(argument, &error)
            },
        }
    }

    fn new(
        session: &str,
        code: ErrorCode,
        issue_code: Option<IssueCode>,
        message: String,
        details: serde_json::Value,
    ) -> Self {
        let issue = issue_code.map(|code| Issue {
            code,
            message: format!("{session}: {message}"),
            details: Some(details),
        });
        Self {
            session: session.to_owned(),
            code,
            message,
            issue,
            force_removes: false,
        }
    }
}

/// The error for arguments that name no one session each, with the first failure's code.
fn unresolved(mut failures: Vec<Failure>) -> OpError {
    let code = failures[0].code;
    let issues: Vec<Issue> = failures
        .iter_mut()
        .filter_map(|failure| failure.issue.take())
        .collect();
    let shown: Vec<String> = failures
        .iter()
        .map(|failure| format!("{}: {}", failure.session, failure.message))
        .collect();
    OpError::new(code, shown.join("; ")).with_issues(issues)
}

/// "1 session was" or "3 sessions were".
fn plural(count: usize) -> String {
    if count == 1 {
        "1 session was".to_owned()
    } else {
        format!("{count} sessions were")
    }
}

/// The session of `record` as `ps` lists it, with how its last run ended read from that run's
/// record.
///
/// # Errors
///
/// `record_invalid` or `io_error` when the run record cannot be read.
pub(crate) fn summarize(
    sessions: &Sessions,
    record: &SessionRecord,
) -> Result<SessionSummary, OpError> {
    Ok(SessionSummary {
        session_id: record.id,
        name: record.name.clone(),
        agent: record.agent.identity.to_string(),
        package_digest: record.agent.package_digest,
        harness: record.harness,
        state: record.state,
        last_run_outcome: last_run_outcome(sessions, record)?,
        workspace: record.workspace.path.clone(),
        created_at: record.created_at,
        updated_at: record.updated_at,
    })
}

/// How the last run of `record` ended; `None` while it runs or when the session has no run. A run
/// that left no end behind while its session is no longer owned was interrupted.
fn last_run_outcome(
    sessions: &Sessions,
    record: &SessionRecord,
) -> Result<Option<Outcome>, OpError> {
    let Some(last) = record.runs.last() else {
        return Ok(None);
    };
    let owned = matches!(record.state, SessionState::Creating | SessionState::Active);
    Ok(sessions.read_run(&last.run_id)?.and_then(|run| {
        let interrupted = !owned && run.ended_at.is_none();
        run.outcome.or(interrupted.then_some(Outcome::Interrupted))
    }))
}

/// The build provenance of the stored package `digest`, read checked against its digest, as
/// `agent inspect` reads a package, since an agent can write the store and the provenance names
/// where its instructions come from; `None` when the store no longer has the package.
fn provenance_of(
    cx: &Context,
    store: &Store,
    digest: &Digest,
) -> Result<Option<Provenance>, OpError> {
    let Some(stored) = store.package(digest)? else {
        return Ok(None);
    };
    let package = read_package(cx, &stored, Reached::Digest)?;
    Ok(package.manifest().provenance.clone())
}

/// Every fact of the session of `record`, with the facts of the run records it names and its
/// package's `provenance`.
fn detail(
    sessions: &Sessions,
    environments: &Environments,
    record: &SessionRecord,
    listed: &[SessionRecord],
    provenance: Option<Provenance>,
) -> Result<SessionDetail, OpError> {
    let owned = owned_run(record);
    let runs = record
        .runs
        .iter()
        .map(|session_run| run_detail(sessions, &record.id, session_run, owned))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    Ok(SessionDetail {
        session_id: record.id,
        name: record.name.clone(),
        agent: record.agent.identity.to_string(),
        package_digest: record.agent.package_digest,
        provenance,
        guild: record.guild.clone(),
        harness: record.harness,
        state: record.state,
        last_run_outcome: last_run_outcome(sessions, record)?,
        workspace: record.workspace.path.clone(),
        created_at: record.created_at,
        updated_at: record.updated_at,
        identity: IdentityDetail {
            kind: match &record.agent.identity {
                Identity::LocalName(_) => IdentityKind::LocalName,
                Identity::LocalPath(_) => IdentityKind::LocalPath,
                Identity::Oci(_) => IdentityKind::Oci,
                Identity::Git(_) => IdentityKind::Git,
            },
            key: record.agent.identity.to_string(),
        },
        target: record.target.clone(),
        instructions_mode: record.instructions_mode,
        preload: record.preload.clone(),
        harness_home: environments
            .home_dir(record.home_id())
            .to_string_lossy()
            .into_owned(),
        environment: record.environment.clone(),
        native_conversation_id: record
            .conversation
            .as_ref()
            .map(|conversation| conversation.id.clone()),
        workspace_kind: match record.workspace.kind {
            WorkspaceKind::Generated => SessionWorkspaceKind::Generated,
            WorkspaceKind::External => SessionWorkspaceKind::External,
            WorkspaceKind::Worktree(_) => SessionWorkspaceKind::Worktree,
        },
        worktree: match &record.workspace.kind {
            WorkspaceKind::Worktree(worktree) => Some(WorktreeDetail {
                repository: worktree.common_dir.clone(),
                branch: worktree.branch.clone(),
                start_commit: worktree.start_commit.clone(),
            }),
            _ => None,
        },
        lineage: record.lineage.map(|lineage| LineageDetail {
            kind: match lineage.kind {
                LineageKind::Successor => LineageRelation::Successor,
                LineageKind::Fork => LineageRelation::Fork,
            },
            session: lineage.session,
        }),
        ancestry: record.ancestry.map(|ancestry| AncestryDetail {
            parent_run: ancestry.parent_run,
            parent_session: ancestry.parent_session,
            root_run: ancestry.root_run,
        }),
        children: children(&record.id, listed),
        removal: record.removal.map(|removal| RemovalDetail {
            started_at: removal.started_at,
            force: removal.force == Force::Yes,
        }),
        runs,
        backend: SessionBackendDetail {
            kind: record.backend(),
            disk: record.vm.as_ref().map(|vm| vm.disk.to_string()),
            image: record.vm.as_ref().map(|vm| vm.image.clone()),
            image_digest: record.vm.as_ref().map(|vm| vm.image_digest),
            approved_hosts: Vec::new(),
            recorded_network: None,
        },
    })
}

/// The run of `record` that holds the session, if any: only the last run can still be working,
/// and only while the session, in the state a reader shows, is owned.
pub(super) fn owned_run(record: &SessionRecord) -> Option<&RunId> {
    matches!(record.state, SessionState::Creating | SessionState::Active)
        .then(|| record.runs.last())
        .flatten()
        .map(|last| &last.run_id)
}

/// The record of the run `session_run` names as `session inspect` and the log show it; `None`
/// when its record is gone. `owned` is the run that holds the session, if any: a run that left
/// no end behind and that no owner holds was interrupted, as `ps` reads it.
///
/// # Errors
///
/// `record_invalid` or `io_error` when the run record cannot be read.
pub(super) fn shown_run(
    sessions: &Sessions,
    session_run: &SessionRun,
    owned: Option<&RunId>,
) -> Result<Option<RunRecord>, OpError> {
    let Some(mut run) = sessions.read_run(&session_run.run_id)? else {
        return Ok(None);
    };
    if run.ended_at.is_none() && owned != Some(&run.id) {
        run.outcome = Some(Outcome::Interrupted);
        run.exit_code = None;
    }
    Ok(Some(run))
}

/// The facts of the run `session_run` names, with the skills of `session`'s conversation; `None`
/// when its record is gone. `owned` is the run that holds the session, if any.
fn run_detail(
    sessions: &Sessions,
    session: &SessionId,
    session_run: &SessionRun,
    owned: Option<&RunId>,
) -> Result<Option<RunDetail>, OpError> {
    let Some(run) = shown_run(sessions, session_run, owned)? else {
        return Ok(None);
    };
    let skills = run.skills_of(session).cloned();
    Ok(Some(RunDetail {
        run_id: run.id,
        guild: run.guild,
        mode: run.interaction,
        started_at: run.started_at,
        ended_at: run.ended_at,
        outcome: run.outcome,
        exit_code: run.exit_code,
        usage: run.usage,
        depth: run.ancestry.depth,
        pandra_skill: run.pandra_skill,
        effective: effective(&run.effective),
        mcp_servers: run.effective.mcp_configurations.clone(),
        runtime_mcp_servers: run.runtime_mcp_servers,
        added: run.added,
        skills,
        vm: run.vm.map(|vm| *vm),
    }))
}

/// The recorded configuration of a run.
fn effective(config: &EffectiveConfig) -> EffectiveDetail {
    EffectiveDetail {
        harness: config.harness,
        harness_path: config.harness_path.clone(),
        harness_version: config.harness_version.clone(),
        permission_mode: config.permission_mode,
        model: config.model.clone(),
        effort: config.effort.clone(),
        provider: config.provider.clone(),
        harness_args: config.harness_args,
        output_schema_sha256: config.output_schema_sha256.clone(),
        environment: config.environment.clone(),
        generation: config.generation.clone(),
    }
}

/// Adds to `quests` the quests that the removed session `done` recorded or worked in, each to be
/// swept with force when a removal of one of their sessions was forced.
pub(super) fn swept_with(quests: &mut BTreeMap<QuestId, Force>, done: &Removed) {
    for quest in done.quest_id.into_iter().chain(done.workspace_quest) {
        let force = quests.entry(quest).or_insert(Force::No);
        if done.force == Force::Yes {
            *force = Force::Yes;
        }
    }
}
