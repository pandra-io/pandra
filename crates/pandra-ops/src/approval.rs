//! Approving packages: the facts an approval records and compares, the summary a user reads
//! before approving, and the lines that say whether a package is approved.

pub(crate) mod question;
pub(crate) mod text;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pandra_config::ConfigRead;
use pandra_harness::{SkillRemoval, prepare_skills};
use pandra_package::{
    Digest, Execution, Manifest, McpServer, MethodBody, Package, ServerIdentity, ServerName, Tree,
    Untrusted, hook_dir_digests, skill_front_matter,
};
use pandra_package::{
    Limits, Origin, bundle_command_line, check_bundle_fixed_arguments, check_fixed_arguments,
};
use pandra_protocol::{
    ApprovalDetail, ApprovalEntry, ApprovalKind, ApprovalState, ApprovalSummary, Backend,
    CommandLine, ErrorCode, Identity, Issue, IssueCode, LocalName, McpDestination,
    McpDestinationKind, Reference, RegistryClaim, RegistryNameState, RemovedItem, RequestedSecret,
    SCHEMA_VERSION, ServerSummary, SkillSummary, Timestamp, TrustDocument, UntrustDocument,
};
use pandra_state::{
    ApprovalFacts, ApprovalRecord, ApprovalSubject, Approvals, Coverage, LocalNames, NameOrigin,
    RemovedApproval, SkillTools, Store, coverage,
};
use serde_json::json;

use crate::config::nested::{Invocation, refuse_nested_approval};
use crate::error::require_utf8;
use crate::mcp_registry::command_line;
use crate::resolve::{
    REFERENCE_PLACEHOLDER, StepTaker, ambiguous_references, fetched_package, not_a_reference,
    not_installed_remote, session_only_digest, with_reference_steps_for,
};
use crate::run::mcp::inputs::method_identity;
use crate::store::{lock_store, read_package_file_bounded, record_issue};
use crate::unreadable::{Reached, read_package};
use crate::{Context, OpError, Remediation, ResolvedAgent, StoredAgent, resolve_agent};

use text::approved_text;
pub(crate) use text::{
    LATER_REVISION_NOTE, LATER_REVISIONS_NOTE, SkillNamespaces, SummaryShown, change_entry,
    change_line, hook_summary, rows_and_summary, subject_rows, summary_fields, summary_text,
};

/// The facts an approval of the package with `manifest`, `tree`, and `digest` records: where each
/// MCP server's default method sends its data, what each skill pre-approves, each hook, and the
/// digest of each directory of `hooks/` in `tree`. `skill_md` reads a skill's `SKILL.md`, `None`
/// when it is missing or cannot be read; `digest` comes from the caller, since computing it would
/// build the whole archive.
pub(crate) fn approval_facts(
    manifest: &Manifest,
    tree: &Tree,
    skill_md: impl Fn(&str) -> Option<Vec<u8>>,
    digest: &Digest,
) -> ApprovalFacts {
    let servers = manifest
        .mcp_servers
        .iter()
        .map(|(name, server)| {
            let method = server
                .select(None)
                .expect("a stored manifest has a valid default method");
            (name.clone(), ServerIdentity::of(method).destination())
        })
        .collect();
    let tools = manifest
        .skills
        .iter()
        .map(|skill| (skill.clone(), skill_tools(skill_md(skill.as_str()))))
        .collect();
    let hooks = manifest
        .hooks
        .iter()
        .map(|hook| (hook.digest(), hook_summary(hook)))
        .collect();
    ApprovalFacts {
        digest: *digest,
        servers,
        tools,
        hooks,
        hook_dirs: hook_dir_digests(tree),
    }
}

/// The `allowed-tools` of a `SKILL.md`, or `Unreadable` when it is missing or its front matter
/// cannot be read.
fn skill_tools(contents: Option<Vec<u8>>) -> SkillTools {
    contents
        .and_then(|contents| skill_front_matter(&contents).ok())
        .map_or(SkillTools::Unreadable, |front_matter| {
            SkillTools::Entries(front_matter.allowed_tools().to_vec())
        })
}

