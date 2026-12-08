//! A bounded walk of a directory tree that never follows a symbolic link.
//!
//! The tree may come from a cloned repository, so every entry the caller includes is examined with
//! `symlink_metadata`, links are reported rather than entered or read, and a [`Budget`] shared by
//! the walks of one build bounds the entries and bytes held in memory.

use std::fs::{self, File, FileType, Metadata};
use std::io::{self, Read as _};
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// Any of the owner, group, and other execute permissions.
const ANY_EXECUTE: u32 = 0o111;

/// The entries and file bytes that the walks of one build may still read.
///
/// Every entry a walk includes counts once, whatever its kind, and every byte of a file it reads
/// counts once; [`read_file_no_follow`] counts its file the same way. The budget only shrinks, so
/// walks that share it are bounded together.
#[derive(Debug)]
pub struct Budget {
    max_entries: usize,
    max_bytes: u64,
    remaining_entries: usize,
    remaining_bytes: u64,
}

impl Budget {
    /// Creates a budget of `max_entries` entries and `max_bytes` bytes of file contents.
    pub fn new(max_entries: usize, max_bytes: u64) -> Self {
        Self {
            max_entries,
            max_bytes,
            remaining_entries: max_entries,
            remaining_bytes: max_bytes,
        }
    }

    /// A new budget of this one's size with nothing taken, for reads that are bounded apart from
    /// this budget's but within the same limits.
    #[must_use]
    pub fn fresh(&self) -> Self {
        Self::new(self.max_entries, self.max_bytes)
    }

    /// The entries that may still be read.
    pub fn remaining_entries(&self) -> usize {
        self.remaining_entries
    }

    /// The bytes of file contents that may still be read.
    pub fn remaining_bytes(&self) -> u64 {
        self.remaining_bytes
    }

    /// Counts one entry that the caller examines without reading it here, such as a file it
    /// leaves out after checking its metadata, so that such entries are bounded too.
    ///
    /// # Errors
    ///
    /// [`WalkError::TooManyEntries`] when the entries have run out.
    pub fn take_entry(&mut self) -> Result<(), WalkError> {
        self.remaining_entries =
            self.remaining_entries
                .checked_sub(1)
                .ok_or(WalkError::TooManyEntries {
                    limit: self.max_entries,
                })?;
        Ok(())
    }

    /// Counts content read elsewhere, such as a fetched source: `entries` entries holding
    /// `bytes` bytes of file contents. Nothing is counted when either runs out.
    ///
    /// # Errors
    ///
    /// [`WalkError::TooManyEntries`] or [`WalkError::TooManyBytes`] when the budget runs out.
    pub fn take_content(&mut self, entries: usize, bytes: u64) -> Result<(), WalkError> {
        let remaining_entries =
            self.remaining_entries
                .checked_sub(entries)
                .ok_or(WalkError::TooManyEntries {
                    limit: self.max_entries,
                })?;
        let remaining_bytes =
            self.remaining_bytes
                .checked_sub(bytes)
                .ok_or(WalkError::TooManyBytes {
                    limit: self.max_bytes,
                })?;
        self.remaining_entries = remaining_entries;
        self.remaining_bytes = remaining_bytes;
        Ok(())
    }
}

/// What an entry is, as the filter of [`walk`] sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    /// Anything but a directory: a regular file, a symbolic link (even to a directory), or a
    /// special file, as Git's ignore rules treat them.
    File,
    /// A directory.
    Dir,
}

/// Whether [`walk`] takes an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visit {
    /// Check the entry, read it, and enter it if it is a directory.
    Include,
    /// Leave the entry out unchecked; a directory is not entered.
    Skip,
}

/// An entry that [`walk`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkItem {
    /// A directory.
    Dir,
    /// A regular file.
    File {
        /// The file's bytes.
        contents: Vec<u8>,
        /// Whether any execute permission is set.
        executable: bool,
    },
}

/// A regular file that [`read_file_no_follow`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    /// The file's bytes.
    pub contents: Vec<u8>,
    /// Whether any execute permission is set.
    pub executable: bool,
}

