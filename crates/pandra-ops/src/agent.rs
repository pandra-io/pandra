//! Listing, inspecting, removing, and saving the agents in the store: the operations behind
//! `pandra agent list`, `inspect`, `remove`, and `save`.
//!
//! The commands that only read take no lock: the names record is replaced atomically and a stored
//! package is never changed. Removing takes the store-wide lock, once for all references.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::config::load::load_lenient;
use crate::remedy::pandra_command;
use pandra_config::ConfigRead;
use pandra_fs::write_atomic;
use pandra_package::{Digest, Escaped, write_package_file};
use pandra_protocol::{
    AgentEntry, AgentListDocument, AgentReference, ApprovalDetail, ApprovalState, CommandLine,
    ErrorCode, HeldByKind, Identity, InspectDocument, InspectedAgent, InspectedIdentity, Issue,
    OriginKind, Reference, SCHEMA_VERSION, SaveDocument, SavedFile, command_reference,
};
use pandra_state::{
    ApprovalSubject, HeldBy, NameOrigin, PackageHolder, RemoteRef, Store, StoreError, StoredPackage,
};

pub(crate) mod readiness;
pub(crate) mod remove;
pub(crate) mod settings;

use readiness::readiness;

pub(crate) use readiness::{
    AgentFacts, CodeCompared, LocalPlan, MemberLayers, agent_checks, listed_readiness,
    listed_secret_names, local_plan,
};

use crate::approval::{
    approval_detail, hook_summary, not_applicable, removed_items, skill_summaries, subject_for,
};
use crate::error::require_utf8;
use crate::project::{BuiltProject, FILE_MODE, build_project};
use crate::pull::pinned_reference;
use crate::resolve::{
    fetched_package, held_by_several, not_installed_remote, select_agent_package,
    session_only_digest, with_reference_steps,
};
use crate::run::mcp::{inspected_environment, inspected_servers};
use crate::session::ancestry::nested_blocker;
use crate::store::{read_package_file_bounded, usable_records};
use crate::unreadable::{Reached, listed_blocker, read_artifact, read_manifest, read_package};
use crate::{
    Context, LockfileMode, OpError, Remediation, ResolvedAgent, StoredAgent, resolve_agent,
};

/// Which holders `agent list` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListScope {
    /// The installed references and local names.
    Held,
    /// Those and the lockfiles' pins, as `--all` asks.
    All,
}

/// Lists the agents in the store, one entry per local name and per package of a remote identity
/// that a holder in `scope` holds, with what stops each from starting, and writes nothing.
///
/// A name whose package directory has disappeared is left out; a package that cannot be read is
/// listed as not ready. A package that only sessions hold is never listed. A store record this
/// Pandra cannot use leaves out what it holds, every local name for the local names' record, with
/// a `record_invalid` warning; those of records of an older form come last, the last with one step
/// that removes them all.
///
/// # Errors
///
/// `configuration_not_found` when the configuration file that was named does not exist, and the
/// other errors of reading the store, such as `io_error`.
pub async fn agent_ls(cx: &Context, scope: ListScope) -> Result<AgentListDocument, OpError> {
    let store = Store::read_only(cx.dirs());
    // A store record this Pandra cannot use leaves out what it holds, with a warning.
    let (names, references, unusable) = usable_records(&store)?;
    let config = load_lenient(cx)?;
    // What stops a run of any agent in a nested invocation, the same for every row.
    let nested = nested_blocker(cx);
    // Each entry with when its package was fetched; a local name has one package.
    let mut agents = Vec::new();
    for (name, record) in names.iter() {
        cx.cancel().check()?;
        let Some(package) = store.package(&record.digest)? else {
            continue;
        };
        let stored = StoredAgent {
            identity: Identity::LocalName(name.clone()),
            reference: format!("{name}@{}", record.digest),
            package,
            held_by: HeldBy::LocalName,
        };
        let holder = PackageHolder {
            identity: stored.identity.clone(),
            key: None,
            held_by: HeldBy::LocalName,
        };
        let (mut entry, _) = agent_entry(
            cx,
            stored,
            name.to_string(),
            Some(&record.origin),
            &config,
            nested.as_ref(),
            MemberLayers::default(),
        )?;
        entry.references = vec![listed_holder(&holder, &entry.reference)];
        agents.push((entry, None));
    }
    // One entry per remote identity and package that a holder in scope holds.
    for record in references {
        for (digest, fetched) in &record.packages {
            let mut holders = record.holders(digest);
            holders.retain(|holder| {
                scope == ListScope::All || !matches!(holder.held_by, HeldBy::Pin { .. })
            });
            if holders.is_empty() {
                continue;
            }
            cx.cancel().check()?;
            let Some(package) = store.package(digest)? else {
                continue;
            };
            let stored = StoredAgent {
                reference: pinned_reference(&record.identity, digest, fetched.commit.as_deref()),
                identity: record.identity.clone(),
                package,
                held_by: holders[0].held_by.clone(),
            };
            let (mut entry, _) = agent_entry(
                cx,
                stored,
                fetched
                    .name
                    .as_ref()
                    .map_or_else(|| command_reference(&record.identity), ToString::to_string),
                None,
                &config,
                nested.as_ref(),
                MemberLayers::default(),
            )?;
            entry.references = holders
                .iter()
                .map(|holder| listed_holder(holder, &entry.reference))
                .collect();
            agents.push((entry, Some(fetched.fetched_at)));
        }
    }
    // Names in natural order, as `ls -v` sorts them, and each identity's newest package first,
    // as `docker images` lists them.
    agents.sort_by(|(a, a_fetched), (b, b_fetched)| {
        natural_cmp(&a.agent, &b.agent)
            .then_with(|| b_fetched.cmp(a_fetched))
            .then_with(|| a.package_digest.cmp(&b.package_digest))
    });
    Ok(AgentListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        agents: agents.into_iter().map(|(entry, _)| entry).collect(),
        warnings: unusable.warnings(cx),
    })
}

