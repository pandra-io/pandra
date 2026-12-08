//! `pandra guild trust`: shows what the pinned package of every remote member contains, and
//! approves those that need approval after one question.

use std::collections::BTreeMap;

use pandra_package::{Package, ServerName};
use pandra_project::{LockedBase, Member};
use pandra_protocol::{
    Backend, CommandLine, ErrorCode, Event, GuildDocument, GuildMemberOutcome, MemberOutcome,
    RegistryNameState, SCHEMA_VERSION,
};
use pandra_state::{ApprovalFacts, ApprovalSubject, Coverage};
use serde_json::json;

use super::{
    Pins, charge_member, guild_command, guild_path, local_outcome, not_in_store, open_guild,
    pin_reference, selected, stored_pin,
};
use crate::approval::{
    ConfiguredPolicy, LATER_REVISIONS_NOTE, SkillNamespaces, approval_facts, approval_summary,
    approve, change_entry, configured_backend, configured_policy, coverage_of, skill_md_of,
    summary_fields, summary_text,
};
use crate::config::nested::invocation;
use crate::session::confirm_removal;
use crate::unreadable::{Reached, read_package};
use crate::{Coloring, Context, Invocation, OpError, Remediation, fields_text, reference_rows};

/// What `guild trust` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildTrustRequest {
    /// The members to approve; every member when empty.
    pub names: Vec<String>,
}

/// A remote member's pinned package, read from the store, and whether it needs approval.
pub(super) struct Pinned<'g> {
    member: &'g Member,
    reference: String,
    subject: ApprovalSubject,
    facts: ApprovalFacts,
    package: Package,
    /// The state of each MCP server's registry name, as the fetch recorded it.
    registry_names: BTreeMap<ServerName, RegistryNameState>,
    coverage: Coverage,
    /// Where the configuration runs the member, and whether it sets a policy, which its summary
    /// says.
    backend: Backend,
    policy: ConfiguredPolicy,
}

impl Pinned<'_> {
    fn needs_approval(&self) -> bool {
        matches!(
            self.coverage,
            Coverage::NotApproved | Coverage::NeedsApproval { .. }
        )
    }
}

/// `pandra guild trust`: approves the pinned packages of the selected remote members that need
/// approval, after showing what each contains and asking once; `--yes` answers the question.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; the errors of opening the guild; `member_not_found`;
/// the lockfile's errors; `agent_not_found` for a pinned package the store lacks;
/// `package_too_large` when the pinned packages together exceed one command's budget; all before
/// the question. Then `confirmation_required` when nobody can be asked, `interrupted` when the
/// answer is no, and the errors of writing the approvals.
pub async fn guild_trust(
    cx: &Context,
    request: GuildTrustRequest,
) -> Result<GuildDocument, OpError> {
    let guild = open_guild(cx)?;
    let members = selected(&guild, &request.names)?;
    refuse_nested(cx, &request.names)?;
    let pins = Pins::read(cx, &guild, &members)?;
    let path = guild_path(&guild)?;
    let identities = cx.member_identities(&guild, members.iter().copied())?;
    // Every pinned package is read before anything is shown or asked, under one budget.
    let mut budget = cx.read_budget();
    let mut pinned = Vec::new();
    for member in &members {
        let Some(pin) = pins.of(member) else { continue };
        let reference = pin_reference(member, pin);
        let fetched = stored_pin(cx, member, pin)?
            .ok_or_else(|| not_in_store(cx, &reference, &request.names))?;
        let reached = Reached::Agent {
            identity: &fetched.identity,
            reference: &reference,
        };
        let package = read_package(cx, &fetched.package, reached)?;
        charge_member(&package, &mut budget, member)?;
        pinned.push(pinned_of(cx, member, pin, package)?);
    }
    approve_pinned(cx, &members, &pinned, &request.names).await?;
    let mut outcomes = Vec::new();
    for (member, (agent, dir)) in members.iter().zip(identities) {
        let outcome = match pinned.iter().find(|p| p.member.name == member.name) {
            None => local_outcome(member, agent, dir),
            Some(pinned) => GuildMemberOutcome {
                name: member.name.to_string(),
                agent,
                reference: Some(pinned.reference.clone()),
                package_digest: Some(pinned.facts.digest),
                outcome: if pinned.needs_approval() {
                    MemberOutcome::Approved
                } else {
                    MemberOutcome::ApprovedAlready
                },
                summary: None,
            },
        };
        outcomes.push(outcome);
    }
    Ok(GuildDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        guild: path,
        members: outcomes,
        warnings: Vec::new(),
    })
}

