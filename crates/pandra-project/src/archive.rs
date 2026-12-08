//! Bounded, in-memory reading of downloaded archives without extracting to disk.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor, Read};
use std::ops::Bound;

use pandra_package::{
    FileMode, Limits, LinkList, ListedEntry, ListedKind, Listing, MAX_LINK_TARGET_BYTES,
    Materialized, PackagePath, Tree, Untrusted,
};

const DEFAULT_WALK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DEFAULT_WALK_ENTRIES: usize = 200_000;
const MAX_NAME_BYTES: usize = 4096;
const MAX_EXTENSION_BYTES: u64 = 64 * 1024;
// Matches the largest download, bounding content retained across all members.
const MAX_RETAINED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PATH_BYTES: u64 = 64 * 1024 * 1024;

/// Bounds on the work spent inspecting the whole archive, including unselected entries.
/// Stored and synthesized paths have a separate 64 MiB budget; names are at most 4096 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    /// The most uncompressed bytes read in each pass.
    pub max_walk_bytes: u64,
    /// The most entries inspected or retained, including implicit parent directories.
    pub max_walk_entries: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_walk_bytes: DEFAULT_WALK_BYTES,
            max_walk_entries: DEFAULT_WALK_ENTRIES,
        }
    }
}

/// A download format recognized from its URL path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    /// A gzip-compressed tar archive.
    TarGz,
    /// An uncompressed tar archive.
    Tar,
    /// A zip archive containing stored or deflated entries.
    Zip,
}

/// Why downloaded content could not be listed or selected.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// The archive format is malformed or unsupported.
    #[error("invalid archive: {}", Untrusted(.reason))]
    Invalid {
        /// The format reader's explanation.
        reason: String,
    },
    /// An entry is unsafe anywhere in the archive.
    #[error("unsafe archive entry {}: {reason}", Untrusted(.entry))]
    Unsafe {
        /// The offending entry's name.
        entry: String,
        /// The violated safety rule.
        reason: &'static str,
    },
    /// The walk or selected content exceeds its byte budget.
    #[error("archive exceeds its size limit")]
    TooLarge,
    /// The walk or selected content exceeds its entry budget.
    #[error("archive exceeds its entry limit")]
    TooManyEntries,
    /// No entry or implicit directory matches the selected member.
    #[error("archive member not found: {}", Untrusted(.member))]
    MemberNotFound {
        /// The requested member.
        member: String,
    },
    /// A member path was supplied for a download that is not an archive.
    #[error("a single-file download cannot select an archive member")]
    MemberWithFile,
    /// The selected directory contains symbolic or hard links.
    #[error("archive selection contains links: {}", LinkList(.paths))]
    Links {
        /// Every link, relative to the selection and sorted by path.
        paths: Vec<String>,
    },
    /// The selected member itself is a link.
    #[error("archive member {} is a link to {}", Untrusted(.path), Untrusted(.target))]
    SelectedLink {
        /// The selected member.
        path: String,
        /// The link's target.
        target: String,
    },
    /// A selected entry cannot be represented by a package path.
    #[error("invalid archive selection name: {}", Untrusted(.path))]
    InvalidName {
        /// The invalid path relative to the selection.
        path: String,
    },
}

/// Recognizes archive suffixes, comparing the URL path in ASCII lower case.
pub fn archive_kind(url_path: &str) -> Option<ArchiveKind> {
    [
        (".tar.gz", ArchiveKind::TarGz),
        (".tgz", ArchiveKind::TarGz),
        (".tar", ArchiveKind::Tar),
        (".zip", ArchiveKind::Zip),
    ]
    .into_iter()
    .find_map(|(suffix, kind)| {
        url_path
            .get(url_path.len().saturating_sub(suffix.len())..)
            .filter(|tail| tail.eq_ignore_ascii_case(suffix))
            .map(|_| kind)
    })
}

/// What a zip archive's central directory declares, which the archive's author chose and its
/// entries need not match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipDeclared {
    /// The entries it lists, directories included.
    pub entries: usize,
    /// The bytes its files take uncompressed.
    pub bytes: u64,
}

