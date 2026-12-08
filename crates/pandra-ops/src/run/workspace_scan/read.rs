//! The scan's reads: the places it reads, in the file system or the commit, and its budget.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use pandra_config::ConfiguredVar;
use pandra_fs::{OpenMode, Opened, open_regular, open_regular_below};
use pandra_git::{CommitError, FetchedCommit};
use pandra_harness::{WorkspaceCustomizations, WorkspaceItems};
use pandra_package::{Escaped, ListedKind, MAX_LINK_TARGET_BYTES, Untrusted};
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, IgnoredAny, MapAccess, Visitor};

use crate::run::vm::env::FlagEnv;

/// The most directory entries the scan lists and paths it looks up, in all.
const MAX_ENTRIES: usize = 1_000;

/// The most JSON files the scan reads.
const MAX_JSON_FILES: usize = 64;

/// The most bytes of one JSON file the scan reads; a longer one names nothing.
const MAX_JSON_BYTES: u64 = 1024 * 1024;

/// The most bytes the scan reads in all: its JSON files and what Git writes for its listings.
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024;

/// Why the scan stopped at [`MAX_TOTAL_BYTES`].
const TOTAL_BYTES_REACHED: &str = "it stopped after reading 4 MiB";

/// The most names the scan keeps.
pub(super) const MAX_NAMES: usize = 10_000;

/// How many manifests deep the scan follows `inherits`.
pub(super) const MAX_INHERITS: usize = 4;

/// How many links of the commit in a row the scan follows to reach one path.
const MAX_LINK_HOPS: usize = 8;

/// A path the scan reads.
#[derive(Debug, Clone)]
pub(super) struct Place {
    /// The path as the harness reads it; under the commit, the source checkout's path that stands
    /// for the worktree's.
    pub(super) path: PathBuf,
    /// The folder a link may lead within.
    pub(super) root: PathBuf,
    /// The path relative to the commit's root, when it is read from the commit.
    pub(super) in_commit: Option<String>,
    /// For a file reached through a link, the canonical root and the canonical path it is read
    /// from, so that the read follows no link the check did not.
    pub(super) target: Option<(PathBuf, PathBuf)>,
}

impl Place {
    /// The file-system path `path`, its own root.
    pub(super) fn named(path: PathBuf) -> Place {
        Place {
            root: path.clone(),
            path,
            in_commit: None,
            target: None,
        }
    }

    /// The entry `name` of this folder.
    pub(super) fn join(&self, name: &str) -> Place {
        Place {
            path: self.path.join(name),
            root: self.root.clone(),
            in_commit: self.in_commit.as_ref().map(|dir| {
                if dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{dir}/{name}")
                }
            }),
            target: None,
        }
    }

    /// The canonical directory `dir` below this place's path, read as this place is.
    pub(super) fn join_below(&self, dir: &Path) -> Place {
        let relative = dir.strip_prefix(&self.path).ok().and_then(Path::to_str);
        self.join_relative(relative.unwrap_or(""))
    }

    /// The relative path `relative`, of plain names, below this folder.
    pub(super) fn join_relative(&self, relative: &str) -> Place {
        relative
            .split('/')
            .filter(|name| !name.is_empty())
            .fold(self.clone(), |place, name| place.join(name))
    }

    /// The name of the entry this place is.
    pub(super) fn name(&self) -> Option<&str> {
        self.path.file_name().and_then(OsStr::to_str)
    }
}

/// What a listed or looked-up path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Found {
    File,
    Dir,
}

/// What a listing says an entry is, before a link is followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Listed {
    File,
    Dir,
    Link,
    Other,
}

/// The keys of a JSON object, its values passed over.
#[derive(Default)]
pub(super) struct ObjectKeys(pub(super) Vec<String>);