/// `a` against `b` with each run of ASCII digits compared as a number, so `n-2` comes before
/// `n-10`.
fn natural_cmp(mut a: &str, mut b: &str) -> Ordering {
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let a_digits = a.bytes().take_while(u8::is_ascii_digit).count();
            let b_digits = b.bytes().take_while(u8::is_ascii_digit).count();
            let a_value = a[..a_digits].trim_start_matches('0');
            let b_value = b[..b_digits].trim_start_matches('0');
            let order = a_value
                .len()
                .cmp(&b_value.len())
                .then_with(|| a_value.cmp(b_value));
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (&a[a_digits..], &b[b_digits..]);
        } else {
            if x != y {
                return x.cmp(&y);
            }
            (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
        }
    }
}

/// The entry of `stored` in `agent list`, shown as `name`, without the holders the listing adds,
/// and the model a run would request on the entry's harness, which `guild list` shows;
/// `origin` is how its local name entered the store, `nested` what stops every run of a nested
/// invocation, and `member` what the guild member it runs as adds to its settings. The package is
/// read whole, as a run reads it, and blocked with `store_corrupt` when it cannot be read.
pub(crate) fn agent_entry(
    cx: &Context,
    stored: StoredAgent,
    name: String,
    origin: Option<&NameOrigin>,
    config: &ConfigRead,
    nested: Option<&Issue>,
    member: MemberLayers<'_>,
) -> Result<(AgentEntry, Option<String>), OpError> {
    let unreadable = listed_blocker(cx, &stored)?;
    let description = match stored.package.manifest() {
        Ok(manifest) => manifest.description,
        Err(StoreError::Corrupt { .. }) => None,
        Err(error) => return Err(error.into()),
    };
    let mut readiness = readiness(cx, &stored, origin, config, member);
    readiness
        .blockers
        .splice(0..0, nested.cloned().into_iter().chain(unreadable));
    let entry = AgentEntry {
        agent: stored.identity.to_string(),
        name,
        reference: stored.reference,
        references: Vec::new(),
        package_digest: *stored.package.digest(),
        description,
        ready: readiness.is_ready(),
        harness: readiness.harness,
        blockers: readiness.blockers,
    };
    Ok((entry, readiness.model))
}

/// `holder` of the package `pinned` runs exactly, as `agent list` shows it: a pin as that pinned
/// reference, since running the reference it was fetched by would install it.
fn listed_holder(holder: &PackageHolder, pinned: &str) -> AgentReference {
    let (reference, held_by, lockfile) = match &holder.held_by {
        HeldBy::Installed => (holder.command_text(), HeldByKind::Installed, None),
        HeldBy::LocalName => (holder.command_text(), HeldByKind::LocalName, None),
        HeldBy::Pin { lockfile } => (
            pinned.to_owned(),
            HeldByKind::Pin,
            Some(lockfile.to_string_lossy().into_owned()),
        ),
    };
    AgentReference {
        reference,
        label: holder.short_ref(),
        held_by,
        lockfile,
    }
}