/// Reads what the zip archive `bytes` declares in its central directory, without reading an
/// entry, within the walk's default entry bound; `None` for an archive the reader cannot open.
#[must_use]
pub fn zip_declared(bytes: &[u8]) -> Option<ZipDeclared> {
    check_zip_entry_count(bytes, DEFAULT_WALK_ENTRIES).ok()?;
    let archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut total: u64 = 0;
    for index in 0..archive.len() {
        total = total.saturating_add(archive.by_index_data(index).ok()?.size());
    }
    Some(ZipDeclared {
        entries: archive.len(),
        bytes: total,
    })
}

/// Lists the archive, checking every entry and retaining links for discovery.
///
/// Implicit parent directories are included. Names that are not UTF-8 are refused.
///
/// # Errors
/// Returns an error for unsafe entries, malformed formats, or exceeded walk limits.
pub fn list_archive(
    bytes: &[u8],
    kind: ArchiveKind,
    limits: &ArchiveLimits,
) -> Result<Listing, ArchiveError> {
    let mut walk = Walk::new(limits, Vec::new(), None);
    walk_archive(bytes, kind, limits, &mut walk)?;
    let entries = walk
        .entries
        .into_iter()
        .map(|(path, entry)| ListedEntry {
            path,
            kind: entry.kind,
        })
        .collect();
    Ok(Listing { entries })
}

/// Selects an archive member or the whole archive, or reads a single-file download.
///
/// # Errors
/// Returns an error for unsafe archives, missing members, selected links, invalid package names,
/// exceeded walk or content limits, or a member supplied for a single-file download.
pub fn read_download(
    bytes: &[u8],
    url_path: &str,
    member: Option<&str>,
    archive: &ArchiveLimits,
    content: &Limits,
) -> Result<Materialized, ArchiveError> {
    let Some(kind) = archive_kind(url_path) else {
        if member.is_some() {
            return Err(ArchiveError::MemberWithFile);
        }
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > content.max_bytes {
            return Err(ArchiveError::TooLarge);
        }
        return Ok(Materialized::File(bytes.to_vec()));
    };
    let mut walk = Walk::new(archive, vec![member], Some(content));
    walk_archive(bytes, kind, archive, &mut walk)?;
    walk.materialize(member)
}

/// Reads disjoint archive members in one walk, each with its own content budget.
/// An empty member selects the archive root and must be the only member.
///
/// # Errors
/// Unsafe structure, malformed archives, overlapping members, exceeded walk limits and
/// total retained content above 512 MiB fail the whole call.
/// Missing members, links, invalid package names and content limits fail only their member.
pub fn read_members(
    bytes: &[u8],
    url_path: &str,
    members: &[String],
    archive: &ArchiveLimits,
    content: &Limits,
) -> Result<Vec<Result<Materialized, ArchiveError>>, ArchiveError> {
    read_members_bounded(
        bytes,
        url_path,
        members,
        archive,
        content,
        MAX_RETAINED_BYTES,
    )
}

fn read_members_bounded(
    bytes: &[u8],
    url_path: &str,
    members: &[String],
    archive: &ArchiveLimits,
    content: &Limits,
    max_bytes: u64,
) -> Result<Vec<Result<Materialized, ArchiveError>>, ArchiveError> {
    if members.len() > 1 && members.iter().any(String::is_empty) {
        return Err(invalid("overlapping archive members"));
    }
    let mut member_indices = BTreeMap::new();
    let mut ordered: Vec<_> = members.iter().enumerate().collect();
    ordered.sort_unstable_by_key(|(_, member)| member.as_str());
    for (index, member) in ordered {
        if selection_index(&member_indices, member).is_some() {
            return Err(invalid("overlapping archive members"));
        }
        member_indices.insert(member.as_str(), index);
    }
    let kind = archive_kind(url_path).ok_or(ArchiveError::MemberWithFile)?;
    let selections: Vec<Option<&str>> = members
        .iter()
        .map(|member| Some(member.as_str()).filter(|member| !member.is_empty()))
        .collect();
    let mut walk = Walk::new(archive, selections.clone(), Some(content));
    walk.member_indices = member_indices;
    walk.max_retained_bytes = Some(max_bytes);
    walk_archive(bytes, kind, archive, &mut walk)?;
    Ok(selections
        .iter()
        .map(|&member| walk.materialize(member))
        .collect())
}