/// What a user reads before approving `package`: its skills and their pre-approved tools, what
/// preparation removes, what each MCP server runs or connects to with the state of its registry
/// name, and the secrets it asks for. `registry_names` is what the fetch recorded; a registry
/// name it does not hold, or every one without it, is one no fetch checked.
pub(crate) fn approval_summary(
    package: &Package,
    digest: &Digest,
    source: &str,
    registry_names: Option<&BTreeMap<ServerName, RegistryNameState>>,
) -> ApprovalSummary {
    let manifest = package.manifest();
    let skills = skill_summaries(package);
    let removed = removed_items(package);
    let mut servers = Vec::new();
    let mut secrets = Vec::new();
    for (name, server) in &manifest.mcp_servers {
        let state = registry_names.and_then(|states| states.get(name)).cloned();
        let (summary, requested) = server_summary(name, server, state);
        servers.push(summary);
        secrets.extend(requested);
    }
    secrets.extend(
        manifest
            .env
            .iter()
            .filter(|(_, decl)| decl.is_secret)
            .map(|(var, decl)| RequestedSecret {
                server: None,
                name: var.to_string(),
                description: decl.description.clone(),
            }),
    );
    ApprovalSummary {
        name: manifest.name.to_string(),
        version: manifest.version.clone(),
        source: source.to_owned(),
        package_digest: *digest,
        description: manifest.description.clone(),
        skills,
        removed,
        hooks: manifest.hooks.iter().map(hook_summary).collect(),
        servers,
        secrets,
    }
}

/// The skills of `package` with the tools each pre-approves, as the approval summary lists them.
pub(crate) fn skill_summaries(package: &Package) -> Vec<SkillSummary> {
    let manifest = package.manifest();
    manifest
        .skills
        .iter()
        .map(|skill| SkillSummary {
            name: skill.to_string(),
            namespace: manifest.namespace_of(skill).map(ToString::to_string),
            allowed_tools: match skill_tools(skill_md_of(package, skill.as_str())) {
                SkillTools::Entries(entries) => Some(entries),
                SkillTools::Unreadable => None,
            },
        })
        .collect()
}

/// What preparing the skills of `package` removes; nothing when it cannot be prepared, which
/// fails the run, and the run reports why.
pub(crate) fn removed_items(package: &Package) -> Vec<RemovedItem> {
    let Ok(prepared) = prepare_skills(package) else {
        return Vec::new();
    };
    prepared.removals.iter().map(removed_item).collect()
}

/// What the dry run and the approval summary say of `removal`.
pub(crate) fn removed_item(removal: &SkillRemoval) -> RemovedItem {
    match removal {
        SkillRemoval::Hooks { skill, .. } => RemovedItem::Hooks {
            skill: skill.to_string(),
        },
        SkillRemoval::OpenAiYaml { skill } => RemovedItem::OpenAiYaml {
            skill: skill.to_string(),
        },
        SkillRemoval::PluginManifest { skill } => RemovedItem::PluginManifest {
            skill: skill.to_string(),
        },
    }
}

/// The summary of the MCP server `name` for its default method, and the secrets that method
/// asks for; `state` is what the fetch's check of its registry name found, or `None` when no
/// fetch checked it.
pub(crate) fn server_summary(
    name: &ServerName,
    server: &McpServer,
    state: Option<RegistryNameState>,
) -> (ServerSummary, Vec<RequestedSecret>) {
    let method = server
        .select(None)
        .expect("a stored manifest has a valid default method");
    // The server-level check, so a method identifier the server repeats cannot run here either.
    let support = server.support_of(method);
    let registry = server.registry.as_ref().map(|registry| RegistryClaim {
        name: registry.name.clone(),
        version: registry.version.clone(),
        url: registry.url.clone(),
        state,
    });
    let remote = |url, origin| McpDestination {
        kind: McpDestinationKind::Remote,
        url,
        origin,
        command: None,
    };
    let local = |command| McpDestination {
        kind: McpDestinationKind::Local,
        url: None,
        origin: None,
        command,
    };
    let (destination, supported) = match (&method.body, support.execution()) {
        // The URL as the package's values expand it, and the origin approvals compare, also for
        // a remote that cannot run: the approval binds it all the same.
        (MethodBody::Remote(_), execution) => {
            let url = ServerIdentity::of(method).shown_url();
            let origin = url
                .as_deref()
                .and_then(Origin::parse)
                .map(|origin| origin.to_string());
            (remote(url, origin), execution.is_some())
        }
        // Arguments past the bound make the method unsupported, as the run refuses it; otherwise
        // they show the package's own values.
        (_, Some(Execution::Package(package))) => match check_fixed_arguments(package)
            .and_then(|()| command_line(package, &BTreeMap::new()))
        {
            Ok(line) => (local(Some(line.args().to_vec())), true),
            Err(_) => (local(None), false),
        },
        (_, Some(Execution::Bundle(bundle))) => match check_bundle_fixed_arguments(bundle)
            .and_then(|()| bundle_command_line(bundle, &BTreeMap::new()))
        {
            Ok(line) => (local(Some(line)), true),
            Err(_) => (local(None), false),
        },
        (_, Some(Execution::Remote(_)) | None) => (local(None), false),
    };
    let secrets = support
        .inputs()
        .iter()
        .filter(|(_, decl)| decl.is_secret)
        .map(|(input, decl)| RequestedSecret {
            server: Some(name.to_string()),
            name: input.clone(),
            description: decl.description.clone(),
        })
        .collect();
    let summary = ServerSummary {
        name: name.to_string(),
        identity: method_identity(server.registry.as_ref(), support.execution()),
        registry,
        method: method.id.to_string(),
        destination,
        supported,
    };
    (summary, secrets)
}