/// The kind of an entry that is neither a regular file, a directory, nor a symbolic link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecialKind {
    /// A named pipe.
    Fifo,
    /// A Unix domain socket.
    Socket,
    /// A block device.
    BlockDevice,
    /// A character device.
    CharDevice,
    /// Any other kind the operating system reports.
    Other,
}

impl SpecialKind {
    /// Returns the kind of `file_type`, which is neither a regular file, a directory, nor a
    /// symbolic link.
    pub fn of(file_type: FileType) -> Self {
        if file_type.is_fifo() {
            Self::Fifo
        } else if file_type.is_socket() {
            Self::Socket
        } else if file_type.is_block_device() {
            Self::BlockDevice
        } else if file_type.is_char_device() {
            Self::CharDevice
        } else {
            Self::Other
        }
    }
}

impl std::fmt::Display for SpecialKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Fifo => "fifo",
            Self::Socket => "socket",
            Self::BlockDevice => "block device",
            Self::CharDevice => "character device",
            Self::Other => "special file",
        })
    }
}

/// Why a walk or a file read stopped.
///
/// Messages never contain a path or a file name: they are in fields, and the crate that reports
/// the error shows them escaped. Paths of entries below a walked root are relative to it.
#[derive(Debug, Error)]
pub enum WalkError {
    /// The path given does not end in a file or directory name, as an empty path, `/`, `.`, and a
    /// path ending in `..` do not.
    #[error("the path does not end in a file or directory name")]
    RootInvalid {
        /// The path given.
        root: PathBuf,
    },
    /// The path given is itself a symbolic link, which is not followed.
    #[error("the path is a symbolic link")]
    RootIsLink {
        /// The path given, without trailing separators.
        root: PathBuf,
        /// What the link points to, as stored in the link.
        target: PathBuf,
    },
    /// The root of a walk is not a directory.
    #[error("the path is not a directory")]
    RootNotDirectory {
        /// The path given, without trailing separators.
        root: PathBuf,
    },
    /// The path given to [`read_file_no_follow`] is a directory.
    #[error("the path is a directory, not a file")]
    IsDirectory {
        /// The path given, without trailing separators.
        path: PathBuf,
    },
    /// The tree holds symbolic links; none was entered or read.
    #[error("the directory holds symbolic links")]
    Links {
        /// Every included link, relative to the root and sorted byte-wise.
        links: Vec<PathBuf>,
    },
    /// An entry is a FIFO, a socket, a device, or another special file.
    #[error("an entry is a {kind}, which is neither a regular file nor a directory")]
    Unsupported {
        /// The entry, relative to the root of a walk, or the path given to [`read_file_no_follow`]
        /// without trailing separators.
        path: PathBuf,
        /// What the entry is.
        kind: SpecialKind,
    },
    /// The budget's entries ran out.
    #[error("there are more than {limit} entries")]
    TooManyEntries {
        /// The budget's [`max_entries`](Budget::new).
        limit: usize,
    },
    /// The budget's bytes ran out.
    #[error("the files hold more than {limit} bytes")]
    TooManyBytes {
        /// The budget's [`max_bytes`](Budget::new).
        limit: u64,
    },
    /// Reading the file system failed, or a file changed between its check and its read.
    #[error("cannot read the entry")]
    Io {
        /// The file system path that failed.
        path: PathBuf,
        /// The operating system's error.
        source: io::Error,
    },
}

