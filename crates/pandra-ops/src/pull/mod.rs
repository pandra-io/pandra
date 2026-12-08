//! `pandra pull`: fetching a remote agent into the store, verified before anything is written,
//! with the reference it was pulled under recorded so that the store keeps it. Pulling never
//! approves; it reports whether the package is approved.

pub(crate) mod git;
mod installed;
mod oci;

use std::collections::BTreeMap;

use pandra_fs::NetworkMode;
use pandra_mcp::{RegistryClient, RegistryError};
use pandra_package::{AgentName, Digest, Package, ServerName, Untrusted};
use pandra_protocol::{
    ErrorCode, Event, Identity, Issue, IssueCode, NotVerifiedReason, Phase, PullDocument,
    PulledAgent, PulledPackage, Reference, RegistryNameState, Replaced, SCHEMA_VERSION, Timestamp,
    command_reference,
};
use pandra_state::{
    ApprovalSubject, FetchHolder, MovedFrom, PendingRemoval, RecordedFetch, RemoteRef, Staged,
    Store, StoreError, StoredPackage,
};
use serde_json::json;

use crate::agents::BuildChain;
use crate::approval::{approval_facts, approval_summary, coverage_of, detail_of, skill_md_of};
use crate::net::{Net, naming_source};
use crate::resolve::{not_a_reference, recorded_package, shared_names};
use crate::store::{finish, kept_for_record, lock_store};
use crate::unreadable::{Reached, read_package, unreadable_error};
use crate::{Context, OpError};
use pandra_fs::StoreLock;

pub(crate) use git::{LockedAgentPin, pull_git};
pub(crate) use installed::replaced_line;
pub(crate) use oci::pull_oci;

/// A remote package in the store, and how it got there.
#[derive(Debug)]
pub(crate) struct Fetched {
    /// The identity it was pulled under.
    pub identity: Identity,
    /// The reference that names exactly this package: `<identity>@sha256:<hex>` for OCI,
    /// `<identity>@<commit>` for Git.
    pub pinned_reference: String,
    /// The stored package.
    pub package: StoredPackage,
    /// The package as the lookup or the fetch already read it, so the caller reads it once.
    pub read: Option<Box<Package>>,
    /// Its digest.
    pub digest: Digest,
    /// Its manifest `name`, `None` when the record of an earlier fetch did not keep it.
    pub name: Option<AgentName>,
    /// The commit it was built from, for Git.
    pub commit: Option<String>,
    /// The state of each MCP server's registry name, as recorded.
    pub registry_names: BTreeMap<ServerName, RegistryNameState>,
    /// Whether the reference already named this package, so nothing was downloaded.
    pub unchanged: bool,
    /// Whether what the fetch holds the package by already holds it under the reference, so
    /// recording it changes nothing.
    pub keyed: bool,
    /// What this fetch warned about: the Git build's warnings, then the registry check's, then a
    /// `package_kept` warning when the package a moved reference named stays; only that last one
    /// when nothing was fetched (the record, or a tag or commit that did not move, answered).
    pub warnings: Vec<Issue>,
    /// The package a moved reference released, whose files the caller deletes with
    /// [`finish`] once it no longer reads them.
    pub pending: Option<PendingRemoval>,
    /// The identity's installed reference that recording the fetch replaced with another one.
    pub replaced: Option<Replaced>,
    /// With [`Recording::OnAccept`], what the store does not hold yet: the staged package, if
    /// the store lacked it, and the record to write once the caller accepts the fetch.
    pub deferred: Option<DeferredRecord>,
}

/// When a fetch writes the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recording {
    /// At once, as `pull` and a run do.
    Now,
    /// Once the caller accepts what was fetched, with [`DeferredRecord::record`]: a base that
    /// `add --base` or `lock` pins, whose update can still be refused, and which a refusal must
    /// leave the store as it was.
    OnAccept,
}

/// A fetch the store has not recorded yet.
#[derive(Debug)]
pub(crate) struct DeferredRecord {
    /// The package, staged when the store did not hold it.
    staged: Option<Staged>,
    /// The record to write.
    fetch: RecordedFetch,
}

impl DeferredRecord {
    /// The registry-name states the fetch found.
    pub(crate) fn registry_names(&self) -> &BTreeMap<ServerName, RegistryNameState> {
        &self.fetch.registry_names
    }

