//! Removing the references and local names of stored agents: the operation behind
//! `pandra agent remove`.

use pandra_fs::{StoreLock, Writes};
use pandra_package::{Digest, Untrusted};
use pandra_protocol::{
    AgentRemoveDocument, ErrorCode, Identity, Issue, LocalName, Reference, RemovedReference,
    SCHEMA_VERSION,
};
use pandra_state::{
    ApprovalSubject, Approvals, Force, HeldBy, NameOrigin, OlderKind, OlderRecord, PackageHolder,
    PackageUsers, PendingRemoval, Pin, ReferenceRecord, Release, RemoteRef, RemovedRemote, Store,
    StoreError,
};
use serde_json::json;

use super::require_stored;
use crate::approval::removed_entry;
use crate::pull::without_tag;
use crate::remedy::pandra_command;
use crate::resolve::{
    bare_name_not_found, by_name, installed_named, not_installed, pins_of, record_pins, resolve_in,
    with_list_step, with_reference_steps,
};
use crate::store::{finish, kept_for_record, lock_store, package_users};
use crate::{Context, OpError, Remediation};

/// What `agent remove` is asked for.
#[derive(Debug, Clone)]
pub struct AgentRemoveRequest {
    /// The references to remove, in the order given.
    pub references: Vec<String>,
    /// Whether to remove the last reference or local name of a package that sessions use, and
    /// every holder of a pinned package that has several.
    pub force: Force,
}

/// Removes the reference or local name each reference names, under one store-wide lock. A package
/// goes with its last one, and so does an approval: that of a source with the last reference of
/// its identity, and that of a digest with the last local name `pandra agent load` gave it. Each
/// removed approval is the `approval_removed` of the reference or name whose removal took it.
///
/// Every reference is tried; those that fail are reported together in one error, whose `details`
/// hold the references that were removed (`{"removed": [...]}`), in the order of the references;
/// a single failure keeps its own details and steps beside them. An approval that cannot be
/// removed is such a failure, after its reference's removal. With `force`, the holders of a
/// digest are removed in order, and only the last one reports that the package was deleted, and a
/// local name's entry or a remote identity's record of an older form is removed without reading
/// it: its package and its approval stay, and its entry has no digest.
///
/// # Errors
///
/// `agent_not_found`, `not_a_stored_agent`, `name_moved`, `several_references`, `package_in_use`,
/// and the errors of resolving references and of the store; with several failures, the code of
/// the first.
pub async fn agent_rm(
    cx: &Context,
    request: AgentRemoveRequest,
) -> Result<AgentRemoveDocument, OpError> {
    agent_rm_writing(cx, request)
        .await
        .map(|(document, _writes)| document)
}

/// [`agent_rm`], with the writes it started on the context's cancel token once it holds the
/// store's lock, so a caller that writes more after it, such as the configuration's save, keeps
/// them counted until it drops them: a cancel before that point removes nothing, and one after
/// it waits for the writes.
///
/// # Errors
///
/// As [`agent_rm`], and `interrupted` for a cancel before its first write.
pub(crate) async fn agent_rm_writing(
    cx: &Context,
    request: AgentRemoveRequest,
) -> Result<(AgentRemoveDocument, Writes), OpError> {
    cx.cancel().check()?;
    // When the records alone refuse every AGENT, nothing is opened, locked, or created.
    let read_only = Store::read_only(cx.dirs());
    // `--force` removes a name whose entry is of an older form; the lock's reading decides.
    let older = match request.force {
        Force::Yes => read_only.older_names().unwrap_or_default(),
        Force::No => Vec::new(),
    };
    let refused: Vec<OpError> = request
        .references
        .iter()
        .filter_map(|input| {
            let Ok(Reference::LocalName(name)) = Reference::parse(input) else {
                return None;
            };
            if older.contains(&name) {
                return None;
            }
            let error = resolve_bare(cx, &read_only, &name).err()?;
            Some(with_force_step(cx, input, error))
        })
        .collect();
    if !refused.is_empty() && refused.len() == request.references.len() {
        return Err(failed(refused, &[], Vec::new()));
    }
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let lock = lock_store(cx, &locks).await?;
    // The last point a cancel stops the removal, after the wait for the lock.
    let writes = cx.cancel().start_writes()?;
    let mut remover = Remover {
        cx,
        store: &store,
        lock: &lock,
        users: package_users(cx),
        force: request.force,
        removed: Vec::new(),
        warnings: Vec::new(),
        pending: Vec::new(),
        approval_failures: Vec::new(),
    };
    let mut failures = Vec::new();
    for input in &request.references {
        if let Err(error) = remover.remove_reference(input) {
            failures.push(with_force_step(cx, input, error));
        }
        failures.append(&mut remover.approval_failures);
    }
    let Remover {
        removed,
        warnings,
        pending,
        ..
    } = remover;
    drop(lock);
    for pending in pending {
        finish(Some(pending));
    }

    if failures.is_empty() {
        return Ok((
            AgentRemoveDocument {
                schema_version: SCHEMA_VERSION.to_owned(),
                removed,
                warnings,
            },
            writes,
        ));
    }
    Err(failed(failures, &removed, warnings))
}

