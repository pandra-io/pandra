//! The directories a VM run shares with its guest, checked in the preflight: a workspace or a
//! linked worktree's Git directory that is, holds, or lies in one of Pandra's own directories, and
//! a worktree's `.git` that leads elsewhere.

use std::path::{Path, PathBuf};

use pandra_git::LocalRepository;
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{Issue, IssueCode};
use pandra_state::SessionRecord;
use serde_json::json;

use super::VmPlanInput;
use crate::Context;
use crate::problems::{PinnedChange, PinnedStep, Problems, issue};
use crate::run::PlannedWorkspace;

/// What a share of a VM run is to Pandra's own directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareKind {
    Workspace,
    Git,
}

/// Refuses each directory a VM run would share read and write that is one of Pandra's own
/// directories or holds one: the workspace a user named, and the Git directory of a linked
/// worktree, which the run also shares. Returns that Git directory.
pub(super) fn check_shares(
    cx: &Context,
    input: &VmPlanInput<'_>,
    problems: &mut Problems,
) -> Option<PathBuf> {
    let (workspace, git_dir) = match input.workspace {
        Some(PlannedWorkspace::External(dir)) => match linked_git_dir(cx, dir) {
            Ok(git_dir) => (Some(dir), git_dir),
            Err(issue) => {
                problems.omit_rerun();
                problems.add(issue, []);
                (Some(dir), None)
            }
        },
        Some(PlannedWorkspace::Worktree { path, worktree }) => {
            let common_dir = PathBuf::from(&worktree.common_dir);
            // A resume shares what its record holds, which this check passed when it was made.
            if input.resumed.is_none()
                && let Err(issue) = check_worktree_source(cx, &common_dir)
            {
                problems.omit_rerun();
                problems.add(issue, []);
            }
            (Some(path), Some(common_dir))
        }
        // A generated workspace lies inside the data directory and holds none of Pandra's.
        _ => (None, None),
    };
    let resumed = input.resumed;
    if let Some(dir) = workspace {
        too_broad(cx, ShareKind::Workspace, dir, problems, resumed);
    }
    if let Some(dir) = &git_dir {
        too_broad(cx, ShareKind::Git, dir, problems, resumed);
    }
    git_dir
}

/// The most bytes read of a Git link file, a worktree's `.git` or its `gitdir` back-link, far
/// above any path's.
const GIT_LINK_BYTES: u64 = 8 << 10;

/// The common Git directory of the repository at `dir` when `dir` is a linked worktree, whose
/// Git directory lies outside its work tree; `None` when no repository holds `dir`, `dir` is in
/// its main work tree, or its `.git` file names the common directory itself, as a submodule's or
/// a `--separate-git-dir` repository's does, whose Git directory is not shared. The guest of an
/// earlier run can rewrite the workspace's `.git`, so a linked worktree counts only as
/// [`git_link`] finds it.
///
/// # Errors
///
/// The issue that refuses the share, as [`git_link`] gives it, and `io_error` when the
/// repository cannot be read.
fn linked_git_dir(cx: &Context, dir: &Path) -> Result<Option<PathBuf>, Issue> {
    let location = locate(cx, dir)?;
    let Some(location) = location else {
        return Ok(None);
    };
    if location.common_dir.starts_with(&location.work_dir) {
        return Ok(None);
    }
    Ok(
        match git_link(dir, &location.work_dir, &location.common_dir)? {
            GitLink::Worktree => Some(location.common_dir),
            GitLink::Directory | GitLink::NamesCommon => None,
        },
    )
}

