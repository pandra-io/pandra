//! What a session's VM may reach, and the approvals that widen it: `pandra policy`, and the calls
//! a run's task answers for it.
//!
//! An approval is kept in the policy beside the session's VM disk, which every session on the
//! disk shares. Only a holder of the home lock that guards the disk writes it: the run that uses
//! the disk, through its policy handler, or the command itself when no run does.

use std::path::Path;
use std::str::FromStr as _;

use pandra_config::{Configuration, KeyPath, PolicySettings, VmSettings};
use pandra_net::Destination;
use pandra_package::Untrusted;
use pandra_protocol::{
    ControlMethod, ErrorCode, Issue, IssueCode, NetworkPreset, PolicyDocument, PolicyRefused,
    RunId, SCHEMA_VERSION, SavedPolicy, SessionId, SessionSelector, SessionState,
};
use pandra_state::{
    DiskId, DiskPolicy, HomeLock, LockAttempt, Resource, SOCKET_FALLBACK_ROOT, SessionLock,
    SessionRecord, Sessions, VmStore,
};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::config::write::with_editor;
use crate::remedy::{pandra_command, pandra_command_elsewhere};
use crate::run::vm::network::{
    MAX_ADDED_DESTINATIONS, added_destinations, network_section, session_network_plan,
};
use crate::run::vm::start::VmRun;
use crate::run::{ControlClient, ControlError, Repeated, Run};
use crate::session::ancestry::is_nested;
use crate::session::{SessionChoice, owner_socket, select_session, session_label};
use crate::{Context, OpError, Remediation};

/// The policy calls a run's handler holds before the control server waits for room.
pub(crate) const POLICY_QUEUE: usize = 16;

/// The most destinations a session's VM disk keeps approved.
pub(crate) const MAX_APPROVED_HOSTS: usize = 1_000;

/// The most sessions on one VM disk whose locks an idle change of its policy holds together, each
/// a descriptor, well under the soft limit of 1,024 a process starts with.
pub(crate) const MAX_DISK_SESSIONS: usize = 256;

/// What a refusal past [`MAX_APPROVED_HOSTS`] offers instead.
const WIDER: &str = "allow a wildcard such as `*.example.com`, or a wider preset with `pandra policy network-preset`";

/// What a policy call asks of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PolicyChange {
    /// Nothing: report the policy in effect.
    Show,
    /// Allow these destinations for the session.
    AllowHosts(Vec<Destination>),
    /// Take these destinations back from what was approved for the session.
    RemoveHosts(Vec<Destination>),
    /// Set the network preset, which may only widen the one in effect.
    Network(NetworkPreset),
}

/// A policy call on its way to the run's task, with where its answer goes.
#[derive(Debug)]
pub(crate) struct PolicyCall {
    pub change: PolicyChange,
    pub answer: oneshot::Sender<Result<PolicyDocument, OpError>>,
}

/// Where the control server sends a run's policy calls: the run's task reads them one at a time,
/// so it alone changes the run.
pub(crate) type PolicyHandler = mpsc::Sender<PolicyCall>;

/// What `pandra policy allow host` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyAllowHost {
    /// The session, as `resume` names it.
    pub session: String,
    /// Each destination as `--allow-host` takes it.
    pub destinations: Vec<String>,
    /// Where the approval is kept.
    pub save: SavePolicy,
}

/// What `pandra policy remove host` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRemoveHost {
    /// The session, as `resume` names it.
    pub session: String,
    /// Each destination as `policy allow host` takes it.
    pub destinations: Vec<String>,
}

/// Where an approval is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavePolicy {
    /// For the session's VM disk only.
    SessionOnly,
    /// For the session's VM disk, and in `allow-hosts` of the agent's `policy` table (`--save`).
    Configuration,
}

/// What was approved for a session's VM disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Approvals {
    /// The approved destinations.
    pub hosts: Vec<Destination>,
    /// The preset `pandra policy network-preset` recorded.
    pub network: Option<NetworkPreset>,
}

