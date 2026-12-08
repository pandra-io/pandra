//! The in-memory package directory that the archive writer and reader work on.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::Digest as _;

use crate::archive::{self, ArchiveError, Limits};
use crate::digest::Digest;
use crate::display::{Escaped, Untrusted};
use crate::path::{PackagePath, PathError};

/// The most bytes a file can have: the 11 octal digits of the archive's `size` field.
pub const MAX_FILE_BYTES: u64 = 0o77_777_777_777;

/// The owner's execute permission, which makes a regular file executable.
const OWNER_EXECUTE: u64 = 0o100;

/// Whether a regular file has its owner execute bit set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMode {
    /// Not executable.
    Regular,
    /// The owner's execute permission is set.
    Executable,
}

impl FileMode {
    /// Returns the mode of a regular file with the permission bits `mode`.
    pub(crate) fn from_permissions(mode: u64) -> Self {
        if mode & OWNER_EXECUTE == 0 {
            Self::Regular
        } else {
            Self::Executable
        }
    }
}

/// A regular file: its bytes and whether it is executable. A clone shares them: a run clones its
/// package's tree as it stages the package and prepares the harness's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    data: Arc<FileData>,
}

/// What a [`File`] holds, which never changes once it is read. A `Vec`, not an `Arc<[u8]>`,
/// so that the bytes read are not copied once more.
#[derive(Debug, PartialEq, Eq)]
struct FileData {
    contents: Vec<u8>,
    mode: FileMode,
}

impl File {
    /// Returns the file contents.
    pub fn contents(&self) -> &[u8] {
        &self.data.contents
    }

    /// Returns the file mode.
    pub fn mode(&self) -> FileMode {
        self.data.mode
    }
}

/// An entry of a [`Tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// A directory.
    Directory,
    /// A regular file.
    File(File),
}

/// The kind of a directory entry that is neither a regular file nor a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A symbolic link.
    SymbolicLink,
    /// A named pipe.
    Fifo,
    /// A Unix domain socket.
    Socket,
    /// A block device.
    BlockDevice,
    /// A character device.
    CharacterDevice,
    /// Any other special file.
    Other,
}

impl std::fmt::Display for EntryKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SymbolicLink => "symbolic link",
            Self::Fifo => "fifo",
            Self::Socket => "socket",
            Self::BlockDevice => "block device",
            Self::CharacterDevice => "character device",
            Self::Other => "special file",
        })
    }
}

/// Why a tree could not be built.
#[derive(Debug, thiserror::Error)]
pub enum TreeError {
    /// A path is not a valid package path.
    #[error(transparent)]
    Path(#[from] PathError),
    /// The same path was inserted twice.
    #[error("duplicate package path \"{}\"", Untrusted(.path))]
    Duplicate {
        /// The repeated path.
        path: String,
    },
    /// Two paths differ only in case, so they would unpack to one file on a case-insensitive file system.
    #[error(
        "package path \"{}\" collides with \"{}\" on a case-insensitive file system",
        Untrusted(.path),
        Untrusted(.existing)
    )]
    CaseCollision {
        /// The path being inserted, or its ancestor that collides.
        path: String,
        /// The path already in the tree.
        existing: String,
    },
    /// A path is used as both a file and a directory.
    #[error("package path \"{}\" is both a file and a directory", Untrusted(.path))]
    FileDirectoryConflict {
        /// The conflicting path.
        path: String,
    },
    /// A directory entry is neither a regular file nor a directory.
    #[error("\"{}\" is a {kind}, which a package cannot contain", Untrusted(.path))]
    UnsupportedEntry {
        /// The path relative to the package root.
        path: String,
        /// The kind of entry.
        kind: EntryKind,
    },
    /// A file name is not valid UTF-8.
    #[error(
        "file name in \"{}\" is not valid UTF-8: \"{}\"",
        Untrusted(.parent),
        Untrusted(.name)
    )]
    NonUtf8Name {
        /// The directory containing the file, relative to the package root; empty for the root
        /// and for an archive entry, whose whole stored name is `name`.
        parent: String,
        /// The name, with invalid bytes replaced.
        name: String,
    },
    /// A file is larger than the archive can store.
    #[error(
        "file \"{}\" is {len} bytes, more than the {max} an archive can store",
        Untrusted(.path)
    )]
    TooLarge {
        /// The path of the file.
        path: String,
        /// The size of the file.
        len: u64,
        /// The most bytes a file may have, [`MAX_FILE_BYTES`].
        max: u64,
    },
    /// The directory has more entries than the limit allows.
    #[error("the directory has more than {limit} entries")]
    TooManyEntries {
        /// The most entries allowed, [`Limits::max_entries`].
        limit: usize,
    },
    /// The files of the directory hold more bytes than the limit allows.
    #[error("the files in the directory hold more than {limit} bytes")]
    TooManyBytes {
        /// The most bytes of file contents allowed, [`Limits::max_bytes`].
        limit: u64,
    },
    /// Reading the directory failed.
    #[error("cannot read {}", Escaped(.path.display()))]
    Io {
        /// The file system path that failed.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
}

