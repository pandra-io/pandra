//! The approval a run checks before it starts: which subject approves the agent, the question
//! that can approve it, and the blocker and detail the checks and the dry run report.

use pandra_package::Digest;
use pandra_protocol::{ApprovalDetail, Backend, ErrorCode, Event, Identity, SessionId};
use pandra_state::{AgentRef, ApprovalSubject, Coverage, PackageApproval, Store};

use super::plan::PreflightMode;
use super::preflight::Agent;
use crate::approval::question::{approval_message, approval_view, changes_text};
use crate::approval::{
    ApprovalBlocker, ConfiguredPolicy, SkillNamespaces, SummaryShown, approval_detail,
    approval_facts, approval_notice, approval_of, approval_summary, approve, coverage_of,
    not_applicable, skill_md_of, subject_for,
};
use crate::prompt::{Answer, ConfirmDefault, Question};
use crate::resolve::{fetched_package, pinned_of, resolve_in, session_only_digest};
use crate::session::ancestry::is_nested;
use crate::{Confirmations, Context, Interaction, OpError, ResolvedAgent};

/// The approval of `agent` the checks report, after the question that can give it in a run;
/// `written` is how the summary names the agent, `backend` where the run runs it and `policy`
/// whether a policy is configured, which the summary says, and `recorded` a resumed session's
/// choice.
///
/// # Errors
///
/// The errors of [`ask_approval`] and of reading the names and the approval record.
pub(crate) async fn settle_approval(
    cx: &Context,
    agent: &Agent,
    recorded: Option<PackageApproval>,
    (written, backend, policy): (&str, Backend, ConfiguredPolicy),
    mode: PreflightMode,
) -> Result<(Option<ApprovalBlocker>, ApprovalDetail, PackageApproval), OpError> {
    let subject = approval_subject(cx, agent, recorded)?;
    if mode == PreflightMode::Run {
        Box::pin(ask_approval(
            cx,
            (written, backend, policy),
            agent,
            subject.as_ref(),
        ))
        .await?;
    }
    let (blocker, detail) = approval(cx, agent, subject.as_ref())?;
    // What the new session records, decided here and not again when it is created.
    Ok((blocker, detail, package_approval_of(subject.as_ref())))
}

/// The approval a session records for an agent that `subject` approves.
pub(crate) fn package_approval_of(subject: Option<&ApprovalSubject>) -> PackageApproval {
    match subject {
        None => PackageApproval::NotNeeded,
        Some(ApprovalSubject::Digest(_)) => PackageApproval::Digest,
        Some(ApprovalSubject::Source(_)) => PackageApproval::FromIdentity,
    }
}

/// What approves `agent`: nothing for a build, the digest of a package file, and for a stored
/// package what its identity needs; a resumed session's `recorded` choice wins over what its
/// local name stands for now.
///
/// A resumed remote package keeps the approval of the source it was created from while that
/// approval covers it. Otherwise it needs what `agent trust` approves for the reference the
/// resume prints, [`resumed_reference`], so the printed steps work as given.
///
/// # Errors
///
/// The errors of reading the store, the approval record, and resolving that reference.
fn approval_subject(
    cx: &Context,
    agent: &Agent,
    recorded: Option<PackageApproval>,
) -> Result<Option<ApprovalSubject>, OpError> {
    Ok(match (agent, recorded) {
        (Agent::Built(..), _) | (Agent::Stored(..), Some(PackageApproval::NotNeeded)) => None,
        (Agent::File { digest, .. }, _) => Some(ApprovalSubject::Digest(*digest)),
        (Agent::Stored(stored, _), Some(PackageApproval::Digest)) => {
            Some(ApprovalSubject::Digest(*stored.package.digest()))
        }
        (Agent::Stored(stored, _), None) => subject_for(stored, &cx.store()?.names()?),
        (Agent::Stored(stored, package), Some(PackageApproval::FromIdentity)) => {
            let source = subject_for(stored, &cx.store()?.names()?);
            let digest = *stored.package.digest();
            if let Some(subject) = &source
                && approval_of(
                    cx,
                    subject,
                    package.manifest(),
                    package.tree(),
                    |skill| skill_md_of(package, skill),
                    &digest,
                )?
                .is_none()
            {
                return Ok(source);
            }
            trusted_subject(cx, &stored.reference)?.or(source)
        }
    })
}