/// The approvals of `disk`, each entry parsed.
///
/// # Errors
///
/// `record_invalid` for a policy that is not a record or an entry that is not a destination,
/// naming the file and the entry, and `io_error`.
pub(crate) fn read_approvals(cx: &Context, disk: &DiskId) -> Result<Approvals, OpError> {
    let store = vm_store(cx);
    let policy = store.read_policy(disk)?;
    let hosts = policy
        .allowed_hosts
        .iter()
        .map(|entry| {
            Destination::from_str(entry).map_err(|error| {
                OpError::new(
                    ErrorCode::RecordInvalid,
                    format!(
                        "{} approves {}, which is not a destination: {error}",
                        store.policy_path(disk).display(),
                        Untrusted(entry)
                    ),
                )
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(Approvals {
        hosts,
        network: policy.network,
    })
}

/// The approvals of the VM disk of `resumed`, the session a resume continues; none for a new
/// session, which has no disk yet.
///
/// # Errors
///
/// As for [`read_approvals`].
pub(crate) fn session_approvals(
    cx: &Context,
    resumed: Option<&SessionRecord>,
) -> Result<Approvals, OpError> {
    resumed
        .and_then(SessionRecord::vm_disk)
        .map_or_else(|| Ok(Approvals::default()), |disk| read_approvals(cx, disk))
}

/// The VM store of `cx`'s data directory.
fn vm_store(cx: &Context) -> VmStore {
    VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION)
}

/// Adds `destinations` to `policy`, keeping at most [`MAX_APPROVED_HOSTS`]; `session` names the
/// session in the refusal.
///
/// # Errors
///
/// `usage_error` when the policy would keep more; `policy` is then unchanged.
fn approve_in(
    policy: &mut DiskPolicy,
    destinations: &[Destination],
    session: &str,
) -> Result<(), OpError> {
    let new: std::collections::BTreeSet<String> = destinations
        .iter()
        .map(ToString::to_string)
        .filter(|shown| !policy.allowed_hosts.contains(shown))
        .collect();
    if policy.allowed_hosts.len() + new.len() > MAX_APPROVED_HOSTS {
        return Err(OpError::usage(format!(
            "session {session} keeps at most {MAX_APPROVED_HOSTS} approved destinations; {WIDER}"
        )));
    }
    policy.allowed_hosts.extend(new);
    Ok(())
}

/// Takes `destinations` back from `policy`; `session` names the session in the refusal.
///
/// # Errors
///
/// `usage_error` naming each of `destinations` that `policy` does not approve, such as one a
/// preset, the configuration, or a flag allows; `policy` is then unchanged.
fn revoke_in(
    policy: &mut DiskPolicy,
    destinations: &[Destination],
    session: &str,
) -> Result<(), OpError> {
    let shown: Vec<String> = destinations.iter().map(ToString::to_string).collect();
    let missing: Vec<String> = shown
        .iter()
        .filter(|shown| !policy.allowed_hosts.contains(*shown))
        .map(|shown| Untrusted(shown).to_string())
        .collect();
    if !missing.is_empty() {
        return Err(OpError::usage(format!(
            "session {session} has no approval of {}; only a destination approved for the session can be removed",
            missing.join(", ")
        )));
    }
    for shown in &shown {
        policy.allowed_hosts.remove(shown);
    }
    Ok(())
}

/// Answers `call` on the run's task, which holds `run`: a call whose caller is gone, and one that
/// arrives while the run holds no VM with a network, are dropped, which the caller reads as a run
/// that ended.
pub(crate) fn answer_policy_call(cx: &Context, run: &Run, call: PolicyCall) {
    if call.answer.is_closed() {
        return;
    }
    let Some(vm) = run.vm().cloned() else {
        return;
    };
    let Some(answer) = apply_policy_change(cx, run, &vm, &call.change) else {
        return;
    };
    let _ = call.answer.send(answer);
}

/// Carries `change` out for `run`, whose VM is `vm`: the disk's policy is written first, then the
/// rules change, so an approval that was answered is never lost and a failed write changes
/// nothing. `None` when the VM has no network, or no longer has it.
fn apply_policy_change(
    cx: &Context,
    run: &Run,
    vm: &VmRun,
    change: &PolicyChange,
) -> Option<Result<PolicyDocument, OpError>> {
    let (rules, egress) = vm.network()?;
    // A run with a VM has an active session, and every session of the run uses its disk.
    let active = run.record().active_session?;
    let record = run.session(&active);
    let label = session_label(record);
    let applied = (|| {
        let disk = || {
            record.vm_disk().ok_or_else(|| {
                OpError::new(
                    ErrorCode::IoError,
                    format!("session {active} has no VM disk"),
                )
            })
        };
        match change {
            PolicyChange::Show => {}
            PolicyChange::AllowHosts(destinations) => {
                change_disk(cx, disk()?, |policy| {
                    approve_in(policy, destinations, &label)
                })?;
                egress.approve(&rules, destinations);
            }
            PolicyChange::RemoveHosts(destinations) => {
                change_disk(cx, disk()?, |policy| {
                    revoke_in(policy, destinations, &label)
                })?;
                egress.revoke(&rules, destinations);
            }
            PolicyChange::Network(preset) => {
                // Checked before anything is written: a refused or unplannable preset changes
                // nothing.
                let plan = egress.widened(*preset, &label)?;
                change_disk(cx, disk()?, |policy| {
                    policy.network = Some(*preset);
                    Ok(())
                })?;
                egress.set_preset(&rules, plan);
            }
        }
        Ok(PolicyDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            session_id: active,
            run_id: Some(*run.id()),
            network: Some(egress.section()),
            destinations_beyond_limit: 0,
            refused: PolicyRefused {
                destinations: egress.refused_destinations(),
                refused_beyond_limit: egress.refused_beyond_limit(),
            },
            saved: None,
            warnings: Vec::new(),
        })
    })();
    Some(applied)
}

/// Changes the policy of `disk` with `change`: one read and one write, by a holder of the home
/// lock that guards the disk.
///
/// # Errors
///
/// `change`'s, and the store's for the policy; nothing is written after an error.
fn change_disk(
    cx: &Context,
    disk: &DiskId,
    change: impl FnOnce(&mut DiskPolicy) -> Result<(), OpError>,
) -> Result<(), OpError> {
    let store = vm_store(cx);
    let mut policy = store.read_policy(disk)?;
    change(&mut policy)?;
    store.write_policy(disk, &policy)?;
    Ok(())
}

/// The `usage_error` of a preset narrower than `current`, the one the run of `session` is
/// running with.
pub(crate) fn narrowing(session: &str, current: NetworkPreset) -> OpError {
    OpError::usage(format!(
        "session {session} is running with network {current}; while it runs the preset can only be widened (strict, minimal, balanced, open)"
    ))
}

/// Where a session's policy is changed or read.
enum PolicyTarget {
    /// A run uses the session's VM disk, through the owner at `socket`.
    Running {
        named: SessionRecord,
        run: RunId,
        socket: std::path::PathBuf,
    },
    /// No run does; `sharing` are the other sessions on the disk.
    Idle {
        named: SessionRecord,
        disk: DiskId,
        sharing: Vec<SessionId>,
    },
}

/// The run that uses the VM disk of the session `session` names, or the disk when none does:
/// the first of the named session and those that share its home that is active with an owner.
///
/// # Errors
///
/// The errors of selecting the session; `usage_error` for a session on the host backend;
/// `path_invalid` for a run record whose socket is not where owners put theirs.
fn target(cx: &Context, session: &str, fallback_root: &Path) -> Result<PolicyTarget, OpError> {
    let named = select_session(
        cx,
        &SessionChoice::Named(session.to_owned()),
        Repeated::NONE,
    )?;
    let Some(disk) = named.vm_disk().cloned() else {
        return Err(OpError::usage(format!(
            "session {} runs on the host backend and has no policy",
            session_label(&named)
        )));
    };
    let sessions = cx.sessions()?;
    let running = |record: &SessionRecord| -> Result<Option<RunId>, OpError> {
        let active = sessions.effective_state(record)? == SessionState::Active;
        Ok(record.owner.filter(|_| active))
    };
    // The named session first, so a running one needs no listing of the others.
    let mut run = running(&named)?;
    let mut sharing = Vec::new();
    if run.is_none() {
        for record in sessions.sharing(&named, Resource::Home)? {
            if record.home_id() != named.home_id() {
                continue;
            }
            run = running(&record)?;
            if run.is_some() {
                break;
            }
            sharing.push(record.id);
        }
    }
    match run {
        Some(run) => {
            let socket = owner_socket(&sessions, &run, fallback_root)?;
            Ok(PolicyTarget::Running { named, run, socket })
        }
        None => Ok(PolicyTarget::Idle {
            named,
            disk,
            sharing,
        }),
    }
}

/// Refuses a change of a session's policy in a nested invocation: only the user approves a
/// destination. `words` are the command's arguments as given, which the step repeats.
///
/// # Errors
///
/// `nested_refused` in a nested invocation.
fn refuse_nested_change(cx: &Context, words: &[String]) -> Result<(), OpError> {
    if is_nested(cx) {
        return Err(OpError::new(
            ErrorCode::NestedRefused,
            "a nested run cannot change a session's policy",
        )
        .with_remediation(Remediation {
            // The user's shell may not set the variable that chose this command's file.
            command: pandra_command_elsewhere(cx, words.iter().cloned()),
            needs_user: true,
            description: "Ask the user to run it".to_owned(),
        }));
    }
    Ok(())
}

/// The `session_busy` error of a run whose VM is still starting, with the step that runs the
/// command, `words`, again.
fn still_starting(cx: &Context, named: &SessionRecord, words: &[String]) -> OpError {
    OpError::new(
        ErrorCode::SessionBusy,
        format!(
            "the VM of session {} is still starting",
            session_label(named)
        ),
    )
    .with_remediation(Remediation {
        command: pandra_command(cx, words.iter().cloned()),
        needs_user: false,
        description: "Run it again in a moment".to_owned(),
    })
}

/// The `session_busy` error of a disk that a run took while the command looked, twice.
fn disk_in_use(named: &SessionRecord) -> OpError {
    OpError::new(
        ErrorCode::SessionBusy,
        format!("the VM disk of session {} is in use", session_label(named)),
    )
}

/// What a command asks of a session's policy.
enum Asked<'a> {
    Show,
    AllowHosts(&'a [Destination]),
    RemoveHosts(&'a [Destination]),
    Network(NetworkPreset),
}

/// What the owner of the run that uses a session's disk answered.
enum Owner {
    /// The policy after the request.
    Answered(Box<PolicyDocument>),
    /// Nothing yet: the run's VM is still starting.
    Starting,
    /// Nothing: the preset asked for is narrower than this one, which the run is running with.
    Narrower(NetworkPreset),
}

/// Carries `asked` out for the session `session` names, through the run that uses its disk or,
/// when none does, itself; `words` are the command as given, for its steps.
async fn change(
    cx: &Context,
    session: &str,
    asked: &Asked<'_>,
    words: &[String],
    fallback_root: &Path,
) -> Result<(PolicyDocument, SessionRecord), OpError> {
    let mut first = true;
    loop {
        let may_retry = std::mem::replace(&mut first, false);
        match target(cx, session, fallback_root)? {
            PolicyTarget::Running { named, run, socket } => {
                match ask_owner(&socket, &run, asked).await {
                    Ok(Owner::Answered(mut document)) => {
                        document.session_id = named.id;
                        return Ok((*document, named));
                    }
                    Ok(Owner::Starting) => return Err(still_starting(cx, &named, words)),
                    Ok(Owner::Narrower(current)) => {
                        return Err(narrowing(&session_label(&named), current).with_remediation(
                            Remediation {
                                command: pandra_command(cx, words.iter().cloned()),
                                needs_user: false,
                                description: "Run it again when the session is not running"
                                    .to_owned(),
                            },
                        ));
                    }
                    // The run ended meanwhile.
                    Err(ControlError::RunNotFound | ControlError::Unreachable { .. })
                        if may_retry => {}
                    Err(error) => return Err(error.into()),
                }
            }
            PolicyTarget::Idle {
                named,
                disk,
                sharing,
            } => {
                if let Some(document) = idle(cx, (&named, &disk, &sharing), asked).await? {
                    return Ok((document, named));
                }
                // A run took the disk since the look: it is asked from the start once.
                if !may_retry {
                    return Err(disk_in_use(&named));
                }
            }
        }
    }
}

/// Asks the owner at `socket` for `asked` of `run`. A preset is checked against the one in
/// effect first, so a narrower one is refused here with its step; the owner checks again.
async fn ask_owner(socket: &Path, run: &RunId, asked: &Asked<'_>) -> Result<Owner, ControlError> {
    let mut client = ControlClient::connect(socket).await?;
    if !client.serves(ControlMethod::Policy) {
        return Ok(Owner::Starting);
    }
    let document = match asked {
        Asked::Show => client.policy(run).await?,
        Asked::AllowHosts(destinations) => {
            let shown: Vec<String> = destinations.iter().map(ToString::to_string).collect();
            client.allow_hosts(run, &shown).await?
        }
        Asked::RemoveHosts(destinations) => {
            let shown: Vec<String> = destinations.iter().map(ToString::to_string).collect();
            client.remove_hosts(run, &shown).await?
        }
        Asked::Network(preset) => {
            let current = client
                .policy(run)
                .await?
                .network
                .map(|network| network.preset);
            if let Some(current) = current.filter(|current| preset < current) {
                return Ok(Owner::Narrower(current));
            }
            client.set_network(run, *preset).await?
        }
    };
    Ok(Owner::Answered(Box::new(document)))
}

/// Carries `asked` out for the idle session `named` on `disk`; `None` when a run holds the home
/// lock that guards the disk.
async fn idle(
    cx: &Context,
    (named, disk, sharing): (&SessionRecord, &DiskId, &[SessionId]),
    asked: &Asked<'_>,
) -> Result<Option<PolicyDocument>, OpError> {
    let home_lock = || hold_disk(cx, named, sharing);
    let network = match asked {
        // What a resume would start with, from the resume's own preflight.
        Asked::Show => Some(network_section(
            &session_network_plan(cx, named, None).await?,
        )),
        Asked::AllowHosts(destinations) => {
            let Some(_lock) = home_lock()? else {
                return Ok(None);
            };
            change_disk(cx, disk, |policy| {
                approve_in(policy, destinations, &session_label(named))
            })?;
            None
        }
        Asked::RemoveHosts(destinations) => {
            let Some(_lock) = home_lock()? else {
                return Ok(None);
            };
            change_disk(cx, disk, |policy| {
                revoke_in(policy, destinations, &session_label(named))
            })?;
            None
        }
        // Planned before the lock: a resume that tries the lock meanwhile would be refused.
        Asked::Network(preset) => {
            let plan = session_network_plan(cx, named, Some(*preset)).await?;
            let Some(_lock) = home_lock()? else {
                return Ok(None);
            };
            change_disk(cx, disk, |policy| {
                policy.network = Some(*preset);
                Ok(())
            })?;
            Some(network_section(&plan))
        }
    };
    Ok(Some(PolicyDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        session_id: named.id,
        run_id: None,
        network,
        destinations_beyond_limit: 0,
        refused: PolicyRefused::default(),
        saved: None,
        warnings: Vec::new(),
    }))
}

/// What keeps every run off the disk of `named` while the command writes its policy: the lock of
/// each session on the disk, which a resume holds from before its preflight reads the policy, and
/// the home lock that guards the disk; `None` when a process holds one of them.
///
/// # Errors
///
/// `usage_error` for a disk of more than [`MAX_DISK_SESSIONS`] sessions, checked before any lock
/// is taken; `session_not_found` when the named session was removed since it was selected; and
/// `io_error` when a lock cannot be tried.
fn hold_disk(
    cx: &Context,
    named: &SessionRecord,
    sharing: &[SessionId],
) -> Result<Option<(Vec<SessionLock>, HomeLock)>, OpError> {
    // Each session's lock is a descriptor held until the write ends.
    let count = sharing.len() + 1;
    if count > MAX_DISK_SESSIONS {
        return Err(OpError::usage(format!(
            "session {} shares its VM disk with {} other sessions, and a change of the disk's policy takes at most {MAX_DISK_SESSIONS} together; remove sessions with `pandra session remove`",
            session_label(named),
            sharing.len()
        )));
    }
    let sessions = Sessions::open(cx.dirs())?;
    let mut held = Vec::with_capacity(count);
    for id in std::iter::once(&named.id).chain(sharing) {
        match sessions.try_lock_session(id)? {
            LockAttempt::Acquired(lock) => held.push(lock),
            LockAttempt::Busy => return Ok(None),
            // A change for a session that is gone would approve what nobody asked to keep.
            LockAttempt::Gone if *id == named.id => {
                return Err(OpError::new(
                    ErrorCode::SessionNotFound,
                    format!("session {} was removed", named.id),
                ));
            }
            LockAttempt::Gone => {}
        }
    }
    Ok(sessions
        .try_lock_home(named.home_id())?
        .map(|home| (held, home)))
}

/// Shows what the VM of the session `session` names may reach and what its run refused; for a
/// session that is not running, what a resume would start with.
///
/// # Errors
///
/// `usage_error` for an argument that is no session selector or a session on the host backend;
/// the errors of selecting the session; `session_busy` while its VM is still starting; for a
/// running session the owner's errors, and for an idle one the errors of the resume's preflight.
pub async fn policy_ls(cx: &Context, session: &str) -> Result<PolicyDocument, OpError> {
    policy_ls_in(cx, session, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// [`policy_ls`] with owners' fallback socket directory under `fallback_root`, as
/// [`RunOwner::start_in`](crate::RunOwner::start_in) puts it for tests.
///
/// # Errors
///
/// As for [`policy_ls`].
pub async fn policy_ls_in(
    cx: &Context,
    session: &str,
    fallback_root: &Path,
) -> Result<PolicyDocument, OpError> {
    SessionSelector::parse(session)?;
    let words = ["policy", "list", session].map(str::to_owned);
    let (document, _) = change(cx, session, &Asked::Show, &words, fallback_root).await?;
    Ok(document)
}

/// Allows the destinations of `request` for the VM disk of its session: at once in the run that
/// uses the disk, if any, and for every later run on it.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` for an argument that is no session
/// selector, a destination that does not parse, a session on the host backend, or one destination
/// more than the disk keeps; `session_busy` while the session's VM is still starting, or when a
/// run took its disk twice while the command looked; the owner's errors; and `record_invalid` and
/// `io_error` for the disk's policy.
pub async fn policy_allow_host(
    cx: &Context,
    request: PolicyAllowHost,
) -> Result<PolicyDocument, OpError> {
    policy_allow_host_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// [`policy_allow_host`] with owners' fallback socket directory under `fallback_root`.
///
/// # Errors
///
/// As for [`policy_allow_host`].
pub async fn policy_allow_host_in(
    cx: &Context,
    request: PolicyAllowHost,
    fallback_root: &Path,
) -> Result<PolicyDocument, OpError> {
    let flag = (request.save == SavePolicy::Configuration).then(|| "--save".to_owned());
    let words: Vec<String> = ["policy", "allow", "host", &request.session]
        .into_iter()
        .map(str::to_owned)
        .chain(request.destinations.iter().cloned())
        .chain(flag)
        .collect();
    // The arguments first, so the step of the nested refusal works as printed.
    SessionSelector::parse(&request.session)?;
    let destinations = parse_destinations(&request.destinations)?;
    if request.save == SavePolicy::Configuration {
        // Before the change, so `--no-config` allows nothing, and before the nested refusal,
        // whose step would save into another file.
        cx.require_config_file()?;
    }
    refuse_nested_change(cx, &words)?;
    let (mut document, named) = change(
        cx,
        &request.session,
        &Asked::AllowHosts(&destinations),
        &words,
        fallback_root,
    )
    .await?;
    if request.save == SavePolicy::Configuration {
        let saved = save(cx, &named, &destinations).await;
        document.saved = Some(saved.map_err(|error| not_saved(&error, &destinations))?);
    }
    Ok(document)
}

/// Takes the destinations of `request` back from what was approved for the VM disk of its
/// session: at once in the run that uses the disk, if any, for new lookups and connections, and
/// for every later run on it.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` for an argument that is no session
/// selector, a destination that does not parse, a session on the host backend, or a destination
/// the disk does not approve; otherwise as for [`policy_allow_host`].
pub async fn policy_remove_host(
    cx: &Context,
    request: PolicyRemoveHost,
) -> Result<PolicyDocument, OpError> {
    policy_remove_host_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// [`policy_remove_host`] with owners' fallback socket directory under `fallback_root`.
///
/// # Errors
///
/// As for [`policy_remove_host`].
pub async fn policy_remove_host_in(
    cx: &Context,
    request: PolicyRemoveHost,
    fallback_root: &Path,
) -> Result<PolicyDocument, OpError> {
    let words: Vec<String> = ["policy", "remove", "host", &request.session]
        .into_iter()
        .map(str::to_owned)
        .chain(request.destinations.iter().cloned())
        .collect();
    SessionSelector::parse(&request.session)?;
    let destinations = parse_destinations(&request.destinations)?;
    refuse_nested_change(cx, &words)?;
    let asked = Asked::RemoveHosts(&destinations);
    let (document, _) = change(cx, &request.session, &asked, &words, fallback_root).await?;
    Ok(document)
}

/// Adds `destinations` to `allow-hosts` of the `policy` table of `named`'s agent, keeping the
/// file's text, unless every run of the agent would then add more destinations than it takes.
///
/// # Errors
///
/// `configuration_invalid` past [`MAX_ADDED_DESTINATIONS`], with the issue at the agent's key;
/// the errors of [`with_editor`]. The file is unchanged after an error.
async fn save(
    cx: &Context,
    named: &SessionRecord,
    destinations: &[Destination],
) -> Result<SavedPolicy, OpError> {
    let identity = named.agent.identity.to_string();
    let table = KeyPath::new(["agents", identity.as_str(), "policy"]);
    let key = KeyPath::new(["agents", identity.as_str(), "policy", "allow-hosts"]);
    let ((), saved) = with_editor(cx, &[], |editor| {
        // The list compares destinations, so `example.com` already lists `example.com:443`.
        let listed: std::collections::HashSet<Destination> = editor
            .validate()
            .ok()
            .and_then(|config| {
                let agent = config.agents.get(&identity)?;
                Some(
                    agent
                        .value
                        .policy
                        .allow_hosts
                        .iter()
                        .map(|host| host.value.clone())
                        .collect(),
                )
            })
            .unwrap_or_default();
        let shown: Vec<String> = destinations
            .iter()
            .filter(|destination| !listed.contains(destination))
            .map(ToString::to_string)
            .collect();
        editor.append_strings(&key, &shown)?;
        // A file the edit broke is refused by the writer itself.
        let Ok(config) = editor.validate() else {
            return Ok(());
        };
        let added = added_by_agent(&config, &identity);
        if added > MAX_ADDED_DESTINATIONS {
            return Err(too_many_saved(&table, &key, added));
        }
        Ok(())
    })
    .await?;
    Ok(SavedPolicy {
        file: saved.path.to_string_lossy().into_owned(),
        table: table.to_string(),
    })
}

/// The `configuration_invalid` error of a save after which a run of the agent of `table` would
/// add `added` destinations, past what it takes.
fn too_many_saved(table: &KeyPath, key: &KeyPath, added: usize) -> OpError {
    OpError::new(
        ErrorCode::ConfigurationInvalid,
        format!(
            "[policy], [{table}], and the hosts of the agent's tokens would add {added} destinations together, and a run takes at most {MAX_ADDED_DESTINATIONS}"
        ),
    )
    .with_issue(Issue {
        code: IssueCode::ValueInvalid,
        message: format!("{key} would bring the destinations a run adds to {added}"),
        details: Some(json!({
            "key": key.to_string(),
            "count": added,
            "bound": MAX_ADDED_DESTINATIONS,
        })),
    })
}

/// The destinations a run of the agent `identity` adds under `config`, counted as its preflight
/// counts them.
fn added_by_agent(config: &Configuration, identity: &str) -> usize {
    let agent = config.agents.get(identity).map(|agent| &agent.value);
    let policy =
        PolicySettings::merged(&config.policy, agent.map(|agent| (identity, &agent.policy)));
    let vm = VmSettings::merged(&config.vm, agent.map(|agent| (identity, &agent.vm)));
    added_destinations(&policy, &vm, 0)
}

/// `error`, a save that failed after `destinations` were allowed, said so: the message starts
/// with what was done, and the details list each destination allowed.
fn not_saved(error: &OpError, destinations: &[Destination]) -> OpError {
    let object = error.to_error_object();
    let allowed: Vec<String> = destinations.iter().map(ToString::to_string).collect();
    OpError::new(
        object.code,
        format!("allowed for the session, but not saved: {}", object.message),
    )
    .with_issues(object.issues)
    .with_details(json!({ "allowed": allowed }))
}

/// What `pandra policy network-preset` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyNetworkRequest {
    /// The session, as `resume` names it.
    pub session: String,
    /// The preset, which a running session may only widen.
    pub preset: NetworkPreset,
}

/// Sets the network preset of the VM disk of `request`'s session: at once in the run that uses
/// the disk, if any, which may only widen it, and for every later run on the disk.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` for an argument that is no session
/// selector, a session on the host backend, or a preset narrower than a running session's, with
/// the step that runs the command again; the error of a preset whose network cannot be planned;
/// `session_busy` as for [`policy_allow_host`]; the owner's errors; and `record_invalid` and
/// `io_error` for the disk's policy.
pub async fn policy_network(
    cx: &Context,
    request: PolicyNetworkRequest,
) -> Result<PolicyDocument, OpError> {
    policy_network_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// [`policy_network`] with owners' fallback socket directory under `fallback_root`.
///
/// # Errors
///
/// As for [`policy_network`].
pub async fn policy_network_in(
    cx: &Context,
    request: PolicyNetworkRequest,
    fallback_root: &Path,
) -> Result<PolicyDocument, OpError> {
    let words = [
        "policy",
        "network-preset",
        &request.session,
        request.preset.as_str(),
    ]
    .map(str::to_owned);
    SessionSelector::parse(&request.session)?;
    refuse_nested_change(cx, &words)?;
    let asked = Asked::Network(request.preset);
    let (document, _) = change(cx, &request.session, &asked, &words, fallback_root).await?;
    Ok(document)
}

/// Each of `destinations` parsed as `--allow-host` parses it, each once in the order given.
///
/// # Errors
///
/// `usage_error` with the first that does not parse, and for more than [`MAX_APPROVED_HOSTS`]
/// distinct destinations.
pub(crate) fn parse_destinations(destinations: &[String]) -> Result<Vec<Destination>, OpError> {
    let mut parsed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for text in destinations {
        let destination = Destination::from_str(text).map_err(|error| {
            OpError::usage(format!("invalid destination {}: {error}", Untrusted(text)))
        })?;
        // Each once, and never more than a disk keeps, so a repeated one adds no work.
        if seen.insert(destination.clone()) {
            if parsed.len() == MAX_APPROVED_HOSTS {
                return Err(OpError::usage(format!(
                    "a session keeps at most {MAX_APPROVED_HOSTS} approved destinations; {WIDER}"
                )));
            }
            parsed.push(destination);
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests;
