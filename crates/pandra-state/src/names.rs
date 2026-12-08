//! Local names: the record `store/names.json` that binds each name to a stored package, the rules
//! that assign, move, and remove names, and the release of a package that has lost its last
//! identity.
//!
//! Every change reads the record under the store-wide lock, decides, writes the record once, and
//! only then renames a released package out of the store, so a crash never leaves a name without
//! its package. The files are deleted by [`PendingRemoval::finish`] after the lock is released.

use std::collections::BTreeMap;
use std::fmt;

use pandra_fs::StoreLock;
use pandra_package::{AgentName, Digest, Untrusted};
use pandra_protocol::{Identity, LocalName, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::record::{
    MAX_RECORD_BYTES, classify, read_store_object, read_store_record, write_record, written_len,
};
use crate::references::{HeldBy, PackageHolder, ReferenceRecord};
use crate::store::{PendingRemoval, Store};
use crate::users::{PackageUser, PackageUsers, UnusableRecord};
use crate::{OlderKind, OlderRecord, StoreError, StoreRecord};

/// The local names in the store, in name order, as `store/names.json` holds them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalNames {
    names: BTreeMap<LocalName, NameRecord>,
}

impl LocalNames {
    /// The record of `name`, or `None` when no package has it.
    pub fn get(&self, name: &LocalName) -> Option<&NameRecord> {
        self.names.get(name)
    }

    /// Every name with its record, in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&LocalName, &NameRecord)> {
        self.names.iter()
    }

    /// Removes every name bound to the package with `digest`.
    pub(crate) fn remove_digest(&mut self, digest: &Digest) {
        self.names.retain(|_, record| record.digest != *digest);
    }

    /// The names bound to the package with `digest`, in name order.
    pub fn names_for(&self, digest: &Digest) -> Vec<&LocalName> {
        self.names
            .iter()
            .filter(|(_, record)| record.digest == *digest)
            .map(|(name, _)| name)
            .collect()
    }
}

/// What a local name is bound to, and how it got there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRecord {
    /// The package the name is bound to.
    pub digest: Digest,
    /// Where the package came from, which decides whether it needs approval and whether a later
    /// build moves the name.
    pub origin: NameOrigin,
    /// The manifest `name` of the package, which tells a rebuild of the same agent from one whose
    /// manifest names another; `None` in a record an earlier Pandra wrote without it. Left out of
    /// the record while unknown, so a rewrite does not grow every such entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_name: Option<AgentName>,
    /// When the name was bound to this digest.
    pub bound_at: Timestamp,
    /// The Pandra that wrote the record, such as `pandra 0.1.0`.
    pub builder: String,
}

/// Where a named package came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NameOrigin {
    /// `pandra build` of a project.
    Build {
        /// The canonical path of the project directory.
        project_dir: String,
    },
    /// `pandra agent load` of a package file.
    Load {
        /// The canonical path of the package file.
        file: String,
    },
}

/// A request to bind a local name to a stored package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindRequest {
    /// The name and how it was chosen.
    pub name: NameChoice,
    /// The package, which is in the store by the time [`Store::bind_name`] is called.
    pub digest: Digest,
    /// The package's manifest `name`.
    pub manifest_name: AgentName,
    /// Where the package came from.
    pub origin: NameOrigin,
    /// Whether the configuration in effect uses the name.
    pub config: ConfigUse,
    /// The time recorded when the name is bound to the digest.
    pub now: Timestamp,
    /// The Pandra that binds it, such as `pandra 0.1.0`.
    pub builder: String,
}

/// How the name of a [`BindRequest`] was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameChoice {
    /// Given with `--name`: it is assigned, or moved from the package it named, whatever the
    /// store and the configuration say.
    Explicit(LocalName),
    /// The manifest `name`, taken only when it is free or its own project's.
    FromManifest(LocalName),
    /// The name the agent already has, taken without `--name`: a build's project's name for the
    /// same manifest `name`, or a load's first name of the digest. It is never refused, and it
    /// renames nothing.
    Kept(LocalName),
}

impl NameChoice {
    /// The name to bind.
    pub fn name(&self) -> &LocalName {
        match self {
            Self::Explicit(name) | Self::FromManifest(name) | Self::Kept(name) => name,
        }
    }
}