/// The one error of `failures`, with the references that were `removed` and the `warnings`: a
/// single failure keeps its own details and steps; several give the first one's code, every
/// message, and each step once.
pub(crate) fn failed(
    mut failures: Vec<OpError>,
    removed: &[RemovedReference],
    warnings: Vec<Issue>,
) -> OpError {
    if failures.len() == 1 {
        return failures
            .remove(0)
            .with_detail("removed", json!(removed))
            .with_issues(warnings);
    }
    let code = failures[0].code();
    let messages: Vec<String> = failures.iter().map(ToString::to_string).collect();
    // Each failure's steps, a step that several give once, such as the removal of the session
    // whose record refuses them all.
    let mut steps: Vec<Remediation> = Vec::new();
    for step in failures.iter().flat_map(OpError::remediation) {
        if !steps.contains(step) {
            steps.push(step.clone());
        }
    }
    OpError::new(code, messages.join("; "))
        .with_details(json!({ "removed": removed }))
        .with_issues(warnings)
        .with_remediations(steps)
}

/// `error` with the step that forces the removal of `input` first, when `--force` would remove
/// it: a package that several references hold, or the last name of one that sessions use or a
/// session record that cannot be used may name. First, so that taking the steps in order removes
/// the name before the record's session, and the package stays as the step says.
fn with_force_step(cx: &Context, input: &str, error: OpError) -> OpError {
    let Some(step) = force_step(cx, input, &error) else {
        return error;
    };
    let others = error.remediation().to_vec();
    error
        .without_remediation()
        .with_remediation(step)
        .with_remediations(others)
}

/// Whether `--force` overrides the refusal `error` of `agent remove`: a package that several
/// references hold, the last name of one that sessions use, and a session record that cannot be
/// used. A store record's error, which names the record in `details.record`, has a step of its
/// own instead.
pub fn force_overrides(error: &OpError) -> bool {
    let store_record = error
        .details()
        .is_some_and(|details| details.get("record").is_some());
    !store_record
        && matches!(
            error.code(),
            ErrorCode::SeveralReferences | ErrorCode::PackageInUse | ErrorCode::RecordInvalid
        )
}

/// The step that removes `input` with `--force`, after the refusal `error`, when `--force`
/// overrides it.
fn force_step(cx: &Context, input: &str, error: &OpError) -> Option<Remediation> {
    if !force_overrides(error) {
        return None;
    }
    let (needs_user, description) = match error.code() {
        // It removes references the user did not name.
        ErrorCode::SeveralReferences => (
            true,
            "remove the package with every reference and local name that holds it",
        ),
        ErrorCode::PackageInUse => (
            false,
            "remove it anyway; the package goes with its last session",
        ),
        // Only a session record that cannot be used refuses a removal with this code.
        ErrorCode::RecordInvalid => (
            false,
            "remove it without removing the session, keeping the package until the record is gone",
        ),
        _ => return None,
    };
    Some(Remediation {
        command: pandra_command(cx, ["agent", "remove", input, "--force"]),
        needs_user,
        description: description.to_owned(),
    })
}