fn invalid(error: impl std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid {
        reason: error.to_string(),
    }
}

fn invalid_name(path: &str) -> ArchiveError {
    ArchiveError::InvalidName {
        path: path.to_owned(),
    }
}

fn package_path(path: &str) -> Result<PackagePath, ArchiveError> {
    PackagePath::try_new(path).map_err(|_| invalid_name(path))
}

fn unsafe_entry(path: &str, reason: &'static str) -> ArchiveError {
    ArchiveError::Unsafe {
        entry: path.to_owned(),
        reason,
    }
}

struct Entry {
    kind: ListedKind,
    explicit: bool,
    mode: FileMode,
    contents: Vec<u8>,
}

struct Selection<'a> {
    member: Option<&'a str>,
    entries: usize,
    bytes: u64,
    error: Option<ArchiveError>,
}

struct Walk<'a> {
    entries: BTreeMap<String, Entry>,
    limits: &'a ArchiveLimits,
    remaining_path_bytes: u64,
    selections: Vec<Selection<'a>>,
    member_indices: BTreeMap<&'a str, usize>,
    content: Option<&'a Limits>,
    retained_bytes: u64,
    max_retained_bytes: Option<u64>,
}

impl<'a> Walk<'a> {
    fn new(
        limits: &'a ArchiveLimits,
        selections: Vec<Option<&'a str>>,
        content: Option<&'a Limits>,
    ) -> Self {
        Self {
            entries: BTreeMap::new(),
            limits,
            remaining_path_bytes: MAX_PATH_BYTES,
            member_indices: selections
                .iter()
                .enumerate()
                .map(|(index, member)| (member.unwrap_or(""), index))
                .collect(),
            selections: selections
                .into_iter()
                .map(|member| Selection {
                    member,
                    entries: 0,
                    bytes: 0,
                    error: None,
                })
                .collect(),
            content,
            retained_bytes: 0,
            max_retained_bytes: None,
        }
    }

    fn selection(&self, path: &str) -> Option<usize> {
        if self
            .selections
            .first()
            .is_some_and(|selection| selection.member.is_none())
        {
            return Some(0);
        }
        selection_index(&self.member_indices, path)
    }

    fn fail_selection(&mut self, index: usize, error: ArchiveError) -> Result<(), ArchiveError> {
        if self.max_retained_bytes.is_none() {
            return Err(error);
        }
        let selection = &mut self.selections[index];
        selection.error = Some(error);
        self.retained_bytes -= selection.bytes;
        selection.bytes = 0;
        if let Some(member) = selection.member
            && let Some(entry) = self.entries.get_mut(member)
        {
            entry.contents = Vec::new();
        }
        for entry in self
            .entries
            .range_mut(member_bounds(selection.member))
            .map(|(_, entry)| entry)
        {
            entry.contents = Vec::new();
        }
        Ok(())
    }