/// Whether the configuration uses a name: an `[agents."<name>"]` table or an allowed-servers
/// entry for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigUse {
    /// There is no configuration, or it does not use the name.
    Unused,
    /// The configuration uses the name.
    Used,
    /// The configuration cannot be read, so it counts as using every name.
    Unreadable,
}

/// Why a name taken from the manifest cannot be bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameInUseReason {
    /// The name is bound to another package, which neither the same project built nor the
    /// request asked to move.
    Store {
        /// The package the name is bound to.
        digest: Digest,
    },
    /// The configuration uses the name.
    Configuration,
    /// The configuration cannot be read, so it counts as using every name.
    ConfigurationUnreadable,
    /// The name is the short name of installed agents, each named by its installed reference.
    Installed {
        /// The installed references, sorted.
        references: Vec<String>,
    },
}

impl fmt::Display for NameInUseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store { digest } => write!(f, "it names the stored package {digest}"),
            Self::Configuration => {
                f.write_str("the configuration has agent settings or allowed servers for it")
            }
            Self::ConfigurationUnreadable => {
                f.write_str("the configuration cannot be read, so every name counts as used")
            }
            Self::Installed { references } => {
                let shown: Vec<String> = references
                    .iter()
                    .map(|reference| Untrusted(reference).to_string())
                    .collect();
                write!(f, "it is the name of the installed {}", shown.join(", "))
            }
        }
    }
}

/// What [`Store::bind_name`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindOutcome {
    /// The name was free and now names the package.
    Assigned,
    /// The name moved from the package `previous`, which was released.
    Moved {
        /// The package the name named before.
        previous: Digest,
        /// What became of it.
        release: Release,
    },
    /// The name already named the package, and its record was left untouched.
    Unchanged,
    /// The name already named the package; the record now names this build as its origin, so
    /// a package built locally never needs approval, even when a loaded file had the same bytes.
    OriginMoved,
}

/// A name the agent had before [`Store::bind_name`] gave it another, which went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    /// The name that went.
    pub previous_name: LocalName,
    /// The package it named.
    pub digest: Digest,
    /// What became of the package it named.
    pub release: Release,
}

/// What became of a package that lost an identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Release {
    /// It had no identity and no user left, so it was renamed out of the store; the
    /// [`PendingRemoval`] returned with it deletes its files. A package directory that was
    /// already gone counts as deleted, with nothing to finish.
    Deleted,
    /// Other identities still name it.
    KeptByIdentities,
    /// It has no identity left but these sessions use it; it goes with the last of them.
    KeptBySessions(Vec<PackageUser>),
    /// It has no identity left, and whether sessions use it is unknown because this session
    /// record cannot be used; it stays until no such record remains.
    KeptForUnusableRecord(UnusableRecord),
}

/// Whether a removal goes past what would refuse it, such as sessions that use a package or keys
/// that name a part of the configuration; each function that takes it says what it removes then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Force {
    /// Refuse it.
    No,
    /// Remove it all the same.
    Yes,
}

/// A name [`Store::remove_name`] removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedName {
    /// The package the name named.
    pub digest: Digest,
    /// Where the name's package came from.
    pub origin: NameOrigin,
    /// What became of the package.
    pub release: Release,
}

/// What binding a name changes in the record.
enum Decision {
    Assign,
    Move {
        previous: Digest,
    },
    Keep,
    /// The name keeps its digest, which it has had since `bound_at`, and gets the build's origin.
    MoveOrigin {
        bound_at: Timestamp,
    },
}