    /// Publishes the staged package and writes the record, under the store-wide lock. Returns
    /// the package a moved reference released, which the caller deletes with [`finish`].
    ///
    /// # Errors
    ///
    /// The errors of taking the lock and of [`DeferredRecord::record_locked`].
    pub(crate) async fn record(self, cx: &Context) -> Result<Option<PendingRemoval>, OpError> {
        let store = Store::open(cx.dirs())?;
        let locks = store.lock_dir()?;
        let lock = lock_store(cx, &locks).await?;
        self.record_locked(cx, &store, &lock)
    }

    /// Refuses the record as [`Store::check_fetch`] does, writing nothing.
    ///
    /// # Errors
    ///
    /// `record_too_large`, and the errors of reading the store.
    pub(crate) fn check(&self, store: &Store, lock: &StoreLock<'_>) -> Result<(), OpError> {
        Ok(store.check_fetch(lock, &self.fetch)?)
    }

    /// As [`DeferredRecord::record`], under the store-wide `lock` the caller holds: refused
    /// before the package is published when the record would be too large.
    ///
    /// # Errors
    ///
    /// `record_too_large`, and the errors of publishing and recording.
    pub(crate) fn record_locked(
        self,
        cx: &Context,
        store: &Store,
        lock: &StoreLock<'_>,
    ) -> Result<Option<PendingRemoval>, OpError> {
        store.check_fetch(lock, &self.fetch)?;
        if let Some(staged) = self.staged {
            store.publish(lock, staged)?;
        }
        let recorded = installed::record(cx, store, lock, &self.fetch)?;
        // The command that accepts the fetch has no document for the warning.
        if let Some(warning) = recorded.warning {
            cx.emit(Event::Warning(warning));
        }
        Ok(recorded.pending)
    }
}

/// The `package_kept` warning when the package a reference `moved` from stays because a session
/// record cannot be used.
fn kept_warning(moved: Option<&MovedFrom>) -> Option<Issue> {
    moved.and_then(|moved| {
        let release = moved.release.as_ref()?;
        kept_for_record(&moved.previous, release)
    })
}

impl Fetched {
    /// The package, as the lookup or the fetch read it, or read from the store now; `reached`
    /// names it when it cannot be read.
    ///
    /// # Errors
    ///
    /// As [`read_package`].
    pub(crate) fn take_package(
        &mut self,
        cx: &Context,
        reached: Reached<'_>,
    ) -> Result<Package, OpError> {
        match self.read.take() {
            Some(package) => Ok(*package),
            None => read_package(cx, &self.package, reached),
        }
    }

    /// Emits each of the fetch's warnings as an event, for a command whose document has no
    /// place for them.
    pub(crate) fn emit_warnings(&self, cx: &Context) {
        for warning in &self.warnings {
            cx.emit(Event::Warning(warning.clone()));
        }
    }
}

/// What `pull` is asked for.
#[derive(Debug, Clone)]
pub struct PullRequest {
    /// The remote reference as typed.
    pub reference: String,
}

/// Fetches a remote agent into the store and reports what it is and whether it is approved.
///
/// # Errors
///
/// `usage_error` for a local reference, `reference_without_tag` for an OCI reference without a
/// tag or digest, `offline_unavailable` for anything but a recorded pinned reference with
/// `--offline`, and the errors of the registry, the Git server, verification, and the store.
pub async fn pull(cx: &Context, request: PullRequest) -> Result<PullDocument, OpError> {
    let input = request.reference.as_str();
    let reference = Reference::parse(input).map_err(|error| not_a_reference(cx, input, error))?;
    match &reference {
        Reference::LocalPath(_)
        | Reference::LocalName(_)
        | Reference::PinnedLocalName { .. }
        | Reference::Digest(_) => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!(
                    "`{}` is not a remote reference; build a local project with `pandra build` or load a package file with `pandra agent load`",
                    Untrusted(input)
                ),
            ));
        }
        Reference::Oci(oci) if oci.digest.is_none() && oci.tag.is_none() => {
            return Err(without_tag(input));
        }
        Reference::Oci(_) | Reference::Git(_) => {}
    }
    // Read before the install, so a record the shared-name warning cannot read refuses the pull
    // before it changes anything; the pull changes no other identity's record.
    let store = Store::read_only(cx.dirs());
    let (records, names) = (store.reference_records()?, store.names()?);
    let net = Net::new(cx);
    let mut fetched = Box::pin(fetch_remote(cx, &net, &reference)).await?;
    finish(fetched.pending.take());
    let package = fetched.take_package(cx, Reached::Fetched { reference: input })?;
    let pulled = pulled_package(cx, input, &fetched, &package)?;
    let mut warnings = fetched.warnings;
    if let Some(name) = &fetched.name {
        warnings.extend(shared_names(
            &records,
            &names,
            &fetched.identity,
            name.as_str(),
        ));
    }
    Ok(PullDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        pulled: PulledAgent {
            package: pulled,
            replaced: fetched.replaced,
        },
        warnings,
    })
}