/// What `agent inspect` is asked for.
#[derive(Debug, Clone)]
pub struct InspectRequest {
    /// The agent reference: a stored agent, a project directory, or a package file.
    pub reference: String,
    /// What it prints.
    pub form: InspectForm,
}

/// What `agent inspect` prints, so that it expands only what it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectForm {
    /// The human layout, which shows each server's destination.
    Text,
    /// The JSON document, which has no destination.
    Json,
}

/// Shows an agent and changes nothing. A stored package is verified against its digest, a project
/// is built in memory under the lockfile rules of `build`, and a package file is read and verified
/// in memory.
///
/// # Errors
///
/// The errors of resolving the reference, of building the project, of reading the store, and
/// `package_file_invalid` for a package file that is not valid.
pub async fn agent_inspect(
    cx: &Context,
    request: InspectRequest,
) -> Result<InspectDocument, OpError> {
    let (document, selected) = inspected(cx, request).await?;
    Ok(with_hooks_off(cx, document, selected.as_deref()))
}

/// What [`agent_inspect`] shows of the local project `built`, the build a caller already has,
/// without building it again, as [`config_show_built`](crate::config_show_built) shows it.
///
/// # Errors
///
/// The errors of naming the project's identity.
pub fn agent_inspect_built(
    cx: &Context,
    built: &BuiltProject,
    form: InspectForm,
) -> Result<InspectDocument, OpError> {
    let (document, selected) = project_document(cx, &built.project_dir, built, form)?;
    Ok(with_hooks_off(cx, document, selected.as_deref()))
}

/// `document` with its hooks marked off as the configuration turns them off for `selected`.
fn with_hooks_off(
    cx: &Context,
    mut document: InspectDocument,
    selected: Option<&str>,
) -> InspectDocument {
    // Inspect changes nothing, so a configuration it cannot read marks no hook rather than
    // failing the command.
    let config = load_lenient(cx).ok();
    document.hooks_off = hooks_off(
        config.as_ref().and_then(ConfigRead::configuration),
        selected,
        &document.agent,
    );
    document
}

/// Whether the configuration turns off the hooks of `agent`: under the identity a run of the
/// reference uses (`selected`); for a digest that selects none, under every identity the package is
/// known by, or in `[defaults]` for a package known by none.
fn hooks_off(
    config: Option<&pandra_config::Configuration>,
    selected: Option<&str>,
    agent: &InspectedAgent,
) -> bool {
    let off = |identity: &str| !pandra_config::agent_hooks(config, identity).value;
    match (selected, agent.identities.as_slice()) {
        (Some(identity), _) => off(identity),
        (None, []) => off(""),
        (None, identities) => identities.iter().all(|identity| off(&identity.agent)),
    }
}

