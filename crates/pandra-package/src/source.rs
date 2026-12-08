//! The content of a source as the lockfile and provenance digest it, and the listing that skill
//! discovery reads before anything is materialized.

use crate::{Digest, Tree};

/// The content a source selects: a file's bytes, or a directory as a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Materialized {
    /// A single file.
    File(Vec<u8>),
    /// A directory.
    Dir(Tree),
}

impl Materialized {
    /// The digest the lockfile pins: the SHA-256 of a file's bytes, or of a directory's
    /// canonical archive (specification section 8).
    pub fn digest(&self) -> Digest {
        match self {
            Self::File(bytes) => Digest::sha256(bytes),
            Self::Dir(tree) => tree.digest(),
        }
    }
}

/// What an entry of a [`Listing`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListedKind {
    /// A regular or executable file.
    File,
    /// A directory.
    Dir,
    /// A symbolic or hard link.
    Link,
    /// A Git submodule.
    Gitlink,
}

/// One entry of a [`Listing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    /// The path relative to the listed directory, with `/` between segments.
    pub path: String,
    /// What the entry is.
    pub kind: ListedKind,
}

/// The entries of a source's directory, sorted by path in byte order, without their contents.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Listing {
    /// The entries.
    pub entries: Vec<ListedEntry>,
}