impl<'de> Deserialize<'de> for ObjectKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = ObjectKeys;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ObjectKeys, A::Error> {
                let mut keys = Vec::new();
                while let Some((key, IgnoredAny)) = map.next_entry::<String, IgnoredAny>()? {
                    keys.push(key);
                }
                Ok(ObjectKeys(keys))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

/// One scan's state: its budget, what it found, and why it is incomplete.
pub(super) struct Scan<'a> {
    pub(super) custom: WorkspaceCustomizations,
    pub(super) commit: Option<&'a FetchedCommit>,
    /// The project's root, which a relative path falls back to.
    pub(super) top: Option<PathBuf>,
    /// The plugins Pandra writes for the package, one per namespace.
    pub(super) own_plugins: Vec<String>,
    pub(super) entries: usize,
    pub(super) json_files: usize,
    pub(super) bytes: u64,
    pub(super) names: usize,
    /// Whether a bound stopped the scan.
    pub(super) stopped: bool,
    /// The variables the run's configuration sets for the harness.
    pub(super) environment: &'a [ConfiguredVar],
    /// The variables the run's configuration removes.
    pub(super) removals: &'a [String],
    /// In a VM run, the variables `--env` passes to the guest, where the harness runs as the
    /// guest's user.
    pub(super) guest: Option<&'a FlagEnv>,
    /// The first reason the scan may have missed something.
    pub(super) incomplete: Option<String>,
    pub(super) items: WorkspaceItems,
    /// Each rule or hook that takes Pandra's own prefix, and each plugin named like Pandra's, and
    /// its file.
    pub(super) taken: Vec<(PathBuf, String)>,
    /// Each plugin named like one of the agent's, left in, and its file.
    pub(super) shared: Vec<(PathBuf, String)>,
}