/// A package directory held in memory, ordered byte-wise by path.
///
/// Parent directories exist as entries, the root does not, and no two paths collide after case folding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree {
    nodes: BTreeMap<PackagePath, Node>,
    /// The first path that used each case-folded key.
    folded: BTreeMap<String, PackagePath>,
}

impl Tree {
    /// Creates an empty tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a file and any missing parent directories.
    ///
    /// # Errors
    ///
    /// Returns [`TreeError::TooLarge`] for contents over [`MAX_FILE_BYTES`], and the collision
    /// errors for a path that is taken, differs only in case from another, or is used as both file
    /// and directory. The tree is unchanged on error.
    pub fn insert_file(
        &mut self,
        path: PackagePath,
        contents: Vec<u8>,
        mode: FileMode,
    ) -> Result<(), TreeError> {
        let len = u64::try_from(contents.len()).unwrap_or(u64::MAX);
        if len > MAX_FILE_BYTES {
            return Err(TreeError::TooLarge {
                path: path.to_string(),
                len,
                max: MAX_FILE_BYTES,
            });
        }
        self.insert(
            path,
            Node::File(File {
                data: Arc::new(FileData { contents, mode }),
            }),
        )
    }

    /// Inserts a directory and any missing parents; inserting an existing directory is a no-op.
    ///
    /// # Errors
    ///
    /// Returns the collision errors, as [`Tree::insert_file`] does.
    pub fn insert_dir(&mut self, path: PackagePath) -> Result<(), TreeError> {
        self.insert(path, Node::Directory)
    }

    /// Inserts `node`, an entry of another tree, at `path`, sharing a file's bytes with that
    /// tree, which already held them within [`MAX_FILE_BYTES`].
    ///
    /// # Errors
    ///
    /// The collision errors, as [`Tree::insert_file`] gives them.
    pub fn insert_node(&mut self, path: PackagePath, node: &Node) -> Result<(), TreeError> {
        self.insert(path, node.clone())
    }

    /// Returns the entry at `path`, or `None` if there is none or `path` is not a package path.
    pub fn get(&self, path: &str) -> Option<&Node> {
        self.nodes.get(&PackagePath::try_new(path).ok()?)
    }

    /// Reports whether `path` has an entry.
    pub(crate) fn contains(&self, path: &PackagePath) -> bool {
        self.nodes.contains_key(path)
    }

    /// Returns the file at `path`, or `None` if there is none or it is a directory.
    pub fn file(&self, path: &str) -> Option<&File> {
        match self.get(path)? {
            Node::File(file) => Some(file),
            Node::Directory => None,
        }
    }

    /// Iterates over all entries in path order.
    pub fn iter(&self) -> impl Iterator<Item = (&PackagePath, &Node)> {
        self.nodes.iter()
    }