/// The inspect document of `request`, with no hook marked off, and the identity whose
/// `[agents."<identity>"]` table a run of the reference reads, unless it is a digest that selects
/// none.
async fn inspected(
    cx: &Context,
    request: InspectRequest,
) -> Result<(InspectDocument, Option<String>), OpError> {
    // A bare digest that several identities hold, or only sessions keep, is shown as its bytes,
    // with every identity that holds it, and approved as its digest is.
    let bare = match held_by_several(cx, &request.reference)? {
        Some(held) => Some(held),
        None => session_only_digest(cx, &request.reference)?,
    };
    if let Some((digest, stored)) = bare {
        let package = read_package(cx, &stored, Reached::Digest)?;
        let identities: Vec<InspectedIdentity> = remote_identities(cx, &stored, &package)?
            .into_iter()
            .chain(stored_identities(cx, &stored, &package)?)
            .collect();
        let by_digest = approved_by_digest(cx, digest.to_string(), &package, digest)?;
        // Each identity runs under its own approval: the view shows no more than the least.
        let approval = least_approval(&identities).unwrap_or(by_digest.approval);
        let agent = InspectedAgent {
            identities,
            approval,
            ..by_digest
        };
        return Ok((inspect_document(agent, &package, request.form), None));
    }
    let step = |reference: &str| pandra_command(cx, ["agent", "inspect", reference]);
    let listed = listed_agent(cx, &request.reference)
        .await
        .map_err(|error| with_reference_steps(error, step))?;
    match listed {
        ResolvedAgent::Stored(agent) => {
            let reached = Reached::Agent {
                identity: &agent.identity,
                reference: &request.reference,
            };
            let package = read_package(cx, &agent.package, reached)?;
            let named_reference = tag_or_branch(cx, &request.reference, agent.package.digest())?;
            let subject = subject_for(&agent, &Store::open(cx.dirs())?.names()?);
            let approval = approval_detail(cx, subject.as_ref(), &package, agent.package.digest())?;
            let selected = agent.identity.to_string();
            let shown = InspectedAgent {
                reference: agent.reference,
                package_digest: *agent.package.digest(),
                identities: remote_identities(cx, &agent.package, &package)?
                    .into_iter()
                    .chain(stored_identities(cx, &agent.package, &package)?)
                    .collect(),
                approval,
                manifest: manifest_value(&package),
            };
            let document = InspectDocument {
                named_reference,
                ..inspect_document(shown, &package, request.form)
            };
            Ok((document, Some(selected)))
        }
        ResolvedAgent::Project { dir } => {
            let built = build_project(cx, &dir, LockfileMode::Frozen).await?;
            project_document(cx, &dir, &built, request.form)
        }
        ResolvedAgent::PackageFile { path } => {
            let read = read_package_file_bounded(&path)?;
            let reference = require_utf8(&path)?.to_owned();
            let identity = cx.local_identity(&path)?.to_string();
            let agent = approved_by_digest(cx, reference, &read.package, read.artifact.digest())?;
            let document = inspect_document(agent, &read.package, request.form);
            Ok((document, Some(identity)))
        }
        ResolvedAgent::Remote { input, .. } => {
            Err(with_reference_steps(not_installed_remote(cx, &input), step))
        }
    }
}

/// The inspect document of the project in `dir`, built as `built`, and its identity.
fn project_document(
    cx: &Context,
    dir: &Path,
    built: &BuiltProject,
    form: InspectForm,
) -> Result<(InspectDocument, Option<String>), OpError> {
    let path = require_utf8(dir)?.to_owned();
    let identity = cx.local_identity(dir)?.to_string();
    let agent = InspectedAgent {
        reference: path.clone(),
        package_digest: built.artifact.digest(),
        identities: vec![InspectedIdentity {
            agent: identity.clone(),
            origin: None,
            path: Some(path),
            stored_at: None,
            registry_names: None,
            approval: not_applicable(),
        }],
        approval: not_applicable(),
        manifest: manifest_value(&built.package),
    };
    let document = InspectDocument {
        base: built.base.clone(),
        warnings: built.warnings.clone(),
        ..inspect_document(agent, &built.package, form)
    };
    Ok((document, Some(identity)))
}

/// The inspect document of `agent` whose package is `package`, in `form`, with no base, no
/// warnings, and no named reference.
fn inspect_document(
    agent: InspectedAgent,
    package: &pandra_package::Package,
    form: InspectForm,
) -> InspectDocument {
    InspectDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        agent,
        skills: skill_summaries(package),
        removed: removed_items(package),
        hooks: package.manifest().hooks.iter().map(hook_summary).collect(),
        hooks_off: false,
        mcp_servers: inspected_servers(package.manifest(), form),
        environment: inspected_environment(package.manifest()),
        base: None,
        warnings: Vec::new(),
        named_reference: None,
        instructions: package.instructions().map(lossy_text),
        prompt: package.prompt().map(lossy_text),
    }
}

/// `bytes` as text, for display only, any invalid UTF-8 replaced.
fn lossy_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The tag or branch reference `input` names, as a command names it, when the store holds the
/// package of `digest` under it; `None` for a digest, a commit, a local name, or a local path,
/// and for a bare identity that names no default branch the store holds.
///
/// # Errors
///
/// The errors of reading the store.
fn tag_or_branch(cx: &Context, input: &str, digest: &Digest) -> Result<Option<String>, OpError> {
    let (identity, remote) = match Reference::parse(input) {
        Ok(Reference::Oci(oci)) if oci.tag.is_some() && oci.digest.is_none() => {
            (Identity::of_oci(&oci), RemoteRef::of_oci(&oci))
        }
        Ok(Reference::Git(git)) => (Identity::of_git(&git), RemoteRef::of_git(&git)),
        _ => return Ok(None),
    };
    if remote.is_pinned() {
        return Ok(None);
    }
    let key = remote.key();
    let held = Store::open(cx.dirs())?
        .reference_record(&identity)?
        .and_then(|record| record.installed)
        .is_some_and(|held| held.key == key && held.digest == *digest);
    Ok(held.then(|| {
        PackageHolder {
            identity,
            key: Some(key),
            held_by: HeldBy::Installed,
        }
        .command_text()
    }))
}

