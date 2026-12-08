//! Reading committed source contents without a checkout.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

use crate::git::{Git, entries};
use crate::{CommitId, GitError};
use pandra_package::{
    FileMode, Limits, LinkList, ListedEntry, ListedKind, Listing, MAX_LINK_TARGET_BYTES,
    Materialized, PackagePath, Tree, Untrusted,
};

/// The maximum output of a Git tree or network command.
pub(crate) const MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_HEADER_BYTES: u64 = 256;
const LFS_POINTER_BYTES: usize = 1024;

/// A failure to select committed source content.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    /// The requested path does not exist with the required kind.
    #[error("source path not found: {}", Untrusted(.path))]
    PathNotFound {
        /// The requested path.
        path: String,
    },
    /// The selected entry itself is a symbolic link.
    #[error("source path {} is a link to {}", Untrusted(.path), Untrusted(.target))]
    SelectedLink {
        /// The selected path.
        path: String,
        /// The link contents.
        target: String,
    },
    /// The selected directory contains links.
    #[error("source contains symbolic links: {}", LinkList(.paths))]
    Links {
        /// All links relative to the selection.
        paths: Vec<String>,
    },
    /// Submodules cannot supply package contents.
    #[error("source contains a submodule: {}", Untrusted(.path))]
    Submodule {
        /// The relative path.
        path: String,
    },
    /// LFS content has not been downloaded.
    #[error("source contains a Git LFS pointer: {}", Untrusted(.path))]
    Lfs {
        /// The relative path.
        path: String,
    },
    /// The selection has a name a package cannot represent.
    #[error("invalid source name: {}", Untrusted(.path))]
    InvalidName {
        /// The relative path.
        path: String,
    },
    /// The selection or command output exceeds its budget.
    #[error("source exceeds its size or entry limit")]
    TooLarge,
    /// Git failed or returned malformed object data.
    #[error("cannot read git object: {}", Untrusted(.message))]
    Object {
        /// The command or parsing failure.
        message: String,
    },
    /// Starting Git failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

fn object(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> CommitError {
    CommitError::Object {
        message: message.into().to_string(),
    }
}

/// An entry of a commit that a package cannot hold, which [`FetchedCommit::select_repository`]
/// leaves out of the tree it returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unheld {
    /// The entry's path in the repository.
    pub path: String,
    /// Why a package cannot hold it.
    pub kind: UnheldKind,
}

/// Why a package cannot hold an entry of a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnheldKind {
    /// A symbolic link.
    Link,
    /// A submodule.
    Submodule,
    /// A Git LFS pointer, whose content was never downloaded.
    Lfs,
    /// A name a package path cannot spell.
    InvalidName,
}

impl Unheld {
    fn new(path: &[u8], kind: UnheldKind) -> Self {
        Self {
            path: String::from_utf8_lossy(path).into_owned(),
            kind,
        }
    }

    /// The error [`FetchedCommit::select`] gives for this entry.
    pub fn error(&self) -> CommitError {
        let path = self.path.clone();
        match self.kind {
            UnheldKind::Link => CommitError::Links { paths: vec![path] },
            UnheldKind::Submodule => CommitError::Submodule { path },
            UnheldKind::Lfs => CommitError::Lfs { path },
            UnheldKind::InvalidName => CommitError::InvalidName { path },
        }
    }
}

/// A fetched commit whose objects can be read without checking out files.
#[derive(Debug)]
pub struct FetchedCommit {
    git: Git,
    commit: CommitId,
}
impl FetchedCommit {
    /// Binds a commit to its cached repository.
    pub(crate) fn new(git: Git, commit: CommitId) -> Self {
        Self { git, commit }
    }
    /// The full commit identifier.
    pub fn commit(&self) -> &CommitId {
        &self.commit
    }

    fn tree_ish(&self, path: Option<&str>) -> String {
        match path {
            None => self.commit.to_string(),
            Some(p) => format!("{}:{p}", self.commit),
        }
    }

    fn require_tree(&self, path: &str) -> Result<(), CommitError> {
        let name = self.tree_ish(Some(path));
        let kind = self.git.output(["cat-file", "-t", &name])?;
        if kind.status.success() && kind.stdout == b"tree\n" {
            return Ok(());
        }
        Err(CommitError::PathNotFound {
            path: path.to_owned(),
        })
    }

