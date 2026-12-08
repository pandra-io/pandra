//! Approval records: which revision of a remote source, or which package digest, the user
//! approved, with what it ran and pre-approved then, and the comparison that decides whether a
//! later revision of the same source is covered by that approval.
//!
//! Records live under `approvals/sources/` for remote identities and `approvals/digests/` for
//! package files and loaded packages, so a source never meets a digest. Writes run under the
//! store-wide lock.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pandra_fs::{Dirs, StoreLock};
use pandra_package::{Destination, Digest, ServerName, SkillName};
use pandra_protocol::{
    ApprovalChange, ArgumentChange, ChangeKind, HookSummary, Identity, Timestamp,
};
use serde::{Deserialize, Serialize};

use crate::layout::Layout;
use crate::record::{MAX_RECORD_BYTES, damaged, read_store_record, write_record, written_len};
use crate::references::record_name;
use crate::sessions::identity_form;
use crate::{OlderKind, StoreError, StoreRecord, io_error};

/// What an approval covers: a remote source and its later revisions, or one package digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSubject {
    /// A remote identity.
    Source(#[serde(with = "identity_form")] Identity),
    /// A package file or a loaded package, by digest.
    Digest(Digest),
}

impl ApprovalSubject {
    /// The identity text, or `sha256:<hex>`.
    pub fn text(&self) -> String {
        match self {
            Self::Source(identity) => identity.to_string(),
            Self::Digest(digest) => digest.to_string(),
        }
    }
}

/// The tools a skill pre-approves with `allowed-tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTools {
    /// The entries, in order; empty when it pre-approves nothing.
    Entries(Vec<String>),
    /// The front matter cannot be read.
    Unreadable,
}

/// An approval: the revision approved, and what it ran and pre-approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    /// What the approval covers.
    pub subject: ApprovalSubject,
    /// The digest that was approved.
    pub approved_digest: Digest,
    /// Where each MCP server's data went in that revision.
    pub servers: BTreeMap<ServerName, Destination>,
    /// What each skill pre-approved in that revision.
    pub tools: BTreeMap<SkillName, SkillTools>,
    /// The digest of each hook of that revision's manifest, in its order, repeats kept: at most
    /// `MAX_HOOKS` digests, which with `hook_dirs` add at most 241,000 bytes to the record.
    #[serde(default)]
    pub hooks: Vec<Digest>,
    /// The digest of each directory of that revision's `hooks/`, by its path.
    #[serde(default)]
    pub hook_dirs: BTreeMap<String, Digest>,
    /// When it was approved.
    pub approved_at: Timestamp,
}

/// What a revision runs and pre-approves, as the comparison reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalFacts {
    /// The revision's digest.
    pub digest: Digest,
    /// Where each MCP server's data goes, for the server's default method.
    pub servers: BTreeMap<ServerName, Destination>,
    /// What each skill pre-approves; every skill has an entry.
    pub tools: BTreeMap<SkillName, SkillTools>,
    /// The digest and the summary of each hook of the manifest, in its order.
    pub hooks: Vec<(Digest, HookSummary)>,
    /// The digest of each directory of `hooks/`, by its path.
    pub hook_dirs: BTreeMap<String, Digest>,
}

/// The approval records in the data directory.
#[derive(Debug)]
pub struct Approvals {
    layout: Layout,
}

impl Approvals {
    /// Opens the records, creating their directories.
    ///
    /// # Errors
    ///
    /// `Io` when a directory cannot be created.
    pub fn open(dirs: &Dirs) -> Result<Approvals, StoreError> {
        let layout = Layout::new(dirs.data_dir());
        for dir in [layout.approval_sources(), layout.approval_digests()] {
            pandra_fs::create_private_dirs(&dir).map_err(io_error(&dir))?;
        }
        Ok(Self { layout })
    }

    /// The records, without creating anything: missing directories read as no approvals, so
    /// `agent remove` removes approvals through it without creating their directories.
    pub fn read_only(dirs: &Dirs) -> Approvals {
        Self {
            layout: Layout::new(dirs.data_dir()),
        }
    }

