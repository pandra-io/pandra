//! Reference records: one file per remote identity under `store/references/`, holding the
//! reference the identity is installed under and the pins lockfiles hold, which keep their
//! packages in the store, and what each fetch of a package the store still has recorded.
//!
//! Every change runs under the store-wide lock, reads the records again, writes each changed
//! record once, and only then renames a released package out of the store, so a crash never
//! leaves a record naming an absent package.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pandra_fs::StoreLock;
use pandra_package::{AgentName, Digest, ServerName, is_full_commit};
use pandra_protocol::{
    GitReference, Identity, LocalName, OciReference, RegistryNameState, Timestamp,
    command_reference,
};
use serde::{Deserialize, Serialize};

use crate::names::{LocalNames, NameOrigin, Release, refuse_in_use, release_of};
use crate::record::{MAX_RECORD_BYTES, damaged, read_store_record, write_record, written_len};
use crate::sessions::identity_form;
use crate::store::{PendingRemoval, Store};
use crate::users::PackageUsers;
use crate::{Force, OlderKind, RecordScan, StoreError, StoreRecord, io_error};

/// How many hexadecimal digits of a pinned commit or digest a listing shows, as `docker images`
/// shortens an image ID.
const SHORT_PIN_LENGTH: usize = 12;

/// What a remote reference names within its identity: the key of its reference record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteRef {
    /// An OCI tag.
    Tag(String),
    /// A Git tag, branch, or full ref name.
    GitRef(String),
    /// A Git repository's default branch.
    DefaultBranch,
    /// An OCI digest.
    PinnedDigest(Digest),
    /// A full Git commit.
    PinnedCommit(String),
}

impl RemoteRef {
    /// The key of the reference in the record: `tag:<t>`, `ref:<r>`, `default`,
    /// `digest:sha256:<hex>`, or `commit:<hex>`.
    pub fn key(&self) -> String {
        match self {
            Self::Tag(tag) => format!("tag:{tag}"),
            Self::GitRef(name) => format!("ref:{name}"),
            Self::DefaultBranch => "default".to_owned(),
            Self::PinnedDigest(digest) => format!("digest:{digest}"),
            Self::PinnedCommit(commit) => format!("commit:{commit}"),
        }
    }

    /// Whether the reference names one package for good: a digest or a commit.
    pub fn is_pinned(&self) -> bool {
        matches!(self, Self::PinnedDigest(_) | Self::PinnedCommit(_))
    }

    /// The reference an OCI reference names: its digest when it has one, else its tag, else the
    /// tag `latest`.
    pub fn of_oci(reference: &OciReference) -> RemoteRef {
        match (&reference.digest, &reference.tag) {
            (Some(digest), _) => Self::PinnedDigest(*digest),
            (None, Some(tag)) => Self::Tag(tag.clone()),
            // Commands refuse a reference without either (`reference_without_tag`) first.
            (None, None) => Self::Tag("latest".to_owned()),
        }
    }

    /// The reference a Git reference names: the default branch without a ref, a commit for 40 or
    /// 64 lowercase hexadecimal digits, and a ref name otherwise.
    pub fn of_git(reference: &GitReference) -> RemoteRef {
        match &reference.git_ref {
            None => Self::DefaultBranch,
            Some(name) if is_full_commit(name) => Self::PinnedCommit(name.clone()),
            Some(name) => Self::GitRef(name.clone()),
        }
    }
}

/// What the store records about one fetched package of an identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedPackage {
    /// The package's manifest `name`, its short name while it is installed; `None` in a record an
    /// earlier Pandra wrote without it. Left out of the record while unknown, so a rewrite does
    /// not grow every such entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<AgentName>,
    /// The Git commit it was built from, or `None` for an OCI package.
    pub commit: Option<String>,
    /// When it was last fetched.
    pub fetched_at: Timestamp,
    /// Whether each MCP server's registry name was confirmed when it was fetched.
    pub registry_names: BTreeMap<ServerName, RegistryNameState>,
}