    /// Selects a file or directory, checking package names and content budgets.
    ///
    /// # Errors
    /// Returns an error for missing paths, unsupported entries, invalid names, exceeded limits,
    /// or unreadable Git objects.
    pub fn select(&self, path: Option<&str>, limits: &Limits) -> Result<Materialized, CommitError> {
        let entries = if let Some(path) = path {
            let (parent, name) = path
                .rsplit_once('/')
                .map_or((None, path), |(p, n)| (Some(p), n));
            if let Some(parent) = parent {
                self.require_tree(parent)?;
            }
            let entry = self
                .ls_tree(&self.tree_ish(parent), Recursive::No)?
                .into_iter()
                .find(|e| e.path == name.as_bytes())
                .ok_or_else(|| CommitError::PathNotFound {
                    path: path.to_owned(),
                })?;
            match entry.mode {
                0o040_000 => self.ls_tree(&self.tree_ish(Some(path)), Recursive::Yes)?,
                0o120_000 => {
                    let target =
                        CatFile::new(&self.git)?.read(&entry.oid, MAX_LINK_TARGET_BYTES)?;
                    return Err(CommitError::SelectedLink {
                        path: path.to_owned(),
                        target: String::from_utf8_lossy_owned(target),
                    });
                }
                0o160_000 => {
                    return Err(CommitError::Submodule {
                        path: path.to_owned(),
                    });
                }
                _ => {
                    let bytes = read_blob(&self.git, &entry, limits.max_bytes, path)?;
                    return Ok(Materialized::File(bytes));
                }
            }
        } else {
            self.ls_tree(&self.tree_ish(None), Recursive::Yes)?
        };
        let tree = self.checked_tree(entries, limits, None)?;
        Ok(Materialized::Dir(tree))
    }

    /// Selects the whole commit as [`select`](Self::select) does with no path, but leaves out,
    /// and returns, the entries a package cannot hold where `select` fails on the first:
    /// symbolic links, submodules, Git LFS pointers, and names a package path cannot spell. A
    /// caller refuses one of them where it would read it.
    ///
    /// # Errors
    /// [`CommitError::TooLarge`] and the errors of reading Git objects, as `select`.
    pub fn select_repository(&self, limits: &Limits) -> Result<(Tree, Vec<Unheld>), CommitError> {
        let entries = self.ls_tree(&self.tree_ish(None), Recursive::Yes)?;
        let mut unheld = Vec::new();
        let tree = self.checked_tree(entries, limits, Some(&mut unheld))?;
        Ok((tree, unheld))
    }