/// The subject `agent trust reference` approves: a package only sessions keep by its digest,
/// otherwise what the reference resolves to.
fn trusted_subject(cx: &Context, reference: &str) -> Result<Option<ApprovalSubject>, OpError> {
    if let Some((digest, _)) = session_only_digest(cx, reference)? {
        return Ok(Some(ApprovalSubject::Digest(digest)));
    }
    Ok(match resolve_in(cx, reference, None)? {
        ResolvedAgent::Stored(agent) => subject_for(&agent, &cx.store()?.names()?),
        _ => None,
    })
}

/// The references a frontend opens to fix what blocks a resume, as the resume reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumedAgent {
    /// The reference the resume's `pandra agent trust` step names: for a package from a store,
    /// the session's identity pinned to its package, or the package's digest; for a package file,
    /// the digest it is approved by; for a project, its directory.
    pub approve: String,
    /// The agent whose settings the resume reads, as `config show --agent` takes it: the pinned
    /// reference for a package from a store, the name for a local name loaded from a package
    /// file, and the directory for a project; `None` for a package file's own session, which
    /// `config show --agent` does not open, so only the blockers' steps fix it.
    pub configure: Option<String>,
}

/// The [`ResumedAgent`] of `session`.
///
/// # Errors
///
/// `session_not_found` for a session that is gone, and the errors of reading its record and the
/// store.
pub fn resumed_agent(cx: &Context, session: &SessionId) -> Result<ResumedAgent, OpError> {
    let record = cx.sessions()?.read(session)?.ok_or_else(|| {
        OpError::new(
            ErrorCode::SessionNotFound,
            format!("session {session} was removed"),
        )
    })?;
    let identity = record.agent.identity.to_string();
    Ok(match record.agent.approval {
        PackageApproval::NotNeeded => ResumedAgent {
            approve: identity.clone(),
            configure: Some(identity),
        },
        PackageApproval::Digest => ResumedAgent {
            approve: resumed_reference(cx, &record.agent)?,
            // A package file's own session, whose identity is the file's path; a local name
            // loaded from a file is a stored agent whose settings its name keys.
            configure: match &record.agent.identity {
                Identity::LocalPath(_) => None,
                _ => Some(identity),
            },
        },
        PackageApproval::FromIdentity => {
            let pinned = resumed_reference(cx, &record.agent)?;
            ResumedAgent {
                approve: pinned.clone(),
                configure: Some(pinned),
            }
        }
    })
}

/// The reference a resumed session of a remote package prints in its steps: the package pinned
/// under the identity the session was created from while that identity holds it, else under the
/// first identity that holds it now, else its digest, which only sessions keep.
///
/// # Errors
///
/// The errors of reading the store.
pub(super) fn resumed_reference(cx: &Context, agent: &AgentRef) -> Result<String, OpError> {
    let digest = agent.package_digest;
    if agent.approval != PackageApproval::FromIdentity {
        return Ok(digest.to_string());
    }
    Ok(held_reference(&cx.store()?, &digest, &agent.identity)?
        .unwrap_or_else(|| digest.to_string()))
}

/// The package `digest` pinned under `preferred` while that identity holds it, else under the
/// first identity that holds it now, so the reference runs exactly that package; `None` when
/// no identity holds it and only sessions keep it.
///
/// # Errors
///
/// The errors of reading the store.
pub(super) fn held_reference(
    store: &Store,
    digest: &Digest,
    preferred: &Identity,
) -> Result<Option<String>, OpError> {
    let holders = store.identities(digest)?;
    let holder = holders
        .iter()
        .find(|holder| *holder == preferred)
        .or_else(|| holders.first());
    holder
        .map(|holder| pinned_of(store, holder, digest))
        .transpose()
}