impl Scan<'_> {
    /// The project's root, read from the commit when there is one; an empty path without one.
    pub(super) fn top_place(&self) -> Place {
        let top = self.top.clone().unwrap_or_default();
        Place {
            in_commit: self.commit.map(|_| String::new()),
            ..Place::named(top)
        }
    }

    /// Records why the scan may have missed something, the first reason only.
    pub(super) fn incomplete(&mut self, reason: String) {
        self.incomplete.get_or_insert(reason);
    }

    /// Stops the scan at a bound.
    pub(super) fn stop(&mut self, reason: String) {
        self.stopped = true;
        self.incomplete(reason);
    }

    /// Charges `count` entries, or stops the scan when they pass its bound.
    pub(super) fn spend_entries(&mut self, count: usize) -> bool {
        if self.stopped {
            return false;
        }
        self.entries += count;
        if self.entries > MAX_ENTRIES {
            self.stop(format!("it stopped after {MAX_ENTRIES} directory entries"));
            return false;
        }
        true
    }

    /// Charges `count` names, or stops the scan when they pass its bound.
    pub(super) fn spend_names(&mut self, count: usize) -> bool {
        if self.stopped {
            return false;
        }
        self.names += count;
        if self.names > MAX_NAMES {
            self.stop(format!("it stopped after {MAX_NAMES} names"));
            return false;
        }
        true
    }

    /// Charges `bytes`, or stops the scan when they pass its bound.
    pub(super) fn spend_bytes(&mut self, bytes: u64) -> bool {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_TOTAL_BYTES {
            self.stop(TOTAL_BYTES_REACHED.to_owned());
            return false;
        }
        true
    }

    /// `relative` resolved from `base` as the harness resolves it, without following links:
    /// read from the commit when `base` is and it stays inside the commit's root.
    pub(super) fn relative(&mut self, base: &Place, relative: &Path) -> Option<Place> {
        let path = normalized(&base.path.join(relative));
        if let Some(dir) = &base.in_commit {
            let joined = Path::new(dir).join(relative);
            let Some(in_commit) = normalized_relative(&joined) else {
                self.incomplete(format!(
                    "{} leads out of the worktree",
                    Escaped(relative.display())
                ));
                return None;
            };
            return Some(Place {
                path,
                root: base.root.clone(),
                in_commit: Some(in_commit),
                target: None,
            });
        }
        let root = if path.starts_with(&base.root) {
            base.root.clone()
        } else {
            path.clone()
        };
        Some(Place {
            path,
            root,
            in_commit: None,
            target: None,
        })
    }

    /// What `place` is, with a link followed while it stays inside its root, and the place to
    /// read it from, which keeps the path it was found at; `None` for nothing, a link that leads
    /// elsewhere, or neither a file nor a folder.
    pub(super) fn resolve(&mut self, place: &Place) -> Option<(Place, Found)> {
        if !self.spend_entries(1) {
            return None;
        }
        match (&place.in_commit, self.commit) {
            (Some(path), Some(commit)) => self.resolve_in_commit(commit, place, path.clone()),
            _ => self.resolve_file(place),
        }
    }

    pub(super) fn resolve_file(&mut self, place: &Place) -> Option<(Place, Found)> {
        let canonical = match fs::canonicalize(&place.path) {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => {
                self.unreadable(&place.path, &error.to_string());
                return None;
            }
        };
        let root = fs::canonicalize(&place.root).ok()?;
        if !canonical.starts_with(&root) {
            return None;
        }
        let metadata = fs::metadata(&canonical).ok()?;
        if metadata.is_dir() {
            Some((place.clone(), Found::Dir))
        } else if metadata.is_file() {
            let read_at = Place {
                target: Some((root, canonical)),
                ..place.clone()
            };
            Some((read_at, Found::File))
        } else {
            None
        }
    }

    pub(super) fn resolve_in_commit(
        &mut self,
        commit: &FetchedCommit,
        place: &Place,
        mut path: String,
    ) -> Option<(Place, Found)> {
        for hop in 0..MAX_LINK_HOPS {
            // The first lookup was charged by the caller.
            if hop > 0 && !self.spend_entries(1) {
                return None;
            }
            let kind = match self.read_commit(|left| commit.entry(&path, left)) {
                Ok(kind) => kind?,
                Err(error) => {
                    self.commit_unreadable(&error);
                    return None;
                }
            };
            let found = match kind {
                ListedKind::Dir => Found::Dir,
                ListedKind::File => Found::File,
                ListedKind::Gitlink => return None,
                ListedKind::Link => {
                    let read =
                        |left: &mut u64| commit.read_file(&path, MAX_LINK_TARGET_BYTES, left);
                    let target = match self.read_commit(read) {
                        Ok(target) => String::from_utf8(target).ok()?,
                        Err(error) => {
                            self.commit_unreadable(&error);
                            return None;
                        }
                    };
                    let parent = Path::new(&path).parent().unwrap_or(Path::new(""));
                    if Path::new(&target).is_absolute() {
                        return None;
                    }
                    path = normalized_relative(&parent.join(target))?;
                    continue;
                }
            };
            return Some((
                Place {
                    in_commit: Some(path),
                    ..place.clone()
                },
                found,
            ));
        }
        None
    }

    pub(super) fn unreadable(&mut self, path: &Path, error: &str) {
        self.incomplete(format!(
            "it could not read {}: {}",
            Escaped(path.display()),
            Untrusted(error)
        ));
    }

    /// Runs `read` on the commit with what is left of the byte budget, and charges what it took
    /// from it on every path; a read that passes the budget stops the scan.
    fn read_commit<T>(
        &mut self,
        read: impl FnOnce(&mut u64) -> Result<T, CommitError>,
    ) -> Result<T, CommitError> {
        let before = MAX_TOTAL_BYTES.saturating_sub(self.bytes);
        let mut left = before;
        let result = read(&mut left);
        self.bytes += before - left;
        if left == 0 && matches!(result, Err(CommitError::TooLarge)) {
            self.stop(TOTAL_BYTES_REACHED.to_owned());
        }
        result
    }

    pub(super) fn commit_unreadable(&mut self, error: &CommitError) {
        self.incomplete(format!("it could not read the worktree's commit: {error}"));
    }

    /// The entries of the folder `dir`, each with what the listing says it is.
    pub(super) fn list(&mut self, dir: &Place) -> Vec<(Place, Listed)> {
        if self.stopped {
            return Vec::new();
        }
        match (&dir.in_commit, self.commit) {
            (Some(path), Some(commit)) => self.list_commit(commit, dir, path),
            _ => self.list_files(dir),
        }
    }

    pub(super) fn list_files(&mut self, dir: &Place) -> Vec<(Place, Listed)> {
        let entries = match fs::read_dir(&dir.path) {
            Ok(entries) => entries,
            Err(error) => {
                self.unreadable(&dir.path, &error.to_string());
                return Vec::new();
            }
        };
        let mut listed = Vec::new();
        for entry in entries {
            if !self.spend_entries(1) {
                break;
            }
            let Ok(entry) = entry else { continue };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let kind = match entry.file_type() {
                Ok(kind) if kind.is_dir() => Listed::Dir,
                Ok(kind) if kind.is_file() => Listed::File,
                Ok(kind) if kind.is_symlink() => Listed::Link,
                _ => Listed::Other,
            };
            listed.push((dir.join(&name), kind));
        }
        listed
    }

    pub(super) fn list_commit(
        &mut self,
        commit: &FetchedCommit,
        dir: &Place,
        path: &str,
    ) -> Vec<(Place, Listed)> {
        let listing = match self.read_commit(|left| commit.children(path, left)) {
            Ok(listing) => listing,
            Err(CommitError::TooLarge) => return Vec::new(),
            Err(error) => {
                self.commit_unreadable(&error);
                return Vec::new();
            }
        };
        let mut listed = Vec::new();
        for entry in listing.entries {
            if !self.spend_entries(1) {
                break;
            }
            let kind = match entry.kind {
                ListedKind::Dir => Listed::Dir,
                ListedKind::File => Listed::File,
                ListedKind::Link => Listed::Link,
                ListedKind::Gitlink => Listed::Other,
            };
            listed.push((dir.join(&entry.path), kind));
        }
        listed
    }

    /// What a listed entry is, its link followed.
    pub(super) fn found(&mut self, place: &Place, listed: Listed) -> Option<(Place, Found)> {
        match listed {
            Listed::File => Some((place.clone(), Found::File)),
            Listed::Dir => Some((place.clone(), Found::Dir)),
            Listed::Link => self.resolve(place),
            Listed::Other => None,
        }
    }

    /// The file `file` as JSON of the shape `T`; `None` when it is over its bound, is not JSON
    /// of that shape, or cannot be read.
    pub(super) fn read_json<T: DeserializeOwned>(&mut self, file: &Place) -> Option<T> {
        if self.stopped {
            return None;
        }
        self.json_files += 1;
        if self.json_files > MAX_JSON_FILES {
            self.stop(format!("it stopped after {MAX_JSON_FILES} JSON files"));
            return None;
        }
        let bytes = if let (Some(path), Some(commit)) = (&file.in_commit, self.commit) {
            match self.read_commit(|left| commit.read_file(path, MAX_JSON_BYTES, left)) {
                Ok(bytes) => bytes,
                Err(CommitError::TooLarge) => return None,
                Err(error) => {
                    self.commit_unreadable(&error);
                    return None;
                }
            }
        } else {
            // A file is read no further than what is left of the budget, so one more byte than
            // that stops the scan.
            let max = MAX_JSON_BYTES.min(MAX_TOTAL_BYTES.saturating_sub(self.bytes));
            let bytes = self.read_capped(file, max)?;
            let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            if !self.spend_bytes(length) {
                return None;
            }
            bytes
        };
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_JSON_BYTES {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    /// At most one byte more than `max` of the regular file `file`, read from its link's target
    /// below the target's root when it was reached through a link; a failed read is charged what
    /// it read, and a file that is no longer a regular file makes the scan incomplete.
    fn read_capped(&mut self, file: &Place, max: u64) -> Option<Vec<u8>> {
        let path = &file.path;
        let opened = match &file.target {
            Some((root, target)) => open_regular_below(root, target),
            None => open_regular(path, OpenMode::Read),
        };
        let file = match opened {
            Ok(Opened::File(file)) => file,
            Ok(Opened::Missing | Opened::NotRegular) => {
                self.unreadable(path, "it is no longer a regular file");
                return None;
            }
            Err(error) => {
                self.unreadable(path, &error.to_string());
                return None;
            }
        };
        let mut bytes = Vec::new();
        if let Err(error) = file.take(max + 1).read_to_end(&mut bytes) {
            self.spend_bytes(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            self.unreadable(path, &error.to_string());
            return None;
        }
        Some(bytes)
    }
}

/// `path` with `.` and `..` resolved by name, as the harness resolves a path it is given.
fn normalized(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }
    normal
}

/// The relative `path` with `.` and `..` resolved by name, in `/`-separated form; `None` when it
/// leads above its start or is not UTF-8.
fn normalized_relative(path: &Path) -> Option<String> {
    let mut names: Vec<&str> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => names.push(name.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                names.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(names.join("/"))
}