/// The reference an identity is installed under and the package it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// The reference's key (`tag:1.2.0`, `ref:v1`, `default`, `digest:sha256:<hex>`,
    /// `commit:<hex>`).
    pub key: String,
    /// The package it names.
    pub digest: Digest,
}

/// A lockfile's pin of a package of an identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Pin {
    /// The canonical path of the lockfile, `pandra-guild.lock` or `pandra.lock`.
    pub lockfile: PathBuf,
    /// The key of the reference the package was fetched under.
    pub key: String,
    /// The package.
    pub digest: Digest,
}

/// The record of one remote identity: the reference it is installed under, the pins lockfiles
/// hold, and what was recorded when each package the store holds was fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceRecord {
    /// The remote identity.
    #[serde(with = "identity_form")]
    pub identity: Identity,
    /// The installed reference, if the identity is installed.
    pub installed: Option<Held>,
    /// The lockfiles' pins, sorted by lockfile, key, and digest.
    #[serde(default)]
    pub pins: Vec<Pin>,
    /// What each fetched package's fetch recorded, kept while the store holds the package,
    /// whatever holds it.
    pub packages: BTreeMap<Digest, FetchedPackage>,
}

impl ReferenceRecord {
    /// A record of `identity` that holds nothing.
    fn empty(identity: Identity) -> Self {
        Self {
            identity,
            installed: None,
            pins: Vec::new(),
            packages: BTreeMap::new(),
        }
    }

    /// Whether the installed reference or a pin holds `digest`.
    pub fn holds(&self, digest: &Digest) -> bool {
        self.installed
            .as_ref()
            .is_some_and(|held| held.digest == *digest)
            || self.pins.iter().any(|pin| pin.digest == *digest)
    }

    /// The holders of `digest` in this record: the installed reference first, then the pins.
    pub fn holders(&self, digest: &Digest) -> Vec<PackageHolder> {
        let installed = self
            .installed
            .iter()
            .filter(|held| held.digest == *digest)
            .map(|held| PackageHolder {
                identity: self.identity.clone(),
                key: Some(held.key.clone()),
                held_by: HeldBy::Installed,
            });
        let pins = self
            .pins
            .iter()
            .filter(|pin| pin.digest == *digest)
            .map(|pin| PackageHolder {
                identity: self.identity.clone(),
                key: Some(pin.key.clone()),
                held_by: HeldBy::Pin {
                    lockfile: pin.lockfile.clone(),
                },
            });
        installed.chain(pins).collect()
    }

    /// Whether `holder` already holds `digest` under `key`.
    pub fn held_as(&self, holder: &FetchHolder, key: &str, digest: &Digest) -> bool {
        match holder {
            FetchHolder::Installed => self
                .installed
                .as_ref()
                .is_some_and(|held| held.key == key && held.digest == *digest),
            FetchHolder::Pin { lockfile } => self
                .pins
                .iter()
                .any(|pin| pin.lockfile == *lockfile && pin.key == key && pin.digest == *digest),
        }
    }
}

/// What holds a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldBy {
    /// The identity's installed reference.
    Installed,
    /// A local name.
    LocalName,
    /// A lockfile's pin.
    Pin {
        /// The canonical path of the lockfile.
        lockfile: PathBuf,
    },
}

/// One holder of a package: the installed reference or a pin of a remote identity, or a local
/// name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageHolder {
    /// The remote identity whose record holds the key, or `Identity::LocalName` for a name.
    pub identity: Identity,
    /// The reference's key (`tag:1.2.0`, `ref:v1`, `default`, `commit:<hex>`,
    /// `digest:sha256:<hex>`); `None` for a local name.
    pub key: Option<String>,
    /// What holds it.
    pub held_by: HeldBy,
}

impl PackageHolder {
    /// As a command names it: the identity as a command names it and the key's suffix, or the
    /// local name.
    pub fn command_text(&self) -> String {
        match &self.key {
            Some(key) => format!("{}{}", command_reference(&self.identity), key_suffix(key)),
            None => self.identity.to_string(),
        }
    }