/// Decides how `request` binds its name, given the names in the store.
///
/// A name that already names the digest keeps it, and a build then records itself as the origin;
/// a name the same project built, or one given with `--name`, moves; a free name is assigned when
/// it was given with `--name` or the configuration can be read and does not use it. The
/// configuration is consulted only for a free name, so settings for an agent never stop its own
/// project from rebuilding it.
fn decide(
    names: &LocalNames,
    records: &[ReferenceRecord],
    request: &BindRequest,
) -> Result<Decision, StoreError> {
    let explicit = matches!(request.name, NameChoice::Explicit(_) | NameChoice::Kept(_));
    let name = request.name.name();
    let in_use = |reason| StoreError::NameInUse {
        name: name.clone(),
        reason,
    };
    match names.get(name) {
        Some(record) if record.digest == request.digest => {
            let rebuilt = matches!(request.origin, NameOrigin::Build { .. })
                && record.origin != request.origin;
            Ok(if rebuilt {
                Decision::MoveOrigin {
                    bound_at: record.bound_at,
                }
            } else {
                Decision::Keep
            })
        }
        Some(record) => {
            let same_project = matches!(
                (&record.origin, &request.origin),
                (
                    NameOrigin::Build { project_dir: recorded },
                    NameOrigin::Build { project_dir: building },
                ) if recorded == building
            );
            if explicit || same_project {
                Ok(Decision::Move {
                    previous: record.digest,
                })
            } else {
                Err(in_use(NameInUseReason::Store {
                    digest: record.digest,
                }))
            }
        }
        None if explicit => Ok(Decision::Assign),
        None if !installed_named(records, name).is_empty() => {
            Err(in_use(NameInUseReason::Installed {
                references: installed_named(records, name),
            }))
        }
        None => match request.config {
            ConfigUse::Unused => Ok(Decision::Assign),
            ConfigUse::Used => Err(in_use(NameInUseReason::Configuration)),
            ConfigUse::Unreadable => Err(in_use(NameInUseReason::ConfigurationUnreadable)),
        },
    }
}

/// The installed references whose package's manifest `name` is `name`, sorted.
fn installed_named(records: &[ReferenceRecord], name: &LocalName) -> Vec<String> {
    let mut references: Vec<String> = records
        .iter()
        .filter_map(|record| {
            let held = record.installed.as_ref()?;
            let entry = record.packages.get(&held.digest)?;
            (entry.name.as_ref()?.as_str() == name.as_str()).then(|| {
                PackageHolder {
                    identity: record.identity.clone(),
                    key: Some(held.key.clone()),
                    held_by: HeldBy::Installed,
                }
                .command_text()
            })
        })
        .collect();
    references.sort();
    references
}

/// The names the agent of `request` had that a bind of another name takes away: for a build, the
/// names its project's builds have, and for a load, every name of the digest. A kept name takes
/// none.
fn old_names(names: &LocalNames, request: &BindRequest) -> Vec<LocalName> {
    let name = request.name.name();
    if matches!(request.name, NameChoice::Kept(_)) {
        return Vec::new();
    }
    names
        .iter()
        .filter(|(other, record)| {
            *other != name
                && match &request.origin {
                    NameOrigin::Build { .. } => record.origin == request.origin,
                    NameOrigin::Load { .. } => record.digest == request.digest,
                }
        })
        .map(|(other, _)| other.clone())
        .collect()
}

/// `release`, or, unless `force` overrides it, [`StoreError::InUse`] when it keeps the package
/// only for sessions that use it, and [`StoreError::SessionsUnreadable`] when it keeps it because
/// whether sessions use it is unknown.
pub(crate) fn refuse_in_use(release: Release, force: Force) -> Result<Release, StoreError> {
    match (release, force) {
        (Release::KeptBySessions(users), Force::No) => Err(StoreError::InUse { users }),
        (Release::KeptForUnusableRecord(record), Force::No) => {
            Err(StoreError::SessionsUnreadable(record))
        }
        (release, _) => Ok(release),
    }
}

/// Decides what becomes of the package with `digest` when `names` are the names left; a session
/// record that cannot be used keeps it ([`Release::KeptForUnusableRecord`]) rather than failing.
pub(crate) fn release_of(
    lock: &StoreLock<'_>,
    names: &LocalNames,
    records: &[ReferenceRecord],
    digest: &Digest,
    users: &dyn PackageUsers,
) -> Result<Release, StoreError> {
    let referenced = records.iter().any(|record| record.holds(digest));
    if referenced || !names.names_for(digest).is_empty() {
        return Ok(Release::KeptByIdentities);
    }
    Ok(match users.users_of(lock, digest) {
        Ok(users) if users.is_empty() => Release::Deleted,
        Ok(users) => Release::KeptBySessions(users),
        Err(StoreError::SessionsUnreadable(record)) => Release::KeptForUnusableRecord(record),
        Err(error) => return Err(error),
    })
}

/// The local names whose entries cannot be used, in name order, when the record's `names` is an
/// object whose keys are all local names and some of whose entries cannot be used.
fn older_entries(record: &Value) -> Option<OlderKind> {
    let entries = record.get("names")?.as_object()?;
    let mut older = Vec::new();
    for (key, entry) in entries {
        let name = LocalName::try_new(key).ok()?;
        if NameRecord::deserialize(entry).is_err() {
            older.push(name);
        }
    }
    (!older.is_empty()).then_some(OlderKind::Names(older))
}