    /// The tree of the listed `entries`, every one counted against `limits`. Without `unheld`, an
    /// entry a package cannot hold fails; with it, the entry is pushed there and left out.
    fn checked_tree(
        &self,
        entries: Vec<TreeEntry>,
        limits: &Limits,
        mut unheld: Option<&mut Vec<Unheld>>,
    ) -> Result<Tree, CommitError> {
        if entries.len() > limits.max_entries {
            return Err(CommitError::TooLarge);
        }
        let mut bytes = 0u64;
        let mut links = Vec::new();
        let mut checked = Vec::with_capacity(entries.len());
        for entry in entries {
            // Every listed entry counts, the ones left out included (Bounds are totals).
            bytes = bytes
                .checked_add(entry.size.unwrap_or(0))
                .ok_or(CommitError::TooLarge)?;
            if bytes > limits.max_bytes {
                return Err(CommitError::TooLarge);
            }
            let path = match (entry.package_path(), unheld.as_deref_mut()) {
                (Ok(path), _) => path,
                (Err(_), Some(unheld)) => {
                    unheld.push(Unheld::new(&entry.path, UnheldKind::InvalidName));
                    continue;
                }
                (Err(error), None) => return Err(error),
            };
            let kind = match entry.mode {
                0o120_000 => Some(UnheldKind::Link),
                0o160_000 => Some(UnheldKind::Submodule),
                _ => None,
            };
            match (kind, unheld.as_deref_mut()) {
                (None, _) => checked.push((path, entry)),
                (Some(kind), Some(unheld)) => unheld.push(Unheld::new(&entry.path, kind)),
                (Some(UnheldKind::Link), None) => links.push(path.to_string()),
                (Some(_), None) => {
                    return Err(CommitError::Submodule {
                        path: path.to_string(),
                    });
                }
            }
        }
        if !links.is_empty() {
            return Err(CommitError::Links { paths: links });
        }
        let mut tree = Tree::new();
        let mut blobs = Blobs {
            git: &self.git,
            batch: None,
            oids: checked
                .iter()
                .filter(|(_, entry)| entry.mode != 0o040_000)
                .map(|(_, entry)| entry.oid.as_str())
                .collect(),
            requested: 0,
            read: 0,
        };
        let mut remaining = limits.max_bytes;
        for (path, entry) in &checked {
            let result = if entry.mode == 0o040_000 {
                tree.insert_dir(path.clone())
            } else {
                let read = blobs.next(entry, remaining, path.as_str());
                let bytes = match read {
                    Ok(bytes) => bytes,
                    Err(CommitError::Lfs { .. }) if let Some(unheld) = unheld.as_deref_mut() => {
                        unheld.push(Unheld::new(&entry.path, UnheldKind::Lfs));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                remaining -= u64::try_from(bytes.len()).map_err(object)?;
                let mode = if entry.mode == 0o100_755 {
                    FileMode::Executable
                } else {
                    FileMode::Regular
                };
                tree.insert_file(path.clone(), bytes, mode)
            };
            match (result, unheld.as_deref_mut()) {
                (Ok(()), _) => {}
                (Err(_), Some(unheld)) => {
                    unheld.push(Unheld::new(&entry.path, UnheldKind::InvalidName));
                }
                (Err(_), None) => {
                    return Err(CommitError::InvalidName {
                        path: path.to_string(),
                    });
                }
            }
        }
        Ok(tree)
    }

    /// Lists entries relative to a directory without reading any blob contents.
    ///
    /// # Errors
    /// Returns an error for a missing directory, oversized output, or unreadable objects.
    pub fn list(&self, under: Option<&str>) -> Result<Listing, CommitError> {
        if let Some(path) = under {
            self.require_tree(path)?;
        }
        let mut entries = self
            .ls_tree(&self.tree_ish(under), Recursive::Yes)?
            .into_iter()
            .filter_map(TreeEntry::listed)
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Listing { entries })
    }

    /// The entries of the folder `path` of the commit, one level deep, the root for an empty
    /// `path`, with the bytes Git wrote for the folder's lookup and its listing taken from `left`,
    /// a caller's budget, on every path; a read that would pass it takes all that is left.
    ///
    /// # Errors
    /// [`CommitError::PathNotFound`] when `path` is no folder of the commit,
    /// [`CommitError::TooLarge`] when Git writes more than `left`, and the errors of reading Git
    /// objects.
    pub fn children(&self, path: &str, left: &mut u64) -> Result<Listing, CommitError> {
        let under = (!path.is_empty()).then_some(path);
        if let Some(path) = under {
            let entry = self.lookup(path, left)?;
            if entry.is_none_or(|entry| entry.kind() != ListedKind::Dir) {
                return Err(CommitError::PathNotFound {
                    path: path.to_owned(),
                });
            }
        }
        let entries = self.ls_tree_capped(&[&self.tree_ish(under)], Recursive::No, left)?;
        let entries = entries.into_iter().filter_map(TreeEntry::listed).collect();
        Ok(Listing { entries })
    }

    /// What the commit holds at `path`, a path of the repository taken as written, with no
    /// pathspec magic, or `None` when it holds nothing there; the bytes Git wrote for it are taken
    /// from `left`, a caller's budget, as [`Self::children`] takes them.
    ///
    /// # Errors
    /// [`CommitError::TooLarge`] when Git writes more than `left`, and the errors of reading Git
    /// objects.
    pub fn entry(&self, path: &str, left: &mut u64) -> Result<Option<ListedKind>, CommitError> {
        Ok(self.lookup(path, left)?.map(|entry| entry.kind()))
    }

    /// The blob of the file or the link at `path`, a link's being its target. The lookup's bytes
    /// and then the blob's with the header and newline `git cat-file` frames it with are taken
    /// from `left`, a caller's budget, as [`Self::children`] takes them; a blob over `max` is
    /// refused before it is read and takes nothing.
    ///
    /// # Errors
    /// [`CommitError::PathNotFound`] when the commit holds no file or link at `path`,
    /// [`CommitError::TooLarge`] when the blob holds more than `max` bytes or the lookup and the
    /// blob more than `left`, and the errors of reading Git objects.
    pub fn read_file(&self, path: &str, max: u64, left: &mut u64) -> Result<Vec<u8>, CommitError> {
        match self.lookup(path, left)? {
            Some(entry) if matches!(entry.kind(), ListedKind::File | ListedKind::Link) => {
                let size = entry.size.unwrap_or(u64::MAX);
                if size <= max {
                    // `<oid> blob <size>\n`, the blob, and `\n`.
                    let framing = entry.oid.len() + " blob \n\n".len() + size.to_string().len();
                    take(
                        left,
                        size.saturating_add(u64::try_from(framing).unwrap_or(u64::MAX)),
                    )?;
                }
                read_blob(&self.git, &entry, max, path)
            }
            _ => Err(CommitError::PathNotFound {
                path: path.to_owned(),
            }),
        }
    }

    /// The tree entry at `path`, listed alone, with its bytes taken from `left`: `--full-tree`
    /// reads it from the root wherever Git runs, and literal pathspecs take `*` and `:` as
    /// characters of the name.
    fn lookup(&self, path: &str, left: &mut u64) -> Result<Option<TreeEntry>, CommitError> {
        let path = path.trim_end_matches('/');
        let commit = self.commit.to_string();
        let entries =
            self.ls_tree_capped(&["--full-tree", &commit, "--", path], Recursive::No, left)?;
        Ok(entries
            .into_iter()
            .find(|entry| entry.path == path.as_bytes()))
    }

    fn ls_tree(&self, tree_ish: &str, recursive: Recursive) -> Result<Vec<TreeEntry>, CommitError> {
        let mut left = MAX_OUTPUT_BYTES;
        self.ls_tree_capped(&[tree_ish], recursive, &mut left)
    }

    /// The entries `git ls-tree` lists with `args`, with the bytes it wrote taken from `left` as
    /// soon as they are read, whatever comes next.
    fn ls_tree_capped(
        &self,
        args: &[&str],
        recursive: Recursive,
        left: &mut u64,
    ) -> Result<Vec<TreeEntry>, CommitError> {
        let mut command = self.git.command(["ls-tree", "-z", "-l"])?;
        if matches!(recursive, Recursive::Yes) {
            command.args(["-r", "-t"]);
        }
        let mut child = command
            .args(args)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| self.git.spawn_error(&e))?;
        let mut output = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("piped stdout")
            .take(left.saturating_add(1))
            .read_to_end(&mut output);
        let charged = take(left, u64::try_from(output.len()).unwrap_or(u64::MAX));
        if read.is_err() || charged.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            read.map_err(object)?;
            return Err(CommitError::TooLarge);
        }
        let status = child.wait().map_err(object)?;
        if !status.success() {
            return Err(object(format!("git ls-tree exited with {status}")));
        }
        if !output.is_empty() && output.last() != Some(&0) {
            return Err(object("unterminated ls-tree record"));
        }
        entries(&output).map(TreeEntry::parse).collect()
    }
}