/// What `pandra pull` reports about `fetched`, whose read package is `package`, pulled as
/// `input`, a remote reference: the reference with the tag, digest, or ref `input` names, what
/// the package contains, and whether it is approved.
///
/// # Errors
///
/// The errors of reading the approval records.
pub(crate) fn pulled_package(
    cx: &Context,
    input: &str,
    fetched: &Fetched,
    package: &Package,
) -> Result<PulledPackage, OpError> {
    let suffix = match Reference::parse(input) {
        Ok(Reference::Oci(oci)) => match (&oci.digest, &oci.tag) {
            (Some(digest), _) => format!("@{digest}"),
            (None, Some(tag)) => format!(":{tag}"),
            (None, None) => String::new(),
        },
        Ok(Reference::Git(git)) => git
            .git_ref
            .as_ref()
            .map_or_default(|git_ref| format!("@{git_ref}")),
        Ok(_) | Err(_) => String::new(),
    };
    let facts = approval_facts(
        package.manifest(),
        package.tree(),
        |skill| skill_md_of(package, skill),
        &fetched.digest,
    );
    let subject = ApprovalSubject::Source(fetched.identity.clone());
    let (coverage, record) = coverage_of(cx, &subject, &facts)?;
    let summary = approval_summary(
        package,
        &fetched.digest,
        input,
        Some(&fetched.registry_names),
    );
    Ok(PulledPackage {
        reference: format!("{}{suffix}", command_reference(&fetched.identity)),
        agent: fetched.identity.to_string(),
        package_digest: fetched.digest,
        revision: fetched.commit.clone(),
        unchanged: fetched.unchanged,
        summary,
        approval: detail_of(&coverage, record.as_ref()),
    })
}

/// The error for an OCI reference `input` with neither a tag nor a digest.
pub(crate) fn without_tag(input: &str) -> OpError {
    let input = Untrusted(input);
    OpError::new(
        ErrorCode::ReferenceWithoutTag,
        format!("{input} names no tag or digest; add one, for example {input}:1.2.0"),
    )
}

/// Fetches the remote package `reference` names into the store, or finds it there, and installs
/// it.
///
/// # Errors
///
/// `usage_error` for a reference that is not remote, and the errors of [`pull_oci`] and
/// [`pull_git`].
pub(crate) async fn fetch_remote(
    cx: &Context,
    net: &Net<'_>,
    reference: &Reference,
) -> Result<Fetched, OpError> {
    let recording = Recording::Now;
    let holder = &FetchHolder::Installed;
    match reference {
        Reference::Oci(oci) => pull_oci(cx, net, oci, None, recording, holder, |_| Ok(())).await,
        Reference::Git(git) => {
            let budget = &mut cx.read_budget();
            Box::pin(pull_git(
                cx,
                net,
                git,
                None,
                None,
                None,
                &BuildChain::default(),
                budget,
                recording,
                holder,
                |_, _| Ok(()),
            ))
            .await
        }
        Reference::LocalPath(_)
        | Reference::LocalName(_)
        | Reference::PinnedLocalName { .. }
        | Reference::Digest(_) => Err(OpError::new(
            ErrorCode::UsageError,
            "only a remote reference can be fetched",
        )),
    }
}

/// The error for a package built from `source` whose digest `built` is not the `pinned` one that
/// `lockfile` (`pandra.lock` or `pandra-guild.lock`) pins.
pub(crate) fn digest_mismatch(
    source: &str,
    built: &Digest,
    pinned: &Digest,
    lockfile: &str,
) -> OpError {
    OpError::new(
        ErrorCode::DigestMismatch,
        format!(
            "{} builds another package than {lockfile} pins ({built}, not {pinned})",
            Untrusted(source)
        ),
    )
}