    fn content(&self) -> &'a Limits {
        self.content.expect("a selected entry has limits")
    }

    fn insert(&mut self, path: &str, kind: ListedKind) -> Result<(), ArchiveError> {
        // Synthesized parents must not amplify one stored name into unbounded metadata.
        if self.entries.len() >= self.limits.max_walk_entries {
            return Err(ArchiveError::TooManyEntries);
        }
        self.remaining_path_bytes = self
            .remaining_path_bytes
            .checked_sub(u64::try_from(path.len()).unwrap_or(u64::MAX))
            .ok_or(ArchiveError::TooLarge)?;
        if let Some(index) = self.selection(path) {
            let selection = &mut self.selections[index];
            if selection.error.is_none()
                && (relative_to(selection.member, path) != Some("") || kind != ListedKind::Dir)
            {
                selection.entries += 1;
                if selection.entries > self.content().max_entries {
                    self.fail_selection(index, ArchiveError::TooManyEntries)?;
                }
            }
        }
        self.entries.insert(
            path.to_owned(),
            Entry {
                kind,
                explicit: false,
                mode: FileMode::Regular,
                contents: Vec::new(),
            },
        );
        Ok(())
    }

    fn register(&mut self, raw: &str, kind: ListedKind) -> Result<String, ArchiveError> {
        if raw.len() > MAX_NAME_BYTES {
            return Err(unsafe_entry(raw, "path exceeds 4096 bytes"));
        }
        let path = raw.trim_prefix("./");
        if path.starts_with('/') {
            return Err(unsafe_entry(path, "absolute path"));
        }
        if path.split('/').any(|part| part == "..") {
            return Err(unsafe_entry(path, "parent path segment"));
        }
        let mut path = path;
        if kind == ListedKind::Dir {
            path = path.trim_suffix('/');
            if path.is_empty() || path == "." {
                return Ok(String::new());
            }
        }
        if path.split('/').any(|part| part.is_empty() || part == ".") {
            return Err(unsafe_entry(path, "non-normal path segment"));
        }
        if let Some(existing) = self.entries.get(path) {
            if existing.explicit {
                return Err(unsafe_entry(path, "duplicate path"));
            }
            if existing.kind != ListedKind::Dir || kind != ListedKind::Dir {
                return Err(unsafe_entry(path, "file and directory collision"));
            }
        }
        let mut parent = path;
        let mut missing = Vec::new();
        while let Some(index) = parent.rfind('/') {
            parent = &parent[..index];
            if let Some(existing) = self.entries.get(parent) {
                if existing.kind != ListedKind::Dir {
                    return Err(unsafe_entry(path, "file and directory collision"));
                }
                break;
            }
            missing.push(parent.len());
        }
        for length in missing.into_iter().rev() {
            self.insert(&path[..length], ListedKind::Dir)?;
        }
        if !self.entries.contains_key(path) {
            self.insert(path, kind)?;
        }
        self.entries
            .get_mut(path)
            .expect("registered entry exists")
            .explicit = true;
        Ok(path.to_owned())
    }

    fn read_entry(
        &mut self,
        path: &str,
        reader: &mut dyn Read,
        mode: FileMode,
        target: Option<Vec<u8>>,
    ) -> Result<(), ArchiveError> {
        let Some(index) = self
            .selection(path)
            .filter(|&index| !path.is_empty() && self.selections[index].error.is_none())
        else {
            io::copy(reader, &mut io::sink()).map_err(invalid)?;
            return Ok(());
        };
        let selected_member = relative_to(self.selections[index].member, path) == Some("");
        let remaining = self
            .content()
            .max_bytes
            .saturating_sub(self.selections[index].bytes);
        let total_remaining = self
            .max_retained_bytes
            .unwrap_or(u64::MAX)
            .saturating_sub(self.retained_bytes);
        let entry = self.entries.get_mut(path).expect("registered entry exists");
        entry.mode = mode;
        let is_file = entry.kind == ListedKind::File;
        if is_file {
            reader
                .take(remaining.min(total_remaining).saturating_add(1))
                .read_to_end(&mut entry.contents)
                .map_err(invalid)?;
        } else if entry.kind == ListedKind::Link && selected_member {
            if let Some(target) = target {
                entry.contents = target;
            } else {
                reader
                    .take(MAX_LINK_TARGET_BYTES)
                    .read_to_end(&mut entry.contents)
                    .map_err(invalid)?;
            }
        }
        let len = u64::try_from(entry.contents.len()).unwrap_or(u64::MAX);
        if len > total_remaining {
            return Err(ArchiveError::TooLarge);
        }
        self.selections[index].bytes += len;
        self.retained_bytes += len;
        if is_file {
            // A file read within its bound has been read to its end.
            if len <= remaining {
                return Ok(());
            }
            self.fail_selection(index, ArchiveError::TooLarge)?;
        }
        io::copy(reader, &mut io::sink()).map_err(invalid)?;
        Ok(())
    }

    fn materialize(&mut self, member: Option<&str>) -> Result<Materialized, ArchiveError> {
        if let Some(selection) = self
            .member_indices
            .get(member.unwrap_or(""))
            .map(|&index| &mut self.selections[index])
            && let Some(error) = selection.error.take()
        {
            return Err(error);
        }
        if let Some(member) = member {
            let entry =
                self.entries
                    .get_mut(member)
                    .ok_or_else(|| ArchiveError::MemberNotFound {
                        member: member.to_owned(),
                    })?;
            match entry.kind {
                ListedKind::File => {
                    return Ok(Materialized::File(std::mem::take(&mut entry.contents)));
                }
                ListedKind::Link => {
                    return Err(ArchiveError::SelectedLink {
                        path: member.to_owned(),
                        target: String::from_utf8_lossy(&entry.contents).into_owned(),
                    });
                }
                _ => {}
            }
        }
        let links = self
            .entries
            .range(member_bounds(member))
            .filter(|(_, entry)| entry.kind == ListedKind::Link)
            .filter_map(|(path, _)| relative_to(member, path).map(str::to_owned))
            .collect::<Vec<_>>();
        if !links.is_empty() {
            return Err(ArchiveError::Links { paths: links });
        }
        let mut tree = Tree::new();
        for (path, entry) in self.entries.range_mut(member_bounds(member)) {
            let Some(relative) = relative_to(member, path).filter(|r| !r.is_empty()) else {
                continue;
            };
            let path = package_path(relative)?;
            let result = if entry.kind == ListedKind::Dir {
                tree.insert_dir(path)
            } else {
                tree.insert_file(path, std::mem::take(&mut entry.contents), entry.mode)
            };
            result.map_err(|_| invalid_name(relative))?;
        }
        Ok(Materialized::Dir(tree))
    }
}