/// Takes `bytes` from the budget `left`, or all that is left when they pass it.
fn take(left: &mut u64, bytes: u64) -> Result<(), CommitError> {
    if let Some(rest) = left.checked_sub(bytes) {
        *left = rest;
        Ok(())
    } else {
        *left = 0;
        Err(CommitError::TooLarge)
    }
}

#[derive(Clone, Copy)]
enum Recursive {
    No,
    Yes,
}
struct TreeEntry {
    mode: u32,
    oid: String,
    size: Option<u64>,
    path: Vec<u8>,
}
impl TreeEntry {
    fn kind(&self) -> ListedKind {
        match self.mode {
            0o040_000 => ListedKind::Dir,
            0o120_000 => ListedKind::Link,
            0o160_000 => ListedKind::Gitlink,
            _ => ListedKind::File,
        }
    }

    /// The entry as a listing gives it; `None` for a path that is not UTF-8.
    fn listed(self) -> Option<ListedEntry> {
        let kind = self.kind();
        let path = String::from_utf8(self.path).ok()?;
        Some(ListedEntry { path, kind })
    }

    fn parse(record: &[u8]) -> Result<Self, CommitError> {
        let tab = record
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| object("malformed ls-tree record"))?;
        let header = std::str::from_utf8(&record[..tab]).map_err(object)?;
        let fields = header.split_ascii_whitespace().collect::<Vec<_>>();
        if fields.len() != 4 {
            return Err(object("malformed ls-tree header"));
        }
        let mode = u32::from_str_radix(fields[0], 8).map_err(object)?;
        if CommitId::try_new(fields[2]).is_err() {
            return Err(object("invalid ls-tree object"));
        }
        let size = if fields[3] == "-" {
            None
        } else {
            Some(fields[3].parse::<u64>().map_err(object)?)
        };
        Ok(Self {
            mode,
            oid: fields[2].into(),
            size,
            path: record[tab + 1..].to_vec(),
        })
    }
    fn package_path(&self) -> Result<PackagePath, CommitError> {
        std::str::from_utf8(&self.path)
            .ok()
            .and_then(|p| PackagePath::try_new(p).ok())
            .ok_or_else(|| CommitError::InvalidName {
                path: String::from_utf8_lossy(&self.path).into_owned(),
            })
    }
}

