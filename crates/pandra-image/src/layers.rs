//! An image's layers applied as one namespace, never as files on the host.
//!
//! Pass 1 ([`Namespace::read`]) reads every layer's headers in order and keeps the names and
//! inodes that survive: a later entry replaces an earlier one, a whiteout hides what earlier
//! layers declared, and a hard link names its target's inode. Pass 2 ([`Namespace::fill`]) reads
//! the layers again and hands each surviving file's content to a sink. Names are normalized within
//! the root and no link is ever followed, here or on the host.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::rc::Rc;

use pandra_fs::CancelToken;
use pandra_package::Digest;

use crate::{ImageError, ImageLimit, ImageLimits};

mod read;

use crate::limits::ENTRY_COST;
use read::open_layer;

/// How a layer's archive is compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// gzip, one member or several.
    Gzip,
    /// zstd, one frame or several.
    Zstd,
}

/// One layer of an image, downloaded to a file.
#[derive(Debug, Clone, Copy)]
pub struct Layer<'a> {
    /// The compressed archive.
    pub path: &'a Path,
    /// How it is compressed.
    pub compression: Compression,
    /// The digest of the uncompressed archive.
    pub diff_id: Digest,
}

/// The longest symbolic link target ext4 holds, without its terminating NUL.
const MAX_LINK_TARGET: usize = 4095;
/// The longest name of one directory entry ext4 holds.
const MAX_NAME: usize = 255;
/// No name or no layer.
const NONE: u32 = u32::MAX;
/// The layer that names `ensure_directory` adds are declared by, after every image layer.
const ENSURED: u32 = u32::MAX - 1;
const OPAQUE: &str = ".wh..wh..opq";
/// The root directory every ext4 file system has.
const LOST_AND_FOUND: &str = "lost+found";
const WHITEOUT: &str = ".wh.";

/// An inode of the namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct NodeId(u32);

impl NodeId {
    /// The root directory.
    pub(crate) const ROOT: NodeId = NodeId(0);

    fn index(self) -> usize {
        usize::try_from(self.0).expect("a node index fits usize")
    }
}

/// An inode's owner, permission bits, and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Metadata {
    /// The permission bits, `0o7777`.
    pub(crate) mode: u16,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    /// Whole seconds since the epoch.
    pub(crate) mtime: i64,
}

/// What a directory Pandra adds has: 0755, owned by root, at time 0.
const IMPLICIT: Metadata = Metadata {
    mode: 0o755,
    uid: 0,
    gid: 0,
    mtime: 0,
};

/// What a surviving name is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EntryKind<'a> {
    Directory,
    File {
        size: u64,
    },
    Symlink {
        target: &'a str,
    },
    CharDevice {
        major: u32,
        minor: u32,
    },
    BlockDevice {
        major: u32,
        minor: u32,
    },
    Fifo,
    /// A further name of `to`, listed after `to`'s first name.
    HardLink {
        to: NodeId,
    },
}

/// One surviving name, borrowed from the namespace: the directory it is in and its own name; the
/// root itself is not listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry<'a> {
    pub(crate) parent: NodeId,
    pub(crate) name: &'a str,
    pub(crate) node: NodeId,
    pub(crate) kind: EntryKind<'a>,
    pub(crate) meta: Metadata,
    pub(crate) xattrs: &'a [(String, Vec<u8>)],
}

/// Where pass 2 writes: the ext4 writer, `extract_file`, and the tests' recorder.
pub(crate) trait EntrySink {
    /// `content` yields exactly the bytes of the file `node`, whose size `entries` gave.
    fn content(&mut self, node: NodeId, content: &mut dyn Read) -> Result<(), ImageError>;
}

/// One name in a directory. Names are kept in the order they were declared, and a name that a
/// later entry removed stays, dead, so that order is never rebuilt.
#[derive(Debug)]
struct Dirent {
    name: Rc<str>,
    parent: NodeId,
    node: NodeId,
    /// The layer that declared it last.
    layer: u32,
    /// The inode's names in declaration order, alive ones only: the previous and the next.
    prev: u32,
    next: u32,
    alive: bool,
    /// Whether this name's entry created its inode.
    creates: bool,
}

#[derive(Debug)]
enum Kind {
    Directory {
        children: BTreeMap<Rc<str>, u32>,
        /// The layer whose whiteouts hid every child that layer did not declare.
        marked: u32,
    },
    File {
        size: u64,
        /// The layer and entry that hold the content.
        layer: u32,
        position: u64,
    },
    Symlink {
        target: Box<str>,
    },
    Char {
        major: u32,
        minor: u32,
    },
    Block {
        major: u32,
        minor: u32,
    },
    Fifo,
}