/// Checks the repository a new `--worktree` run is made from, the one holding the current
/// directory, before the run creates the worktree in it and shares `common_dir`: its `.git` is
/// the common directory itself, or a linked worktree's whose back-link agrees. A `.git` file that
/// names the common directory is refused, since a guest could have planted it to name another
/// repository.
///
/// # Errors
///
/// The issue that refuses the run, as [`git_link`] gives it.
pub(super) fn check_worktree_source(cx: &Context, common_dir: &Path) -> Result<(), Issue> {
    let dir = cx.current_dir();
    let named = |what: &str| {
        git_link_issue(
            IssueCode::ValueInvalid,
            dir,
            &format!(
                "{what}, and a VM run shares the Git directory a worktree of it uses ({})",
                Escaped(common_dir.display())
            ),
        )
    };
    // The share is the planned one only while the repository it came from is still there.
    let Some(location) = locate(cx, dir)? else {
        return Err(named("no repository holds it any more"));
    };
    let planned = std::fs::canonicalize(common_dir).map_err(|error| {
        git_link_issue(
            IssueCode::IoError,
            dir,
            &format!(
                "{} cannot be resolved: {error}",
                Escaped(common_dir.display())
            ),
        )
    })?;
    if planned != location.common_dir {
        return Err(named(
            "its repository changed since the worktree was planned",
        ));
    }
    match git_link(dir, &location.work_dir, &location.common_dir)? {
        GitLink::Directory | GitLink::Worktree => Ok(()),
        GitLink::NamesCommon => Err(named(
            "its .git file names that Git directory itself, as a submodule's does",
        )),
    }
}

/// Where the repository holding `dir` is; `None` outside one.
fn locate(cx: &Context, dir: &Path) -> Result<Option<pandra_git::RepositoryLocation>, Issue> {
    LocalRepository::locate(dir, cx.env_vars()).map_err(|error| {
        git_link_issue(
            IssueCode::IoError,
            dir,
            &format!(
                "its repository cannot be read: {}",
                Untrusted(&error.to_string())
            ),
        )
    })
}

/// How a work tree's `.git` leads to the common Git directory Git found for it.
enum GitLink {
    /// `.git` is a directory, the common directory itself.
    Directory,
    /// `.git` is a file that names the common directory itself.
    NamesCommon,
    /// `.git` is a file that names `<common>/worktrees/<name>`, whose `gitdir` file names that
    /// `.git` back.
    Worktree,
}

/// How the `.git` of `work_dir` leads to `common_dir`, read with `pandra_fs::open_regular` and
/// at most [`GIT_LINK_BYTES`]; `dir` is the directory the issues name.
///
/// # Errors
///
/// `value_invalid` for a `.git` that leads elsewhere, or a worktree's link that does not lead
/// back; `io_error` for a file or path that cannot be read or resolved.
fn git_link(dir: &Path, work_dir: &Path, common_dir: &Path) -> Result<GitLink, Issue> {
    let resolve = |path: &Path| {
        std::fs::canonicalize(path).map_err(|error| {
            git_link_issue(
                IssueCode::IoError,
                dir,
                &format!("{} cannot be resolved: {error}", Escaped(path.display())),
            )
        })
    };
    let dot_git = work_dir.join(".git");
    let leads_elsewhere = |named: &Path| {
        git_link_issue(
            IssueCode::ValueInvalid,
            dir,
            &format!(
                "its .git leads to {}, which is no worktree of {} that names it back",
                Escaped(named.display()),
                Escaped(common_dir.display())
            ),
        )
    };
    if std::fs::symlink_metadata(&dot_git).is_ok_and(|metadata| metadata.is_dir()) {
        let own = resolve(&dot_git)?;
        return if own == common_dir {
            Ok(GitLink::Directory)
        } else {
            Err(leads_elsewhere(&own))
        };
    }
    let git_dir = resolve(&work_dir.join(link_target(&dot_git, "gitdir:")?))?;
    if git_dir == common_dir {
        return Ok(GitLink::NamesCommon);
    }
    if git_dir.parent() != Some(common_dir.join("worktrees").as_path()) {
        return Err(leads_elsewhere(&git_dir));
    }
    let back = resolve(&git_dir.join(link_target(&git_dir.join("gitdir"), "")?))?;
    if back == resolve(&dot_git)? {
        Ok(GitLink::Worktree)
    } else {
        Err(leads_elsewhere(&git_dir))
    }
}