fn selection_index(members: &BTreeMap<&str, usize>, mut path: &str) -> Option<usize> {
    loop {
        if let Some(&index) = members.get(path) {
            return Some(index);
        }
        path = &path[..path.rfind('/')?];
    }
}

fn member_bounds(member: Option<&str>) -> (Bound<String>, Bound<String>) {
    match member {
        // '/' and '0' are adjacent in byte order, bounding exactly the descendants.
        Some(member) => (
            Bound::Included(format!("{member}/")),
            Bound::Excluded(format!("{member}0")),
        ),
        None => (Bound::Unbounded, Bound::Unbounded),
    }
}

/// The path of `path` relative to `member`, the empty path for the member itself.
fn relative_to<'p>(member: Option<&str>, path: &'p str) -> Option<&'p str> {
    match member {
        None => Some(path),
        Some(member) if path == member => Some(""),
        Some(member) => path.strip_prefix(member)?.strip_prefix('/'),
    }
}

const OWNER_EXECUTE: u32 = 0o100;
const UNIX_TYPE_MASK: u32 = 0o170_000;
const UNIX_FILE: u32 = 0o100_000;
const UNIX_DIR: u32 = 0o040_000;
const UNIX_LINK: u32 = 0o120_000;

fn file_mode(mode: u32) -> FileMode {
    if mode & OWNER_EXECUTE == 0 {
        FileMode::Regular
    } else {
        FileMode::Executable
    }
}

fn walk_archive(
    bytes: &[u8],
    kind: ArchiveKind,
    limits: &ArchiveLimits,
    walk: &mut Walk<'_>,
) -> Result<(), ArchiveError> {
    match kind {
        ArchiveKind::TarGz => walk_tar(flate2::read::GzDecoder::new(bytes), limits, walk),
        ArchiveKind::Tar => walk_tar(bytes, limits, walk),
        ArchiveKind::Zip => walk_zip(bytes, limits, walk),
    }
}

fn walk_tar(
    reader: impl Read,
    limits: &ArchiveLimits,
    walk: &mut Walk<'_>,
) -> Result<(), ArchiveError> {
    let mut reader = reader.take(limits.max_walk_bytes.saturating_add(1));
    let result = walk_tar_bounded(&mut reader, limits.max_walk_entries, walk);
    if reader.limit() == 0 {
        Err(ArchiveError::TooLarge)
    } else {
        result
    }
}

