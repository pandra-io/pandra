//! Agent environments, their asset generations, and the harness homes built from them.
//!
//! An agent environment is named by the SHA-256 of its identity ([`environment_id`]) and holds
//! the assets prepared for it in generations: one read-only directory per [`Tree`] digest, written
//! in `tmp/` and published by one rename, so a generation is complete or absent. A session record
//! names the environment and generation it launches from. Collection
//! ([`Environments::take_unused`]), under the store-wide lock, removes what no session record names; it runs only for
//! `pandra system prune`, so a run that is between preparing a generation and writing its record
//! while a prune runs can lose it.
//!
//! A harness home belongs to one session and its agent can write it, so before every launch each
//! entry Pandra generates in it is checked without following links and replaced when it differs,
//! and the harness's own files are never touched. `.pandra-home.json` lists what Pandra
//! generated, so an entry it no longer generates is removed and nothing else is. Every location
//! is recomputed from IDs, never taken from a record or a link.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use pandra_fs::{Dirs, FsError, StoreLock, remove_tree};
use pandra_package::{Digest, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{HarnessKind, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::layout::{DIR_MODE, Layout};
use crate::record::{read_regular_record, write_record_ordered};
use crate::sessions::take_out;
use crate::store::{
    Durability, READ_ONLY_DIR_MODE, claim_temporary, set_mode, sync_dir, write_tree,
};
use crate::{
    HomeLock, Listed, PendingDelete, SessionError, Sessions, StoreError, entries, os_error,
};

/// The version of the identity an [`EnvironmentId`] hashes.
const IDENTITY_VERSION: u64 = 1;

/// The number of hexadecimal digits in an [`EnvironmentId`].
const ID_DIGITS: usize = 64;

/// The file in an environment's directory that holds its inputs, for people debugging.
const ENVIRONMENT_FILE: &str = "environment.json";

/// The permissions of [`ENVIRONMENT_FILE`]: read-only, since it is written once.
const ENVIRONMENT_FILE_MODE: u32 = 0o444;

/// The file in a harness home that lists the entries Pandra generated there.
const MARKER_FILE: &str = ".pandra-home.json";

/// The permission bits compared with a generated file's mode.
const PERMISSION_BITS: u32 = 0o7777;

/// The prefix of a temporary directory a generation is written into.
const STAGE_PREFIX: &str = "generation";

/// The prefix of the directory a collected environment waits in to be deleted.
const ENVIRONMENT_REMOVE_PREFIX: &str = "environment-remove";

/// The prefix of the directory a collected generation waits in to be deleted.
const GENERATION_REMOVE_PREFIX: &str = "generation-remove";

/// The prefix of the directory a removed harness home waits in to be deleted.
const HOME_REMOVE_PREFIX: &str = "home-remove";

/// The identity of an agent environment: 64 lowercase hexadecimal digits, the SHA-256 of its
/// canonical identity ([`environment_id`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnvironmentId(String);

impl EnvironmentId {
    /// The 64 hexadecimal digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EnvironmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for EnvironmentId {
    type Err = ParseEnvironmentRefError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if pandra_package::is_lower_hex(text, ID_DIGITS) {
            Ok(Self(text.to_owned()))
        } else {
            Err(ParseEnvironmentRefError)
        }
    }
}

/// The identity of the agent environment for the package `package` on `harness` with the
/// settings that shape its harness home: the SHA-256 of the canonical JSON
/// `{"harness":...,"package":"sha256:...","settings":{...},"version":1}`.
///
/// # Panics
///
/// Never: a JSON value always serializes.
pub fn environment_id(
    package: &Digest,
    harness: HarnessKind,
    settings: &BTreeMap<String, Value>,
) -> EnvironmentId {
    let identity = json!({
        "harness": harness.as_str(),
        "package": package.to_string(),
        "settings": settings,
        "version": IDENTITY_VERSION,
    });
    let bytes = to_canonical_vec(&identity).expect("a JSON value serializes");
    EnvironmentId(Digest::sha256(&bytes).hex())
}

/// The environment and generation a session launches from, as its record names them: the
/// record's `environment` is the ID's 64 hexadecimal digits and its `generation` the digest's
/// `sha256:<hex>`, as their `Display` writes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentRef {
    /// The agent environment.
    pub environment: EnvironmentId,
    /// The digest of the generation.
    pub generation: Digest,
}

