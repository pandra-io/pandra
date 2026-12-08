//! The approval question as a frontend asks it: the text a run shows above `Approve this agent?`,
//! and the reference that approves exactly the package that text describes.

use std::fmt::Write as _;

use pandra_package::Digest;
use pandra_protocol::{ApprovalChange, ApprovalSummary, Backend, TrustDocument};
use pandra_state::{ApprovalSubject, Coverage};

use super::{
    Approvable, ConfiguredPolicy, LATER_REVISION_NOTE, SkillNamespaces, approvable, approval_facts,
    approval_summary, change_entry, configured_backend, configured_policy, coverage_of,
    rows_and_summary, skill_md_of, subject_rows, trust,
};
use crate::{Coloring, Context, OpError};

/// The approval question of an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalQuestion {
    /// The reference as given.
    pub reference: String,
    /// The reference pinned to the package the message describes, as a run's step pins it: a
    /// stored agent's identity pinned to its digest, or a package file's path.
    pub pinned: String,
    /// The digest of the package the message describes, which [`approve_shown`] approves and no
    /// other.
    pub digest: Digest,
    /// Whether the package needs approval before it runs.
    pub needed: bool,
    /// The text a run shows above `Approve this agent?`, escaped: what changed since the
    /// approval, the package's rows and summary, and the note on later revisions.
    pub message: String,
    /// What the message says, as values a frontend draws on its own.
    pub view: ApprovalView,
}

/// What an approval question shows, from which its message is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalView {
    /// What changed since the approval; empty for a package never approved.
    pub changes: Vec<ApprovalChange>,
    /// What the `Source:` row shows: a source's identity, or the reference that named a package
    /// approved by its digest. Not escaped.
    pub source: String,
    /// The digest of the package shown, which the `Digest:` row shows.
    pub digest: Digest,
    /// The package's summary, which [`summary_parts`](super::text::summary_parts) shows.
    pub summary: ApprovalSummary,
    /// Where a run without `--backend` runs the agent.
    pub backend: Backend,
    /// Whether the configuration sets a network policy for the agent.
    pub policy: ConfiguredPolicy,
    /// Whether a yes also covers later revisions of the source, which the note after the summary
    /// says.
    pub later_revisions: bool,
}

/// The approval question of the stored agent, package file, or digest `reference` names, read
/// from the store without fetching.
///
/// # Errors
///
/// The errors of `agent trust`'s resolution, and of reading the approval record.
pub async fn approval_question(
    cx: &Context,
    reference: String,
) -> Result<ApprovalQuestion, OpError> {
    let Approvable {
        subject,
        package,
        digest,
        source,
        registry_names,
    } = approvable(cx, &reference).await?;
    let facts = approval_facts(
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(&package, skill),
        &digest,
    );
    let (coverage, _) = coverage_of(cx, &subject, &facts)?;
    let (needed, changes) = match coverage {
        Coverage::Approved | Coverage::Covered => (false, Vec::new()),
        Coverage::NeedsApproval { changes } => (true, changes),
        Coverage::NotApproved => (true, Vec::new()),
    };
    let summary = approval_summary(&package, &digest, &reference, registry_names.as_ref());
    // Where a run without `--backend` runs the agent, as `agent trust` reads it for its notice.
    let identity = subject.text();
    let backend = configured_backend(cx, &identity, None);
    let policy = configured_policy(cx, &identity);
    let view = approval_view(
        changes,
        (&subject, &reference),
        &digest,
        summary,
        (backend, policy),
    );
    Ok(ApprovalQuestion {
        message: approval_message(&view),
        view,
        reference,
        pinned: source,
        needed,
        digest,
    })
}

/// Approves the package `question` describes, as `agent_trust` of its pinned reference does,
/// refused when that reference names another package now, such as a package file replaced since
/// the question was asked.
///
/// # Errors
///
/// As `agent_trust`, and `digest_mismatch` when the package changed.
pub async fn approve_shown(
    cx: &Context,
    question: &ApprovalQuestion,
) -> Result<TrustDocument, OpError> {
    trust(cx, &question.pinned, Some(&question.digest)).await
}

/// What changed since the approval, one entry each, followed by an empty line; empty without
/// changes.
pub(crate) fn changes_text(changes: &[ApprovalChange], namespaces: &SkillNamespaces) -> String {
    let mut text = String::new();
    for change in changes {
        for line in change_entry(change, namespaces, 2, Coloring::Off) {
            let _ = writeln!(text, "{line}");
        }
    }
    if !changes.is_empty() {
        text.push('\n');
    }
    text
}

/// What the approval question of `subject` shows: the `Source:` row is the subject's identity
/// for a source and `source` for a package approved by its digest, and only a source's approval
/// covers later revisions.
pub(crate) fn approval_view(
    changes: Vec<ApprovalChange>,
    (subject, source): (&ApprovalSubject, &str),
    digest: &Digest,
    summary: ApprovalSummary,
    (backend, policy): (Backend, ConfiguredPolicy),
) -> ApprovalView {
    let (source, later_revisions) = match subject {
        ApprovalSubject::Source(identity) => (identity.to_string(), true),
        ApprovalSubject::Digest(_) => (source.to_owned(), false),
    };
    ApprovalView {
        changes,
        source,
        digest: *digest,
        summary,
        backend,
        policy,
        later_revisions,
    }
}

/// The text above `Approve this agent?`: [`changes_text`], the rows naming what is approved
/// above the summary, which ends with where the agent runs and what the host does with a policy,
/// and for a source the note on what its approval covers.
pub(crate) fn approval_message(view: &ApprovalView) -> String {
    let mut message = changes_text(&view.changes, &SkillNamespaces::from_summary(&view.summary));
    message.push_str(&rows_and_summary(
        &subject_rows(&view.source, &view.digest),
        &view.summary,
        view.backend,
        view.policy,
    ));
    if view.later_revisions {
        message.push('\n');
        message.push_str(LATER_REVISION_NOTE);
    }
    message
}