fn read_blob(git: &Git, entry: &TreeEntry, max: u64, path: &str) -> Result<Vec<u8>, CommitError> {
    if entry.size.is_none_or(|size| size > max) {
        return Err(CommitError::TooLarge);
    }
    not_lfs(CatFile::new(git)?.read(&entry.oid, max)?, path)
}

/// How many blobs [`Blobs`] asks for before reading the first of them: enough for Git to look up
/// the next ones while this process takes in the last, and few enough that the requests always
/// fit in the pipe, so writing them never waits for Git.
const REQUESTS_AHEAD: usize = 64;

/// The blobs of a listing, read in its order through one `git cat-file --batch`, which is started
/// on the first read and kept [`REQUESTS_AHEAD`] requests ahead of the blob read.
struct Blobs<'a> {
    git: &'a Git,
    batch: Option<CatFile>,
    /// The object of every file of the listing, in its order.
    oids: Vec<&'a str>,
    /// How many of `oids` were requested, and how many read.
    requested: usize,
    read: usize,
}

impl Blobs<'_> {
    /// Reads the next file's blob, which is `entry`'s, as [`read_blob`] does.
    fn next(&mut self, entry: &TreeEntry, max: u64, path: &str) -> Result<Vec<u8>, CommitError> {
        if entry.size.is_none_or(|size| size > max) {
            return Err(CommitError::TooLarge);
        }
        let batch = match &mut self.batch {
            Some(batch) => batch,
            None => self.batch.insert(CatFile::new(self.git)?),
        };
        let ahead = (self.read + REQUESTS_AHEAD).min(self.oids.len());
        for oid in &self.oids[self.requested.min(ahead)..ahead] {
            batch.request(oid)?;
        }
        self.requested = self.requested.max(ahead);
        debug_assert_eq!(
            self.oids.get(self.read),
            Some(&entry.oid.as_str()),
            "the files are read in the order their blobs are requested"
        );
        self.read += 1;
        not_lfs(batch.receive(&entry.oid, max)?, path)
    }
}

/// `bytes` of the file at `path`, unless they are a Git LFS pointer.
fn not_lfs(bytes: Vec<u8>, path: &str) -> Result<Vec<u8>, CommitError> {
    if bytes.len() < LFS_POINTER_BYTES
        && bytes.starts_with(b"version https://git-lfs.github.com/spec/v1")
    {
        return Err(CommitError::Lfs {
            path: path.to_owned(),
        });
    }
    Ok(bytes)
}

