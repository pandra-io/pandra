//! Read-only listings of local names, installed references and short names, and sessions, for
//! shell completion.
//!
//! Completion runs at every key press and must never change anything, so these open no store,
//! create no directory, take no lock, and read no configuration. What is missing reads as empty,
//! and a record that cannot be read is skipped instead of ending the listing.

use std::collections::BTreeMap;
use std::fs;

use pandra_fs::Dirs;
use pandra_protocol::{Identity, SessionId, SessionName, command_reference};

use crate::layout::Layout;
use crate::references::{ReferenceRecord, key_suffix, read_reference};
use crate::sessions::Sessions;
use crate::store::Store;

/// A session as completion offers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    /// The session's ID.
    pub id: SessionId,
    /// The session's name, if it has one.
    pub name: Option<SessionName>,
    /// The identity of the session's agent.
    pub agent: Identity,
}

/// The local names in the store, in name order; empty when the names record is missing or
/// cannot be read.
pub fn list_local_names(dirs: &Dirs) -> Vec<String> {
    Store::read_only(dirs)
        .names()
        .map_or_default(|names| names.iter().map(|(name, _)| name.to_string()).collect())
}

/// Every installed reference as a command names it (`ghcr.io/acme/x:1.2.0`), sorted; reference
/// records that cannot be read are skipped.
pub fn list_references(dirs: &Dirs) -> Vec<String> {
    let mut references: Vec<String> = reference_records(dirs)
        .iter()
        .filter_map(|record| {
            let held = record.installed.as_ref()?;
            Some(format!(
                "{}{}",
                command_reference(&record.identity),
                key_suffix(&held.key)
            ))
        })
        .collect();
    references.sort();
    references
}

/// The short names of installed agents, their manifest `name`, that exactly one installed
/// reference has and no local name equals, sorted: the bare names that resolve to one installed
/// agent. Reference records that cannot be read are skipped.
pub fn list_short_names(dirs: &Dirs) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for record in reference_records(dirs) {
        let name = record
            .installed
            .as_ref()
            .and_then(|held| record.packages.get(&held.digest))
            .and_then(|entry| entry.name.as_ref());
        if let Some(name) = name {
            *counts.entry(name.to_string()).or_default() += 1;
        }
    }
    let local = list_local_names(dirs);
    counts
        .into_iter()
        .filter(|(name, count)| *count == 1 && !local.contains(name))
        .map(|(name, _)| name)
        .collect()
}

/// The reference records that can be read, each through the store's own reader, so that one filed
/// under another identity is skipped.
fn reference_records(dirs: &Dirs) -> Vec<ReferenceRecord> {
    let dir = Layout::new(dirs.data_dir()).references();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| read_reference(&path).ok().flatten())
        .collect()
}

/// The sessions, in ID order; records that cannot be read are skipped.
pub fn listed_sessions(dirs: &Dirs) -> Vec<ListedSession> {
    let Ok(sessions) = Sessions::read_only(dirs) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(Layout::new(dirs.data_dir()).sessions()) else {
        return Vec::new();
    };
    let mut ids: Vec<SessionId> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    ids.sort_unstable();
    ids.iter()
        .filter_map(|id| sessions.read(id).ok().flatten())
        .map(|record| ListedSession {
            id: record.id,
            name: record.name,
            agent: record.agent.identity,
        })
        .collect()
}