#[derive(Debug)]
struct Inode {
    kind: Kind,
    meta: Metadata,
    /// The first and the last of its alive names; `NONE` when it has none.
    head: u32,
    tail: u32,
}

// `ENTRY_COST` covers a name and its inode twice, as the vectors that hold them double, its slot
// in a directory, and the header of the name's own allocation.
#[expect(
    clippy::as_conversions,
    reason = "a usize widens to u64 on every supported target, and From is not const"
)]
const _: () = assert!(
    (2 * (size_of::<Dirent>() + size_of::<Inode>()) + size_of::<(Rc<str>, u32)>() + 16) as u64
        <= ENTRY_COST,
    "ENTRY_COST covers what a name and its inode take"
);

/// Pass 1's result: the names and inodes that survive every layer.
#[derive(Debug)]
pub(crate) struct Namespace {
    names: Vec<Dirent>,
    inodes: Vec<Inode>,
    xattrs: HashMap<NodeId, Vec<(String, Vec<u8>)>>,
}

/// What an entry adds to the namespace.
enum New {
    Inode(Kind, Metadata),
    Link(NodeId),
}

impl Namespace {
    fn new() -> Namespace {
        Namespace {
            names: Vec::new(),
            inodes: vec![Inode {
                kind: Kind::Directory {
                    children: BTreeMap::new(),
                    marked: NONE,
                },
                meta: IMPLICIT,
                head: NONE,
                tail: NONE,
            }],
            xattrs: HashMap::new(),
        }
    }

    /// Declares `name` in `dir` by step 8's rule: a directory over a directory keeps its children
    /// and takes the new metadata; anything else replaces what the name held. Returns the inode
    /// whose attributes the entry sets, which a hard link does not.
    fn declare(
        &mut self,
        dir: NodeId,
        name: &str,
        new: New,
        layer: u32,
    ) -> Result<Option<NodeId>, ImageError> {
        if let Some(id) = self.child(dir, name) {
            let node = self.names[slot(id)].node;
            if let New::Inode(Kind::Directory { .. }, meta) = &new
                && self.is_dir(node)
            {
                self.inodes[node.index()].meta = *meta;
                self.names[slot(id)].layer = layer;
                return Ok(Some(node));
            }
            self.remove(id);
        }
        let linked = matches!(new, New::Link(_));
        let node = self.add(dir, name, new, layer)?;
        Ok((!linked).then_some(node))
    }

    /// Adds a name that `dir` does not have; returns its inode.
    fn add(&mut self, dir: NodeId, name: &str, new: New, layer: u32) -> Result<NodeId, ImageError> {
        let too_many = || ImageError::LimitExceeded {
            limit: ImageLimit::MetadataBytes,
        };
        let id = u32::try_from(self.names.len())
            .ok()
            .filter(|id| *id < ENSURED)
            .ok_or_else(too_many)?;
        let (node, creates) = match new {
            New::Inode(kind, meta) => {
                let node = NodeId(u32::try_from(self.inodes.len()).map_err(|_| too_many())?);
                self.inodes.push(Inode {
                    kind,
                    meta,
                    head: NONE,
                    tail: NONE,
                });
                (node, true)
            }
            New::Link(node) => (node, false),
        };
        let name: Rc<str> = Rc::from(name);
        let inode = &mut self.inodes[node.index()];
        let prev = inode.tail;
        inode.tail = id;
        if prev == NONE {
            inode.head = id;
        } else {
            self.names[slot(prev)].next = id;
        }
        self.names.push(Dirent {
            name: Rc::clone(&name),
            parent: dir,
            node,
            layer,
            prev,
            next: NONE,
            alive: true,
            creates,
        });
        if let Kind::Directory { children, .. } = &mut self.inodes[dir.index()].kind {
            children.insert(name, id);
        }
        Ok(node)
    }

