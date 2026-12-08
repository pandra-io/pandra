//! The workspace scan: what the harness would load from the run's workspace on its own, read in
//! the preflight, so the user hears of the MCP servers it adds and of the plugins named like the
//! agent's own, and the files Pandra writes take no name it uses. The scan reads within one budget
//! and keeps what it found when the budget ends.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_config::RunSettings;
use pandra_git::{CommitId, FetchedCommit, LocalRepository};
use pandra_harness::{WorkspaceCustomizations, WorkspaceItems};
use pandra_package::{Escaped, Package, Untrusted};
use pandra_protocol::{Issue, IssueCode};
use serde_json::json;

use super::added::{Added, Project};
use super::ownership::new_session::PlannedWorkspace;
use super::{PreflightMode, WorkspaceChoice};
use crate::problems::{Problems, issue};
use crate::run::vm::env::FlagEnv;
use crate::{Context, OpError};

mod read;
mod walk;

use read::{Place, Scan};

/// Where the scan reads the workspace from.
pub(crate) enum ScanTree<'a> {
    /// The file system.
    Files,
    /// The commit a worktree will start from, for every path inside the project's root that the
    /// scan reaches from it, which the worktree will hold; other paths come from the file system.
    Commit(&'a FetchedCommit),
}

/// What a run's scan reads.
pub(crate) struct Scanned<'a> {
    /// The run's project: its directories from the root down to the workspace; `None` without
    /// one.
    pub(crate) project: Option<&'a Project>,
    /// The harness arguments, whose added directories are scanned too.
    pub(crate) harness_args: &'a [OsString],
    /// Where the project is read from.
    pub(crate) tree: ScanTree<'a>,
    /// Why the run's workspace is not scanned, although the run has one.
    pub(crate) skipped: Option<&'static str>,
    /// The run's settings, whose environment the harness gets.
    pub(crate) settings: &'a RunSettings,
    /// In a VM run, the variables `--env` passes to the guest, where the harness runs as the
    /// guest's user.
    pub(crate) guest: Option<&'a FlagEnv>,
}

/// Scans what the run's harness would load from a new run's workspace, as [`check`] does: the
/// project of `--worktree` is read from the commit the worktree starts at, and not in a dry run,
/// which starts no Git; that of a quest's or a named workspace from its files.
///
/// # Errors
///
/// The errors of finding the repository a worktree starts from.
pub(crate) fn check_run(
    cx: &Context,
    added: &mut Added,
    (choice, workspace, project): (
        &WorkspaceChoice,
        Option<&PlannedWorkspace>,
        Option<&Project>,
    ),
    (harness_args, settings, guest): (&[OsString], &RunSettings, Option<&FlagEnv>),
    package: &Package,
    (mode, problems): (PreflightMode, &mut Problems),
) -> Result<(), OpError> {
    let scans = added
        .adapter
        .is_some_and(|adapter| adapter.workspace_customizations() != WorkspaceCustomizations::NONE);
    if !scans {
        return Ok(());
    }
    let mut scanned = Scanned {
        project,
        harness_args,
        tree: ScanTree::Files,
        skipped: None,
        settings,
        guest,
    };
    if *choice != WorkspaceChoice::Worktree {
        check(cx, added, &scanned, package, problems);
        return Ok(());
    }
    let commit = match (mode, workspace) {
        (PreflightMode::DryRun, _) => None,
        (PreflightMode::Run, Some(PlannedWorkspace::Worktree { worktree, .. })) => {
            let Some(repository) = LocalRepository::discover(cx.current_dir(), cx.env_vars())?
            else {
                return Ok(());
            };
            let start = CommitId::try_new(&worktree.start_commit)
                .expect("a planned worktree starts at a commit ID");
            Some(repository.commit(&start))
        }
        // The worktree's problem is reported already.
        (PreflightMode::Run, _) => return Ok(()),
    };
    if let Some(commit) = &commit {
        scanned.tree = ScanTree::Commit(commit);
    } else {
        scanned.project = None;
        scanned.skipped = Some("a dry run does not read the commit the worktree starts from");
    }
    check(cx, added, &scanned, package, problems);
    Ok(())
}