impl Store {
    /// Reads the local names. No lock is needed: the record is replaced atomically.
    ///
    /// # Errors
    ///
    /// [`StoreError::Newer`] when a newer Pandra wrote the record, [`StoreError::OlderForm`]
    /// naming each local name whose entry cannot be used, [`StoreError::Damaged`] when it is
    /// damaged otherwise, [`StoreError::NotRegular`] for a directory in its place, and
    /// [`StoreError::Io`] when it cannot be read.
    pub fn names(&self) -> Result<LocalNames, StoreError> {
        let path = self.layout.names();
        Ok(read_store_record(&path, StoreRecord::Names, older_entries)?.unwrap_or_default())
    }

    /// The local names whose entries are of an older form, in name order; none when the record
    /// reads.
    ///
    /// # Errors
    ///
    /// As [`Store::names`], except for a record of an older form.
    pub fn older_names(&self) -> Result<Vec<LocalName>, StoreError> {
        match self.names() {
            Ok(_) => Ok(Vec::new()),
            Err(StoreError::OlderForm(OlderRecord {
                kind: OlderKind::Names(names),
                ..
            })) => Ok(names),
            Err(error) => Err(error),
        }
    }

    /// Removes the entries of `names`, each of an older form, from the local names' record, which
    /// it reads again under `lock`, keeping every other entry as it reads.
    ///
    /// # Errors
    ///
    /// The record's [`StoreError::OlderForm`] when one of `names` is not an entry of an older
    /// form, [`StoreError::NameNotFound`] for the first of `names` when no entry is,
    /// [`StoreError::InvalidRecord`] when the record written would pass the size its reader
    /// takes, and the errors of reading and writing the record.
    pub fn remove_older_names(
        &self,
        _lock: &StoreLock<'_>,
        names: &[LocalName],
    ) -> Result<(), StoreError> {
        let Some(first) = names.first() else {
            return Ok(());
        };
        let path = self.layout.names();
        let fields = read_store_object(&path, StoreRecord::Names)?.unwrap_or_default();
        let mut record = Value::Object(fields);
        let Err(error) = classify::<LocalNames>(&path, StoreRecord::Names, &record, older_entries)
        else {
            return Err(StoreError::NameNotFound {
                name: first.clone(),
            });
        };
        let StoreError::OlderForm(OlderRecord {
            kind: OlderKind::Names(older),
            ..
        }) = &error
        else {
            return Err(error);
        };
        // An older form's entries are in an object, which `older_entries` read.
        let entries = match record.get_mut("names").and_then(Value::as_object_mut) {
            Some(entries) if names.iter().all(|name| older.contains(name)) => entries,
            _ => return Err(error),
        };
        for name in names {
            entries.remove(name.as_str());
        }
        if written_len(&record) > usize::try_from(MAX_RECORD_BYTES).unwrap_or(usize::MAX) {
            return Err(StoreError::InvalidRecord {
                record: path,
                reason: "the record would pass the size its reader takes".to_owned(),
            });
        }
        write_record(&path, &record)
    }

    /// The identities the package with `digest` is stored under: the remote identities whose
    /// references name it, sorted by text, then its local names in name order.
    ///
    /// # Errors
    ///
    /// As [`Store::names`] and [`Store::reference_records`].
    pub fn identities(&self, digest: &Digest) -> Result<Vec<Identity>, StoreError> {
        let mut identities = self.remote_identities(digest)?;
        let names = self.names()?;
        identities.extend(
            names
                .names_for(digest)
                .into_iter()
                .map(|name| Identity::LocalName(name.clone())),
        );
        Ok(identities)
    }

    /// Decides whether [`Store::bind_name`] would bind `request`'s name, writing nothing, so that
    /// a refused name is reported before the package is published.
    ///
    /// # Errors
    ///
    /// [`StoreError::NameInUse`] when the name would be refused, and the errors of
    /// [`Store::names`].
    pub fn check_bind(
        &self,
        _lock: &StoreLock<'_>,
        request: &BindRequest,
    ) -> Result<(), StoreError> {
        decide(&self.names()?, &self.reference_records()?, request).map(drop)
    }