    /// Removes the name `id` and, for a directory, everything under it.
    fn remove(&mut self, id: u32) {
        let (parent, name) = {
            let entry = &self.names[slot(id)];
            (entry.parent, Rc::clone(&entry.name))
        };
        if let Kind::Directory { children, .. } = &mut self.inodes[parent.index()].kind {
            children.remove(&name);
        }
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            self.unlink(id);
            let node = self.names[slot(id)].node;
            if let Kind::Directory { children, .. } = &mut self.inodes[node.index()].kind {
                stack.extend(std::mem::take(children).into_values());
            }
        }
    }

    /// Marks `id` dead and takes it out of its inode's names.
    fn unlink(&mut self, id: u32) {
        let Dirent {
            node, prev, next, ..
        } = self.names[slot(id)];
        self.names[slot(id)].alive = false;
        let inode = &mut self.inodes[node.index()];
        if prev == NONE {
            inode.head = next;
        } else {
            self.names[slot(prev)].next = next;
        }
        let inode = &mut self.inodes[node.index()];
        if next == NONE {
            inode.tail = prev;
        } else {
            self.names[slot(next)].prev = prev;
        }
    }

    /// Hides the name `id` from a whiteout of `layer` (step 6).
    fn hide(&mut self, id: u32, layer: u32) {
        let node = self.names[slot(id)].node;
        if !self.is_dir(node) {
            if self.names[slot(id)].layer != layer {
                self.remove(id);
            }
            return;
        }
        self.hide_children(node, layer);
        if self.names[slot(id)].layer == layer {
            return;
        }
        let empty = matches!(&self.inodes[node.index()].kind, Kind::Directory { children, .. } if children.is_empty());
        if empty {
            self.remove(id);
        } else {
            // It holds a name of this layer: it stays as that name's implicit parent would.
            self.inodes[node.index()].meta = IMPLICIT;
            self.xattrs.remove(&node);
            self.names[slot(id)].layer = layer;
        }
    }

    /// Hides every child of `dir` that `layer` did not declare; a directory already marked by
    /// `layer` holds no other.
    fn hide_children(&mut self, dir: NodeId, layer: u32) {
        let children: Vec<u32> = match &self.inodes[dir.index()].kind {
            Kind::Directory { children, marked } if *marked != layer => {
                children.values().copied().collect()
            }
            _ => return,
        };
        for id in children {
            self.hide(id, layer);
        }
        if let Kind::Directory { marked, .. } = &mut self.inodes[dir.index()].kind {
            *marked = layer;
        }
    }

    fn set_xattrs(&mut self, node: NodeId, xattrs: Vec<(String, Vec<u8>)>) {
        if xattrs.is_empty() {
            self.xattrs.remove(&node);
        } else {
            self.xattrs.insert(node, xattrs);
        }
    }

    fn is_dir(&self, node: NodeId) -> bool {
        matches!(self.inodes[node.index()].kind, Kind::Directory { .. })
    }

    /// The name `name` in `dir`.
    fn child(&self, dir: NodeId, name: &str) -> Option<u32> {
        match &self.inodes[dir.index()].kind {
            Kind::Directory { children, .. } => children.get(name).copied(),
            _ => None,
        }
    }

    /// The name a normalized path names, looked up from the root without following a link.
    fn lookup(&self, components: &[&str]) -> Option<u32> {
        let (last, parents) = components.split_last()?;
        let mut dir = NodeId::ROOT;
        for component in parents {
            dir = self.names[slot(self.child(dir, component)?)].node;
        }
        self.child(dir, last)
    }

    /// Makes `path` (normalized, relative to the root) a directory: an existing one keeps its
    /// metadata and children; anything else is replaced by a directory with `meta`; a missing one
    /// is added with its parents as implicit directories.
    pub(crate) fn ensure_directory(&mut self, path: &str, meta: Metadata) {
        let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        let mut dir = NodeId::ROOT;
        for (position, component) in components.iter().enumerate() {
            let existing = self.child(dir, component);
            if let Some(id) = existing
                && self.is_dir(self.names[slot(id)].node)
            {
                dir = self.names[slot(id)].node;
                continue;
            }
            if let Some(id) = existing {
                self.remove(id);
            }
            let meta = if position + 1 == components.len() {
                meta
            } else {
                IMPLICIT
            };
            dir = self
                .add(dir, component, New::Inode(directory(), meta), ENSURED)
                .expect("a few directories fit the namespace");
        }
    }

    /// Gives the root's `lost+found` to the ext4 writer, which writes its own, empty, 0700, and
    /// owned by root: an image's directory of that name that is the same, its time aside, is
    /// removed, and anything else of that name is refused, since removing it would lose what the
    /// image holds there, its owner, its mode, or its attributes.
    pub(crate) fn yield_lost_and_found(&mut self) -> Result<(), ImageError> {
        let Some(id) = self.child(NodeId::ROOT, LOST_AND_FOUND) else {
            return Ok(());
        };
        let node = self.names[slot(id)].node;
        let inode = &self.inodes[node.index()];
        let empty = matches!(&inode.kind, Kind::Directory { children, .. } if children.is_empty());
        let Metadata { mode, uid, gid, .. } = inode.meta;
        if empty && (mode, uid, gid) == (0o700, 0, 0) && self.attributes(node).is_empty() {
            self.remove(id);
            return Ok(());
        }
        Err(ImageError::EntryInvalid {
            layer: usize::try_from(self.names[slot(id)].layer).unwrap_or(usize::MAX),
            path: LOST_AND_FOUND.to_owned(),
            reason: "a lost+found other than an empty directory 0700 owned by root",
        })
    }

    /// The root's metadata and attributes.
    pub(crate) fn root(&self) -> (Metadata, &[(String, Vec<u8>)]) {
        (self.inodes[0].meta, self.attributes(NodeId::ROOT))
    }

    fn attributes(&self, node: NodeId) -> &[(String, Vec<u8>)] {
        self.xattrs.get(&node).map_or(&[], Vec::as_slice)
    }

    /// The survivors in declaration order: every directory, parents first and siblings by name
    /// bytes; then every other inode in the order of the entry that created it (the one that
    /// holds a file's content), under its first surviving name, each further name following as
    /// a `HardLink` at the position of the entry that declared it. A link never precedes its
    /// target, and files come in the order pass 2 meets their content.
    pub(crate) fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        let mut stack = vec![self.children(NodeId::ROOT)];
        let directories = std::iter::from_fn(move || {
            loop {
                let top = stack.last_mut()?;
                let Some(&id) = top.next() else {
                    stack.pop();
                    continue;
                };
                let node = self.names[slot(id)].node;
                if self.is_dir(node) {
                    stack.push(self.children(node));
                    return Some(self.entry(id, node));
                }
            }
        });
        let others = (0..self.names.len()).filter_map(move |position| {
            let name = &self.names[position];
            let inode = &self.inodes[name.node.index()];
            if self.is_dir(name.node) || inode.head == NONE {
                return None;
            }
            if name.creates {
                return Some(self.entry(inode.head, name.node));
            }
            let id = u32::try_from(position).expect("a name index fits u32");
            (name.alive && inode.head != id).then(|| Entry {
                kind: EntryKind::HardLink { to: name.node },
                xattrs: &[],
                ..self.entry(id, name.node)
            })
        });
        directories.chain(others)
    }

    fn children(&self, dir: NodeId) -> std::collections::btree_map::Values<'_, Rc<str>, u32> {
        match &self.inodes[dir.index()].kind {
            Kind::Directory { children, .. } => children.values(),
            _ => unreachable!("only a directory's children are walked"),
        }
    }

    /// The entry of the name `id` for its inode `node`.
    fn entry(&self, id: u32, node: NodeId) -> Entry<'_> {
        let name = &self.names[slot(id)];
        let inode = &self.inodes[node.index()];
        let kind = match &inode.kind {
            Kind::Directory { .. } => EntryKind::Directory,
            Kind::File { size, .. } => EntryKind::File { size: *size },
            Kind::Symlink { target } => EntryKind::Symlink { target },
            Kind::Char { major, minor } => EntryKind::CharDevice {
                major: *major,
                minor: *minor,
            },
            Kind::Block { major, minor } => EntryKind::BlockDevice {
                major: *major,
                minor: *minor,
            },
            Kind::Fifo => EntryKind::Fifo,
        };
        Entry {
            parent: name.parent,
            name: &name.name,
            node,
            kind,
            meta: inode.meta,
            xattrs: self.attributes(node),
        }
    }

    /// The surviving files with their content's layer and position, in that order.
    fn sources(&self) -> impl Iterator<Item = (u32, u64, NodeId)> + '_ {
        self.names.iter().filter_map(|name| {
            let inode = &self.inodes[name.node.index()];
            match inode.kind {
                Kind::File {
                    layer, position, ..
                } if name.creates && inode.head != NONE => Some((layer, position, name.node)),
                _ => None,
            }
        })
    }

    /// Pass 2: reads the layers again and gives `sink` the content of each surviving regular
    /// file, in the order `entries` lists the files.
    pub(crate) fn fill(
        &self,
        layers: &[Layer<'_>],
        sink: &mut dyn EntrySink,
        cancel: &CancelToken,
    ) -> Result<(), ImageError> {
        let cancelled = || cancel.check().map_err(|_| ImageError::Cancelled);
        let mut sources = self.sources().peekable();
        for (index, layer) in layers.iter().enumerate() {
            cancelled()?;
            if sources.peek().is_none() {
                break;
            }
            let archive_error = |source: io::Error| {
                if cancel.is_cancelled() {
                    ImageError::Cancelled
                } else {
                    ImageError::Archive {
                        layer: index,
                        source,
                    }
                }
            };
            let mut archive = tar::Archive::new(open_layer(layer, cancel)?);
            let entries = archive.entries().map_err(archive_error)?.raw(true);
            for (position, entry) in (0u64..).zip(entries) {
                let Some(&(source_layer, source_position, node)) = sources.peek() else {
                    break;
                };
                let entry = entry.map_err(archive_error)?;
                if usize::try_from(source_layer).ok() != Some(index) {
                    break;
                }
                if source_position != position {
                    continue;
                }
                let mut content = Content {
                    inner: entry,
                    error: None,
                };
                let filled = sink.content(node, &mut content);
                cancelled()?;
                // A sink that wraps the reader's error loses it; the layer's own error is kept.
                if let Some(source) = content.error {
                    return Err(archive_error(source));
                }
                filled?;
                sources.next();
            }
        }
        cancelled()?;
        match sources.next() {
            None => Ok(()),
            Some((layer, ..)) => Err(ImageError::Archive {
                layer: usize::try_from(layer).unwrap_or(usize::MAX),
                source: io::Error::other("a file's content is not where pass 1 found it"),
            }),
        }
    }
}