/// What the records decide before any request.
pub(crate) enum Before {
    /// The recorded package answers the pull: a pinned reference that is recorded, read.
    Done(Fetched),
    /// The pull asks the server, knowing what the reference names now, if anything, unread: a
    /// tag or branch that has moved reads nothing of the package it named, and one that has not
    /// moved answers through [`readable`].
    Fetch(Option<Fetched>),
}

/// Decides from the records alone, before any request, whether a pull of `remote` under
/// `identity` for `holder` needs the server, which it does when the recorded package cannot be
/// read; nothing is recorded here. `text` is the reference as the user would type it, and
/// `source` a base's source as its definition writes it, which names the fetch in its place.
/// Announces the fetch when it does.
///
/// # Errors
///
/// `offline_unavailable` with `--offline` unless a pinned reference is recorded, and the errors of
/// [`readable`].
pub(crate) fn before_fetching(
    cx: &Context,
    store: &Store,
    identity: &Identity,
    remote: &RemoteRef,
    text: &str,
    source: Option<&str>,
    holder: &FetchHolder,
) -> Result<Before, OpError> {
    let known = match recorded(store, identity, remote, holder)? {
        Some(fetched) if remote.is_pinned() => match readable(fetched)? {
            Some(fetched) => return Ok(Before::Done(fetched)),
            // A pin whose package cannot be read is fetched again.
            None => None,
        },
        known => known,
    };
    if cx.network() == NetworkMode::Offline {
        let offline = OpError::new(
            ErrorCode::OfflineUnavailable,
            format!(
                "cannot fetch {} with --offline; pull it online first",
                Untrusted(text)
            ),
        );
        // A base is fetched by the command that builds on it, so it names no pull of its own.
        return Err(match source {
            Some(source) => naming_source(offline, source),
            None => offline,
        });
    }
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(source.unwrap_or(text).to_owned()),
    });
    Ok(Before::Fetch(known))
}

/// A recorded package of `identity` under `reference` that is still in the store, returned as
/// fetched without a request; `unchanged` when the installed reference or a pin holds it, and
/// `keyed` when `holder` holds it under `reference` already.
pub(crate) fn recorded(
    store: &Store,
    identity: &Identity,
    reference: &RemoteRef,
    holder: &FetchHolder,
) -> Result<Option<Fetched>, OpError> {
    let Some(record) = store.reference_record(identity)? else {
        return Ok(None);
    };
    let Some((digest, commit)) = recorded_package(&record, reference) else {
        return Ok(None);
    };
    let Some(entry) = record.packages.get(&digest) else {
        return Ok(None);
    };
    let Some(package) = store.package(&digest)? else {
        return Ok(None);
    };
    Ok(Some(Fetched {
        identity: identity.clone(),
        pinned_reference: pinned_reference(identity, &digest, commit.as_deref()),
        package,
        digest,
        name: entry.name.clone(),
        commit,
        registry_names: entry.registry_names.clone(),
        read: None,
        // A package that only a session holds is installed or pinned anew, so the pull reports it
        // as fetched.
        unchanged: record.holds(&digest),
        keyed: record.held_as(holder, &reference.key(), &digest),
        warnings: Vec::new(),
        pending: None,
        replaced: None,
        deferred: None,
    }))
}