    /// Binds `request`'s name to its package, which is already published, and takes away the
    /// names the agent had before when the name is another: for a build, the names its project's
    /// builds have, and for a load, every name of the digest; a load that takes a name from a
    /// build keeps the build's origin.
    ///
    /// A package a name moves away from is released: deleted unless another identity names it,
    /// `users` reports sessions that use it, or a session record cannot be used. The returned
    /// [`PendingRemoval`]s, one for each deleted package, are finished after the lock is released.
    ///
    /// # Errors
    ///
    /// [`StoreError::NameInUse`] when the name is refused, which changes nothing; the other errors
    /// of `users`, which also change nothing; and the errors of [`Store::names`] and of writing
    /// the record or renaming the released packages.
    pub fn bind_name(
        &self,
        lock: &StoreLock<'_>,
        request: &BindRequest,
        users: &dyn PackageUsers,
    ) -> Result<(BindOutcome, Vec<Renamed>, Vec<PendingRemoval>), StoreError> {
        let mut names = self.names()?;
        let records = self.reference_records()?;
        let decision = decide(&names, &records, request)?;
        let old: Vec<(LocalName, NameRecord)> = old_names(&names, request)
            .into_iter()
            .filter_map(|old| names.names.remove(&old).map(|record| (old, record)))
            .collect();
        // A load that takes a name from a build keeps the origin of the first build in name
        // order, the destination's own included, so the package still needs no approval.
        let kept = names
            .names
            .get_key_value(request.name.name())
            .filter(|(_, record)| record.digest == request.digest);
        let built = old
            .iter()
            .map(|(name, record)| (name, record))
            .chain(kept)
            .filter(|(_, record)| {
                matches!(request.origin, NameOrigin::Load { .. })
                    && matches!(record.origin, NameOrigin::Build { .. })
            })
            .min_by(|(a, _), (b, _)| a.cmp(b))
            .map(|(_, record)| record.origin.clone());
        let record = NameRecord {
            digest: request.digest,
            origin: built.clone().unwrap_or_else(|| request.origin.clone()),
            manifest_name: Some(request.manifest_name.clone()),
            bound_at: request.now,
            builder: request.builder.clone(),
        };
        let name = request.name.name().clone();
        let (outcome, previous) = match decision {
            Decision::Keep => {
                // A name that keeps its package still takes the origin of a build it replaces.
                if let (Some(built), Some(kept)) = (built, names.names.get_mut(&name)) {
                    kept.origin = built;
                }
                (BindOutcome::Unchanged, None)
            }
            Decision::Assign => {
                names.names.insert(name, record);
                (BindOutcome::Assigned, None)
            }
            Decision::MoveOrigin { bound_at } => {
                names.names.insert(name, NameRecord { bound_at, ..record });
                (BindOutcome::OriginMoved, None)
            }
            Decision::Move { previous } => {
                names.names.insert(name, record);
                (BindOutcome::Unchanged, Some(previous))
            }
        };
        if outcome == BindOutcome::Unchanged && previous.is_none() && old.is_empty() {
            return Ok((outcome, Vec::new(), Vec::new()));
        }
        let moved = previous
            .map(|previous| release_of(lock, &names, &records, &previous, users))
            .transpose()?;
        let mut renamed = Vec::new();
        for (previous_name, record) in old {
            let release = release_of(lock, &names, &records, &record.digest, users)?;
            renamed.push(Renamed {
                previous_name,
                digest: record.digest,
                release,
            });
        }
        self.write_names(&names)?;
        let mut pending = Vec::new();
        let outcome = match (previous, moved) {
            (Some(previous), Some(release)) => {
                pending.extend(self.carry_out(lock, &previous, &release)?);
                BindOutcome::Moved { previous, release }
            }
            _ => outcome,
        };
        for renamed in &renamed {
            pending.extend(self.carry_out(lock, &renamed.digest, &renamed.release)?);
        }
        Ok((outcome, renamed, pending))
    }