impl EnvironmentRef {
    /// Reads the reference from a record's `environment` and `generation` fields; `None` when
    /// the record names none.
    ///
    /// # Errors
    ///
    /// [`ParseEnvironmentRefError`] when only one field is set or either is not spelled as
    /// Pandra writes it.
    pub fn from_record_fields(
        environment: Option<&str>,
        generation: Option<&str>,
    ) -> Result<Option<Self>, ParseEnvironmentRefError> {
        match (environment, generation) {
            (None, None) => Ok(None),
            (Some(environment), Some(generation)) => Ok(Some(Self {
                environment: environment.parse()?,
                generation: generation.parse().map_err(|_| ParseEnvironmentRefError)?,
            })),
            _ => Err(ParseEnvironmentRefError),
        }
    }
}

/// Text that does not spell an agent environment reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid agent environment reference")]
pub struct ParseEnvironmentRefError;

/// A generation of an agent environment: the assets prepared for it, in a read-only directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    /// The environment it belongs to.
    pub environment: EnvironmentId,
    /// The digest of its tree, which names it.
    pub digest: Digest,
    /// Its directory.
    pub dir: PathBuf,
}

/// An entry Pandra generates in a harness home, at a `/`-separated path relative to the home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeItem {
    /// A regular file.
    File {
        /// Its path in the home.
        path: String,
        /// Its contents.
        contents: Vec<u8>,
        /// Its permission bits, such as `0o644`.
        mode: u32,
    },
    /// A symbolic link.
    Link {
        /// Its path in the home.
        path: String,
        /// What it points to.
        target: PathBuf,
    },
}

impl HomeItem {
    /// Its path in the home.
    fn path(&self) -> &str {
        match self {
            Self::File { path, .. } | Self::Link { path, .. } => path,
        }
    }
}

/// What [`Environments::sync_home`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeSync {
    /// Whether the home was created because there was none.
    pub created: bool,
    /// The paths of the generated entries written because they were missing or differed from
    /// what is generated, in the order of the items.
    pub rewritten: Vec<String>,
}

/// An agent environment operation failed.
#[derive(Debug, Error)]
pub enum EnvironmentError {
    /// Reading or writing the data directory failed.
    #[error("cannot use the agent environments")]
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A harness home entry has a path that is not a relative path of normal segments, which is a
    /// bug in the adapter that generated it.
    #[error("a generated harness home entry has an invalid path")]
    InvalidPath {
        /// The path.
        path: String,
    },
    /// The home lock held is another session's.
    #[error("the lock held is not the lock of the harness home to prepare")]
    WrongLock,
    /// Claiming a temporary directory or writing a generation's files failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The session records cannot be read.
    #[error(transparent)]
    Session(#[from] SessionError),
}

impl From<FsError> for EnvironmentError {
    fn from(error: FsError) -> Self {
        let path = error.path().to_path_buf();
        Self::Io {
            path,
            source: os_error(error),
        }
    }
}

/// The agent environments and harness homes under one data directory.
#[derive(Debug)]
pub struct Environments {
    layout: Layout,
}

impl Environments {
    /// Opens the agent environments in the data directory of `dirs`, creating the directories
    /// they use with mode 0700 when they are missing.
    ///
    /// # Errors
    ///
    /// [`EnvironmentError::Io`] when a directory cannot be created.
    pub fn open(dirs: &Dirs) -> Result<Environments, EnvironmentError> {
        let layout = Layout::new(dirs.data_dir());
        for dir in [
            layout.environments(),
            layout.homes(),
            layout.locks(),
            layout.tmp(),
        ] {
            pandra_fs::create_private_dirs(&dir).map_err(io_error(&dir))?;
        }
        Ok(Self { layout })
    }

