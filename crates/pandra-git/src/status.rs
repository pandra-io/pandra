//! What `git status` showed of a work tree, and whether paths in it differ from `HEAD`.

use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization as _;

use crate::changes::Tracked;
use crate::git::entries;
use crate::local::{CommitId, PathState, RemoteCandidate};

/// What one `git status` run showed of a work tree: the commit `HEAD` pointed to, the remotes that
/// may name the published source, and the paths that differed from the commit.
#[derive(Debug, Clone)]
pub struct WorkTreeStatus {
    pub(crate) work_dir: PathBuf,
    pub(crate) head: Option<CommitId>,
    pub(crate) remotes: Vec<RemoteCandidate>,
    /// The paths `git status` listed, relative to the work tree, without the slash after a
    /// directory, with the state each stands for, and each path whose change the status does not
    /// show: an entry the index hides as its mark, unless the status lists a change of it, and a
    /// submodule with a change as [`PathState::Modified`];
    /// only the empty path, which stands for the whole work tree, when
    /// the listing passed its budget.
    pub(crate) changes: BTreeMap<Vec<u8>, PathState>,
    /// The paths the index holds, empty when the listing passed its budget.
    pub(crate) tracked: Tracked,
}

/// The changes of a work tree whose listing passed its budget: every path is modified.
pub(crate) fn every_path_changed() -> BTreeMap<Vec<u8>, PathState> {
    BTreeMap::from([(Vec::new(), PathState::Modified)])
}

impl WorkTreeStatus {
    /// The commit `HEAD` points to, or `None` before the first commit.
    pub fn head(&self) -> Option<&CommitId> {
        self.head.as_ref()
    }

    /// The remotes that may name the project's published source, each with a fetch URL: the
    /// current branch's `branch.<name>.remote`, then `origin`, then `upstream`, each once.
    ///
    /// Remotes without a URL, and names or URLs that are not UTF-8, are left out.
    pub fn remotes(&self) -> &[RemoteCandidate] {
        &self.remotes
    }

    /// Whether each of `paths`, absolute paths of files, differs from the commit `HEAD` points
    /// to, in the same order.
    ///
    /// A path is [`PathState::Modified`] when `git status` lists a change of it or of the index
    /// at it, when it is in a submodule whose commit differs, that has a change, that the check
    /// could not read, or whose own entry the work tree's index marks, and, whatever it is, when
    /// the work tree's own listing passed its budget; otherwise [`PathState::AssumeUnchanged`]
    /// when the work tree's index marks it assume-unchanged, and [`PathState::SkipWorktree`] when
    /// it marks it skip-worktree while it is in the work tree;
    /// [`PathState::Untracked`] when it is untracked or ignored, in an untracked or
    /// ignored directory, or neither it nor a directory above it is a path the index holds,
    /// spelled exactly so or in NFC; and [`PathState::Outside`] when it does not start with
    /// [`LocalRepository::work_dir`](crate::LocalRepository::work_dir), spelled as that returns
    /// it, or climbs out of it with `..`. A path that is not ASCII is looked up as given, then
    /// in NFC, as Git lists it with `core.precomposeunicode`.
    pub fn path_states(&self, paths: &[PathBuf]) -> Vec<PathState> {
        paths
            .iter()
            .map(|path| {
                let Some(relative) = relative_path(&self.work_dir, path) else {
                    return PathState::Outside;
                };
                // With `core.precomposeunicode`, as on macOS, Git lists names in NFC while the
                // file system can spell them in NFD, so a name that is not ASCII is also asked in
                // NFC, after its own spelling.
                let nfc = relative
                    .to_str()
                    .filter(|text| !text.is_ascii())
                    .map(|text| text.nfc().collect::<String>());
                let spellings: Vec<&Path> =
                    [Some(relative.as_path()), nfc.as_deref().map(Path::new)]
                        .into_iter()
                        .flatten()
                        .collect();
                // Each spelling is resolved whole before the next, so a name the index holds as
                // spelled never reads as the other spelling's entry. A path Git compares in
                // another case, or by any other name than the index's, is not one it holds.
                spellings
                    .iter()
                    .find_map(|spelling| {
                        ancestors(spelling)
                            .find_map(|entry| {
                                self.changes.get(entry).map(|state| match state {
                                    // A mark of a submodule's entry is not one of a file inside
                                    // it, which clearing the file's mark would not clear.
                                    PathState::AssumeUnchanged | PathState::SkipWorktree
                                        if entry != spelling.as_os_str().as_bytes() =>
                                    {
                                        PathState::Modified
                                    }
                                    state => *state,
                                })
                            })
                            .or_else(|| {
                                ancestors(spelling)
                                    .any(|entry| self.tracked.contains(entry))
                                    .then_some(PathState::Clean)
                            })
                    })
                    .unwrap_or(PathState::Untracked)
            })
            .collect()
    }
}