    /// Whether the key pins one package for good, a commit or a digest, whose removal takes the
    /// package with every reference and local name that holds it.
    pub fn is_pinned(&self) -> bool {
        self.key
            .as_deref()
            .is_some_and(|key| key.starts_with("commit:") || key.starts_with("digest:"))
    }

    /// What `agent list`'s `REF` column shows: the tag or ref, `<default branch>`, the first 12
    /// hexadecimal digits of a pinned commit or digest, or `-` for a local name.
    pub fn short_ref(&self) -> String {
        let Some(key) = &self.key else {
            return "-".to_owned();
        };
        if let Some(name) = key
            .strip_prefix("tag:")
            .or_else(|| key.strip_prefix("ref:"))
        {
            return name.to_owned();
        }
        let pin = key.strip_prefix("commit:").or_else(|| {
            key.strip_prefix("digest:")
                .map(|digest| digest.split_once(':').map_or(digest, |(_, hex)| hex))
        });
        match pin {
            Some(hex) => hex.chars().take(SHORT_PIN_LENGTH).collect(),
            None => "<default branch>".to_owned(),
        }
    }
}

/// What a fetch holds its package by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchHolder {
    /// The identity's installed reference, which the fetch replaces.
    Installed,
    /// A pin of the lockfile at this canonical path, which the fetch adds.
    Pin {
        /// The lockfile's canonical path.
        lockfile: PathBuf,
    },
}

/// A fetch to record.
#[derive(Debug)]
pub struct RecordedFetch {
    /// The remote identity fetched.
    pub identity: Identity,
    /// The reference within it.
    pub reference: RemoteRef,
    /// The package it named.
    pub digest: Digest,
    /// The package's manifest `name`, `None` when the record of an earlier fetch did not keep it.
    pub name: Option<AgentName>,
    /// The Git commit, for a Git identity.
    pub commit: Option<String>,
    /// When it was fetched.
    pub now: Timestamp,
    /// Whether each MCP server's registry name was confirmed.
    pub registry_names: BTreeMap<ServerName, RegistryNameState>,
    /// What holds the package once it is recorded.
    pub holder: FetchHolder,
}

/// What removing a remote reference or a pinned package did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedRemote {
    /// The package the references named.
    pub digest: Digest,
    /// The references and local names that no longer hold it, remote ones first.
    pub holders: Vec<PackageHolder>,
    /// The last, in `holders`' order, of the local names among them that `pandra agent load`
    /// gave the package.
    pub last_loaded_name: Option<LocalName>,
    /// What happened to the package.
    pub release: Release,
}

/// The installed reference [`Store::record_fetch`] replaced, and what became of its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedFrom {
    /// The package the replaced reference named.
    pub previous: Digest,
    /// The replaced reference's key.
    pub previous_key: String,
    /// What became of the package, or `None` when it stayed the installed one.
    pub release: Option<Release>,
}

impl Store {
    /// The reference record of `identity`, if it has been fetched.
    ///
    /// # Errors
    ///
    /// `Io`, `Damaged`, `NotRegular`, `OlderForm`, or `Newer` when the record cannot be read.
    pub fn reference_record(
        &self,
        identity: &Identity,
    ) -> Result<Option<ReferenceRecord>, StoreError> {
        let name = record_name(identity);
        read_reference(&self.layout.reference_record(&name))
    }

    /// Every reference record, sorted by identity text.
    ///
    /// # Errors
    ///
    /// As [`Store::scan_reference_records`], and the error of the first record, in the order of
    /// their files' paths, that cannot be used.
    pub fn reference_records(&self) -> Result<Vec<ReferenceRecord>, StoreError> {
        let scan = self.scan_reference_records()?;
        match scan.unusable.into_iter().next() {
            Some(error) => Err(error),
            None => Ok(scan.usable),
        }
    }