    /// Returns the generation of `tree` in the environment `id`, writing it first when it does
    /// not exist; a new environment gets `inputs` in its `environment.json`.
    ///
    /// No lock is needed: a generation is written once and published by one rename. Until a
    /// session record names it, collection may remove it again.
    ///
    /// # Errors
    ///
    /// [`EnvironmentError::Store`] when the generation's files cannot be written, and
    /// [`EnvironmentError::Io`] for any other failure. Nothing is left behind in `tmp/`.
    pub fn ensure_generation(
        &self,
        id: &EnvironmentId,
        inputs: &Value,
        tree: &Tree,
    ) -> Result<Generation, EnvironmentError> {
        let digest = tree.digest();
        let dir = self.layout.generation(id, &digest);
        if is_directory(&dir).map_err(io_error(&dir))? {
            return Ok(Generation {
                environment: id.clone(),
                digest,
                dir,
            });
        }
        let staged = self.stage_generation(tree)?;
        self.publish_generation(id, inputs, staged)
    }

    /// Writes `tree` into a new temporary directory, ready for
    /// [`Environments::publish_generation`].
    fn stage_generation(&self, tree: &Tree) -> Result<StagedGeneration, EnvironmentError> {
        let staged = StagedGeneration {
            dir: claim_temporary(&self.layout.tmp(), STAGE_PREFIX)?,
            digest: tree.digest(),
        };
        write_tree(&staged.dir, tree, Durability::Synced)?;
        Ok(staged)
    }

    /// Publishes `staged` as a generation of the environment `id` by renaming it into place, which
    /// then makes it read-only; when the generation exists, the staged copy is discarded.
    fn publish_generation(
        &self,
        id: &EnvironmentId,
        inputs: &Value,
        staged: StagedGeneration,
    ) -> Result<Generation, EnvironmentError> {
        let generation = Generation {
            environment: id.clone(),
            digest: staged.digest,
            dir: self.layout.generation(id, &staged.digest),
        };
        let dir = &generation.dir;
        // Equal digests are equal content, so when the generation exists, the copy just staged is
        // removed.
        if is_directory(dir).map_err(io_error(dir))? {
            drop(staged);
            return Ok(generation);
        }
        self.create_environment(id, inputs)?;
        if let Err(error) = fs::rename(&staged.dir, dir) {
            drop(staged);
            // Another writer published it in between.
            if is_directory(dir).map_err(io_error(dir))? {
                return Ok(generation);
            }
            return Err(io_error(dir)(error));
        }
        set_mode(dir, READ_ONLY_DIR_MODE).map_err(io_error(dir))?;
        // Before a record names the generation, its directory entry must survive a crash.
        let generations = self.layout.generations(id);
        sync_dir(&generations).map_err(io_error(&generations))?;
        Ok(generation)
    }