fn walk_tar_bounded(
    mut reader: impl Read,
    max_entries: usize,
    walk: &mut Walk<'_>,
) -> Result<(), ArchiveError> {
    const BLOCK_BYTES: u64 = 512;
    let mut prefix = Vec::new();
    let mut extensions = BTreeSet::new();
    let mut pax_size = None;
    let mut walked_entries = 0;
    loop {
        // Inspect each header before tar can allocate an extension body. Replay only the
        // bounded extension headers to the normal parser, without decompressing again.
        let mut archive = tar::Archive::new(&mut reader);
        let Some(entry) = archive.entries().map_err(invalid)?.raw(true).next() else {
            return if prefix.is_empty() {
                Ok(())
            } else {
                Err(invalid("archive ends before extended member"))
            };
        };
        let mut entry = entry.map_err(invalid)?;
        walked_entries += 1;
        if walked_entries > max_entries {
            return Err(ArchiveError::TooManyEntries);
        }
        let kind = entry.header().entry_type();
        let extension =
            kind.is_gnu_longname() || kind.is_gnu_longlink() || kind.is_pax_local_extensions();
        let mut size = entry.size();
        if extension && size > MAX_EXTENSION_BYTES {
            return Err(unsafe_entry(
                &entry.path().map_err(invalid)?.to_string_lossy(),
                "name extension exceeds its size limit",
            ));
        }
        let start = prefix.len();
        prefix.extend_from_slice(entry.header().as_bytes());
        if extension {
            if !extensions.insert(kind.as_byte()) {
                return Err(invalid("duplicate name extension"));
            }
            entry.read_to_end(&mut prefix).map_err(invalid)?;
        }
        drop(entry);
        if extension {
            let padded = size.div_ceil(BLOCK_BYTES) * BLOCK_BYTES;
            let mut padding = reader.by_ref().take(padded - size);
            padding.read_to_end(&mut prefix).map_err(invalid)?;
            if kind.is_pax_local_extensions() {
                let mut archive = tar::Archive::new(&prefix[start..]);
                let mut entries = archive.entries().map_err(invalid)?.raw(true);
                let mut entry = entries
                    .next()
                    .expect("extension header exists")
                    .map_err(invalid)?;
                pax_size = entry
                    .pax_extensions()
                    .map_err(invalid)?
                    .and_then(|extensions| {
                        extensions
                            .map_while(Result::ok)
                            .find(|extension| extension.key_bytes() == b"size")
                            .and_then(|extension| extension.value().ok()?.parse::<u64>().ok())
                    });
            }
            continue;
        }
        let override_size = pax_size.take();
        if !kind.is_pax_global_extensions() {
            size = override_size.unwrap_or(size);
        }
        let padded = size
            .checked_add(BLOCK_BYTES - 1)
            .ok_or(ArchiveError::TooLarge)?
            / BLOCK_BYTES
            * BLOCK_BYTES;
        let mut body = reader.by_ref().take(padded);
        walk_tar_entries(Cursor::new(&prefix).chain(&mut body), walk)?;
        io::copy(&mut body, &mut io::sink()).map_err(invalid)?;
        prefix.clear();
        extensions.clear();
    }
}

fn walk_tar_entries(reader: impl Read, walk: &mut Walk<'_>) -> Result<(), ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().map_err(invalid)? {
        let mut entry = entry.map_err(invalid)?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions() {
            continue;
        }
        let path = entry.path().map_err(invalid)?;
        let path = path
            .to_str()
            .ok_or_else(|| invalid("archive path is not UTF-8"))?;
        let kind = if entry_type.is_file() {
            ListedKind::File
        } else if entry_type.is_dir() {
            ListedKind::Dir
        } else if entry_type.is_symlink() || entry_type.is_hard_link() {
            ListedKind::Link
        } else {
            return Err(unsafe_entry(path, "unsupported entry type"));
        };
        let path = walk.register(path, kind)?;
        let mode = file_mode(entry.header().mode().map_err(invalid)?);
        let target = entry.link_name().map_err(invalid)?.map(|target| {
            target
                .as_os_str()
                .as_encoded_bytes()
                .iter()
                .take(usize::try_from(MAX_LINK_TARGET_BYTES).expect("link target limit fits usize"))
                .copied()
                .collect()
        });
        walk.read_entry(&path, &mut entry, mode, target)?;
    }
    Ok(())
}

fn check_zip_entry_count(bytes: &[u8], max: usize) -> Result<(), ArchiveError> {
    const END_BYTES: usize = 22;
    // How far back zip 9.5.1 looks for the record (`min_eocd_position` in its
    // `read/zip_archive.rs`): the size of its in-memory record (32 bytes on 64-bit targets), the
    // signature, and 64 KiB. It accepts bytes after the record's comment, so a record can sit
    // anywhere in that range.
    const SEARCH_BYTES: usize = 32 + 4 + (1 << 16);
    let start = bytes.len().saturating_sub(SEARCH_BYTES);
    // The reader tries the candidates from the end back, signatures inside a comment included,
    // until one it settles on; check each one it may try.
    for (index, end) in bytes[start..].windows(END_BYTES).enumerate().rev() {
        if !end.starts_with(b"PK\x05\x06") {
            continue;
        }
        let count = u16::from_le_bytes([end[10], end[11]]);
        if count == u16::MAX || end[12..16] == [255; 4] || end[16..20] == [255; 4] {
            return Err(invalid("zip64 archives are not supported"));
        }
        if usize::from(count) > max {
            return Err(ArchiveError::TooManyEntries);
        }
        if zip_settles_on(bytes, start + index, end) {
            break;
        }
    }
    Ok(())
}