    /// Removes the local `name`, as `docker image rm` removes a tag, and releases its package:
    /// deleted unless another identity names it or `users` reports sessions that use it.
    ///
    /// `expected` is the digest a pinned reference (`name@sha256:...`) names: the removal is
    /// refused when the name has moved since. With [`Force::Yes`], a name whose package sessions use goes,
    /// and the package stays until its last session goes. The returned [`PendingRemoval`], present when the
    /// package was deleted, is finished after the lock is released.
    ///
    /// # Errors
    ///
    /// [`StoreError::NameNotFound`] when no package has the name, [`StoreError::NameMoved`] when
    /// it names another digest than `expected`, [`StoreError::InUse`] when it is the last reference
    /// or local name of a package sessions use and `force` is [`Force::No`],
    /// [`StoreError::SessionsUnreadable`] when it is the last one while a session record cannot be
    /// used and `force` is [`Force::No`], and the other errors of `users`, all of which change
    /// nothing; and the errors of [`Store::names`] and of writing the record or
    /// renaming the released package.
    pub fn remove_name(
        &self,
        lock: &StoreLock<'_>,
        name: &LocalName,
        expected: Option<&Digest>,
        force: Force,
        users: &dyn PackageUsers,
    ) -> Result<(RemovedName, Option<PendingRemoval>), StoreError> {
        let mut names = self.names()?;
        let Some(record) = names.names.remove(name) else {
            return Err(StoreError::NameNotFound { name: name.clone() });
        };
        if expected.is_some_and(|expected| *expected != record.digest) {
            return Err(StoreError::NameMoved {
                name: name.clone(),
                now: record.digest,
            });
        }
        let release = refuse_in_use(
            release_of(
                lock,
                &names,
                &self.reference_records()?,
                &record.digest,
                users,
            )?,
            force,
        )?;
        self.write_names(&names)?;
        let pending = self.carry_out(lock, &record.digest, &release)?;
        Ok((
            RemovedName {
                digest: record.digest,
                origin: record.origin,
                release,
            },
            pending,
        ))
    }

    /// Deletes the package with `digest` when no identity names it and `users` reports no
    /// session that uses it; called after removing a session record that named the digest, or a
    /// binding that failed after its package was published. The returned [`PendingRemoval`],
    /// present when the package was deleted, is finished after the lock is released.
    ///
    /// # Errors
    ///
    /// The errors of [`Store::names`] and of `users`, which change nothing, and
    /// [`StoreError::Io`] when the package cannot be renamed out of the store.
    pub fn release_package(
        &self,
        lock: &StoreLock<'_>,
        digest: &Digest,
        users: &dyn PackageUsers,
    ) -> Result<(Release, Option<PendingRemoval>), StoreError> {
        let release = release_of(
            lock,
            &self.names()?,
            &self.reference_records()?,
            digest,
            users,
        )?;
        let pending = self.carry_out(lock, digest, &release)?;
        Ok((release, pending))
    }

    /// Releases each of `digests` as [`Store::release_package`] does, in their order, reading the
    /// local names and the reference records once for all of them: a release renames a package
    /// out of the store and changes neither.
    ///
    /// When either cannot be read, each package is released alone, and reports the failure as
    /// [`Store::release_package`] does.
    pub fn release_packages(
        &self,
        lock: &StoreLock<'_>,
        digests: &[Digest],
        users: &dyn PackageUsers,
    ) -> Vec<Result<(Release, Option<PendingRemoval>), StoreError>> {
        let Ok((names, records)) = self
            .names()
            .and_then(|names| Ok((names, self.reference_records()?)))
        else {
            return digests
                .iter()
                .map(|digest| self.release_package(lock, digest, users))
                .collect();
        };
        digests
            .iter()
            .map(|digest| {
                let release = release_of(lock, &names, &records, digest, users)?;
                let pending = self.carry_out(lock, digest, &release)?;
                Ok((release, pending))
            })
            .collect()
    }

    pub(crate) fn write_names(&self, names: &LocalNames) -> Result<(), StoreError> {
        write_record(&self.layout.names(), names)
    }

    /// Renames the package with `digest` out of the store when `release` deletes it.
    pub(crate) fn carry_out(
        &self,
        lock: &StoreLock<'_>,
        digest: &Digest,
        release: &Release,
    ) -> Result<Option<PendingRemoval>, StoreError> {
        match release {
            // A directory deleted by hand is already removed; failing here would leave its
            // names impossible to move or remove.
            Release::Deleted if self.package(digest)?.is_none() => Ok(None),
            Release::Deleted => self.delete_package(lock, digest).map(Some),
            Release::KeptByIdentities
            | Release::KeptBySessions(_)
            | Release::KeptForUnusableRecord(_) => Ok(None),
        }
    }
}