    /// The record of `subject`, if it was approved.
    ///
    /// # Errors
    ///
    /// `Io` or `Newer` when the record cannot be read, `OlderForm` when it names `subject` but
    /// does not read, `Damaged` when it is damaged otherwise or names another subject, and
    /// `NotRegular` for a directory in its place.
    pub fn get(&self, subject: &ApprovalSubject) -> Result<Option<ApprovalRecord>, StoreError> {
        let path = self.path(subject);
        let record = read_store_record::<ApprovalRecord>(&path, StoreRecord::Approval, |record| {
            let named = ApprovalSubject::deserialize(record.get("subject")?).ok()?;
            (named == *subject).then_some(OlderKind::Approval(named))
        })?;
        match record {
            // An approval read under another subject would approve that subject's packages.
            Some(record) if record.subject != *subject => Err(damaged(
                &path,
                StoreRecord::Approval,
                "it names another subject than its file is for".to_owned(),
            )),
            record => Ok(record),
        }
    }

    /// Writes `record`, replacing the subject's earlier approval. A record larger than a record
    /// may be read back is refused before anything is written, so every record written reads back.
    ///
    /// # Errors
    ///
    /// `InvalidRecord` when the record would be larger than `MAX_RECORD_BYTES`, and `Io` when it
    /// cannot be written.
    pub fn put(&self, _lock: &StoreLock<'_>, record: &ApprovalRecord) -> Result<(), StoreError> {
        let path = self.path(&record.subject);
        if u64::try_from(written_len(record)).unwrap_or(u64::MAX) > MAX_RECORD_BYTES {
            return Err(StoreError::InvalidRecord {
                record: path,
                reason: format!("it would be larger than {MAX_RECORD_BYTES} bytes"),
            });
        }
        write_record(&path, record)
    }

    /// Removes the approval of `subject` and returns what it held, or `None` when there was none.
    /// An approval of an older form, which names `subject` but does not read, is removed without
    /// reading the rest of it.
    ///
    /// # Errors
    ///
    /// The errors of reading the record other than `OlderForm`, and `Io` when it cannot be
    /// deleted.
    pub fn remove(
        &self,
        _lock: &StoreLock<'_>,
        subject: &ApprovalSubject,
    ) -> Result<Option<RemovedApproval>, StoreError> {
        let path = self.path(subject);
        let removed = match self.get(subject) {
            Ok(Some(record)) => RemovedApproval::Record(record),
            Ok(None) => return Ok(None),
            Err(StoreError::OlderForm(_)) => RemovedApproval::OlderForm(subject.clone()),
            Err(error) => return Err(error),
        };
        let deleted = pandra_fs::remove_file_if_present(&path).map_err(io_error(&path))?;
        Ok(deleted.then_some(removed))
    }

    fn path(&self, subject: &ApprovalSubject) -> PathBuf {
        match subject {
            // The hash keeps an identity's text out of the path.
            ApprovalSubject::Source(identity) => {
                self.layout.approval_source(&record_name(identity))
            }
            ApprovalSubject::Digest(digest) => self.layout.approval_digest(digest),
        }
    }
}

/// An approval [`Approvals::remove`] removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovedApproval {
    /// The record as it read.
    Record(ApprovalRecord),
    /// A record of an older form, of this subject, which was not read.
    OlderForm(ApprovalSubject),
}

/// Whether an approval covers a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// The revision is the one approved.
    Approved,
    /// A later revision of the approved source that adds nothing that needs approval.
    Covered,
    /// A later revision that adds or changes what needs approval.
    NeedsApproval {
        /// What needs approval: servers, skills, hooks in the manifest's order, then directories.
        changes: Vec<ApprovalChange>,
    },
    /// Nothing was approved.
    NotApproved,
}