/// The pinned package `package` of the remote `member`, as the store records it for `pin`, with
/// its approval facts and whether they are approved.
///
/// # Errors
///
/// `agent_not_found` when the store lacks the pin, `digest_mismatch` when it records another
/// package for it, and the errors of reading the approvals.
pub(super) fn pinned_of<'g>(
    cx: &Context,
    member: &'g Member,
    pin: &LockedBase,
    package: Package,
) -> Result<Pinned<'g>, OpError> {
    let reference = pin_reference(member, pin);
    let fetched = stored_pin(cx, member, pin)?
        .ok_or_else(|| not_in_store(cx, &reference, &[member.name.to_string()]))?;
    let facts = approval_facts(
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(&package, skill),
        &fetched.digest,
    );
    let subject = ApprovalSubject::Source(fetched.identity.clone());
    let (coverage, _) = coverage_of(cx, &subject, &facts)?;
    let identity = fetched.identity.to_string();
    let backend = configured_backend(cx, &identity, None);
    let policy = configured_policy(cx, &identity);
    Ok(Pinned {
        member,
        reference,
        subject,
        facts,
        package,
        registry_names: fetched.registry_names,
        coverage,
        backend,
        policy,
    })
}

/// Approves those of `pinned` that need approval, after showing the blocks of `members` and asking
/// once; the step that answers the question names `names`. Nothing is shown or asked when none
/// needs approval.
///
/// # Errors
///
/// `confirmation_required` when nobody can be asked, `interrupted` when the answer is no, and the
/// errors of writing the approvals.
pub(super) async fn approve_pinned(
    cx: &Context,
    members: &[&Member],
    pinned: &[Pinned<'_>],
    names: &[String],
) -> Result<(), OpError> {
    let to_approve: Vec<&Pinned<'_>> = pinned.iter().filter(|p| p.needs_approval()).collect();
    if to_approve.is_empty() {
        return Ok(());
    }
    cx.emit(Event::Notice(notice(members, pinned)));
    let approving: Vec<&str> = to_approve.iter().map(|p| p.member.name.as_str()).collect();
    let question = format!("{LATER_REVISIONS_NOTE}\nApprove {}?", and_list(&approving));
    let refusal = format!(
        "approving {} needs a confirmation, and nobody can be asked",
        and_list(&approving)
    );
    let step = Remediation {
        command: trust_command(cx, &["--yes"], names),
        needs_user: true,
        description: "approve the members' packages without asking".to_owned(),
    };
    let yes = confirm_removal(cx, question, &refusal, step)
        .map_err(|error| error.with_details(json!({ "members": approving })))?;
    // A no ends the command as an interruption, as a run's approval question does.
    if !yes {
        return Err(OpError::new(ErrorCode::Interrupted, "nothing was approved"));
    }
    for pinned in &to_approve {
        approve(cx, pinned.subject.clone(), &pinned.facts, &pinned.reference).await?;
    }
    Ok(())
}

/// Refuses a nested invocation, as `agent trust` does: approving is the user's act. `names` are
/// members, so the step's arguments are member names and never options.
fn refuse_nested(cx: &Context, names: &[String]) -> Result<(), OpError> {
    if invocation(cx) != Invocation::Nested {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::NestedRefused,
        "a nested run cannot approve a package",
    )
    .with_remediation(Remediation {
        command: trust_command(cx, &[], names),
        needs_user: true,
        description: "Ask the user to approve the members' packages".to_owned(),
    }))
}

/// The lines shown before the question: one block per member with a blank line between them,
/// and under each member that needs approval what changed since its approval, then its reference
/// and what its package contains. A blank line ends them, before the question.
fn notice(members: &[&Member], pinned: &[Pinned<'_>]) -> Vec<String> {
    let mut blocks = Vec::new();
    for member in members {
        let Some(pinned) = pinned.iter().find(|p| p.member.name == member.name) else {
            blocks.push(vec![format!(
                "{} is a local project, which needs no approval",
                member.name
            )]);
            continue;
        };
        let rows = reference_rows(&pinned.reference, &pinned.facts.digest);
        if !pinned.needs_approval() {
            let mut lines = vec![format!("{} is approved already", member.name)];
            lines.extend(fields_text(&rows).lines().map(ToOwned::to_owned));
            blocks.push(lines);
            continue;
        }
        let mut lines = vec![format!("{} needs approval", member.name)];
        let summary = approval_summary(
            &pinned.package,
            &pinned.facts.digest,
            &pinned.reference,
            Some(&pinned.registry_names),
        );
        let namespaces = SkillNamespaces::from_summary(&summary);
        if let Coverage::NeedsApproval { changes } = &pinned.coverage {
            for change in changes {
                lines.extend(change_entry(change, &namespaces, 2, Coloring::Off));
            }
            lines.push(String::new());
        }
        lines.extend(summary_fields(&rows).lines().map(ToOwned::to_owned));
        lines.extend(
            summary_text(&summary, pinned.backend, pinned.policy)
                .lines()
                .map(ToOwned::to_owned),
        );
        blocks.push(lines);
    }
    blocks.push(Vec::new());
    blocks.join(&String::new())
}

/// `pandra guild trust` with the options `flags`, then `names`.
pub(super) fn trust_command(cx: &Context, flags: &[&str], names: &[String]) -> CommandLine {
    let flags = flags.iter().map(|flag| (*flag).to_owned());
    guild_command(cx, "trust", flags.chain(names.iter().cloned()))
}

/// `a`, `a and b`, or `a, b, and c`.
fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [one, two] => format!("{one} and {two}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}