/// The state of one `agent remove` while it holds the store-wide lock.
struct Remover<'a, 'lock> {
    cx: &'a Context,
    store: &'a Store,
    lock: &'a StoreLock<'lock>,
    users: Box<dyn PackageUsers>,
    force: Force,
    removed: Vec<RemovedReference>,
    /// A `package_kept` warning for each package a removal kept because a session record cannot
    /// be used.
    warnings: Vec<Issue>,
    pending: Vec<PendingRemoval>,
    /// The failures to find or to remove the approvals the last removal left behind.
    approval_failures: Vec<OpError>,
}

/// The failure of `input`, a reference the store does not hold, with the step that lists what it
/// holds.
fn not_held(cx: &Context, input: &str) -> OpError {
    OpError::new(
        ErrorCode::AgentNotFound,
        format!("{} is not in the store", Untrusted(input)),
    )
    .with_remediation(Remediation {
        command: pandra_command(cx, ["agent", "list"]),
        needs_user: false,
        description: "list the agents in the store".to_owned(),
    })
}

/// What a bare name names for `agent remove`.
enum Bare {
    /// Its local name.
    Name,
    /// The installed reference of the one installed agent of this identity with that short name.
    Installed(Identity),
}

/// What the bare name `name` names in `store`, read from its records alone.
///
/// # Errors
///
/// `agent_ambiguous` with the step that removes the reference the user chooses, and
/// [`bare_name_not_found`]'s refusals.
fn resolve_bare(cx: &Context, store: &Store, name: &LocalName) -> Result<Bare, OpError> {
    if store.names()?.get(name).is_some() {
        return Ok(Bare::Name);
    }
    let installed = installed_named(store, name.as_str()).map_err(|error| {
        with_reference_steps(error, |reference| {
            pandra_command(cx, ["agent", "remove", reference])
        })
    })?;
    match installed {
        Some(record) => Ok(Bare::Installed(record.identity)),
        None => Err(bare_name_not_found(cx, store, name.clone())),
    }
}

/// What a removal that found nothing to remove named.
#[derive(Clone, Copy)]
enum Named<'a> {
    Digest(&'a Digest),
    Remote(&'a Identity, &'a RemoteRef),
}

/// How a reference that names an identity but none of its references was written: as the bare
/// identity, or with a tag or Git ref the store has not installed.
#[derive(Clone, Copy)]
enum Miss {
    Bare,
    Tagged,
}

impl Remover<'_, '_> {
    fn remove_reference(&mut self, input: &str) -> Result<(), OpError> {
        if self.force == Force::Yes && self.remove_older(input)? {
            return Ok(());
        }
        match Reference::parse(input) {
            Ok(Reference::LocalName(name)) => self.remove_bare(&name),
            Ok(Reference::PinnedLocalName { name, digest }) => {
                // The name must still hold the digest it is pinned to.
                by_name(self.store, name, Some(digest))?;
                self.remove_package(&digest).map_err(OpError::from)
            }
            Ok(Reference::Digest(digest)) => self
                .remove_package(&digest)
                .map_err(|error| self.not_found(input, Named::Digest(&digest), error)),
            // The identity `agent list` shows for a tag: its installed reference is the step.
            Ok(Reference::Oci(oci)) if !oci.is_pinned() => Err(self
                .held_references(input, &Identity::of_oci(&oci), Miss::Bare)
                .unwrap_or_else(|| without_tag(input))),
            Ok(Reference::Oci(oci)) => {
                self.remove_remote(input, &Identity::of_oci(&oci), &RemoteRef::of_oci(&oci))
            }
            Ok(Reference::Git(git)) => {
                self.remove_remote(input, &Identity::of_git(&git), &RemoteRef::of_git(&git))
            }
            // A path, or text that is no reference: resolving it only produces the error that
            // says why it names nothing to remove.
            _ => Err(
                match resolve_in(self.cx, input, Some((self.lock, &*self.users))).and_then(
                    |resolved| {
                        let step = |reference: &str| {
                            pandra_command(self.cx, ["agent", "remove", reference])
                        };
                        require_stored(self.cx, resolved, &step)
                    },
                ) {
                    Err(error) => error,
                    Ok(_) => OpError::new(
                        ErrorCode::NotAStoredAgent,
                        format!("`{}` names no identity to remove", Untrusted(input)),
                    ),
                },
            ),
        }
    }