/// Whether `agent` needs approval under `subject` before it runs, and the approval a dry run
/// shows.
///
/// # Errors
///
/// The errors of reading the approval record.
fn approval(
    cx: &Context,
    agent: &Agent,
    subject: Option<&ApprovalSubject>,
) -> Result<(Option<ApprovalBlocker>, ApprovalDetail), OpError> {
    let Some(subject) = subject else {
        return Ok((None, not_applicable()));
    };
    let (package, digest) = (agent.package(), agent.digest());
    let blocker = approval_of(
        cx,
        subject,
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(package, skill),
        &digest,
    )?;
    let detail = approval_detail(cx, Some(subject), package, &digest)?;
    Ok((blocker, detail))
}

/// Before the checks, the question that can approve `agent` under `subject`, showing what
/// changed and the summary: a terminal asks once (a nested invocation's context is never on
/// one), and `--yes` approves, then shows one notice: what changed, the approval, and the
/// summary. A nested `--yes` shows and records nothing. Without a terminal, nothing is approved and the checks report it.
/// `written` is the reference as given, which the summary shows.
///
/// # Errors
///
/// `interrupted` with `nothing was approved` when the answer is no or the question is
/// cancelled, and the errors of asking, reading, and writing the approval.
async fn ask_approval(
    cx: &Context,
    (written, backend, policy): (&str, Backend, ConfiguredPolicy),
    agent: &Agent,
    subject: Option<&ApprovalSubject>,
) -> Result<(), OpError> {
    let Some(subject) = subject else {
        return Ok(());
    };
    let (package, digest) = (agent.package(), agent.digest());
    let facts = approval_facts(
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(package, skill),
        &digest,
    );
    let (coverage, _) = coverage_of(cx, subject, &facts)?;
    let changes = match coverage {
        Coverage::Approved | Coverage::Covered => return Ok(()),
        Coverage::NeedsApproval { changes } => changes,
        Coverage::NotApproved => Vec::new(),
    };
    let assume_yes = cx.confirmations() == Confirmations::AssumeYes;
    // A nested `--yes` approves nothing and shows nothing: the preflight reports the package as
    // not approved, with the step the user runs outside the agent, as its dry run does.
    if assume_yes && is_nested(cx) {
        return Ok(());
    }
    if !assume_yes && cx.interaction() != Interaction::Terminal {
        return Ok(());
    }
    let registry_names = match subject {
        ApprovalSubject::Source(identity) => {
            fetched_package(&cx.store()?, identity, &digest)?.map(|f| f.registry_names)
        }
        ApprovalSubject::Digest(_) => None,
    };
    let summary = approval_summary(package, &digest, written, registry_names.as_ref());
    if assume_yes {
        // What `--yes` let in is shown once it is recorded, in the block `agent trust` prints,
        // after what changed since the approval, so a run's log says so.
        let pinned = agent.pinned_reference(written);
        let record = approve(cx, subject.clone(), &facts, &pinned).await?;
        let text = changes_text(&changes, &SkillNamespaces::from_summary(&summary));
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.extend(approval_notice(
            cx,
            &record,
            &summary,
            (&pinned, backend, policy),
            SummaryShown::InNotice,
        ));
        cx.emit(Event::Notice(lines));
        return Ok(());
    }
    // What is approved is named in rows above the summary, so that the question stays short.
    let view = approval_view(
        changes,
        (subject, written),
        &digest,
        summary,
        (backend, policy),
    );
    let mut message = approval_message(&view);
    message.push_str("\nApprove this agent?");
    let answer = cx.prompter().ask(&Question::Confirm {
        message,
        default: ConfirmDefault::No,
    })?;
    // A no to a question the run needs ends it as an interruption, before anything is created.
    if answer != Answer::Yes {
        return Err(OpError::new(ErrorCode::Interrupted, "nothing was approved"));
    }
    // Recorded now and kept whatever the run does next, so the user hears of it at once.
    let pinned = agent.pinned_reference(written);
    let record = approve(cx, subject.clone(), &facts, &pinned).await?;
    cx.emit(Event::Notice(approval_notice(
        cx,
        &record,
        &view.summary,
        (&pinned, backend, policy),
        SummaryShown::ByQuestion,
    )));
    Ok(())
}