    /// The entries of the tree below `dir`, with `dir` as the root. It walks only the keys under
    /// `dir/`, a range of the ordered map, and shares the files' bytes with this tree.
    #[must_use]
    pub fn subtree(&self, dir: &str) -> Tree {
        let prefix = format!("{dir}/");
        let mut sub = Tree::new();
        let below = self
            .nodes
            .range::<str, _>((Bound::Excluded(prefix.as_str()), Bound::Unbounded))
            .map_while(|(path, node)| Some((path.strip_dir(&prefix)?, node)));
        // Suffixes of paths that neither collide nor are both a file and a directory do neither,
        // and come in an order where each parent precedes its children.
        for (rest, node) in below {
            sub.folded.insert(rest.fold_key(), rest.clone());
            sub.nodes.insert(rest, node.clone());
        }
        sub
    }

    /// Writes the tree as its canonical archive: the uncompressed tar of specification section 8.
    ///
    /// The specification fixes every byte, so equal trees give identical archives in every
    /// implementation.
    pub fn to_archive(&self) -> Vec<u8> {
        let mut out = Vec::new();
        archive::write(self, &mut out);
        out
    }

    /// Returns the SHA-256 of [`Tree::to_archive`], which identifies package contents and lockfile directories.
    ///
    /// The archive is hashed while it is written, never held in memory whole.
    pub fn digest(&self) -> Digest {
        let mut hasher = sha2::Sha256::new();
        archive::write(self, &mut hasher);
        Digest::from_bytes(hasher.finalize().into())
    }

    /// Reads a package archive, accepting exactly the bytes [`Tree::to_archive`] writes for some tree.
    ///
    /// The bytes may come from anyone: the reader never panics on them, checks their length
    /// against `limits` before parsing and the entry count before copying each entry, and rejects
    /// everything a conforming producer cannot write.
    ///
    /// # Errors
    ///
    /// Returns [`ArchiveError::TooLarge`] or [`ArchiveError::TooManyEntries`] for an archive over
    /// `limits`; [`ArchiveError::Truncated`], [`ArchiveError::NotUstar`],
    /// [`ArchiveError::Checksum`], [`ArchiveError::EntryType`], or [`ArchiveError::Pax`] for input
    /// that is not a tar of regular files and directories; [`ArchiveError::Tree`] for a path that
    /// breaks the package path rules, appears twice, or collides with another entry; and
    /// [`ArchiveError::NotCanonical`] for any other difference from the canonical archive.
    pub fn from_archive(bytes: &[u8], limits: &Limits) -> Result<Self, ArchiveError> {
        archive::read(bytes, limits)
    }