/// The approval detail documents carry for `coverage`, with the approved digest and time of
/// `record`.
pub(crate) fn detail_of(coverage: &Coverage, record: Option<&ApprovalRecord>) -> ApprovalDetail {
    let (state, changes) = match coverage {
        Coverage::Approved => (ApprovalState::Approved, Vec::new()),
        Coverage::Covered => (ApprovalState::Covered, Vec::new()),
        Coverage::NeedsApproval { changes } => (ApprovalState::NeedsApproval, changes.clone()),
        Coverage::NotApproved => (ApprovalState::NotApproved, Vec::new()),
    };
    ApprovalDetail {
        state,
        approved_digest: record.map(|record| record.approved_digest),
        approved_at: record.map(|record| record.approved_at),
        changes,
    }
}

/// Why an agent needs approval before it runs: what `agent_checks` reports for `agent list` and
/// every preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApprovalBlocker {
    /// The package that needs approval.
    pub(crate) package_digest: Digest,
    /// `NotApproved`, or `NeedsApproval` with the changes.
    pub(crate) coverage: Coverage,
    /// The digest of the approved revision of its source, when there is one.
    pub(crate) approved_digest: Option<Digest>,
    /// What an approval of it covers.
    pub(crate) scope: ApprovalScope,
    /// The namespaces of the package's skills, for the change lines of its problem.
    pub(crate) namespaces: SkillNamespaces,
}

/// What an approval covers, as the step that approves says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalScope {
    /// A remote source: this revision and the later ones that need no approval.
    Source,
    /// A package file or a loaded package: this digest only.
    Digest,
}

impl From<&ApprovalSubject> for ApprovalScope {
    fn from(subject: &ApprovalSubject) -> Self {
        match subject {
            ApprovalSubject::Source(_) => Self::Source,
            ApprovalSubject::Digest(_) => Self::Digest,
        }
    }
}

/// Decides whether the package `digest` with `manifest` may run under `subject`: `None` when it
/// is approved or covered. This is the one place approval is decided.
///
/// # Errors
///
/// The errors of reading the approval record.
pub(crate) fn approval_of(
    cx: &Context,
    subject: &ApprovalSubject,
    manifest: &Manifest,
    tree: &Tree,
    skill_md: impl Fn(&str) -> Option<Vec<u8>>,
    digest: &Digest,
) -> Result<Option<ApprovalBlocker>, OpError> {
    let facts = approval_facts(manifest, tree, skill_md, digest);
    let (coverage, record) = coverage_of(cx, subject, &facts)?;
    Ok(match coverage {
        Coverage::Approved | Coverage::Covered => None,
        coverage => Some(ApprovalBlocker {
            package_digest: *digest,
            approved_digest: record.map(|record| record.approved_digest),
            coverage,
            scope: subject.into(),
            namespaces: SkillNamespaces::from_manifest(manifest),
        }),
    })
}

/// What approves `agent`: its source for a remote identity, its digest for a package loaded from
/// a file, and nothing for a package built from a local project.
pub(crate) fn subject_for(agent: &StoredAgent, names: &LocalNames) -> Option<ApprovalSubject> {
    let origin = match &agent.identity {
        Identity::LocalName(name) => names.get(name).map(|record| &record.origin),
        _ => None,
    };
    subject_of(agent, origin)
}

/// [`subject_for`] with the origin of the agent's local name already looked up.
pub(crate) fn subject_of(
    agent: &StoredAgent,
    origin: Option<&NameOrigin>,
) -> Option<ApprovalSubject> {
    match &agent.identity {
        Identity::LocalName(_) if matches!(origin, Some(NameOrigin::Build { .. })) => None,
        Identity::LocalName(_) => Some(ApprovalSubject::Digest(*agent.package.digest())),
        // A session keeps a project's directory or a package file's path as its identity; a
        // package file's session records that its digest approves it, which resume reads.
        Identity::LocalPath(_) => None,
        Identity::Oci(_) | Identity::Git(_) => {
            Some(ApprovalSubject::Source(agent.identity.clone()))
        }
    }
}