/// What `reference` names, as [`resolve_agent`] finds it, except that a bare remote identity
/// selects as `--agent` does, from the installed package and the pins of the guild found from the
/// current directory; `run` of a bare Git identity still fetches the default branch.
///
/// # Errors
///
/// The errors of [`resolve_agent`] and of [`select_agent_package`], without the steps that
/// [`agent_inspect`] adds to them.
async fn listed_agent(cx: &Context, reference: &str) -> Result<ResolvedAgent, OpError> {
    let bare = match Reference::parse(reference) {
        Ok(Reference::Oci(oci)) => !oci.is_pinned(),
        Ok(Reference::Git(git)) => git.git_ref.is_none(),
        _ => false,
    };
    if bare {
        return select_agent_package(cx, reference).map(ResolvedAgent::Stored);
    }
    match resolve_agent(cx, reference).await? {
        ResolvedAgent::Remote { input, .. } => match select_agent_package(cx, reference) {
            Ok(agent) => Ok(ResolvedAgent::Stored(agent)),
            Err(error) if error.code() == ErrorCode::AgentNotFound => {
                Err(not_installed_remote(cx, &input))
            }
            Err(error) => Err(error),
        },
        resolved => Ok(resolved),
    }
}

/// An agent with no identity, which its digest approves: a package file, or a package only
/// sessions keep.
fn approved_by_digest(
    cx: &Context,
    reference: String,
    package: &pandra_package::Package,
    digest: Digest,
) -> Result<InspectedAgent, OpError> {
    let subject = ApprovalSubject::Digest(digest);
    Ok(InspectedAgent {
        reference,
        package_digest: digest,
        identities: Vec::new(),
        approval: approval_detail(cx, Some(&subject), package, &digest)?,
        manifest: manifest_value(package),
    })
}

/// The remote identities whose records hold `package`, each with when it was fetched and the
/// state of its registry names, in identity order.
fn remote_identities(
    cx: &Context,
    package: &StoredPackage,
    read: &pandra_package::Package,
) -> Result<Vec<InspectedIdentity>, OpError> {
    let store = Store::open(cx.dirs())?;
    let mut identities = Vec::new();
    for identity in store.remote_identities(package.digest())? {
        let fetched = fetched_package(&store, &identity, package.digest())?;
        let subject = ApprovalSubject::Source(identity.clone());
        let approval = approval_detail(cx, Some(&subject), read, package.digest())?;
        identities.push(InspectedIdentity {
            agent: identity.to_string(),
            origin: None,
            path: None,
            stored_at: fetched.as_ref().map(|fetched| fetched.fetched_at),
            registry_names: fetched.map(|fetched| {
                fetched
                    .registry_names
                    .into_iter()
                    .map(|(name, state)| (name.to_string(), state))
                    .collect()
            }),
            approval,
        });
    }
    Ok(identities)
}

/// The identities the store records for `package`, in name order, each with its approval: a
/// loaded name's is its digest's, and a built one needs none.
fn stored_identities(
    cx: &Context,
    package: &StoredPackage,
    read: &pandra_package::Package,
) -> Result<Vec<InspectedIdentity>, OpError> {
    let names = Store::open(cx.dirs())?.names()?;
    let digest = package.digest();
    names
        .iter()
        .filter(|(_, record)| record.digest == *digest)
        .map(|(name, record)| {
            let (kind, path, approval) = match &record.origin {
                NameOrigin::Build { project_dir } => {
                    (OriginKind::Build, project_dir, not_applicable())
                }
                NameOrigin::Load { file } => {
                    let subject = ApprovalSubject::Digest(*digest);
                    let approval = approval_detail(cx, Some(&subject), read, digest)?;
                    (OriginKind::Load, file, approval)
                }
            };
            Ok(InspectedIdentity {
                agent: name.to_string(),
                origin: Some(kind),
                path: Some(path.clone()),
                stored_at: Some(record.bound_at),
                registry_names: None,
                approval,
            })
        })
        .collect()
}