    /// Every reference record that reads, sorted by identity text, and the error of each that
    /// cannot be used, in the order of their files' paths.
    ///
    /// # Errors
    ///
    /// `Io` when the directory cannot be listed or a record cannot be read.
    pub fn scan_reference_records(&self) -> Result<RecordScan<ReferenceRecord>, StoreError> {
        let dir = self.layout.references();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(RecordScan {
                    usable: Vec::new(),
                    unusable: Vec::new(),
                });
            }
            Err(error) => return Err(io_error(&dir)(error)),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let path = entry.map_err(io_error(&dir))?.path();
            // Records are `<hex>.json`; an atomic write's temporary files end in `.tmp`.
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                paths.push(path);
            }
        }
        paths.sort();
        let mut usable = Vec::new();
        let mut unusable = Vec::new();
        for path in paths {
            match read_reference(&path) {
                // A record deleted since the listing is no record.
                Ok(record) => usable.extend(record),
                Err(error) if error.is_unusable_record() => unusable.push(error),
                Err(error) => return Err(error),
            }
        }
        // An OCI and a Git identity may have the same text; the kind breaks the tie.
        usable.sort_by_key(|record: &ReferenceRecord| {
            (record.identity.to_string(), record.identity.kind_key())
        });
        Ok(RecordScan { usable, unusable })
    }

    /// Deletes the record of `identity`, which it reads again under `lock`, when it is of an
    /// older form.
    ///
    /// # Errors
    ///
    /// `ReferenceNotFound` when there is no record or it reads, the record's own error when it
    /// cannot be used otherwise, and `Io` when it cannot be deleted.
    pub fn remove_older_reference(
        &self,
        _lock: &StoreLock<'_>,
        identity: &Identity,
    ) -> Result<(), StoreError> {
        let path = self.layout.reference_record(&record_name(identity));
        match read_reference(&path) {
            Err(StoreError::OlderForm(_)) => {
                pandra_fs::remove_file_if_present(&path).map_err(io_error(&path))?;
                Ok(())
            }
            Ok(_) => Err(StoreError::ReferenceNotFound {
                reference: identity.to_string(),
            }),
            Err(error) => Err(error),
        }
    }

    /// The record [`Store::record_fetch`] would write for `fetch`, and the installed reference
    /// it would replace, refused when it would be larger than its reader takes.
    fn fetched_record(
        &self,
        fetch: &RecordedFetch,
    ) -> Result<(ReferenceRecord, Option<Held>), StoreError> {
        let mut record = self
            .reference_record(&fetch.identity)?
            .unwrap_or_else(|| ReferenceRecord::empty(fetch.identity.clone()));
        let key = fetch.reference.key();
        let replaced = match &fetch.holder {
            FetchHolder::Installed => record.installed.replace(Held {
                key,
                digest: fetch.digest,
            }),
            FetchHolder::Pin { lockfile } => {
                // A lockfile pins each package once, under the reference it was last fetched by.
                record
                    .pins
                    .retain(|pin| pin.lockfile != *lockfile || pin.digest != fetch.digest);
                let pin = Pin {
                    lockfile: lockfile.clone(),
                    key,
                    digest: fetch.digest,
                };
                let at = record.pins.binary_search(&pin).unwrap_or_else(|at| at);
                record.pins.insert(at, pin);
                None
            }
        };
        record.packages.insert(
            fetch.digest,
            FetchedPackage {
                name: fetch.name.clone(),
                commit: fetch.commit.clone(),
                fetched_at: fetch.now,
                registry_names: fetch.registry_names.clone(),
            },
        );
        let record = self.with_held_entries(record)?;
        if written_len(&record) > usize::try_from(MAX_RECORD_BYTES).unwrap_or(usize::MAX) {
            return Err(StoreError::RecordTooLarge {
                identity: fetch.identity.to_string(),
            });
        }
        Ok((record, replaced))
    }

    /// Refuses `fetch` as [`Store::record_fetch`] would for the size of the record it writes,
    /// writing nothing, so a refusal comes before the package is published.
    ///
    /// # Errors
    ///
    /// `RecordTooLarge` when the record would pass the limit its reader takes, and the errors
    /// of reading the record and the store.
    pub fn check_fetch(
        &self,
        _lock: &StoreLock<'_>,
        fetch: &RecordedFetch,
    ) -> Result<(), StoreError> {
        self.fetched_record(fetch).map(drop)
    }

    /// Records `fetch`, whose package must be published already: as the identity's installed
    /// reference, replacing the one it had, or as a lockfile's pin, which replaces nothing. A
    /// replaced installed reference is returned with what became of its package, which is
    /// renamed out of the store when nothing else holds it.
    ///
    /// # Errors
    ///
    /// `RecordTooLarge` as [`Store::check_fetch`] refuses, which writes nothing, and the errors
    /// of reading and writing records and of releasing the old package.
    pub fn record_fetch(
        &self,
        lock: &StoreLock<'_>,
        fetch: &RecordedFetch,
        users: &dyn PackageUsers,
    ) -> Result<(Option<MovedFrom>, Option<PendingRemoval>), StoreError> {
        let (record, replaced) = self.fetched_record(fetch)?;
        self.write_reference_record(&record)?;
        let key = fetch.reference.key();
        let Some(previous) = replaced.filter(|held| held.key != key || held.digest != fetch.digest)
        else {
            return Ok((None, None));
        };
        if previous.digest == fetch.digest {
            return Ok((
                Some(MovedFrom {
                    previous: previous.digest,
                    previous_key: previous.key,
                    release: None,
                }),
                None,
            ));
        }
        let (release, pending) = self.release_package(lock, &previous.digest, users)?;
        Ok((
            Some(MovedFrom {
                previous: previous.digest,
                previous_key: previous.key,
                release: Some(release),
            }),
            pending,
        ))
    }

    /// Removes `reference`, the installed reference of `identity`. A pinned reference removes
    /// its package with the installed references and local names that hold it, as
    /// [`Store::remove_pinned_package`] does. With [`Force::Yes`], an unpinned reference whose
    /// package sessions use goes, and the package stays until its last session goes.
    ///
    /// # Errors
    ///
    /// `ReferenceNotFound` when the record is missing or `reference` is not its installed one,
    /// `InUse` without `force` when this was the last holder of a package that sessions use,
    /// `SessionsUnreadable` without `force` when it was the last one while a session record cannot
    /// be used, and the errors of [`Store::remove_pinned_package`] for a pinned reference.
    pub fn remove_remote_reference(
        &self,
        lock: &StoreLock<'_>,
        identity: &Identity,
        reference: &RemoteRef,
        force: Force,
        users: &dyn PackageUsers,
    ) -> Result<(RemovedRemote, Option<PendingRemoval>), StoreError> {
        let not_found = || StoreError::ReferenceNotFound {
            reference: identity.to_string(),
        };
        let record = self.reference_record(identity)?.ok_or_else(not_found)?;
        match reference {
            RemoteRef::PinnedDigest(digest) => {
                if !record.holds(digest) {
                    return Err(not_found());
                }
                return self.remove_pinned_package(lock, digest, force, users);
            }
            RemoteRef::PinnedCommit(commit) => {
                // The commit's own key names one package even when two refs built the same
                // commit into different packages.
                let key = reference.key();
                let keyed = record
                    .installed
                    .iter()
                    .map(|held| (&held.key, held.digest))
                    .chain(record.pins.iter().map(|pin| (&pin.key, pin.digest)))
                    .find(|(held, _)| **held == key)
                    .map(|(_, digest)| digest);
                let digest = keyed
                    .or_else(|| {
                        record
                            .packages
                            .iter()
                            .find(|(digest, package)| {
                                package.commit.as_deref() == Some(commit) && record.holds(digest)
                            })
                            .map(|(digest, _)| *digest)
                    })
                    .ok_or_else(not_found)?;
                return self.remove_pinned_package(lock, &digest, force, users);
            }
            RemoteRef::Tag(_) | RemoteRef::GitRef(_) | RemoteRef::DefaultBranch => {}
        }
        let key = reference.key();
        self.remove_installed_key(lock, record, key, force, users)
    }

    /// Removes the installed reference of `identity`, whatever its key: a pinned one too, without
    /// the other holders of its package, as a short name removes the installed agent it names.
    /// With [`Force::Yes`], a reference whose package sessions use goes, and the package stays
    /// until its last session goes.
    ///
    /// # Errors
    ///
    /// `ReferenceNotFound` when the record is missing or holds no installed reference, `InUse`
    /// and `SessionsUnreadable` without `force` as [`Store::remove_remote_reference`] gives them,
    /// and the errors of reading and writing the store.
    pub fn remove_installed(
        &self,
        lock: &StoreLock<'_>,
        identity: &Identity,
        force: Force,
        users: &dyn PackageUsers,
    ) -> Result<(RemovedRemote, Option<PendingRemoval>), StoreError> {
        let not_found = || StoreError::ReferenceNotFound {
            reference: identity.to_string(),
        };
        let record = self.reference_record(identity)?.ok_or_else(not_found)?;
        let key = record.installed.as_ref().ok_or_else(not_found)?.key.clone();
        self.remove_installed_key(lock, record, key, force, users)
    }

    /// Removes the installed reference of `record`, which must have `key`.
    fn remove_installed_key(
        &self,
        lock: &StoreLock<'_>,
        record: ReferenceRecord,
        key: String,
        force: Force,
        users: &dyn PackageUsers,
    ) -> Result<(RemovedRemote, Option<PendingRemoval>), StoreError> {
        let identity = record.identity.clone();
        let (record, digest, release) = self.without_installed(lock, record, &key, users)?;
        let release = refuse_in_use(release, force)?;
        self.write_reference_record(&record)?;
        let pending = self.carry_out(lock, &digest, &release)?;
        Ok((
            RemovedRemote {
                digest,
                holders: vec![PackageHolder {
                    identity,
                    key: Some(key),
                    held_by: HeldBy::Installed,
                }],
                last_loaded_name: None,
                release,
            },
            pending,
        ))
    }

    /// `record` without its installed reference, which must have `key`, with the package it
    /// named and what its release would be, decided on the records as they would be; nothing is
    /// written.
    fn without_installed(
        &self,
        lock: &StoreLock<'_>,
        mut record: ReferenceRecord,
        key: &str,
        users: &dyn PackageUsers,
    ) -> Result<(ReferenceRecord, Digest, Release), StoreError> {
        let Some(held) = record.installed.take().filter(|held| held.key == key) else {
            return Err(StoreError::ReferenceNotFound {
                reference: record.identity.to_string(),
            });
        };
        let mut records = self.reference_records()?;
        records.retain(|other| other.identity != record.identity);
        records.push(record.clone());
        let release = release_of(lock, &self.names()?, &records, &held.digest, users)?;
        Ok((record, held.digest, release))
    }

    /// The refusal removing `holder`, the installed reference of `record`, would meet without
    /// `--force`, by the same checks the removal makes: several holders of a pinned key's
    /// package, or sessions using the package it is the last holder of. Nothing is changed.
    ///
    /// # Errors
    ///
    /// The errors of reading the store and of `users`; `ReferenceNotFound` for a key that is not
    /// `record`'s installed one.
    pub fn removal_refusal(
        &self,
        lock: &StoreLock<'_>,
        record: &ReferenceRecord,
        holder: &PackageHolder,
        users: &dyn PackageUsers,
    ) -> Result<Option<StoreError>, StoreError> {
        let key = holder.key.as_deref().unwrap_or_default();
        if holder.is_pinned() {
            let digest = record
                .installed
                .as_ref()
                .filter(|held| held.key == key)
                .map(|held| held.digest)
                .ok_or_else(|| StoreError::ReferenceNotFound {
                    reference: record.identity.to_string(),
                })?;
            return self.pinned_refusal(lock, &digest, users);
        }
        let release = self.without_installed(lock, record.clone(), key, users)?.2;
        Ok(refuse_in_use(release, Force::No).err())
    }

    /// What refuses the removal of the package `digest` without `--force`: several installed
    /// references or names holding it, sessions using it while no pin keeps it, or a session
    /// record that cannot be used.
    fn pinned_refusal(
        &self,
        lock: &StoreLock<'_>,
        digest: &Digest,
        users: &dyn PackageUsers,
    ) -> Result<Option<StoreError>, StoreError> {
        let records = self.reference_records()?;
        let holders = removable_holders(&records, &self.names()?, digest);
        if holders.len() > 1 {
            return Ok(Some(StoreError::SeveralReferences {
                references: holders.iter().map(PackageHolder::command_text).collect(),
            }));
        }
        let pinned = records
            .iter()
            .any(|record| record.pins.iter().any(|pin| pin.digest == *digest));
        if pinned {
            return Ok(None);
        }
        match users.users_of(lock, digest) {
            Ok(users) => Ok((!users.is_empty()).then_some(StoreError::InUse { users })),
            // Whether sessions use it is unknown, which `--force` gets past as it does sessions.
            Err(StoreError::SessionsUnreadable(record)) => {
                Ok(Some(StoreError::SessionsUnreadable(record)))
            }
            Err(error) => Err(error),
        }
    }

    /// Removes the installed references and local names that hold the package `digest`, never a
    /// pin, and releases the package: the one operation behind every pinned removal.
    ///
    /// # Errors
    ///
    /// `ReferenceNotFound` when no installed reference or local name holds the digest while pins
    /// do, or nothing holds it and the store does not have it, `SeveralReferences` without `force` when more than one installed reference or name holds
    /// it, `InUse` without `force` when sessions use it and no pin keeps it, `SessionsUnreadable`
    /// without `force` when a session record cannot be used, and the errors of reading and
    /// writing records.
    pub fn remove_pinned_package(
        &self,
        lock: &StoreLock<'_>,
        digest: &Digest,
        force: Force,
        users: &dyn PackageUsers,
    ) -> Result<(RemovedRemote, Option<PendingRemoval>), StoreError> {
        let records = self.reference_records()?;
        let mut names = self.names()?;
        let holders = removable_holders(&records, &names, digest);
        let pinned = records.iter().any(|record| record.holds(digest));
        // No command removes a pin its lockfile still names, so a package only pins hold has
        // nothing to remove.
        if holders.is_empty() && (pinned || self.package(digest)?.is_none()) {
            return Err(StoreError::ReferenceNotFound {
                reference: digest.to_string(),
            });
        }
        if force == Force::No
            && let Some(refusal) = self.pinned_refusal(lock, digest, users)?
        {
            return Err(refusal);
        }
        for mut record in records {
            if record
                .installed
                .as_ref()
                .is_none_or(|held| held.digest != *digest)
            {
                continue;
            }
            record.installed = None;
            self.write_reference_record(&record)?;
        }
        // The names come in name order, the order `holders` lists them in.
        let last_loaded_name = names
            .iter()
            .filter(|(_, record)| {
                record.digest == *digest && matches!(record.origin, NameOrigin::Load { .. })
            })
            .last()
            .map(|(name, _)| name.clone());
        if !names.names_for(digest).is_empty() {
            names.remove_digest(digest);
            self.write_names(&names)?;
        }
        let release = release_of(lock, &names, &self.reference_records()?, digest, users)?;
        let pending = self.carry_out(lock, digest, &release)?;
        Ok((
            RemovedRemote {
                digest: *digest,
                holders,
                last_loaded_name,
                release,
            },
            pending,
        ))
    }

    /// The remote identities whose installed reference or pins hold `digest`, sorted by identity
    /// text; a fetch entry alone gives a digest no identity.
    ///
    /// # Errors
    ///
    /// The errors of [`Store::reference_records`].
    pub fn remote_identities(&self, digest: &Digest) -> Result<Vec<Identity>, StoreError> {
        Ok(self
            .reference_records()?
            .into_iter()
            .filter(|record| record.holds(digest))
            .map(|record| record.identity)
            .collect())
    }

    /// `record` with the fetch entries of the packages it holds and of those the store still
    /// has, and no other.
    fn with_held_entries(
        &self,
        mut record: ReferenceRecord,
    ) -> Result<ReferenceRecord, StoreError> {
        let mut packages = BTreeMap::new();
        for (digest, package) in std::mem::take(&mut record.packages) {
            if record.holds(&digest) || self.package(&digest)?.is_some() {
                packages.insert(digest, package);
            }
        }
        record.packages = packages;
        Ok(record)
    }

    /// Writes `record` with the entries [`Store::with_held_entries`] keeps, or deletes its file
    /// once it holds nothing and no entry is left.
    pub(crate) fn write_reference_record(
        &self,
        record: &ReferenceRecord,
    ) -> Result<(), StoreError> {
        let record = self.with_held_entries(record.clone())?;
        let path = self.layout.reference_record(&record_name(&record.identity));
        if record.installed.is_some() || !record.pins.is_empty() || !record.packages.is_empty() {
            return write_record(&path, &record);
        }
        pandra_fs::remove_file_if_present(&path).map_err(io_error(&path))?;
        Ok(())
    }
}