/// The path a Git link file at `path` names after `prefix`, read as a regular file only and no
/// further than [`GIT_LINK_BYTES`].
///
/// # Errors
///
/// The `io_error` issue of a file that cannot be read as one.
fn link_target(path: &Path, prefix: &str) -> Result<PathBuf, Issue> {
    use std::io::Read as _;
    let refused = |cause: &str| {
        git_link_issue(
            IssueCode::IoError,
            path,
            &format!("it cannot be read as a Git link: {cause}"),
        )
    };
    let mut file = match pandra_fs::open_regular(path, pandra_fs::OpenMode::Read) {
        Ok(pandra_fs::Opened::File(file)) => file,
        Ok(pandra_fs::Opened::Missing) => return Err(refused("it does not exist")),
        Ok(pandra_fs::Opened::NotRegular) => return Err(refused("it is not a regular file")),
        Err(error) => return Err(refused(&error.to_string())),
    };
    let mut text = String::new();
    file.by_ref()
        .take(GIT_LINK_BYTES)
        .read_to_string(&mut text)
        .map_err(|error| refused(&error.to_string()))?;
    let line = text.lines().next().unwrap_or_default();
    let target = line
        .strip_prefix(prefix)
        .map(str::trim)
        .filter(|target| !target.is_empty())
        .ok_or_else(|| refused("it names no directory"))?;
    Ok(PathBuf::from(target))
}

/// The issue that refuses the Git share of the workspace `dir` for `cause`.
fn git_link_issue(code: IssueCode, dir: &Path, cause: &str) -> Issue {
    issue(
        code,
        format!(
            "the Git directory of {} cannot be shared with the VM: {cause}",
            Escaped(dir.display())
        ),
        json!({ "path": dir.to_string_lossy(), "share": "git" }),
    )
}

/// Adds one `vm_workspace_too_broad` problem for each of Pandra's directories that `dir` is or
/// holds, or, for a Git directory, lies inside, compared canonical where they exist.
fn too_broad(
    cx: &Context,
    share: ShareKind,
    dir: &Path,
    problems: &mut Problems,
    resumed: Option<&SessionRecord>,
) {
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let shared = canonical(dir);
    let dirs = cx.dirs();
    for (kind, own) in [
        ("data", dirs.data_dir()),
        ("configuration", dirs.config_dir()),
        ("cache", dirs.cache_dir()),
    ] {
        let own = canonical(own);
        // A Git directory inside Pandra's, such as an entry of its Git cache, is Pandra's state
        // too; a workspace inside the data directory is one Pandra made for a session.
        let inside = share == ShareKind::Git && shared.starts_with(&own);
        if !own.starts_with(&shared) && !inside {
            continue;
        }
        let relation = if inside { "lies inside" } else { "contains" };
        let (what, share_name) = match share {
            ShareKind::Workspace => ("the workspace", "workspace"),
            ShareKind::Git => ("the repository's Git directory", "git"),
        };
        let issue = issue(
            IssueCode::VmWorkspaceTooBroad,
            format!(
                "{what} {} {relation} Pandra's {kind} directory {}; a VM run would share it with the guest, which could read and rewrite Pandra's own state",
                Escaped(shared.display()),
                Escaped(own.display()),
            ),
            json!({
                "path": shared.to_string_lossy(),
                "share": share_name,
                "contains": own.to_string_lossy(),
                "kind": kind,
            }),
        );
        // The rerun shares the same directory.
        problems.omit_rerun();
        if share == ShareKind::Workspace && resumed.is_none() {
            problems.add_pinned(
                issue,
                vec![PinnedStep {
                    change: PinnedChange::Workspace,
                    needs_user: true,
                    description: "choose a narrower workspace".to_owned(),
                }],
            );
        } else {
            problems.add(issue, []);
        }
    }
}