    /// Creates the directory of the environment `id` with its `environment.json` and its
    /// `generations/`, keeping what exists.
    fn create_environment(
        &self,
        id: &EnvironmentId,
        inputs: &Value,
    ) -> Result<(), EnvironmentError> {
        let dir = self.layout.environment(id);
        make_directory(&dir).map_err(io_error(&dir))?;
        let mut bytes = serde_json::to_vec_pretty(inputs).expect("a JSON value serializes");
        bytes.push(b'\n');
        match pandra_fs::create_new(&dir.join(ENVIRONMENT_FILE), &bytes, ENVIRONMENT_FILE_MODE) {
            Ok(()) | Err(FsError::Exists { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        let generations = self.layout.generations(id);
        make_directory(&generations).map_err(io_error(&generations))?;
        Ok(())
    }

    /// The generation `reference` names, at its place in the data directory, whether or not it
    /// exists.
    pub fn generation(&self, reference: &EnvironmentRef) -> Generation {
        Generation {
            environment: reference.environment.clone(),
            digest: reference.generation,
            dir: self
                .layout
                .generation(&reference.environment, &reference.generation),
        }
    }

    /// The harness home of the session `session`: `<data>/environments/homes/<ID>`.
    pub fn home_dir(&self, session: &SessionId) -> PathBuf {
        self.layout.home(session)
    }

    /// Prepares the harness home of `session` from `items`, generated for `generation`, under
    /// the home's `lock`: creates the home (mode 0700) when there is none, removes the entries a
    /// previous sync generated that `items` no longer has, and writes each item that is missing
    /// or differs.
    ///
    /// Nothing is followed: an entry in the place of an item or of a directory above it, such as
    /// a link the agent planted, is replaced, never written through. Entries that Pandra did not
    /// generate stay as they are.
    ///
    /// Only a live run syncs a home, so the marker that lists the generated entries is written
    /// ordered: on the device of the data directory, it is durable once the run's flush returns.
    ///
    /// # Errors
    ///
    /// [`EnvironmentError::WrongLock`] when `lock` is another session's home lock,
    /// [`EnvironmentError::InvalidPath`] when an item's path is not a relative path of normal
    /// segments, both before anything changes; and [`EnvironmentError::Io`] when the home cannot
    /// be written.
    pub fn sync_home(
        &self,
        lock: &HomeLock,
        session: &SessionId,
        generation: &Generation,
        items: &[HomeItem],
    ) -> Result<HomeSync, EnvironmentError> {
        if lock.id() != session {
            return Err(EnvironmentError::WrongLock);
        }
        let mut marker = HomeMarker {
            generation: generation.digest,
            entries: BTreeMap::new(),
        };
        for item in items {
            let path =
                PackagePath::try_new(item.path()).map_err(|_| EnvironmentError::InvalidPath {
                    path: item.path().to_owned(),
                })?;
            marker
                .entries
                .insert(path.to_string(), MarkerEntry::of(item));
        }
        let home = self.layout.home(session);
        let created = make_directory(&home).map_err(io_error(&home))?;
        let marker_path = home.join(MARKER_FILE);
        let previous = read_marker(&marker_path)?;
        // Stale entries go first, since an item may need the place of one, such as a directory
        // where a link was.
        if let Some(previous) = &previous {
            for path in previous.entries.keys() {
                // An entry that is no package path is never Pandra's, whoever listed it.
                if !marker.entries.contains_key(path) && PackagePath::try_new(path).is_ok() {
                    remove_stale(&home, path)?;
                }
            }
        }
        let mut rewritten = Vec::new();
        for item in items {
            if sync_item(&home, item)? {
                rewritten.push(item.path().to_owned());
            }
        }
        if previous.as_ref() != Some(&marker) {
            remove_directory(&marker_path)?;
            write_record_ordered(&marker_path, &marker)?;
        }
        Ok(HomeSync { created, rewritten })
    }

    /// Renames the harness home of `session` into `tmp/`, so it is gone at once, deletes its lock
    /// file, best effort, and returns what deletes the home's files; `None` when the home is
    /// already gone.
    ///
    /// The caller removes the session under its session lock, so no run can take the home's lock
    /// again; a later lock of the home would create the file anew, and one left behind is used as
    /// it is.
    ///
    /// # Errors
    ///
    /// [`EnvironmentError::Store`] when the home cannot be moved: it is then where it was, and its
    /// lock file too.
    pub fn take_home(
        &self,
        _lock: &StoreLock<'_>,
        session: &SessionId,
    ) -> Result<Option<PendingDelete>, EnvironmentError> {
        let taken = take_out(
            &self.layout.home(session),
            &self.layout.tmp(),
            HOME_REMOVE_PREFIX,
        )?;
        // Best effort: once the home has moved the caller must hear that it did, and a lock file
        // left behind is harmless.
        let _ = fs::remove_file(self.layout.home_lock(session));
        Ok(taken)
    }

    /// Renames every environment and generation that no session record names into `tmp/`, under
    /// the store-wide lock, so they are gone at once, and returns what deletes their files.
    ///
    /// While a record cannot be read, or names its environment in a way that cannot be read, it
    /// could name anything, so nothing is collected. Only real directories are looked into: a link
    /// where an environment or its `generations/` should be is never followed.
    ///
    /// # Errors
    ///
    /// [`EnvironmentError::Session`] when the records cannot be listed, and
    /// [`EnvironmentError::Store`] or [`EnvironmentError::Io`] when something cannot be moved;
    /// what was moved before the failure stays in `tmp/`, harmless.
    pub fn take_unused(
        &self,
        _lock: &StoreLock<'_>,
        sessions: &Sessions,
    ) -> Result<TakenUnused, EnvironmentError> {
        let mut taken = TakenUnused::default();
        let Some(named) = named_generations(sessions)? else {
            return Ok(taken);
        };
        let tmp = self.layout.tmp();
        let environments = self.layout.environments();
        for id in
            entries(&environments, |name| name.parse().ok()).map_err(io_error(&environments))?
        {
            let dir = self.layout.environment(&id);
            let Some(kept) = named.get(&id) else {
                taken
                    .environments
                    .extend(take_out(&dir, &tmp, ENVIRONMENT_REMOVE_PREFIX)?);
                continue;
            };
            let generations = self.layout.generations(&id);
            if !is_directory(&dir).map_err(io_error(&dir))?
                || !is_directory(&generations).map_err(io_error(&generations))?
            {
                continue;
            }
            let digests = entries(&generations, |name| format!("sha256:{name}").parse().ok())
                .map_err(io_error(&generations))?;
            for digest in digests.iter().filter(|digest| !kept.contains(digest)) {
                let dir = self.layout.generation(&id, digest);
                taken
                    .generations
                    .extend(take_out(&dir, &tmp, GENERATION_REMOVE_PREFIX)?);
            }
        }
        Ok(taken)
    }
}

/// What [`Environments::take_unused`] took out of place, waiting to be deleted.
#[derive(Debug, Default)]
#[must_use = "the files stay in tmp/ until each is finished"]
pub struct TakenUnused {
    /// Whole agent environments that no session uses.
    pub environments: Vec<PendingDelete>,
    /// Generations of environments that sessions use, which no session uses.
    pub generations: Vec<PendingDelete>,
}

/// A generation written to a temporary directory. Dropping it removes the directory, which after
/// a publish is gone already.
#[derive(Debug)]
struct StagedGeneration {
    dir: PathBuf,
    digest: Digest,
}

impl Drop for StagedGeneration {
    fn drop(&mut self) {
        // Best effort: a leftover in `tmp/` is harmless, and after a publish the temporary name,
        // unique to this process, is not reused, so the removal finds nothing.
        let _ = remove_tree(&self.dir);
    }
}

/// The paths of the entries that the last sync of the harness home `home` generated, as
/// [`Environments::sync_home`] recorded them; none when it has no record that can be used.
///
/// # Errors
///
/// [`EnvironmentError::Io`] when the record cannot be read.
pub fn generated_entries(home: &Path) -> Result<BTreeSet<String>, EnvironmentError> {
    let marker = read_marker(&home.join(MARKER_FILE))?;
    Ok(marker.map_or_else(BTreeSet::new, |marker| marker.entries.into_keys().collect()))
}

/// The record in a harness home of what Pandra generated there.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct HomeMarker {
    /// The generation the entries were generated for.
    generation: Digest,
    /// Every generated entry by its path in the home.
    entries: BTreeMap<String, MarkerEntry>,
}

/// A generated entry as [`HomeMarker`] lists it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MarkerEntry {
    /// A file, with the digest of its contents.
    File {
        /// The digest of its contents.
        digest: Digest,
    },
    /// A link, with its target.
    Link {
        /// Its target, for people reading the record; the link itself is what is compared.
        target: String,
    },
}

impl MarkerEntry {
    fn of(item: &HomeItem) -> Self {
        match item {
            HomeItem::File { contents, .. } => Self::File {
                digest: Digest::sha256(contents),
            },
            HomeItem::Link { target, .. } => Self::Link {
                target: target.to_string_lossy().into_owned(),
            },
        }
    }
}

/// The generations that session records name, by environment; `None` when a record or its
/// reference cannot be read, since it could name any of them.
fn named_generations(
    sessions: &Sessions,
) -> Result<Option<BTreeMap<EnvironmentId, BTreeSet<Digest>>>, EnvironmentError> {
    let mut named: BTreeMap<EnvironmentId, BTreeSet<Digest>> = BTreeMap::new();
    for listed in sessions.list()? {
        let Listed::Record(record) = listed else {
            return Ok(None);
        };
        let reference = EnvironmentRef::from_record_fields(
            record.environment.as_deref(),
            record.generation.as_deref(),
        );
        match reference {
            Ok(Some(reference)) => {
                named
                    .entry(reference.environment)
                    .or_default()
                    .insert(reference.generation);
            }
            Ok(None) => {}
            Err(ParseEnvironmentRefError) => return Ok(None),
        }
    }
    Ok(Some(named))
}

/// Reads the list of generated entries at `path`; `None` when there is none that can be used. The
/// agent can write the home, so a list that is not a regular file or not valid lists nothing, and
/// then nothing is removed.
fn read_marker(path: &Path) -> Result<Option<HomeMarker>, EnvironmentError> {
    match read_regular_record(path) {
        Ok(marker) => Ok(marker),
        Err(StoreError::Io { path, source }) => Err(EnvironmentError::Io { path, source }),
        Err(_) => Ok(None),
    }
}

/// Writes `item` into `home` unless it is there as generated, and returns whether it was written.
fn sync_item(home: &Path, item: &HomeItem) -> Result<bool, EnvironmentError> {
    make_parents(home, item.path())?;
    let path = home.join(item.path());
    let found = match fs::symlink_metadata(&path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error(&path)(error)),
    };
    match item {
        HomeItem::File { contents, mode, .. } => {
            if let Some(metadata) = &found
                && metadata.is_file()
                && metadata.permissions().mode() & PERMISSION_BITS == *mode
                && holds(&path, contents).map_err(io_error(&path))?
            {
                return Ok(false);
            }
            remove_directory(&path)?;
            // Replace the directory entry without writing through it. Every launch checks
            // these generated bytes again, even when the home marker already matches.
            pandra_fs::write_atomic_unsynced(&path, contents, *mode)?;
            // The process's umask may have removed bits when the file was created.
            set_mode(&path, *mode).map_err(io_error(&path))?;
        }
        HomeItem::Link { target, .. } => {
            if let Some(metadata) = &found {
                if metadata.is_symlink()
                    && fs::read_link(&path).map_err(io_error(&path))? == *target
                {
                    return Ok(false);
                }
                if metadata.is_dir() {
                    remove_tree(&path)?;
                } else {
                    fs::remove_file(&path).map_err(io_error(&path))?;
                }
            }
            symlink(target, &path).map_err(io_error(&path))?;
        }
    }
    Ok(true)
}

/// Makes every directory above `path` in `home` a real directory.
fn make_parents(home: &Path, path: &str) -> Result<(), EnvironmentError> {
    let Some((parents, _)) = path.rsplit_once('/') else {
        return Ok(());
    };
    let mut dir = home.to_path_buf();
    for segment in parents.split('/') {
        dir.push(segment);
        make_directory(&dir).map_err(io_error(&dir))?;
    }
    Ok(())
}

/// Removes the entry at `path` in `home`, which Pandra generated and no longer generates. Only a
/// file or link is removed, and only when every directory above it is a real one, so nothing is
/// followed and nothing the harness made is removed.
fn remove_stale(home: &Path, path: &str) -> Result<(), EnvironmentError> {
    let mut entry = home.to_path_buf();
    if let Some((parents, _)) = path.rsplit_once('/') {
        for segment in parents.split('/') {
            entry.push(segment);
            if !is_directory(&entry).map_err(io_error(&entry))? {
                return Ok(());
            }
        }
    }
    let entry = home.join(path);
    match fs::symlink_metadata(&entry) {
        Ok(metadata) if !metadata.is_dir() => fs::remove_file(&entry).map_err(io_error(&entry)),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(&entry)(error)),
    }
}