/// The approval of `subject` and whether it covers `facts`; reading creates nothing.
///
/// # Errors
///
/// The errors of reading the approval record.
pub(crate) fn coverage_of(
    cx: &Context,
    subject: &ApprovalSubject,
    facts: &ApprovalFacts,
) -> Result<(Coverage, Option<ApprovalRecord>), OpError> {
    let record = Approvals::read_only(cx.dirs()).get(subject)?;
    Ok((coverage(record.as_ref(), facts), record))
}

/// The approval blocker of a listed agent, from its manifest and its `SKILL.md` files alone, and
/// for an agent with hooks the files of its package's `hooks/` too, which the comparison digests.
/// A package that cannot be read blocks the agent as unapproved, and so does an approval record
/// that cannot be read for another reason than its content; the run reports why.
///
/// # Errors
///
/// The `record_invalid` issue of an approval record this Pandra cannot use, with its steps, as
/// the run's preflight fails with it.
pub(crate) fn listed_approval(
    cx: &Context,
    agent: &StoredAgent,
    origin: Option<&NameOrigin>,
    manifest: Option<&Manifest>,
) -> Result<Option<ApprovalBlocker>, Issue> {
    let (Some(subject), Some(manifest)) = (subject_of(agent, origin), manifest) else {
        return Ok(None);
    };
    let blocked = || {
        Some(ApprovalBlocker {
            package_digest: *agent.package.digest(),
            coverage: Coverage::NotApproved,
            approved_digest: None,
            scope: (&subject).into(),
            namespaces: SkillNamespaces::from_manifest(manifest),
        })
    };
    let package = if manifest.hooks.is_empty() {
        None
    } else {
        match agent.package.read() {
            Ok(package) => Some(package),
            Err(_) => return Ok(blocked()),
        }
    };
    let empty = Tree::new();
    let tree = package.as_ref().map_or(&empty, Package::tree);
    let dir = agent.package.dir();
    match approval_of(
        cx,
        &subject,
        manifest,
        tree,
        |skill| stored_skill_md(dir, skill),
        agent.package.digest(),
    ) {
        Ok(found) => Ok(found),
        Err(error) if error.code() == ErrorCode::RecordInvalid => Err(record_issue(&error)),
        Err(_) => Ok(blocked()),
    }
}

/// The approval of `package` under `subject`, as `agent inspect` shows it; `None` for a package
/// built from a local project.
pub(crate) fn approval_detail(
    cx: &Context,
    subject: Option<&ApprovalSubject>,
    package: &Package,
    digest: &Digest,
) -> Result<ApprovalDetail, OpError> {
    let Some(subject) = subject else {
        return Ok(not_applicable());
    };
    let facts = approval_facts(
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(package, skill),
        digest,
    );
    let (coverage, record) = coverage_of(cx, subject, &facts)?;
    Ok(detail_of(&coverage, record.as_ref()))
}

/// The approval of a package built from a local project, which needs none.
pub(crate) fn not_applicable() -> ApprovalDetail {
    ApprovalDetail {
        state: ApprovalState::NotApplicable,
        approved_digest: None,
        approved_at: None,
        changes: Vec::new(),
    }
}

/// The `SKILL.md` of `skill` in a package read into memory.
pub(crate) fn skill_md_of(package: &Package, skill: &str) -> Option<Vec<u8>> {
    package
        .tree()
        .file(&format!("skills/{skill}/SKILL.md"))
        .map(|file| file.contents().to_vec())
}

/// The `SKILL.md` of `skill` in a stored package's directory, read only up to the package
/// limit; a missing, unreadable, or larger file is `None`, which the comparison counts as a
/// change. Listings read this instead of the whole package.
pub(crate) fn stored_skill_md(dir: &Path, skill: &str) -> Option<Vec<u8>> {
    let max = Limits::default().max_bytes;
    let path = dir.join("skills").join(skill).join("SKILL.md");
    // A link or FIFO planted in the store is never followed or waited on.
    if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    fs::File::open(path)
        .and_then(|file| pandra_fs::read_capped(file, max))
        .ok()?
}