    /// Reads the directory `root` into a tree without following symbolic links below it.
    ///
    /// A symbolic link given as `root` is followed, because it is the directory the caller named;
    /// entries below it never are. The root itself is not an entry. File names must be valid UTF-8
    /// and in NFC, and nothing but regular files and directories may appear. The walk keeps its
    /// directories on an explicit stack, so a deeply nested directory cannot overflow the call
    /// stack. `limits.max_entries` bounds the files and directories together and
    /// `limits.max_bytes` the bytes of file contents.
    ///
    /// # Errors
    ///
    /// The reported problem is the first in byte-wise name order, depth first. Returns
    /// [`TreeError::UnsupportedEntry`] for the first symbolic link, fifo, socket, or device
    /// found, [`TreeError::Path`] or [`TreeError::NonUtf8Name`] for a bad name,
    /// [`TreeError::TooManyEntries`] or [`TreeError::TooManyBytes`] for a directory over `limits`,
    /// and [`TreeError::Io`] when reading fails.
    pub fn from_directory(root: &Path, limits: &Limits) -> Result<Self, TreeError> {
        let mut tree = Self::new();
        let mut entries = 0_usize;
        let mut bytes = 0_u64;
        // Each frame is the unread rest of one directory and that directory's package path, `None`
        // for the root. A subdirectory is read at once, so the order stays depth first.
        let mut stack = vec![(list_dir(root, limits.max_entries)?, None::<PackagePath>)];
        while let Some((listing, prefix)) = stack.last_mut() {
            let Some(entry) = listing.next() else {
                stack.pop();
                continue;
            };
            let fs_path = entry.path();
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                return Err(TreeError::NonUtf8Name {
                    parent: prefix.as_ref().map_or_default(ToString::to_string),
                    name: file_name.to_string_lossy().into_owned(),
                });
            };
            let path = match prefix {
                Some(prefix) => PackagePath::try_new(&format!("{prefix}/{name}"))?,
                None => PackagePath::try_new(name)?,
            };
            let metadata = fs::symlink_metadata(&fs_path).map_err(io_error(&fs_path))?;
            let file_type = metadata.file_type();
            if !file_type.is_dir() && !file_type.is_file() {
                return Err(TreeError::UnsupportedEntry {
                    path: path.to_string(),
                    kind: entry_kind(file_type),
                });
            }
            entries += 1;
            if entries > limits.max_entries {
                return Err(TreeError::TooManyEntries {
                    limit: limits.max_entries,
                });
            }
            if file_type.is_dir() {
                tree.insert_dir(path.clone())?;
                let listing = list_dir(&fs_path, limits.max_entries.saturating_sub(entries))?;
                stack.push((listing, Some(path)));
                continue;
            }
            if metadata.len() > MAX_FILE_BYTES {
                return Err(TreeError::TooLarge {
                    path: path.to_string(),
                    len: metadata.len(),
                    max: MAX_FILE_BYTES,
                });
            }
            // The budget left for this file; a file that grows after the size check is read only
            // to one byte past the smaller of it and the file limit, which is then rejected.
            let left = limits.max_bytes.saturating_sub(bytes);
            if metadata.len() > left {
                return Err(TreeError::TooManyBytes {
                    limit: limits.max_bytes,
                });
            }
            let mut contents = Vec::new();
            fs::File::open(&fs_path)
                .and_then(|file| {
                    file.take(left.min(MAX_FILE_BYTES) + 1)
                        .read_to_end(&mut contents)
                })
                .map_err(io_error(&fs_path))?;
            let read = u64::try_from(contents.len()).unwrap_or(u64::MAX);
            if read > left {
                return Err(TreeError::TooManyBytes {
                    limit: limits.max_bytes,
                });
            }
            bytes += read;
            tree.insert_file(path, contents, file_mode(&metadata))?;
        }
        Ok(tree)
    }

    /// Inserts `leaf` at `path` and directories at its missing ancestors, after checking every one
    /// of them against the tree, so that the tree is unchanged on error; inserting a directory that
    /// exists is a no-op.
    fn insert(&mut self, path: PackagePath, leaf: Node) -> Result<(), TreeError> {
        // An entry's ancestors are all directories, so an existing `path` needs no walk up.
        match (self.nodes.get(&path), &leaf) {
            (None, _) => {}
            (Some(Node::Directory), Node::Directory) => return Ok(()),
            (Some(Node::File(_)), Node::File(_)) => {
                return Err(TreeError::Duplicate {
                    path: path.to_string(),
                });
            }
            (Some(_), _) => {
                return Err(TreeError::FileDirectoryConflict {
                    path: path.to_string(),
                });
            }
        }
        // For the same reason the walk up stops at the first ancestor that exists. Without this,
        // each insert under a deep directory would allocate every ancestor's path again.
        let mut chain = vec![path];
        while let Some(parent) = chain.last().and_then(PackagePath::parent) {
            match self.nodes.get(&parent) {
                None => chain.push(parent),
                Some(Node::Directory) => break,
                Some(Node::File(_)) => {
                    return Err(TreeError::FileDirectoryConflict {
                        path: parent.to_string(),
                    });
                }
            }
        }
        // The missing entries from the top down to `path`, each with its case-folded key.
        let mut missing = chain
            .into_iter()
            .rev()
            .map(|entry| {
                let key = entry.fold_key();
                match self.folded.get(&key) {
                    Some(existing) => Err(TreeError::CaseCollision {
                        path: entry.to_string(),
                        existing: existing.to_string(),
                    }),
                    None => Ok((entry, key)),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let Some((path, key)) = missing.pop() else {
            return Ok(());
        };
        for (directory, key) in missing {
            self.folded.insert(key, directory.clone());
            self.nodes.insert(directory, Node::Directory);
        }
        self.folded.insert(key, path.clone());
        self.nodes.insert(path, leaf);
        Ok(())
    }
}

/// Returns the error for a failed operation on the file system path `path`.
fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> TreeError {
    let path = path.to_owned();
    move |source| TreeError::Io { path, source }
}

/// Lists `dir`, sorted so that the reported problem does not depend on the file system's listing
/// order.
///
/// At most `allowance` plus one entries are collected: one past the allowance is enough for the
/// caller to report [`TreeError::TooManyEntries`], and a huge directory is never held in memory.
fn list_dir(dir: &Path, allowance: usize) -> Result<std::vec::IntoIter<fs::DirEntry>, TreeError> {
    let mut entries = fs::read_dir(dir)
        .map_err(io_error(dir))?
        .take(allowance.saturating_add(1))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_error(dir))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries.into_iter())
}