struct CatFile {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl CatFile {
    fn new(git: &Git) -> Result<Self, CommitError> {
        let mut child = git
            .command(["cat-file", "--batch"])?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| git.spawn_error(&e))?;
        Ok(Self {
            input: child.stdin.take().expect("piped stdin"),
            output: BufReader::new(child.stdout.take().expect("piped stdout")),
            child,
        })
    }
    /// Reads the object `oid`, a blob of at most `max` bytes.
    fn read(&mut self, oid: &str, max: u64) -> Result<Vec<u8>, CommitError> {
        self.request(oid)?;
        self.receive(oid, max)
    }

    /// Asks for the object `oid`, which a later [`receive`](Self::receive) reads: Git answers
    /// the requests in their order.
    fn request(&mut self, oid: &str) -> Result<(), CommitError> {
        self.input
            .write_all(format!("{oid}\n").as_bytes())
            .map_err(object)
    }

    /// Reads the answer to the oldest request not read yet, which was for `oid`: a blob of at
    /// most `max` bytes.
    fn receive(&mut self, oid: &str, max: u64) -> Result<Vec<u8>, CommitError> {
        let mut header = Vec::new();
        self.output
            .by_ref()
            .take(MAX_HEADER_BYTES)
            .read_until(b'\n', &mut header)
            .map_err(object)?;
        if header.last() != Some(&b'\n') {
            return Err(object("invalid cat-file header"));
        }
        let header = std::str::from_utf8(&header).map_err(object)?;
        let fields = header.split_ascii_whitespace().collect::<Vec<_>>();
        if fields.len() != 3 || fields[0] != oid || fields[1] != "blob" {
            return Err(object("invalid cat-file object"));
        }
        let size = fields[2].parse::<u64>().map_err(object)?;
        if size > max {
            return Err(CommitError::TooLarge);
        }
        let mut bytes = vec![0; usize::try_from(size).map_err(object)?];
        self.output.read_exact(&mut bytes).map_err(object)?;
        let mut newline = [0];
        self.output.read_exact(&mut newline).map_err(object)?;
        if newline != *b"\n" {
            return Err(object("invalid cat-file terminator"));
        }
        Ok(bytes)
    }
}
impl Drop for CatFile {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommitId, git::Git};
    use pandra_fs::EnvVars;
    use pandra_package::{FileMode, Limits, ListedKind, Materialized};
    use pandra_test_support::{GitFixture, TempDir, git_vars};
    use std::ffi::OsStr;
    use std::os::unix::fs::symlink;

    fn fetched(f: &GitFixture) -> FetchedCommit {
        f.git(&["add", "--all"]);
        f.git(&["commit", "--quiet", "--allow-empty", "-m", "contents"]);
        let id = f.git(&["rev-parse", "HEAD"]);
        let env = EnvVars::from_vars(git_vars(&[("GIT_CONFIG_GLOBAL", OsStr::new("/dev/null"))]));
        FetchedCommit::new(
            Git::bare(&f.path().join(".git"), &env),
            CommitId::try_new(&id).unwrap(),
        )
    }

    #[test]
    fn selects_files_and_directories() {
        let tmp = TempDir::new();
        let f = GitFixture::init(tmp.path());
        f.write("README.md", b"read me");
        f.write("skills/x/SKILL.md", b"skill");
        f.write_executable("skills/x/run.sh", b"#!/bin/sh\n");
        let c = fetched(&f);
        assert_eq!(
            c.select(Some("README.md"), &Limits::default()).unwrap(),
            Materialized::File(b"read me".to_vec())
        );
        let Materialized::Dir(t) = c.select(Some("skills/x"), &Limits::default()).unwrap() else {
            panic!("directory expected")
        };
        assert_eq!(t.file("SKILL.md").unwrap().contents(), b"skill");
        assert_eq!(t.file("run.sh").unwrap().mode(), FileMode::Executable);
        let Materialized::Dir(root) = c.select(None, &Limits::default()).unwrap() else {
            panic!("root expected")
        };
        assert_eq!(root.file("skills/x/SKILL.md").unwrap().contents(), b"skill");
        for path in ["nope", "README.md/nope"] {
            assert!(
                matches!(
                    c.select(Some(path), &Limits::default()),
                    Err(CommitError::PathNotFound { .. })
                ),
                "{path}"
            );
        }
    }

    #[test]
    fn the_repository_selection_leaves_out_what_a_package_cannot_hold() {
        struct Row {
            name: &'static str,
            setup: fn(&GitFixture),
            unheld: Unheld,
        }
        for row in [
            Row {
                name: "link",
                setup: |f| symlink("AGENTS.md", f.path().join("docs/CLAUDE.md")).expect("link"),
                unheld: Unheld {
                    path: "docs/CLAUDE.md".into(),
                    kind: UnheldKind::Link,
                },
            },
            Row {
                name: "submodule",
                setup: |f| {
                    let id = f.commit_all("base");
                    std::fs::create_dir_all(f.path().join("docs/sub")).expect("directory");
                    f.git(&[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("160000,{id},docs/sub"),
                    ]);
                },
                unheld: Unheld {
                    path: "docs/sub".into(),
                    kind: UnheldKind::Submodule,
                },
            },
            Row {
                name: "lfs",
                setup: |f| {
                    f.write(
                        "docs/pointer",
                        b"version https://git-lfs.github.com/spec/v1\noid sha256:abc\n",
                    );
                },
                unheld: Unheld {
                    path: "docs/pointer".into(),
                    kind: UnheldKind::Lfs,
                },
            },
            Row {
                name: "invalid name",
                setup: |f| f.write("docs/notes.", b"n"),
                unheld: Unheld {
                    path: "docs/notes.".into(),
                    kind: UnheldKind::InvalidName,
                },
            },
        ] {
            let tmp = TempDir::new();
            let f = GitFixture::init(tmp.path());
            f.write("skills/x/SKILL.md", b"skill");
            f.write("docs/AGENTS.md", b"agents");
            (row.setup)(&f);
            let commit = fetched(&f);

            let (tree, unheld) = commit
                .select_repository(&Limits::default())
                .expect(row.name);

            assert_eq!(unheld, std::slice::from_ref(&row.unheld), "{}", row.name);
            assert!(
                tree.iter()
                    .all(|(path, _)| path.as_str() != row.unheld.path),
                "{}",
                row.name
            );
            assert_eq!(
                tree.file("skills/x/SKILL.md")
                    .map(pandra_package::File::contents),
                Some(&b"skill"[..]),
                "{}",
                row.name
            );
            assert!(tree.file("docs/AGENTS.md").is_some(), "{}", row.name);
            let strict = commit.select(None, &Limits::default()).expect_err(row.name);
            assert_eq!(
                strict.to_string(),
                row.unheld.error().to_string(),
                "{}",
                row.name
            );
        }
    }

    #[test]
    fn every_blob_is_read_when_more_are_requested_ahead_than_read() {
        let tmp = TempDir::new();
        let f = GitFixture::init(tmp.path());
        // Directories between the files, a blob two files share, a pointer left out on the way,
        // and an executable after it, past several windows of requests.
        let count = REQUESTS_AHEAD * 3 + 1;
        for i in 0..count {
            f.write(
                &format!("d{}/f{i}.md", i % 7),
                format!("file {i}").as_bytes(),
            );
        }
        f.write("d0/same-a", b"same");
        f.write("d6/same-b", b"same");
        f.write(
            "d3/pointer",
            b"version https://git-lfs.github.com/spec/v1\noid sha256:abc\n",
        );
        f.write_executable("d5/run.sh", b"#!/bin/sh\n");
        let commit = fetched(&f);

        let (tree, unheld) = commit
            .select_repository(&Limits::default())
            .expect("select");

        assert_eq!(
            unheld,
            [Unheld {
                path: "d3/pointer".into(),
                kind: UnheldKind::Lfs,
            }]
        );
        for i in 0..count {
            let path = format!("d{}/f{i}.md", i % 7);
            assert_eq!(
                tree.file(&path).map(pandra_package::File::contents),
                Some(format!("file {i}").as_bytes()),
                "{path}"
            );
        }
        for path in ["d0/same-a", "d6/same-b"] {
            assert_eq!(
                tree.file(path).map(pandra_package::File::contents),
                Some(&b"same"[..])
            );
        }
        assert_eq!(
            tree.file("d5/run.sh").map(pandra_package::File::mode),
            Some(FileMode::Executable)
        );
    }

    #[test]
    fn selections_refuse_what_the_spec_refuses() {
        struct Row {
            name: &'static str,
            setup: fn(&GitFixture),
            path: &'static str,
            limits: Limits,
            accepts: fn(Result<Materialized, CommitError>) -> bool,
        }
        for row in [
            Row {
                name: "links",
                setup: |f| {
                    symlink("a", f.path().join("skills/x/l1")).expect("link");
                    symlink("a", f.path().join("skills/x/l2")).expect("link");
                },
                path: "skills/x",
                limits: Limits::default(),
                accepts: |r| matches!(r, Err(CommitError::Links { paths }) if paths == ["l1", "l2"]),
            },
            Row {
                name: "outside",
                setup: |f| {
                    symlink("skills/x", f.path().join("link-to-dir")).expect("link");
                },
                path: "skills/x",
                limits: Limits::default(),
                accepts: |r| r.is_ok(),
            },
            Row {
                name: "selected",
                setup: |f| {
                    symlink("skills/x", f.path().join("link-to-dir")).expect("link");
                },
                path: "link-to-dir",
                limits: Limits::default(),
                accepts: |r| matches!(r, Err(CommitError::SelectedLink { target, .. }) if target == "skills/x"),
            },
            Row {
                name: "submodule",
                setup: |f| {
                    let id = f.commit_all("base");
                    std::fs::create_dir_all(f.path().join("skills/x/sub")).expect("directory");
                    f.git(&[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("160000,{id},skills/x/sub"),
                    ]);
                },
                path: "skills/x",
                limits: Limits::default(),
                accepts: |r| matches!(r, Err(CommitError::Submodule { path }) if path == "sub"),
            },
            Row {
                name: "lfs",
                setup: |f| {
                    f.write(
                        "skills/x/pointer",
                        b"version https://git-lfs.github.com/spec/v1\noid sha256:abc\n",
                    );
                },
                path: "skills/x",
                limits: Limits::default(),
                accepts: |r| matches!(r, Err(CommitError::Lfs { path }) if path == "pointer"),
            },
            Row {
                name: "entries",
                setup: |f| {
                    f.write("skills/x/b", b"");
                    f.write("skills/x/c", b"");
                },
                path: "skills/x",
                limits: Limits {
                    max_entries: 2,
                    ..Limits::default()
                },
                accepts: |r| matches!(r, Err(CommitError::TooLarge)),
            },
            Row {
                name: "bytes",
                setup: |_| {},
                path: "skills/x",
                limits: Limits {
                    max_bytes: 10,
                    ..Limits::default()
                },
                accepts: |r| matches!(r, Err(CommitError::TooLarge)),
            },
        ] {
            let tmp = TempDir::new();
            let f = GitFixture::init(tmp.path());
            f.write("skills/x/a", b"12345678901");
            (row.setup)(&f);
            let result = fetched(&f).select(Some(row.path), &row.limits);
            assert!((row.accepts)(result), "{}", row.name);
        }
    }

    #[test]
    fn lists_without_failing() {
        let tmp = TempDir::new();
        let f = GitFixture::init(tmp.path());
        f.write("skills/a\nb", b"");
        f.write("skills/a space", b"");
        f.write("pointer", b"version https://git-lfs.github.com/spec/v1\n");
        symlink("skills", f.path().join("link")).unwrap();
        let id = f.commit_all("base");
        std::fs::create_dir_all(f.path().join("sub")).unwrap();
        f.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{id},sub"),
        ]);
        let c = fetched(&f);
        let listing = c.list(None).unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|e| (e.path.as_str(), e.kind))
                .collect::<Vec<_>>(),
            [
                ("link", ListedKind::Link),
                ("pointer", ListedKind::File),
                ("skills", ListedKind::Dir),
                ("skills/a\nb", ListedKind::File),
                ("skills/a space", ListedKind::File),
                ("sub", ListedKind::Gitlink)
            ]
        );
        assert_eq!(
            c.list(Some("skills"))
                .unwrap()
                .entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            ["a\nb", "a space"]
        );
        assert!(matches!(
            c.list(Some("pointer")),
            Err(CommitError::PathNotFound { .. })
        ));
    }
}