/// Approves `subject` at the revision `facts` describes; `reference` is the agent as given, which
/// a nested refusal asks the user to approve.
///
/// # Errors
///
/// `nested_refused` in a nested invocation, and the errors of taking the store-wide lock and
/// writing the record.
pub(crate) async fn approve(
    cx: &Context,
    subject: ApprovalSubject,
    facts: &ApprovalFacts,
    reference: &str,
) -> Result<ApprovalRecord, OpError> {
    refuse_nested_approval(cx, reference)?;
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let lock = lock_store(cx, &locks).await?;
    let record = ApprovalRecord {
        subject,
        approved_digest: facts.digest,
        servers: facts.servers.clone(),
        tools: facts.tools.clone(),
        hooks: facts.hooks.iter().map(|(digest, _)| *digest).collect(),
        hook_dirs: facts.hook_dirs.clone(),
        approved_at: Timestamp::from_system_time(cx.clock().now()),
    };
    Approvals::open(cx.dirs())?.put(&lock, &record)?;
    Ok(record)
}

/// The steps that approve an agent: inspect it, then trust it, which a user must run.
pub(crate) fn approval_remediation(
    pinned: &str,
    invocation: Invocation,
    scope: ApprovalScope,
) -> Vec<Remediation> {
    let trust = match (invocation, scope) {
        (Invocation::Nested, _) => "approve the agent; this command runs outside the agent",
        (Invocation::TopLevel, ApprovalScope::Source) => {
            "approve the agent, and later revisions that keep its MCP servers and hooks and pre-approve no new tool"
        }
        (Invocation::TopLevel, ApprovalScope::Digest) => {
            "approve this package only; a package that differs needs approval again"
        }
    };
    vec![
        Remediation {
            command: CommandLine::new(["pandra", "agent", "inspect", pinned]),
            needs_user: false,
            description: "show what the agent contains".to_owned(),
        },
        Remediation {
            command: CommandLine::new(["pandra", "agent", "trust", pinned]),
            needs_user: true,
            description: trust.to_owned(),
        },
    ]
}

/// The issue `agent_checks` reports for `blocker`: `package_not_approved`, or `package_changed`
/// with what changed; `name` is the agent and `reference` its pinned reference.
pub(crate) fn approval_issue(name: &str, reference: &str, blocker: &ApprovalBlocker) -> Issue {
    let digest = blocker.package_digest;
    match &blocker.coverage {
        Coverage::NeedsApproval { changes } => {
            let lines: Vec<String> = changes
                .iter()
                .map(|change| change_line(change, &blocker.namespaces))
                .collect();
            Issue {
                code: IssueCode::PackageChanged,
                message: format!(
                    "{} changed since it was approved: {}",
                    Untrusted(reference),
                    lines.join("; ")
                ),
                details: Some(json!({
                    "agent": name,
                    "package_digest": digest,
                    "approved_digest": blocker.approved_digest,
                    "changes": changes,
                })),
            }
        }
        Coverage::NotApproved | Coverage::Approved | Coverage::Covered => Issue {
            code: IssueCode::PackageNotApproved,
            message: format!("{} has not been approved", Untrusted(reference)),
            details: Some(json!({ "agent": name, "package_digest": digest })),
        },
    }
}

/// An approval as documents show it.
pub(crate) fn approval_entry(record: &ApprovalRecord) -> ApprovalEntry {
    ApprovalEntry {
        subject: record.subject.text(),
        kind: kind_of(&record.subject),
        approved_digest: Some(record.approved_digest),
        approved_at: Some(record.approved_at),
    }
}

/// The entry of the approval of `subject` that a removal `removed`: one of an older form, which
/// was not read, has no digest and no time.
pub(crate) fn removed_entry(subject: ApprovalSubject, removed: RemovedApproval) -> ApprovalEntry {
    match removed {
        // The subject asked for, also when the file held another one by mistake.
        RemovedApproval::Record(record) => approval_entry(&ApprovalRecord { subject, ..record }),
        RemovedApproval::OlderForm(_) => ApprovalEntry {
            subject: subject.text(),
            kind: kind_of(&subject),
            approved_digest: None,
            approved_at: None,
        },
    }
}

fn kind_of(subject: &ApprovalSubject) -> ApprovalKind {
    match subject {
        ApprovalSubject::Source(_) => ApprovalKind::Source,
        ApprovalSubject::Digest(_) => ApprovalKind::Digest,
    }
}