/// Returns every file and directory below `root` that `filter` includes, without following any
/// symbolic link.
///
/// Paths are relative to `root`, which is not an entry itself, and sorted byte-wise, so a parent
/// comes before its children. `filter` sees each entry's relative path once, before any other
/// check, and a skipped entry is neither checked nor counted; a skipped directory is not entered.
/// Each included entry counts against `budget` when its directory is listed, so a walk holds at
/// most the budget's entries at a time, and each file is read through one handle to no more than
/// the bytes left.
///
/// `root` must end in a name, and that last component is checked for a link however the path is
/// spelled (a trailing `/` or `/.` would otherwise make the operating system resolve it); its
/// ancestors are the caller's to check. The tree is assumed not to change during the walk: Pandra
/// walks the user's own project or its own clone, so an entry swapped for a link between its check
/// and its use is outside what the walk defends against. A file whose handle is not the entry that
/// was checked is refused all the same.
///
/// # Errors
///
/// [`WalkError::RootInvalid`], [`WalkError::RootIsLink`], or [`WalkError::RootNotDirectory`] for a
/// `root` that is not a directory to walk. Below it, entries are checked one directory at a time
/// in byte-wise order, and the first [`WalkError::Unsupported`], [`WalkError::TooManyEntries`],
/// [`WalkError::TooManyBytes`], or [`WalkError::Io`] stops the walk. Symbolic links do not: the
/// walk goes on so that [`WalkError::Links`], returned only when nothing else failed, lists every
/// included link.
pub fn walk(
    root: &Path,
    budget: &mut Budget,
    filter: &mut dyn FnMut(&Path, EntryType) -> Visit,
) -> Result<Vec<(PathBuf, WalkItem)>, WalkError> {
    let root = named_path(root)?;
    let metadata = fs::symlink_metadata(&root).map_err(io_error(&root))?;
    if metadata.is_symlink() {
        return Err(link_error(root));
    }
    if !metadata.is_dir() {
        return Err(WalkError::RootNotDirectory { root });
    }

    let mut items = Vec::new();
    let mut links = Vec::new();
    // Directories still to list, each as its path and its path relative to `root`; pushed in
    // reverse so they are listed in byte-wise order.
    let mut pending = vec![(root, PathBuf::new())];
    while let Some((directory, relative)) = pending.pop() {
        let mut subdirectories = Vec::new();
        for entry in list_included(&directory, &relative, budget, filter)? {
            let file_type = entry.metadata.file_type();
            if file_type.is_symlink() {
                links.push(entry.relative);
            } else if file_type.is_dir() {
                items.push((entry.relative.clone(), WalkItem::Dir));
                subdirectories.push((entry.path, entry.relative));
            } else if file_type.is_file() {
                let FileRead {
                    contents,
                    executable,
                } = read_regular(&entry.path, &entry.metadata, budget)?;
                items.push((
                    entry.relative,
                    WalkItem::File {
                        contents,
                        executable,
                    },
                ));
            } else {
                return Err(WalkError::Unsupported {
                    path: entry.relative,
                    kind: SpecialKind::of(file_type),
                });
            }
        }
        pending.extend(subdirectories.into_iter().rev());
    }

    if !links.is_empty() {
        links.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
        return Err(WalkError::Links { links });
    }
    items.sort_unstable_by(|(a, _), (b, _)| a.as_os_str().cmp(b.as_os_str()));
    Ok(items)
}

/// Reads the regular file at `path` without following a symbolic link, counting it as one entry
/// and its bytes against `budget`.
///
/// `path` must end in a name, and that last component is checked for a link however the path is
/// spelled, as for [`walk`]; its ancestors are the caller's to check. The type is checked before
/// the file is opened, so a FIFO is refused without blocking, and the file is read through one
/// handle that must be the entry that was checked.
///
/// # Errors
///
/// [`WalkError::RootInvalid`] for a `path` that does not end in a name, [`WalkError::RootIsLink`]
/// with the link's target when it is a symbolic link, [`WalkError::IsDirectory`] for a directory,
/// [`WalkError::Unsupported`] for a special file, [`WalkError::TooManyEntries`] or
/// [`WalkError::TooManyBytes`] when the budget runs out, and [`WalkError::Io`] when reading fails.
pub fn read_file_no_follow(path: &Path, budget: &mut Budget) -> Result<FileRead, WalkError> {
    let path = named_path(path)?;
    let metadata = fs::symlink_metadata(&path).map_err(io_error(&path))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(link_error(path));
    }
    if file_type.is_dir() {
        return Err(WalkError::IsDirectory { path });
    }
    if !file_type.is_file() {
        return Err(WalkError::Unsupported {
            path,
            kind: SpecialKind::of(file_type),
        });
    }
    budget.take_entry()?;
    read_regular(&path, &metadata, budget)
}