/// The bytes of `path` and of each directory above it, the empty path last.
fn ancestors(path: &Path) -> impl Iterator<Item = &[u8]> {
    path.ancestors().map(|entry| entry.as_os_str().as_bytes())
}

/// What `git status --porcelain=v2 -z --branch` prints: the `branch.oid` and `branch.head`
/// headers, and the paths it lists, without the slash after a directory, with the state each
/// stands for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct StatusListing<'a> {
    pub(crate) oid: Option<&'a [u8]>,
    pub(crate) branch: Option<&'a [u8]>,
    pub(crate) changes: BTreeMap<&'a [u8], PathState>,
}

impl<'a> StatusListing<'a> {
    pub(crate) fn parse(output: &'a [u8]) -> Self {
        let mut listing = Self::default();
        let mut listed = entries(output);
        while let Some(entry) = listed.next() {
            // The fields before the path: eight for a change, nine for a rename or a copy, whose
            // source is the next entry, ten for a path in conflict, and one for an untracked or
            // an ignored path.
            let (fields, state) = match entry.first() {
                Some(b'#') => {
                    if let Some(oid) = entry.strip_prefix(b"# branch.oid ") {
                        listing.oid = Some(oid);
                    } else if let Some(branch) = entry.strip_prefix(b"# branch.head ") {
                        listing.branch = Some(branch);
                    }
                    continue;
                }
                Some(b'1') => (8, PathState::Modified),
                Some(b'2') => (9, PathState::Modified),
                Some(b'u') => (10, PathState::Modified),
                Some(b'?' | b'!') => (1, PathState::Untracked),
                _ => continue,
            };
            // A path can hold spaces: it is everything after the fields.
            let Some(path) = entry.splitn(fields + 1, |byte| *byte == b' ').nth(fields) else {
                continue;
            };
            listing.changes.insert(path.trim_suffix(b"/"), state);
            if entry.first() == Some(&b'2')
                && let Some(source) = listed.next()
            {
                listing.changes.insert(source, PathState::Modified);
            }
        }
        listing
    }
}

/// `path` relative to `work_dir` with single separators and no `.`, or `None` when it is not
/// below it.
fn relative_path(work_dir: &Path, path: &Path) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for component in path.strip_prefix(work_dir).ok()?.components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => {}
            // `..` may lead out of the work tree again.
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    // An empty path names the work tree itself.
    (!relative.as_os_str().is_empty()).then_some(relative)
}

#[cfg(test)]
mod tests {
    use super::{PathState, StatusListing};

    #[test]
    fn status_listing_reads_every_kind_of_entry() {
        let output = [
            "# branch.oid (initial)",
            "# branch.head feat/a b",
            "# branch.upstream origin/main",
            "# branch.ab +? -?",
            "1 .M N... 100644 100644 100644 aa aa changed file.md",
            "2 R. N... 100644 100644 100644 bb bb R100 new name.md",
            "old name.md",
            "u UU N... 100644 100644 100644 100644 cc dd ee conflict.md",
            "1 .M SC.. 160000 160000 160000 ff ff sub",
            "? untracked/",
            "! ignored.tmp",
            "x an entry git does not print",
        ]
        .map(|entry| format!("{entry}\0"))
        .concat();
        let listing = StatusListing::parse(output.as_bytes());
        assert_eq!(listing.oid, Some(&b"(initial)"[..]));
        assert_eq!(listing.branch, Some(&b"feat/a b"[..]));
        let changes: Vec<(&str, PathState)> = listing
            .changes
            .iter()
            .map(|(path, state)| (std::str::from_utf8(path).expect("UTF-8"), *state))
            .collect();
        assert_eq!(
            changes,
            [
                ("changed file.md", PathState::Modified),
                ("conflict.md", PathState::Modified),
                ("ignored.tmp", PathState::Untracked),
                ("new name.md", PathState::Modified),
                ("old name.md", PathState::Modified),
                ("sub", PathState::Modified),
                ("untracked", PathState::Untracked),
            ]
        );
    }
}