/// Removes the directory at `path`, if there is one, so a file can take its place.
fn remove_directory(path: &Path) -> Result<(), EnvironmentError> {
    if is_directory(path).map_err(io_error(path))? {
        remove_tree(path)?;
    }
    Ok(())
}

/// Whether the file at `path` holds exactly `contents`, reading at most one byte more.
fn holds(path: &Path, contents: &[u8]) -> io::Result<bool> {
    let limit = u64::try_from(contents.len()).map_or(u64::MAX, |len| len.saturating_add(1));
    let mut bytes = Vec::new();
    File::open(path)?.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes == contents)
}

/// Makes `path` a directory with mode 0700 unless it is one already; anything else there, such as
/// a planted link or file, is removed, never followed. Returns whether it was created.
fn make_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => return Ok(false),
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match DirBuilder::new().mode(DIR_MODE).create(path) {
        Ok(()) => Ok(true),
        // Another writer created it in between.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && is_directory(path)? => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Whether `path` is a directory itself, not a link to one; `false` when nothing is there.
fn is_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Wraps an operating system error on `path` in [`EnvironmentError::Io`].
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> EnvironmentError {
    let path = path.to_path_buf();
    move |source| EnvironmentError::Io { path, source }
}

#[cfg(test)]
mod tests {
    use pandra_fs::EnvVars;
    use pandra_package::FileMode;
    use pandra_test_support::TempDir;

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & PERMISSION_BITS
    }

    fn tree(files: &[(&str, &[u8], FileMode)]) -> Tree {
        let mut tree = Tree::new();
        for (path, contents, mode) in files {
            tree.insert_file(
                PackagePath::try_new(path).expect("path"),
                contents.to_vec(),
                *mode,
            )
            .expect("insert");
        }
        tree
    }

    #[test]
    fn generations_are_written_once() {
        let home = TempDir::new();
        let dirs = Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())]))
            .expect("dirs");
        let environments = Environments::open(&dirs).expect("open");
        let id = environment_id(
            &Digest::sha256(b"package"),
            HarnessKind::ClaudeCode,
            &BTreeMap::new(),
        );
        let inputs = json!({"for": "people debugging"});
        let tree = tree(&[
            ("instructions.md", b"Review.", FileMode::Regular),
            ("skills/x/run.sh", b"#!/bin/sh\n", FileMode::Executable),
        ]);

        let first = environments
            .ensure_generation(&id, &inputs, &tree)
            .expect("ensure");
        assert_eq!(
            first.dir,
            environments.layout.generation(&id, &tree.digest())
        );
        assert_eq!(
            environments
                .ensure_generation(&id, &inputs, &tree)
                .expect("ensure again"),
            first
        );
        // (entry, its mode)
        for (path, expected) in [
            ("", 0o555),
            ("instructions.md", 0o444),
            ("skills", 0o555),
            ("skills/x", 0o555),
            ("skills/x/run.sh", 0o555),
        ] {
            assert_eq!(mode(&first.dir.join(path)), expected, "{path}");
        }

        // Two writers stage the same new generation; the second finds it published.
        let tree = self::tree(&[("instructions.md", b"Other.", FileMode::Regular)]);
        let staged = [
            environments.stage_generation(&tree).expect("stage"),
            environments.stage_generation(&tree).expect("stage"),
        ];
        let tmp = environments.layout.tmp();
        assert_eq!(fs::read_dir(&tmp).expect("list").count(), 2);
        let [one, two] = staged;
        let published = environments
            .publish_generation(&id, &inputs, one)
            .expect("publish");
        assert_eq!(
            environments
                .publish_generation(&id, &inputs, two)
                .expect("publish again"),
            published
        );
        assert_eq!(fs::read_dir(&tmp).expect("list").count(), 0);
        assert_eq!(
            fs::read(published.dir.join("instructions.md")).expect("read"),
            b"Other."
        );
    }
}