    /// Removes the record of an older form that `input` names, without reading it: the entry of a
    /// local name, or the whole record of an OCI or Git identity, whatever tag or ref `input`
    /// gives. `false` when `input` names no such record.
    fn remove_older(&mut self, input: &str) -> Result<bool, OpError> {
        let identity = match Reference::parse(input) {
            Ok(Reference::LocalName(name)) => Identity::LocalName(name),
            Ok(Reference::Oci(oci)) => Identity::of_oci(&oci),
            Ok(Reference::Git(git)) => Identity::of_git(&git),
            _ => return Ok(false),
        };
        if let Identity::LocalName(name) = &identity {
            if !self.store.older_names()?.contains(name) {
                return Ok(false);
            }
            self.store
                .remove_older_names(self.lock, std::slice::from_ref(name))?;
        } else {
            let older = matches!(
                self.store.reference_record(&identity),
                Err(StoreError::OlderForm(OlderRecord {
                    kind: OlderKind::Reference(_),
                    ..
                }))
            );
            if !older {
                return Ok(false);
            }
            self.store.remove_older_reference(self.lock, &identity)?;
        }
        self.removed.push(RemovedReference {
            reference: input.to_owned(),
            agent: identity.to_string(),
            name: identity.to_string(),
            version: None,
            package_digest: None,
            package_deleted: false,
            approval_removed: None,
        });
        Ok(true)
    }

    /// Removes what the bare name `name` names, as a run resolves it: its local name, else the
    /// installed reference of the one installed agent whose short name it is. A name that only
    /// pins hold is refused with them and no step, since no command removes a pin its lockfile
    /// still names.
    fn remove_bare(&mut self, name: &LocalName) -> Result<(), OpError> {
        match resolve_bare(self.cx, self.store, name)? {
            Bare::Name => self.remove(name, None),
            Bare::Installed(identity) => {
                let (removed, pending) =
                    self.store
                        .remove_installed(self.lock, &identity, self.force, &*self.users)?;
                self.report(&removed, pending);
                Ok(())
            }
        }
    }

    /// Removes the package `digest` with every reference and local name that holds it.
    fn remove_package(&mut self, digest: &Digest) -> Result<(), StoreError> {
        let (removed, pending) =
            self.store
                .remove_pinned_package(self.lock, digest, self.force, &*self.users)?;
        self.report(&removed, pending);
        Ok(())
    }

    /// Removes the tag, ref, or default branch `remote` of `identity`, which `input` names.
    fn remove_remote(
        &mut self,
        input: &str,
        identity: &Identity,
        remote: &RemoteRef,
    ) -> Result<(), OpError> {
        let (removed, pending) = self
            .store
            .remove_remote_reference(self.lock, identity, remote, self.force, &*self.users)
            .map_err(|error| self.not_found(input, Named::Remote(identity, remote), error))?;
        self.report(&removed, pending);
        Ok(())
    }

    /// `error` as the removal of `input`, which names `named`, reports it: a reference the store
    /// does not hold is named as the user typed it. A tag or Git ref, or a bare Git reference,
    /// that is not installed is refused with its identity's installed reference or pins, and a
    /// digest, or a reference pinned to one or to a commit, that only pins hold with those pins.
    fn not_found(&self, input: &str, named: Named<'_>, error: StoreError) -> OpError {
        if !matches!(error, StoreError::ReferenceNotFound { .. }) {
            return error.into();
        }
        let refusal = match named {
            Named::Digest(digest) => self.pinned_only(input, |_, pin| pin.digest == *digest),
            Named::Remote(identity, RemoteRef::PinnedDigest(digest)) => self
                .pinned_only(input, |record, pin| {
                    record.identity == *identity && pin.digest == *digest
                }),
            Named::Remote(identity, RemoteRef::PinnedCommit(commit)) => {
                self.pinned_only(input, |record, pin| {
                    record.identity == *identity
                        && record
                            .packages
                            .get(&pin.digest)
                            .and_then(|entry| entry.commit.as_deref())
                            == Some(commit.as_str())
                })
            }
            Named::Remote(identity, RemoteRef::DefaultBranch) => {
                self.held_references(input, identity, Miss::Bare)
            }
            Named::Remote(identity, RemoteRef::Tag(_) | RemoteRef::GitRef(_)) => {
                self.held_references(input, identity, Miss::Tagged)
            }
        };
        refusal.unwrap_or_else(|| not_held(self.cx, input))
    }