/// Scans what the run's harness would load from the workspace on its own into `added`'s
/// workspace items, and adds a `workspace_mcp_servers` warning for each MCP configuration file, a
/// `workspace_scan_incomplete` warning when the scan could not read everything, a
/// `workspace_names_shared` warning naming every plugin named like one of the agent's, which the
/// items leave out so that the harness loads it, and a `workspace_name_taken` problem for each
/// rule and hook that takes Pandra's own prefix and each plugin named like Pandra's. A harness
/// that loads nothing gives no items and reads nothing.
pub(crate) fn check(
    cx: &Context,
    added: &mut Added,
    scanned: &Scanned<'_>,
    package: &Package,
    problems: &mut Problems,
) {
    let Some(adapter) = added.adapter else {
        return;
    };
    let custom = adapter.workspace_customizations();
    if custom == WorkspaceCustomizations::NONE {
        return;
    }
    let harness = adapter.rules().kind.as_str();
    let commit = match scanned.tree {
        ScanTree::Files => None,
        ScanTree::Commit(commit) => Some(commit),
    };
    let top = scanned.project.map(|project| project.root().to_path_buf());
    let own_plugins = (package.manifest().namespaces.keys())
        .map(|name| custom.plugin_of(name.as_str()).to_owned())
        .collect();
    let mut scan = Scan {
        custom,
        commit,
        top: top.clone(),
        own_plugins,
        entries: 0,
        json_files: 0,
        bytes: 0,
        names: 0,
        stopped: false,
        environment: &scanned.settings.environment,
        removals: &scanned.settings.removals,
        guest: scanned.guest,
        incomplete: scanned.skipped.map(str::to_owned),
        items: WorkspaceItems::NONE,
        taken: Vec::new(),
        shared: Vec::new(),
    };
    scan_dirs(&mut scan, cx, scanned);
    let shown = |path: &Path| {
        top.as_deref()
            .and_then(|top| path.strip_prefix(top).ok())
            .filter(|relative| !relative.as_os_str().is_empty())
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    };
    for file in &scan.items.mcp_files {
        if file.servers.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        added.warnings.push(mcp_servers(
            harness,
            &shown(&file.path),
            file.servers.as_deref(),
        ));
    }
    if let Some(reason) = &scan.incomplete {
        scan.items.complete = false;
        added.warnings.push(issue(
            IssueCode::WorkspaceScanIncomplete,
            format!("the harness may load more from the workspace than Pandra found: {reason}"),
            json!({ "reason": reason }),
        ));
    }
    if !scan.shared.is_empty() {
        // In the order of their files, not the order the file system lists them in.
        scan.shared.sort();
        added
            .warnings
            .push(names_shared(harness, &scan.shared, shown));
    }
    for (path, name) in &scan.taken {
        let file = shown(path);
        problems.add(
            issue(
                IssueCode::WorkspaceNameTaken,
                format!(
                    "{} takes the name {}, which Pandra gives a file of its own in this run",
                    Escaped(&file),
                    Untrusted(name)
                ),
                json!({ "file": file, "name": name }),
            ),
            Vec::new(),
        );
    }
    added.workspace = scan.items;
}

/// Scans the project's directories, its personal folder, and the directories the harness's
/// arguments add.
fn scan_dirs(scan: &mut Scan<'_>, cx: &Context, scanned: &Scanned<'_>) {
    if let Some(project) = scanned.project {
        for dir in project.dirs() {
            let place = scan.top_place().join_below(dir);
            scan.scan_dir(&place, &place);
        }
        scan.personal(cx);
    }
    let workspace = scanned
        .project
        .and_then(|project| project.dirs().last())
        .map(|dir| scan.top_place().join_below(dir));
    for dir in added_dirs(scan.custom.add_dir_options, scanned.harness_args) {
        let place = match (&workspace, dir.is_absolute()) {
            (_, true) => Some(Place::named(dir)),
            (Some(workspace), false) => scan.relative(workspace, &dir),
            (None, false) => {
                scan.incomplete(format!(
                    "the directory {} is relative to a workspace that does not exist yet",
                    Escaped(dir.display())
                ));
                None
            }
        };
        if let Some(place) = place {
            scan.scan_dir(&place, &place);
        }
    }
}

/// The warning of `harness` loading the workspace's plugins `items` named like the agent's own, in
/// their place, each file as `shown` gives it, with a line for each below the message.
fn names_shared(
    harness: &str,
    items: &[(PathBuf, String)],
    shown: impl Fn(&Path) -> String,
) -> Issue {
    let (listed, identity): (Vec<_>, Vec<_>) = items
        .iter()
        .map(|(path, name)| {
            let file = shown(path);
            let line = format!("Plugin: {} ({})", Escaped(&file), Untrusted(name));
            (json!({ "file": file, "name": name }), line)
        })
        .unzip();
    issue(
        IssueCode::WorkspaceNamesShared,
        format!(
            "{harness} will load the workspace's plugins named like the agent's own in place of the agent's, which Pandra cannot keep out"
        ),
        json!({ "items": listed, "identity": identity }),
    )
}

/// The warning of `harness` starting the servers of the MCP configuration file at `file`, naming
/// `servers`, or `None` when it could not be read, as a line below the message.
fn mcp_servers(harness: &str, file: &str, servers: Option<&[String]>) -> Issue {
    let listed = match servers {
        Some(servers) => {
            let names: Vec<String> = servers
                .iter()
                .map(|name| Untrusted(name).to_string())
                .collect();
            format!("servers: {}", names.join(", "))
        }
        None => "Pandra could not list its servers".to_owned(),
    };
    issue(
        IssueCode::WorkspaceMcpServers,
        format!("{harness} will start the workspace's MCP servers, which Pandra cannot keep out"),
        json!({
            "file": file,
            "servers": servers,
            "identity": [format!("File: {} ({listed})", Escaped(file))],
        }),
    )
}

/// The directories `args` add through one of `options`, as `OPTION DIR` or `OPTION=DIR`.
fn added_dirs(options: &[&str], args: &[OsString]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else { continue };
        for option in options {
            if arg == *option {
                dirs.extend(args.next().map(PathBuf::from));
            } else if let Some(dir) = arg
                .strip_prefix(option)
                .and_then(|rest| rest.strip_prefix('='))
            {
                dirs.push(PathBuf::from(dir));
            }
        }
    }
    dirs
}