/// Whether zip 9.5.1 (`find_central_directory_end` in its `format/find_central_directory.rs`)
/// takes the record `end` at `at` and tries no earlier one: a single-disk record whose comment
/// fits the file and that lists no entries and no directory, or whose central directory ends at
/// the record and starts with a central header. Reading that directory then succeeds, or fails
/// without going further back, since it ends at the record.
fn zip_settles_on(bytes: &[u8], at: usize, end: &[u8]) -> bool {
    let short = |index: usize| usize::from(u16::from_le_bytes([end[index], end[index + 1]]));
    let long = |index: usize| {
        let value =
            u32::from_le_bytes([end[index], end[index + 1], end[index + 2], end[index + 3]]);
        usize::try_from(value).unwrap_or(usize::MAX)
    };
    let (entries, size, offset) = (short(10), long(12), long(16));
    if at + 22 + short(20) > bytes.len() || short(4) != 0 || short(6) != 0 || short(8) != entries {
        return false;
    }
    if entries == 0 {
        return size == 0 && offset <= at;
    }
    at.checked_sub(size).is_some_and(|directory| {
        directory >= offset && bytes[directory..].starts_with(b"PK\x01\x02")
    })
}

fn walk_zip(bytes: &[u8], limits: &ArchiveLimits, walk: &mut Walk<'_>) -> Result<(), ArchiveError> {
    check_zip_entry_count(bytes, limits.max_walk_entries)?;
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(invalid)?;
    if archive.len() > limits.max_walk_entries {
        return Err(ArchiveError::TooManyEntries);
    }
    if archive.has_duplicate_names() {
        return Err(unsafe_entry("<duplicate name>", "duplicate entry names"));
    }
    let mut remaining = limits.max_walk_bytes;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(invalid)?;
        let mode = entry.unix_mode().unwrap_or(0);
        let name = entry.name().map_err(invalid)?;
        let kind = match mode & UNIX_TYPE_MASK {
            UNIX_LINK => ListedKind::Link,
            UNIX_DIR => ListedKind::Dir,
            0 | UNIX_FILE if entry.is_dir() => ListedKind::Dir,
            0 | UNIX_FILE => ListedKind::File,
            _ => return Err(unsafe_entry(&name, "unsupported entry type")),
        };
        let path = walk.register(&name, kind)?;
        let mut reader = (&mut entry).take(remaining.saturating_add(1));
        let result = walk.read_entry(&path, &mut reader, file_mode(mode), None);
        if reader.limit() == 0 {
            return Err(ArchiveError::TooLarge);
        }
        result?;
        remaining = reader.limit() - 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_retained_content_has_a_total_cap() {
        let mut builder = tar::Builder::new(Vec::new());
        for path in ["a", "b"] {
            let mut header = tar::Header::new_ustar();
            header.set_size(3);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, path, b"123".as_slice())
                .unwrap();
        }
        let bytes = builder.into_inner().unwrap();
        for (cap, fits) in [(6, true), (5, false)] {
            let result = read_members_bounded(
                &bytes,
                "/repo.tar",
                &["a".into(), "b".into()],
                &ArchiveLimits::default(),
                &Limits::default(),
                cap,
            );
            if fits {
                let results = result.unwrap();
                assert_eq!(
                    results[0].as_ref().unwrap(),
                    &Materialized::File(b"123".to_vec())
                );
                assert_eq!(
                    results[1].as_ref().unwrap(),
                    &Materialized::File(b"123".to_vec())
                );
            } else {
                assert!(matches!(result, Err(ArchiveError::TooLarge)), "{result:?}");
            }
        }
    }
}