/// The least approval among `identities` that need one, by how much a run of it would still
/// ask; `None` when none needs one.
fn least_approval(identities: &[InspectedIdentity]) -> Option<ApprovalDetail> {
    let rank = |state: ApprovalState| match state {
        ApprovalState::NotApproved => Some(0),
        ApprovalState::NeedsApproval => Some(1),
        ApprovalState::Covered => Some(2),
        ApprovalState::Approved => Some(3),
        ApprovalState::NotApplicable => None,
    };
    identities
        .iter()
        .filter_map(|identity| rank(identity.approval.state).map(|rank| (rank, &identity.approval)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, approval)| approval.clone())
}

fn manifest_value(package: &pandra_package::Package) -> serde_json::Value {
    serde_json::to_value(package.manifest()).expect("a manifest serializes to JSON")
}

/// What `agent save` is asked for.
#[derive(Debug, Clone)]
pub struct SaveRequest {
    /// The stored agent to write.
    pub reference: String,
    /// The package file to write; a relative path is relative to the current directory.
    pub output: PathBuf,
}

/// Writes a stored agent to a package file without a tag, replacing an existing file atomically.
/// The package is verified against its digest first.
///
/// # Errors
///
/// `not_a_stored_agent` (suggesting `pandra build -o FILE` for a project) for a reference that
/// names a project or a package file, the errors of resolving the reference and of reading the
/// store, and `io_error` when the file cannot be written.
pub async fn agent_save(cx: &Context, request: SaveRequest) -> Result<SaveDocument, OpError> {
    // A digest several identities hold is saved as its bytes, with no tag.
    let (package, identity, tag) =
        if let Some((_, stored)) = held_by_several(cx, &request.reference)? {
            (stored, None, None)
        } else {
            let output = request.output.to_string_lossy();
            let step = |reference: &str| {
                pandra_command(cx, ["agent", "save", reference, "-o", output.as_ref()])
            };
            let resolved = resolve_agent(cx, &request.reference)
                .await
                .map_err(|error| with_reference_steps(error, step))?;
            let agent = require_stored(cx, resolved, &step)?;
            // Only an OCI tag is written as the file's tag; a Git ref, a digest, or a name is none.
            let tag = match (&agent.identity, Reference::parse(&request.reference)) {
                (Identity::Oci(_), Ok(Reference::Oci(oci))) if oci.digest.is_none() => oci.tag,
                _ => None,
            };
            (agent.package, Some(agent.identity), tag)
        };
    let reached = || match &identity {
        Some(identity) => Reached::Agent {
            identity,
            reference: &request.reference,
        },
        None => Reached::Digest,
    };
    let artifact = read_artifact(cx, &package, reached())?;
    let manifest = read_manifest(cx, &package, reached())?;
    let bytes = write_package_file(&artifact, tag.as_deref())?;
    let file = cx.current_dir().join(request.output);
    write_atomic(&file, &bytes, FILE_MODE)?;
    Ok(SaveDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file: SavedFile {
            name: manifest.name.to_string(),
            version: manifest.version,
            path: file.to_string_lossy().into_owned(),
            package_digest: artifact.digest(),
            tag,
        },
        warnings: Vec::new(),
    })
}

/// The stored agent a reference reached, or `not_a_stored_agent`. A project comes with the build
/// command that makes a package file of it.
fn require_stored(
    cx: &Context,
    resolved: ResolvedAgent,
    step: &dyn Fn(&str) -> CommandLine,
) -> Result<StoredAgent, OpError> {
    let (what, remedy) = match resolved {
        ResolvedAgent::Stored(agent) => return Ok(agent),
        ResolvedAgent::Project { dir } => (
            format!("{} is a project directory", Escaped(dir.display())),
            true,
        ),
        ResolvedAgent::PackageFile { path } => (
            format!("{} is a package file", Escaped(path.display())),
            false,
        ),
        ResolvedAgent::Remote { input, .. } => {
            return Err(with_reference_steps(not_installed_remote(cx, &input), step));
        }
    };
    let error = OpError::new(
        ErrorCode::NotAStoredAgent,
        format!("{what}, not an agent in the store"),
    );
    Err(if remedy {
        error.with_remediation(Remediation {
            command: pandra_command(cx, ["build", "-o", "FILE"]),
            needs_user: false,
            description: "build the project into a package file".to_owned(),
        })
    } else {
        error
    })
}