/// The lines a run or resume shows when it has recorded `record` for the package `summary`
/// describes: the approved lines, the summary unless the question `shown` it, then, after a blank
/// line, how to remove it, since the approval stays whatever the run does next. `pinned` is the
/// package file's canonical path or the pinned local name, by which [`untrust_step`] removes a
/// digest approval, and `backend` where the run runs the agent.
pub(crate) fn approval_notice(
    cx: &Context,
    record: &ApprovalRecord,
    summary: &ApprovalSummary,
    (pinned, backend, policy): (&str, Backend, ConfiguredPolicy),
    shown: SummaryShown,
) -> Vec<String> {
    let entry = approval_entry(record);
    let step = untrust_step(cx, &entry, pinned);
    approved_text(&entry, summary, shown, step.as_ref(), (backend, policy))
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Whether the configuration sets a network policy for an agent, which the host backend does not
/// enforce and an approval summary of a host run says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfiguredPolicy {
    /// Neither `[policy]` nor the agent's `policy` table sets a preset or names a destination.
    Unset,
    /// A preset is set, or a destination named.
    Set,
}

impl ConfiguredPolicy {
    /// Whether `settings` configure a policy.
    pub(crate) fn of(settings: &pandra_config::PolicySettings) -> Self {
        if settings.is_configured() {
            Self::Set
        } else {
            Self::Unset
        }
    }
}

/// Whether the configuration sets a policy for the agent `identity`; `Unset` when the
/// configuration cannot be read, as [`configured_backend`] reads it.
pub fn configured_policy(cx: &Context, identity: &str) -> ConfiguredPolicy {
    let read = crate::config::load::load(cx).ok();
    let Some(config) = read.as_ref().and_then(ConfigRead::configuration) else {
        return ConfiguredPolicy::Unset;
    };
    let agent = config
        .agent(identity)
        .map(|agent| (identity, &agent.value.policy));
    ConfiguredPolicy::of(&pandra_config::PolicySettings::merged(
        &config.policy,
        agent,
    ))
}

/// The backend a run of the agent `identity` takes: `flag` (`--backend`), else what the
/// configuration selects, as a summary names it; the host when the configuration cannot be read.
pub fn configured_backend(cx: &Context, identity: &str, flag: Option<Backend>) -> Backend {
    let read = crate::config::load::load(cx).ok();
    let config = read.as_ref().and_then(ConfigRead::configuration);
    pandra_config::resolve_backend(config, identity, flag).value
}

/// The `pandra agent untrust` command that removes `approved`: a source approval by its identity,
/// a digest approval by `reference`, the package file or local name the user named, as the user's
/// shell names it. It is `None` unless `agent untrust` resolves its argument to `approved`'s own
/// subject, by the resolution that command uses: the package file can have changed since, or the
/// local name moved, and a step that removes another approval is worse than none.
pub fn untrust_step(
    cx: &Context,
    approved: &ApprovalEntry,
    reference: &str,
) -> Option<CommandLine> {
    let argument = match approved.kind {
        ApprovalKind::Source => approved.subject.clone(),
        ApprovalKind::Digest => shell_reference(cx, reference),
    };
    let subject = untrust_subject(cx, &argument).ok()?;
    (subject.text() == approved.subject && kind_of(&subject) == approved.kind)
        .then(|| CommandLine::new(["pandra", "agent", "untrust", argument.as_str()]))
}

/// What `agent trust` is asked for.
#[derive(Debug, Clone)]
pub struct TrustRequest {
    /// The agent reference: a stored agent or a package file.
    pub reference: String,
}

/// `reference` as the user's own shell names it: a local path is made absolute against the
/// current directory, without touching the file; every other form is kept as written.
fn shell_reference(cx: &Context, reference: &str) -> String {
    match Reference::parse(reference) {
        Ok(Reference::LocalPath(path)) => {
            cx.current_dir().join(path).to_string_lossy().into_owned()
        }
        _ => reference.to_owned(),
    }
}

/// Approves an agent without asking: a remote source, a loaded package, or a package file. The
/// approval of a source covers later revisions that add no MCP server, change none, and
/// pre-approve no new tool.
///
/// # Errors
///
/// `usage_error` for an agent built from a local project, `nested_refused` in a nested
/// invocation, and the errors of resolving and reading the agent and of writing the record.
pub async fn agent_trust(cx: &Context, request: TrustRequest) -> Result<TrustDocument, OpError> {
    trust(cx, &request.reference, None).await
}