/// An included entry of a listed directory.
struct Entry {
    path: PathBuf,
    relative: PathBuf,
    metadata: Metadata,
}

/// Lists `directory`, which is `relative` below the root, and returns the entries `filter`
/// includes in byte-wise order, each counted against `budget` as it is found.
///
/// Counting while listing keeps a directory with a huge number of entries from being held in
/// memory, and entries the filter skips are never held at all. The filter's entry type comes from
/// the listing itself, which does not follow links, so a skipped entry is never examined further.
fn list_included(
    directory: &Path,
    relative: &Path,
    budget: &mut Budget,
    filter: &mut dyn FnMut(&Path, EntryType) -> Visit,
) -> Result<Vec<Entry>, WalkError> {
    let mut included = Vec::new();
    for listed in fs::read_dir(directory).map_err(io_error(directory))? {
        let listed = listed.map_err(io_error(directory))?;
        let path = listed.path();
        let listed_type = listed.file_type().map_err(io_error(&path))?;
        let relative = relative.join(listed.file_name());
        let entry_type = if listed_type.is_dir() {
            EntryType::Dir
        } else {
            EntryType::File
        };
        if filter(&relative, entry_type) == Visit::Skip {
            continue;
        }
        budget.take_entry()?;
        let metadata = fs::symlink_metadata(&path).map_err(io_error(&path))?;
        included.push(Entry {
            path,
            relative,
            metadata,
        });
    }
    included.sort_unstable_by(|a, b| a.relative.as_os_str().cmp(b.relative.as_os_str()));
    Ok(included)
}

/// Reads the regular file at `path`, which `metadata` from `symlink_metadata` describes, counting
/// its bytes against `budget`.
fn read_regular(
    path: &Path,
    metadata: &Metadata,
    budget: &mut Budget,
) -> Result<FileRead, WalkError> {
    let too_many_bytes = WalkError::TooManyBytes {
        limit: budget.max_bytes,
    };
    let left = budget.remaining_bytes;
    if metadata.len() > left {
        return Err(too_many_bytes);
    }
    let file = File::open(path).map_err(io_error(path))?;
    let opened = file.metadata().map_err(io_error(path))?;
    if !opened.is_file() || opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
        return Err(io_error(path)(io::Error::other(
            "the entry changed between its check and its read",
        )));
    }
    // The checked length is within the budget, so reserving it up front is bounded; reading one
    // byte past what is left catches a file that grew since, without reading the rest of it.
    let mut contents = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(left.saturating_add(1))
        .read_to_end(&mut contents)
        .map_err(io_error(path))?;
    let read = u64::try_from(contents.len()).unwrap_or(u64::MAX);
    if read > left {
        return Err(too_many_bytes);
    }
    budget.remaining_bytes = left - read;
    Ok(FileRead {
        contents,
        executable: opened.mode() & ANY_EXECUTE != 0,
    })
}

/// Rebuilds `path` from its components, which drops trailing separators and `.` components, and
/// requires the last one to be a name.
///
/// `lstat` resolves a symbolic link named by a path ending in `/` or `/.`, so only the rebuilt
/// path lets the link check see the link itself.
fn named_path(path: &Path) -> Result<PathBuf, WalkError> {
    let rebuilt: PathBuf = path.components().collect();
    match rebuilt.components().next_back() {
        Some(Component::Normal(_)) => Ok(rebuilt),
        _ => Err(WalkError::RootInvalid {
            root: path.to_path_buf(),
        }),
    }
}

/// The error for the symbolic link at `path`, naming its target.
fn link_error(path: PathBuf) -> WalkError {
    match fs::read_link(&path) {
        Ok(target) => WalkError::RootIsLink { root: path, target },
        Err(source) => WalkError::Io { path, source },
    }
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> WalkError {
    let path = path.to_path_buf();
    move |source| WalkError::Io { path, source }
}