    /// The refusal of `input` when the pins `matches` picks hold what it names, with no step,
    /// since no command removes a pin its lockfile still names; `None` when no pin does.
    fn pinned_only(
        &self,
        input: &str,
        matches: impl Fn(&ReferenceRecord, &Pin) -> bool,
    ) -> Option<OpError> {
        match pins_of(self.store, matches) {
            Ok(pins) => (!pins.is_empty()).then(|| not_installed(input, &pins)),
            Err(error) => Some(error),
        }
    }

    /// The refusal of `input`, which names `identity` but no reference the store holds, as
    /// `miss` says: naming its installed reference, with a step that removes it, or when it has
    /// none, the pins that hold it, with no step, since no command removes a pin its lockfile
    /// still names; `None` when the store has no record of `identity`, or one that holds neither.
    fn held_references(&self, input: &str, identity: &Identity, miss: Miss) -> Option<OpError> {
        let record = match self.store.reference_record(identity) {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(error) => return Some(error.into()),
        };
        let Some(held) = &record.installed else {
            let pins = record_pins(&record, |_| true);
            return (!pins.is_empty()).then(|| not_installed(input, &pins));
        };
        let holder = PackageHolder {
            identity: record.identity.clone(),
            key: Some(held.key.clone()),
            held_by: HeldBy::Installed,
        };
        let text = holder.command_text();
        let refusal = match miss {
            Miss::Bare => OpError::new(
                ErrorCode::AgentNotFound,
                format!(
                    "{} is not a reference the store holds; remove its reference: {}",
                    Untrusted(input),
                    Untrusted(&text)
                ),
            )
            .with_details(json!({ "references": [text] })),
            Miss::Tagged => OpError::new(
                ErrorCode::AgentNotFound,
                format!(
                    "{} is not installed; {} is installed under {}",
                    Untrusted(input),
                    Untrusted(identity.to_string()),
                    Untrusted(&text)
                ),
            )
            .with_details(json!({ "installed": text })),
        };
        let blocked = match self
            .store
            .removal_refusal(self.lock, &record, &holder, &*self.users)
        {
            Ok(blocked) => blocked,
            Err(error) => return Some(error.into()),
        };
        // The step runs as given, and carries `--force` when the removal would refuse it.
        let step = blocked
            .and_then(|refusal| force_step(self.cx, &text, &OpError::from(refusal)))
            .unwrap_or_else(|| Remediation {
                command: pandra_command(self.cx, ["agent", "remove", &text]),
                needs_user: false,
                description: "remove this reference".to_owned(),
            });
        Some(refusal.with_remediation(step))
    }

    /// One removed reference per holder `removed` lists, with the approvals they were the last to
    /// show; only the last says whether the package was deleted.
    fn report(&mut self, removed: &RemovedRemote, pending: Option<PendingRemoval>) {
        let first = self.removed.len();
        let last = removed.holders.len().saturating_sub(1);
        for (index, holder) in removed.holders.iter().enumerate() {
            let agent = holder.identity.to_string();
            let (name, version) = self.package_name(&removed.digest, pending.as_ref(), &agent);
            self.removed.push(RemovedReference {
                reference: holder.command_text(),
                agent,
                name,
                version,
                package_digest: Some(removed.digest),
                package_deleted: index == last && removed.release == Release::Deleted,
                approval_removed: None,
            });
        }
        self.warnings
            .extend(kept_for_record(&removed.digest, &removed.release));
        self.pending.extend(pending);
        self.remove_approvals(first, removed);
    }