/// `fetched`, a package a record names, read whole, so that the caller reads it once; none when
/// its content fails its checks, so that the fetch asks the server again.
///
/// # Errors
///
/// A failure to read the package's files.
pub(crate) fn readable(fetched: Fetched) -> Result<Option<Fetched>, OpError> {
    match fetched.package.read() {
        Ok(package) => Ok(Some(Fetched {
            read: Some(Box::new(package)),
            ..fetched
        })),
        Err(StoreError::Corrupt { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Passes `fetched`, a package the store holds that a fetch takes without downloading or
/// building it, to `admit`, which the caller charges it with before anything records it.
///
/// # Errors
///
/// `admit`'s.
pub(crate) fn admit_held(
    fetched: &Fetched,
    admit: impl FnOnce(&Package) -> Result<(), OpError>,
) -> Result<(), OpError> {
    match &fetched.read {
        Some(package) => admit(package),
        None => Ok(()),
    }
}

/// What the store holds of a fetched digest.
pub(crate) enum HeldCopy {
    /// Nothing.
    Missing,
    /// A copy that reads, as read.
    Readable(Box<Package>),
    /// A copy whose content fails its checks, with the error that refuses the fetch: the store
    /// keeps the copy it holds of a digest, so a record would name the copy that cannot be read.
    Unreadable(OpError),
}

/// The copy the store holds of `digest`, read once, for a fetch of `reference`.
///
/// # Errors
///
/// The errors of looking the package up, and a failure to read its files.
pub(crate) fn held_copy(
    cx: &Context,
    store: &Store,
    digest: &Digest,
    reference: &str,
) -> Result<HeldCopy, OpError> {
    let Some(stored) = store.package(digest)? else {
        return Ok(HeldCopy::Missing);
    };
    match stored.read() {
        Ok(package) => Ok(HeldCopy::Readable(Box::new(package))),
        Err(error @ StoreError::Corrupt { .. }) => Ok(HeldCopy::Unreadable(unreadable_error(
            cx,
            &stored,
            Reached::Fetched { reference },
            error,
        ))),
        Err(error) => Err(error.into()),
    }
}

/// The reference that names exactly the package `digest` of `identity`: by its commit for Git,
/// by its digest otherwise.
pub fn pinned_reference(identity: &Identity, digest: &Digest, commit: Option<&str>) -> String {
    match (identity, commit) {
        (Identity::Git(_), Some(commit)) => format!("{}@{commit}", command_reference(identity)),
        _ => format!("{}@{digest}", command_reference(identity)),
    }
}

/// Asks the MCP Registry about each server of `package` that claims a registry name, one request
/// per server, and returns the states with a warning for each claim that differs; `source` is
/// the reference as the user wrote it, for the warning.
///
/// # Errors
///
/// `interrupted` when the operation is cancelled, and the errors of building the HTTP client.
pub(crate) async fn check_registry_names(
    cx: &Context,
    net: &Net<'_>,
    package: &Package,
    source: &str,
) -> Result<(BTreeMap<ServerName, RegistryNameState>, Vec<Issue>), OpError> {
    let mut states = BTreeMap::new();
    let mut warnings = Vec::new();
    let claims: Vec<_> = package
        .manifest()
        .mcp_servers
        .iter()
        .filter_map(|(name, server)| server.registry.as_ref().map(|claim| (name, claim)))
        .collect();
    if claims.is_empty() {
        return Ok((states, warnings));
    }
    let client = RegistryClient::new(net.http()?, cx.cancel());
    for (name, claim) in claims {
        let warning = |served: &str| Issue {
            code: IssueCode::RegistryNameDiffers,
            message: format!(
                "MCP server \"{}\" of {} claims {} {}, but {} {served}",
                Untrusted(name.as_str()),
                Untrusted(source),
                Untrusted(&claim.name),
                Untrusted(&claim.version),
                Untrusted(url_host(&claim.url)),
            ),
            details: Some(json!({
                "server": name.as_str(),
                "name": claim.name,
                "version": claim.version,
                "registry": claim.url,
            })),
        };
        let state = match client
            .server_entry(&claim.url, &claim.name, &claim.version)
            .await
        {
            Ok(entry) if entry.digest == claim.digest => RegistryNameState::Verified,
            Ok(_) => {
                warnings.push(warning(
                    "serves a different entry for that name and version",
                ));
                RegistryNameState::Differs
            }
            Err(RegistryError::NotFound { .. }) => {
                warnings.push(warning("does not serve that name and version"));
                RegistryNameState::Differs
            }
            Err(RegistryError::Authentication { .. }) => RegistryNameState::NotVerified {
                reason: NotVerifiedReason::Authentication,
            },
            Err(RegistryError::Cancelled) => {
                return Err(OpError::new(ErrorCode::Interrupted, "cancelled"));
            }
            Err(_) => RegistryNameState::NotVerified {
                reason: NotVerifiedReason::Unreachable,
            },
        };
        states.insert(name.clone(), state);
    }
    Ok((states, warnings))
}

/// The host of a registry URL, for messages.
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// [`keep`] of `fetched`, found under `lookup`, recorded under `key`, the spelling the record
/// keeps. A package found under another key than the one it is recorded under, such as a pin
/// fetched by its locked digest and recorded under its tag, is written only when `holder` does
/// not hold it under `key` yet.
///
/// # Errors
///
/// The errors of reading the record, and [`keep`]'s.
pub(crate) async fn keep_as(
    cx: &Context,
    store: &Store,
    mut fetched: Fetched,
    (lookup, key): (&RemoteRef, &RemoteRef),
    recording: Recording,
    holder: &FetchHolder,
) -> Result<Fetched, OpError> {
    if lookup != key {
        fetched.keyed = store
            .reference_record(&fetched.identity)?
            .is_some_and(|record| record.held_as(holder, &key.key(), &fetched.digest));
    }
    keep(cx, fetched, key.clone(), recording, holder).await
}

/// Records `fetched`, a package the store holds, under `reference` for `holder` unless it holds
/// it so already; nothing is requested.
///
/// # Errors
///
/// `record_too_large`, and the errors of taking the store-wide lock and writing the record.
pub(crate) async fn keep(
    cx: &Context,
    fetched: Fetched,
    reference: RemoteRef,
    recording: Recording,
    holder: &FetchHolder,
) -> Result<Fetched, OpError> {
    if fetched.keyed {
        return Ok(fetched);
    }
    let fetch = RecordedFetch {
        identity: fetched.identity.clone(),
        reference,
        digest: fetched.digest,
        name: fetched.name.clone(),
        commit: fetched.commit.clone(),
        now: Timestamp::from_system_time(cx.clock().now()),
        registry_names: fetched.registry_names.clone(),
        holder: holder.clone(),
    };
    if recording == Recording::OnAccept {
        return Ok(Fetched {
            keyed: true,
            deferred: Some(DeferredRecord {
                staged: None,
                fetch,
            }),
            ..fetched
        });
    }
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let lock = lock_store(cx, &locks).await?;
    store.check_fetch(&lock, &fetch)?;
    let recorded = installed::record(cx, &store, &lock, &fetch)?;
    drop(lock);
    let mut warnings = fetched.warnings;
    warnings.extend(recorded.warning);
    Ok(Fetched {
        keyed: true,
        warnings,
        pending: recorded.pending,
        replaced: recorded.replaced,
        ..fetched
    })
}

/// Publishes a verified `package` into the store, unless it is there already, and records the
/// fetch under the store-wide lock. Returns the package as newly fetched, with `package` as what
/// was read and the revision the fetch released in `pending`, which the caller deletes with
/// `store::finish`. The caller refuses first when the store's copy of the digest cannot be read
/// ([`held_copy`]).
///
/// # Errors
///
/// The errors of staging, publishing, and recording.
pub(crate) async fn store_fetched(
    cx: &Context,
    package: Package,
    fetch: RecordedFetch,
    recording: Recording,
) -> Result<Fetched, OpError> {
    let store = Store::open(cx.dirs())?;
    let held = store.package(&fetch.digest)?;
    if recording == Recording::OnAccept {
        let (stored, staged) = if let Some(stored) = held {
            (stored, None)
        } else {
            let staged = store.stage(&package)?;
            (staged.package(), Some(staged))
        };
        return Ok(Fetched {
            pinned_reference: pinned_reference(
                &fetch.identity,
                &fetch.digest,
                fetch.commit.as_deref(),
            ),
            identity: fetch.identity.clone(),
            package: stored,
            read: Some(Box::new(package)),
            digest: fetch.digest,
            name: fetch.name.clone(),
            commit: fetch.commit.clone(),
            registry_names: fetch.registry_names.clone(),
            unchanged: false,
            keyed: true,
            warnings: Vec::new(),
            pending: None,
            replaced: None,
            deferred: Some(DeferredRecord { staged, fetch }),
        });
    }
    let staged = match held {
        Some(_) => None,
        None => Some(store.stage(&package)?),
    };
    let locks = store.lock_dir()?;
    let lock = lock_store(cx, &locks).await?;
    store.check_fetch(&lock, &fetch)?;
    let stored = match (staged, store.package(&fetch.digest)?) {
        (Some(staged), _) => store.publish(&lock, staged)?,
        (None, Some(stored)) => stored,
        // Removed by another process since it was looked up: stored again, under the lock.
        (None, None) => store.publish(&lock, store.stage(&package)?)?,
    };
    let recorded = installed::record(cx, &store, &lock, &fetch)?;
    drop(lock);
    let warnings = recorded.warning.into_iter().collect();
    Ok(Fetched {
        pinned_reference: pinned_reference(&fetch.identity, &fetch.digest, fetch.commit.as_deref()),
        identity: fetch.identity,
        package: stored,
        read: Some(Box::new(package)),
        digest: fetch.digest,
        name: fetch.name,
        commit: fetch.commit,
        registry_names: fetch.registry_names,
        unchanged: false,
        keyed: true,
        warnings,
        pending: recorded.pending,
        replaced: recorded.replaced,
        deferred: None,
    })
}