/// [`agent_trust`] of `reference`, refused when `shown` is given and the package `reference`
/// names now has another digest.
///
/// # Errors
///
/// As [`agent_trust`], and `digest_mismatch` for a package other than the one `shown` names.
pub(crate) async fn trust(
    cx: &Context,
    reference: &str,
    shown: Option<&Digest>,
) -> Result<TrustDocument, OpError> {
    // Refused before anything is resolved, read, or created.
    refuse_nested_approval(cx, &shell_reference(cx, reference))?;
    let Approvable {
        subject,
        package,
        digest,
        source,
        registry_names,
    } = approvable(cx, reference).await?;
    if shown.is_some_and(|shown| *shown != digest) {
        return Err(OpError::new(
            ErrorCode::DigestMismatch,
            format!(
                "{} no longer holds the package the question showed; nothing was approved",
                Untrusted(reference)
            ),
        ));
    }
    let facts = approval_facts(
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(&package, skill),
        &digest,
    );
    let summary = approval_summary(&package, &digest, &source, registry_names.as_ref());
    let record = approve(cx, subject, &facts, reference).await?;
    Ok(TrustDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        approved: approval_entry(&record),
        summary,
        warnings: Vec::new(),
    })
}

/// The package a reference approves, as `agent trust` finds it.
pub(crate) struct Approvable {
    /// What the approval is recorded under.
    pub(crate) subject: ApprovalSubject,
    /// The package.
    pub(crate) package: Package,
    /// Its digest.
    pub(crate) digest: Digest,
    /// The reference that names exactly this package: a stored agent pinned to its digest, a
    /// package file's path, or the digest only sessions keep.
    pub(crate) source: String,
    /// The registry names the fetch checked, for a fetched package.
    pub(crate) registry_names: Option<BTreeMap<ServerName, RegistryNameState>>,
}

/// The package `reference` names, with what approves it: a package only sessions keep, a stored
/// agent, or a package file.
///
/// # Errors
///
/// `usage_error` for an agent built from a local project, `agent_not_found` for a remote reference
/// the store does not hold, each with the steps that approve it, and the errors of reading the
/// store and the package.
pub(crate) async fn approvable(cx: &Context, reference: &str) -> Result<Approvable, OpError> {
    let steps = |error| approval_steps(cx, reference, error);
    // Only sessions keep it, and its digest approves it.
    if let Some((digest, package)) = session_only_digest(cx, reference).map_err(steps)? {
        return Ok(Approvable {
            subject: ApprovalSubject::Digest(digest),
            package: read_package(cx, &package, Reached::Digest)?,
            digest,
            source: reference.to_owned(),
            registry_names: None,
        });
    }
    match resolve_agent(cx, reference).await.map_err(steps)? {
        ResolvedAgent::Stored(agent) => {
            let store = Store::open(cx.dirs())?;
            let subject = subject_for(&agent, &store.names()?)
                .ok_or_else(|| built_needs_no_approval(&agent.identity.to_string()))?;
            let digest = *agent.package.digest();
            let reached = Reached::Agent {
                identity: &agent.identity,
                reference,
            };
            Ok(Approvable {
                subject,
                package: read_package(cx, &agent.package, reached)?,
                registry_names: fetched_package(&store, &agent.identity, &digest)?
                    .map(|fetched| fetched.registry_names),
                digest,
                source: agent.reference,
            })
        }
        ResolvedAgent::PackageFile { path } => {
            let read = read_package_file_bounded(&path)?;
            Ok(Approvable {
                subject: ApprovalSubject::Digest(read.artifact.digest()),
                digest: read.artifact.digest(),
                package: read.package,
                source: require_utf8(&path)?.to_owned(),
                registry_names: None,
            })
        }
        ResolvedAgent::Project { dir } => Err(built_needs_no_approval(require_utf8(&dir)?)),
        ResolvedAgent::Remote { input, .. } => Err(steps(not_installed_remote(cx, &input))),
    }
}

/// What `agent untrust` is asked for.
#[derive(Debug, Clone)]
pub struct UntrustRequest {
    /// The agent reference: a remote reference or identity, a local name, a digest, or a package
    /// file.
    pub reference: String,
}

/// Removes the approval a reference names, without reading stored packages, so an approval can
/// be removed after its packages are gone. It works in nested invocations.
///
/// # Errors
///
/// `approval_not_found` when no approval covers the reference, `usage_error` for an agent built
/// from a local project, `agent_not_found` for an unknown local name, the errors of reading a
/// package file (with a step that names its digest), and the errors of reading and writing
/// records.
pub async fn agent_untrust(
    cx: &Context,
    request: UntrustRequest,
) -> Result<UntrustDocument, OpError> {
    let subject = untrust_subject(cx, &request.reference)?;
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let lock = lock_store(cx, &locks).await?;
    match Approvals::open(cx.dirs())?.remove(&lock, &subject)? {
        Some(removed) => Ok(UntrustDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            removed: Some(removed_entry(subject, removed)),
            warnings: Vec::new(),
        }),
        None => Err(OpError::new(
            ErrorCode::ApprovalNotFound,
            format!("no approval covers {}", Untrusted(subject.text())),
        )),
    }
}