    /// Removes the approvals that the holders of `removed`, just removed, were the last to show,
    /// and puts each on the entry of the holder whose removal took it; `first` is the index in
    /// `self.removed` of the first holder's entry. A failure is kept in `approval_failures`, and
    /// the next approval is still removed.
    fn remove_approvals(&mut self, first: usize, removed: &RemovedRemote) {
        let subjects = match approvals_left_behind(self.store, removed) {
            Ok(subjects) => subjects,
            Err(error) => {
                self.approval_failures.push(error.into());
                return;
            }
        };
        // Read-only, so that no approval directory is created to remove nothing from it.
        let approvals = Approvals::read_only(self.cx.dirs());
        for (index, subject) in subjects {
            match approvals.remove(self.lock, &subject) {
                Ok(Some(removed)) => {
                    self.removed[first + index].approval_removed =
                        Some(removed_entry(subject, removed));
                }
                Ok(None) => {}
                Err(error) => self.approval_failures.push(error.into()),
            }
        }
    }

    fn remove(
        &mut self,
        name: &LocalName,
        expected: Option<&pandra_package::Digest>,
    ) -> Result<(), OpError> {
        let (removed, pending) = self
            .store
            .remove_name(self.lock, name, expected, self.force, &*self.users)
            .map_err(|error| with_list_step(self.cx, error.into()))?;
        let loaded = matches!(removed.origin, NameOrigin::Load { .. });
        let removed = RemovedRemote {
            digest: removed.digest,
            holders: vec![PackageHolder {
                identity: Identity::LocalName(name.clone()),
                key: None,
                held_by: HeldBy::LocalName,
            }],
            last_loaded_name: loaded.then(|| name.clone()),
            release: removed.release,
        };
        self.report(&removed, pending);
        Ok(())
    }

    /// The manifest's name and version of the removed package: from the pending removal when the
    /// package went, otherwise from the store. A manifest that does not read leaves the identity,
    /// without a version.
    fn package_name(
        &self,
        digest: &pandra_package::Digest,
        pending: Option<&PendingRemoval>,
        identity: &str,
    ) -> (String, Option<String>) {
        let manifest = match pending {
            Some(pending) => pending.package().manifest().ok(),
            None => self
                .store
                .package(digest)
                .ok()
                .flatten()
                .and_then(|package| package.manifest().ok()),
        };
        manifest.map_or_else(
            || (identity.to_owned(), None),
            |manifest| (manifest.name.to_string(), manifest.version),
        )
    }
}

/// The approvals that the holders `removed` lists, just removed, were the last to show, each with
/// the index in `removed.holders` of the holder that takes it, in index order: the approval of
/// each remote identity the store now holds no installed reference or pin of, on its last holder,
/// and the approval
/// of the digest when a removed holder was a name `pandra agent load` gave it and no such name is
/// left, on the last of those. The holders list each identity's references together, as the
/// store's removals give them.
///
/// # Errors
///
/// The errors of reading a reference record or the local names.
fn approvals_left_behind(
    store: &Store,
    removed: &RemovedRemote,
) -> Result<Vec<(usize, ApprovalSubject)>, StoreError> {
    let RemovedRemote {
        digest,
        holders,
        last_loaded_name,
        ..
    } = removed;
    let mut left = Vec::new();
    let mut last_loaded = None;
    for (index, holder) in holders.iter().enumerate() {
        if let Identity::LocalName(name) = &holder.identity {
            if last_loaded_name.as_ref() == Some(name) {
                last_loaded = Some(index);
            }
            continue;
        }
        let last_of_identity = holders
            .get(index + 1)
            .is_none_or(|next| next.identity != holder.identity);
        // A fetch entry alone holds nothing; a pin keeps the source's approval.
        let held = store
            .reference_record(&holder.identity)?
            .is_some_and(|record| record.installed.is_some() || !record.pins.is_empty());
        if last_of_identity && !held {
            left.push((index, ApprovalSubject::Source(holder.identity.clone())));
        }
    }
    if let Some(index) = last_loaded {
        let names = store.names()?;
        let loaded_left = names.iter().any(|(_, record)| {
            record.digest == *digest && matches!(record.origin, NameOrigin::Load { .. })
        });
        if !loaded_left {
            left.push((index, ApprovalSubject::Digest(*digest)));
        }
    }
    Ok(left)
}