fn slot(id: u32) -> usize {
    usize::try_from(id).expect("a name index fits usize")
}

fn directory() -> Kind {
    Kind::Directory {
        children: BTreeMap::new(),
        marked: NONE,
    }
}

/// The regular file `name` at the root of `layer`, written to `to` (created new, mode 0600,
/// synced; removed on every error): how the kernel and the guest binary are taken out of their
/// artifacts. Every check of pass 1 holds, the `diff_id` among them.
///
/// # Errors
///
/// The errors of pass 1; [`ImageError::EntryInvalid`] when the layer has no regular file `name`
/// at its root; [`ImageError::Io`] when `to` exists or cannot be written.
pub fn extract_file(
    layer: &Layer<'_>,
    name: &str,
    to: &Path,
    limits: &ImageLimits,
    cancel: &CancelToken,
) -> Result<(), ImageError> {
    let layers = std::slice::from_ref(layer);
    let namespace = Namespace::read(layers, limits, cancel)?;
    let node = namespace
        .child(NodeId::ROOT, name)
        .map(|id| namespace.names[slot(id)].node)
        .filter(|node| matches!(namespace.inodes[node.index()].kind, Kind::File { .. }))
        .ok_or_else(|| ImageError::EntryInvalid {
            layer: 0,
            path: name.to_owned(),
            reason: "the artifact has no such file",
        })?;
    let io_error = |source| ImageError::Io {
        path: to.to_path_buf(),
        source,
    };
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(io_error)?;
    let mut sink = OneFile { node, file, to };
    let written = namespace
        .fill(layers, &mut sink, cancel)
        .and_then(|()| sink.file.sync_all().map_err(io_error));
    if written.is_err() {
        // The error is the one reported; a file left behind lies in the caller's directory.
        let _ = fs::remove_file(to);
    }
    written
}

/// Writes the content of one file.
struct OneFile<'p> {
    node: NodeId,
    file: File,
    to: &'p Path,
}

impl EntrySink for OneFile<'_> {
    fn content(&mut self, node: NodeId, content: &mut dyn Read) -> Result<(), ImageError> {
        if node == self.node {
            io::copy(content, &mut self.file).map_err(|source| ImageError::Io {
                path: self.to.to_path_buf(),
                source,
            })?;
        }
        Ok(())
    }
}

/// A surviving file's content as pass 2 reads it, keeping the first error of the layer's reader.
struct Content<R> {
    inner: R,
    error: Option<io::Error>,
}

impl<R: Read> Read for Content<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).inspect_err(|error| {
            if self.error.is_none() {
                self.error = Some(io::Error::new(error.kind(), error.to_string()));
            }
        })
    }
}

#[cfg(test)]
mod tests;