/// Reads the reference record at `path`, which must name an identity whose record's file `path`
/// is: one that does not read is of an older form when it does, and damaged otherwise, as is one
/// that reads but names another identity.
pub(crate) fn read_reference(path: &Path) -> Result<Option<ReferenceRecord>, StoreError> {
    let filed_as = |identity: &Identity| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| record_name(identity) == stem)
    };
    let record = read_store_record::<ReferenceRecord>(path, StoreRecord::Reference, |record| {
        let identity = identity_form::deserialize(record.get("identity")?).ok()?;
        filed_as(&identity).then_some(OlderKind::Reference(identity))
    })?;
    match record {
        Some(record) if !filed_as(&record.identity) => Err(damaged(
            path,
            StoreRecord::Reference,
            "it names another identity than its file is for".to_owned(),
        )),
        record => Ok(record),
    }
}

/// The file name of an identity's record, without `.json`: the SHA-256 of its kind key, so an
/// identity's text never becomes a path.
pub(crate) fn record_name(identity: &Identity) -> String {
    Digest::sha256(identity.kind_key().as_bytes()).hex()
}

/// The installed references and local names that hold `digest`, which a pinned removal takes:
/// the installed reference of each identity in record order, then the local names in name order.
fn removable_holders(
    records: &[ReferenceRecord],
    names: &LocalNames,
    digest: &Digest,
) -> Vec<PackageHolder> {
    let mut holders: Vec<PackageHolder> = records
        .iter()
        .flat_map(|record| record.holders(digest))
        .filter(|holder| holder.held_by == HeldBy::Installed)
        .collect();
    holders.extend(
        names
            .names_for(digest)
            .into_iter()
            .map(|name| PackageHolder {
                identity: Identity::LocalName(name.clone()),
                key: None,
                held_by: HeldBy::LocalName,
            }),
    );
    holders
}

/// What follows the identity in a command for a reference key: `:<tag>`, `@<digest>`,
/// `@<commit>`, `@<ref>`, or nothing for the default branch.
pub(crate) fn key_suffix(key: &str) -> String {
    if let Some(tag) = key.strip_prefix("tag:") {
        format!(":{tag}")
    } else if let Some(pin) = key
        .strip_prefix("digest:")
        .or_else(|| key.strip_prefix("commit:"))
        .or_else(|| key.strip_prefix("ref:"))
    {
        format!("@{pin}")
    } else {
        String::new()
    }
}

pub(crate) mod pins;