/// Returns the mode of a regular file from its Unix permissions.
#[cfg(unix)]
fn file_mode(metadata: &fs::Metadata) -> FileMode {
    use std::os::unix::fs::PermissionsExt as _;
    FileMode::from_permissions(u64::from(metadata.permissions().mode()))
}

/// Returns the mode of a regular file; without Unix permissions no file is executable.
#[cfg(not(unix))]
fn file_mode(_metadata: &fs::Metadata) -> FileMode {
    FileMode::Regular
}

/// Names the kind of a directory entry that is neither a regular file nor a directory.
fn entry_kind(file_type: fs::FileType) -> EntryKind {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        if file_type.is_fifo() {
            return EntryKind::Fifo;
        }
        if file_type.is_socket() {
            return EntryKind::Socket;
        }
        if file_type.is_block_device() {
            return EntryKind::BlockDevice;
        }
        if file_type.is_char_device() {
            return EntryKind::CharacterDevice;
        }
    }
    if file_type.is_symlink() {
        EntryKind::SymbolicLink
    } else {
        EntryKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PackagePath {
        PackagePath::try_new(path).unwrap()
    }

    #[test]
    fn repeated_inserts() {
        let mut t = Tree::new();
        t.insert_file(p("a/b/c.txt"), vec![], FileMode::Regular)
            .unwrap();
        t.insert_file(p("a/d.txt"), vec![], FileMode::Regular)
            .unwrap();
        assert_eq!(t.iter().count(), 4);
        t.insert_dir(p("a/b")).unwrap();
        t.insert_dir(p("a/b")).unwrap();
        assert_eq!(t.iter().count(), 4, "repeating a directory is a no-op");
    }

    #[test]
    fn collision_rules() {
        let mut t = Tree::new();
        t.insert_file(p("a/b.txt"), b"x".to_vec(), FileMode::Regular)
            .unwrap();
        assert!(matches!(t.get("a"), Some(Node::Directory)));
        assert!(matches!(
            t.insert_file(p("a/b.txt"), vec![], FileMode::Regular),
            Err(TreeError::Duplicate { .. })
        ));
        let err = t
            .insert_file(p("A/c.txt"), vec![], FileMode::Regular)
            .unwrap_err();
        assert!(
            matches!(&err, TreeError::CaseCollision { path, existing } if path == "A" && existing == "a"),
            "{err:?}"
        );
        assert!(matches!(
            t.insert_file(p("a"), vec![], FileMode::Regular),
            Err(TreeError::FileDirectoryConflict { .. })
        ));
        assert!(matches!(
            t.insert_file(p("a/b.txt/c"), vec![], FileMode::Regular),
            Err(TreeError::FileDirectoryConflict { .. })
        ));
        assert!(matches!(
            t.insert_dir(p("a/b.txt")),
            Err(TreeError::FileDirectoryConflict { path }) if path == "a/b.txt"
        ));
        assert_eq!(
            t.iter().count(),
            2,
            "failed inserts leave the tree unchanged"
        );
    }
}