/// Decides whether `record` covers the revision `facts` describes. Only what decides where a
/// server's data goes, the tools skills pre-approve, the hooks, and the files of each directory of
/// `hooks/` are compared; removals never ask.
pub fn coverage(record: Option<&ApprovalRecord>, facts: &ApprovalFacts) -> Coverage {
    let Some(record) = record else {
        return Coverage::NotApproved;
    };
    if record.approved_digest == facts.digest {
        return Coverage::Approved;
    }
    let mut changes = Vec::new();
    for (name, now) in &facts.servers {
        // Each added or changed server says what it runs or connects to.
        let destination = match now {
            Destination::Runs { method, .. } => format!("runs {method}"),
            Destination::ConnectsTo(origin) => format!("connects to {origin}"),
            Destination::Bundled { digest } => format!("runs bundled code {}", digest.short()),
        };
        match record.servers.get(name) {
            None => changes.push(change(
                ChangeKind::ServerAdded,
                Some(name.as_str()),
                None,
                None,
                &destination,
            )),
            Some(old) if old != now => {
                // Only the arguments changed when it still runs the same method.
                let arguments = match (old, now) {
                    (
                        Destination::Runs {
                            method: before_method,
                            arguments: before,
                        },
                        Destination::Runs { method, arguments },
                    ) if before_method == method => Some(ArgumentChange {
                        before: before.clone(),
                        after: arguments.clone(),
                    }),
                    _ => None,
                };
                let detail = match (old, now) {
                    _ if arguments.is_some() => "arguments changed".to_owned(),
                    (Destination::Bundled { digest: before }, Destination::Bundled { digest }) => {
                        format!("bundled code {} -> {}", before.short(), digest.short())
                    }
                    _ => format!("now {destination}"),
                };
                changes.push(ApprovalChange {
                    arguments,
                    ..change(
                        ChangeKind::ServerChanged,
                        Some(name.as_str()),
                        None,
                        None,
                        &detail,
                    )
                });
            }
            Some(_) => {}
        }
    }
    for (skill, tools) in &facts.tools {
        let old = record.tools.get(skill);
        match tools {
            SkillTools::Unreadable => changes.push(change(
                ChangeKind::ToolsUnknown,
                None,
                Some(skill.as_str()),
                None,
                "allowed-tools cannot be read",
            )),
            SkillTools::Entries(entries) => {
                for entry in entries {
                    let had =
                        matches!(old, Some(SkillTools::Entries(before)) if before.contains(entry));
                    if !had {
                        changes.push(change(
                            ChangeKind::ToolAdded,
                            None,
                            Some(skill.as_str()),
                            Some(entry),
                            "pre-approves a new tool",
                        ));
                    }
                }
            }
        }
    }
    hook_changes(record, facts, &mut changes);
    if changes.is_empty() {
        Coverage::Covered
    } else {
        Coverage::NeedsApproval { changes }
    }
}

/// Adds a change for each hook the record does not have, counting repeats, since the run delivers
/// each, and for each directory of `hooks/` whose digest differs from the record's; a new
/// directory comes with new hooks, which ask already.
fn hook_changes(record: &ApprovalRecord, facts: &ApprovalFacts, changes: &mut Vec<ApprovalChange>) {
    let mut approved: BTreeMap<&Digest, usize> = BTreeMap::new();
    for digest in &record.hooks {
        *approved.entry(digest).or_default() += 1;
    }
    for (digest, summary) in &facts.hooks {
        match approved.get_mut(digest) {
            Some(left) if *left > 0 => *left -= 1,
            _ => changes.push(ApprovalChange {
                hook: Some(summary.line()),
                ..change(ChangeKind::HookAdded, None, None, None, "adds a hook")
            }),
        }
    }
    for (path, digest) in &facts.hook_dirs {
        if record.hook_dirs.get(path).is_some_and(|old| old != digest) {
            changes.push(ApprovalChange {
                directory: Some(path.clone()),
                ..change(
                    ChangeKind::HookFilesChanged,
                    None,
                    None,
                    None,
                    "changes the files its hooks run",
                )
            });
        }
    }
}

fn change(
    kind: ChangeKind,
    server: Option<&str>,
    skill: Option<&str>,
    entry: Option<&str>,
    detail: &str,
) -> ApprovalChange {
    ApprovalChange {
        kind,
        server: server.map(str::to_owned),
        skill: skill.map(str::to_owned),
        entry: entry.map(str::to_owned),
        detail: detail.to_owned(),
        arguments: None,
        hook: None,
        directory: None,
    }
}