/// `error`, the refusal of `input`, a digest several identities hold, with the `agent trust` step
/// of its one reference whose approval applies, or with `REF` for the user to choose among
/// several: a name built from a local project needs none. When none applies, the digest is refused as needing no approval.
fn approval_steps(cx: &Context, input: &str, error: OpError) -> OpError {
    if error.code() != ErrorCode::AmbiguousDigest {
        // Approving is the user's act.
        let trust = |reference: &str| CommandLine::new(["pandra", "agent", "trust", reference]);
        return with_reference_steps_for(error, trust, StepTaker::User);
    }
    let names = match Store::read_only(cx.dirs()).names() {
        Ok(names) => names,
        Err(failure) => return failure.into(),
    };
    let applies = |reference: &str| match Reference::parse(reference) {
        Ok(Reference::PinnedLocalName { name, .. }) => names
            .get(&name)
            .is_some_and(|record| !matches!(record.origin, NameOrigin::Build { .. })),
        _ => true,
    };
    let applying: Vec<String> = ambiguous_references(&error)
        .into_iter()
        .filter(|reference| applies(reference))
        .collect();
    if applying.is_empty() {
        let refusal = OpError::new(
            ErrorCode::UsageError,
            format!(
                "{} names packages built from local projects, which need no approval",
                Untrusted(input)
            ),
        );
        return match error.details() {
            Some(details) => refusal.with_details(details.clone()),
            None => refusal,
        };
    }
    // One reference whose approval applies is no choice; among several, the user chooses one.
    let (reference, description) = match applying.as_slice() {
        [only] => (only.as_str(), format!("approve {}", Untrusted(only))),
        _ => (
            REFERENCE_PLACEHOLDER,
            "approve the reference you choose".to_owned(),
        ),
    };
    error.with_remediation(Remediation {
        command: CommandLine::new(["pandra", "agent", "trust", reference]),
        // Approving is the user's act.
        needs_user: true,
        description,
    })
}

/// The refusal to approve, or remove the approval of, `what`, which was built from a local
/// project.
fn built_needs_no_approval(what: &str) -> OpError {
    OpError::new(
        ErrorCode::UsageError,
        format!(
            "{} was built from a local project and needs no approval",
            Untrusted(what)
        ),
    )
}

/// The approval subject `input` names for `agent untrust`.
fn untrust_subject(cx: &Context, input: &str) -> Result<ApprovalSubject, OpError> {
    let store = Store::read_only(cx.dirs());
    let local = |name: &LocalName| -> Result<ApprovalSubject, OpError> {
        let names = store.names()?;
        let record = names.get(name).ok_or_else(|| {
            OpError::new(
                ErrorCode::AgentNotFound,
                format!("no stored agent is named {name}"),
            )
        })?;
        match record.origin {
            NameOrigin::Build { .. } => Err(built_needs_no_approval(name.as_str())),
            NameOrigin::Load { .. } => Ok(ApprovalSubject::Digest(record.digest)),
        }
    };
    let reference = Reference::parse(input).map_err(|error| not_a_reference(cx, input, error))?;
    Ok(match reference {
        Reference::Oci(oci) => ApprovalSubject::Source(Identity::of_oci(&oci)),
        Reference::Git(git) => ApprovalSubject::Source(Identity::of_git(&git)),
        Reference::LocalName(name) => local(&name)?,
        // A digest, bare or pinning a name, is the approval of that digest, found without the
        // store, so it can be removed after its packages are gone or the name moves, and never
        // names a source's approval.
        Reference::Digest(digest) | Reference::PinnedLocalName { digest, .. } => {
            ApprovalSubject::Digest(digest)
        }
        Reference::LocalPath(path) => {
            let full = cx.current_dir().join(&path);
            if full.is_dir() {
                return Err(OpError::new(
                    ErrorCode::UsageError,
                    "a local project needs no approval",
                ));
            }
            let file = read_package_file_bounded(&full).map_err(|error| {
                error.with_remediation(Remediation {
                    command: CommandLine::new(["pandra", "agent", "untrust", "sha256:DIGEST"]),
                    needs_user: false,
                    description: "remove the approval by the digest `agent trust` printed"
                        .to_owned(),
                })
            })?;
            ApprovalSubject::Digest(file.artifact.digest())
        }
    })
}

#[cfg(test)]
mod tests;
