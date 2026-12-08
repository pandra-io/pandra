//! The agent a request names, loaded from a reference or the store.

use std::fs;
use std::path::Path;

use pandra_fs::Budget;
use pandra_package::{Digest, Escaped, Package, Untrusted};
use pandra_project::{SourceInput, charge_content};
use pandra_protocol::{Backend, ErrorCode, Event, Identity, Reference, command_reference};
use pandra_state::{AgentRef, HeldBy, SessionRecord, Store, StoreError, WorkspaceKind};
use serde_json::json;

use crate::agents::BuildChain;
use crate::error::{over_budget, require_utf8};
use crate::net::Net;
use crate::project::build_chained;
use crate::pull::{fetch_remote, replaced_line};
use crate::remedy::pandra_command_elsewhere;
use crate::resolve::{not_a_reference, not_installed_remote};
use crate::run::VmOptions;
use crate::run::approval::resumed_reference;
use crate::run::plan::{PreflightMode, Repeated};
use crate::store::{finish, read_package_file_bounded};
use crate::unreadable::{Reached, read_package, unreadable_error};
use crate::{
    BuiltProject, Context, LockfileMode, OpError, Remediation, ResolvedAgent, StoredAgent,
};

/// The agent a request names, as far as the preflight can look into it.
#[derive(Debug)]
pub(crate) enum Agent {
    /// A project, built, with the [local identity](Context::local_identity) of its directory;
    /// boxed, as every package is, because a package is large.
    Built(Box<BuiltProject>, Identity),
    /// A stored package, read and verified.
    Stored(StoredAgent, Box<Package>),
    /// A package file, read and verified; it runs from the store once the checks pass, approved
    /// by its digest.
    File {
        /// Its canonical path, which is UTF-8.
        path: String,
        /// The [local identity](Context::local_identity) of its path.
        identity: Identity,
        /// The package.
        package: Box<Package>,
        /// Its digest.
        digest: Digest,
    },
}

impl Agent {
    /// The package.
    pub(crate) fn package(&self) -> &Package {
        match self {
            Agent::Built(built, _) => &built.package,
            Agent::Stored(_, package) | Agent::File { package, .. } => package,
        }
    }

    /// How the agent is named in the issues: its identity in the store, or the reference
    /// `written` as it was given.
    pub(crate) fn name(&self, written: &str) -> String {
        match self {
            Agent::Stored(agent, _) => agent.identity.to_string(),
            Agent::File { path, .. } => path.clone(),
            Agent::Built(..) => written.to_owned(),
        }
    }

    /// The agent's configuration identity: a stored package's identity, and the
    /// [local identity](Context::local_identity) of a project's directory or a package file.
    pub(crate) fn config_identity(&self) -> &Identity {
        match self {
            Agent::Stored(agent, _) => &agent.identity,
            Agent::Built(_, identity) | Agent::File { identity, .. } => identity,
        }
    }

    /// What a step that changes the agent's settings names it by with `--agent`: a stored
    /// package's identity, and the canonical path of a project's directory or a package file,
    /// which maps to the identity and, in a linked worktree, still names what this run built.
    pub(crate) fn config_reference(&self) -> Result<String, OpError> {
        match self {
            Agent::Stored(agent, _) => Ok(agent.identity.to_string()),
            Agent::Built(built, _) => Ok(require_utf8(&built.project_dir)?.to_owned()),
            Agent::File { path, .. } => Ok(path.clone()),
        }
    }

    /// The package's digest.
    pub(crate) fn digest(&self) -> Digest {
        match self {
            Agent::Built(built, _) => built.artifact.digest(),
            Agent::Stored(agent, _) => *agent.package.digest(),
            Agent::File { digest, .. } => *digest,
        }
    }

    /// The reference that runs exactly this package. A project is rebuilt for every run, so it
    /// can only be named by its path, the reference `written`; a package file by its canonical
    /// path.
    pub(crate) fn pinned_reference(&self, written: &str) -> String {
        match self {
            Agent::Built(..) => written.to_owned(),
            Agent::Stored(agent, _) => agent.reference.clone(),
            Agent::File { path, .. } => path.clone(),
        }
    }

    /// The package, for a plan that keeps only it.
    pub(super) fn into_package(self) -> Box<Package> {
        match self {
            Agent::Built(built, _) => Box::new(built.package),
            Agent::Stored(_, package) | Agent::File { package, .. } => package,
        }
    }

    /// The reference that starts a new session of the agent: the project's directory, the
    /// identity the stored package was reached under, or the package file's path.
    pub(crate) fn run_reference(&self) -> String {
        match self {
            Agent::Built(built, _) => built.project_dir.to_string_lossy().into_owned(),
            Agent::Stored(agent, _) => agent.identity.to_string(),
            Agent::File { path, .. } => path.clone(),
        }
    }
}

/// The identity the configuration matches `resolved` under, as loading it would give it, known
/// before anything is built or fetched; `None` for a remote reference that names no Git or OCI
/// package.
pub(crate) fn resolved_identity(
    cx: &Context,
    resolved: &ResolvedAgent,
) -> Result<Option<Identity>, OpError> {
    Ok(match resolved {
        ResolvedAgent::Stored(agent) => Some(agent.identity.clone()),
        ResolvedAgent::Project { dir } => Some(cx.local_identity(dir)?),
        ResolvedAgent::PackageFile { path } => Some(cx.local_identity(path)?),
        ResolvedAgent::Remote { reference, .. } => match reference {
            Reference::Git(git) => Some(Identity::of_git(git)),
            Reference::Oci(oci) => Some(Identity::of_oci(oci)),
            _ => None,
        },
    })
}

/// Whether loading a remote agent installs it, as the user's own run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Install {
    /// Install it as `pull` does: a run, the TUI, a console's run, and an ACP session.
    Yes,
    /// Install nothing: a dry run, a guild member's run, a quest's run, and `sync`.
    No,
}

/// Builds a project or reads a stored package, so the checks can look into it.
/// Under [`Install::Yes`], a remote reference the store has not installed is installed as `pull`
/// installs it, from the store without the network when it holds the package, and so is a package
/// that only a pin holds; the replaced installed reference is shown as a notice. A dry run leaves
/// pulling a remote reference, the step that shows what it holds and leads to approving it, to
/// the user, and otherwise [`Install::No`] refuses one. A package file is read and verified. A
/// project's own files and its reads of sources are charged to `budget`, the operation's
/// source-reading budget. `written` is the reference as the command was given it, which the
/// error of a stored package that cannot be read names.
pub(crate) async fn load_agent(
    cx: &Context,
    lockfile: LockfileMode,
    resolved: ResolvedAgent,
    written: &str,
    mode: PreflightMode,
    install: Install,
    budget: &mut Budget,
) -> Result<Agent, OpError> {
    Ok(match resolved {
        ResolvedAgent::Project { dir } => {
            let built = Box::pin(build_chained(
                cx,
                &dir,
                lockfile,
                SourceInput::Discover,
                None,
                &BuildChain::default(),
                budget,
            ))
            .await?;
            // The project's own files, as a local base's are; its sources were charged as they
            // were read.
            let (entries, bytes) = built.local_read;
            charge_content(entries, bytes, budget).map_err(|error| {
                over_budget(
                    error,
                    &format!("the project at {}", Escaped(built.project_dir.display())),
                )
            })?;
            let identity = cx.local_identity(&built.project_dir)?;
            Agent::Built(Box::new(built), identity)
        }
        ResolvedAgent::Stored(agent)
            if install == Install::Yes && matches!(agent.held_by, HeldBy::Pin { .. }) =>
        {
            let reference = Reference::parse(&agent.reference)
                .map_err(|error| not_a_reference(cx, &agent.reference, error))?;
            Box::pin(install_remote(cx, &reference, written)).await?
        }
        ResolvedAgent::Stored(agent) => {
            let reached = Reached::Agent {
                identity: &agent.identity,
                reference: written,
            };
            let package = read_package(cx, &agent.package, reached)?;
            Agent::Stored(agent, Box::new(package))
        }
        ResolvedAgent::PackageFile { path } => {
            let text = require_utf8(&path)?.to_owned();
            let read = read_package_file_bounded(&path)?;
            Agent::File {
                identity: cx.local_identity(&path)?,
                path: text,
                digest: read.artifact.digest(),
                package: Box::new(read.package),
            }
        }
        ResolvedAgent::Remote { input, .. } if mode == PreflightMode::DryRun => {
            // The dry run adds the step that pulls it first.
            return Err(OpError::new(
                ErrorCode::AgentNotFound,
                format!(
                    "{} is not in the store; pull it first to see what it holds and approve it",
                    Untrusted(&input)
                ),
            ));
        }
        ResolvedAgent::Remote { input, .. } if install == Install::No => {
            return Err(not_installed_remote(cx, &input));
        }
        ResolvedAgent::Remote { reference, .. } => {
            Box::pin(install_remote(cx, &reference, written)).await?
        }
    })
}

/// Installs the remote `reference`, as `pull` does, and shows the installed reference it
/// replaced.
async fn install_remote(
    cx: &Context,
    reference: &Reference,
    written: &str,
) -> Result<Agent, OpError> {
    let net = Net::new(cx);
    let mut fetched = Box::pin(fetch_remote(cx, &net, reference)).await?;
    finish(fetched.pending.take());
    fetched.emit_warnings(cx);
    if let Some(replaced) = &fetched.replaced {
        cx.emit(Event::Notice(vec![replaced_line(replaced)]));
    }
    let package = fetched.take_package(cx, Reached::Fetched { reference: written })?;
    Ok(Agent::Stored(
        StoredAgent {
            identity: fetched.identity,
            reference: fetched.pinned_reference,
            package: fetched.package,
            held_by: HeldBy::Installed,
        },
        Box::new(package),
    ))
}

/// What a resumed session's steps that change its agent's settings pass to `--agent`. The
/// session records no directory its project was built from, so for a session in a directory the
/// user named, they name the directory at the place under it where the identity lies under that
/// directory's own identity, when `--agent` maps it to the session's identity: in a linked
/// worktree the session ran in, the directory its runs build. Otherwise, and when a path is not
/// UTF-8, they name the identity.
pub(super) fn resumed_config_reference(cx: &Context, record: &SessionRecord) -> String {
    let identity = &record.agent.identity;
    if let Identity::LocalPath(local) = identity
        && record.workspace.kind == WorkspaceKind::External
    {
        let workspace = Path::new(&record.workspace.path);
        if let Ok(Identity::LocalPath(base)) = cx.local_identity(workspace)
            && let Ok(below) = Path::new(local).strip_prefix(&base)
            && let Ok(dir) = fs::canonicalize(workspace.join(below))
            && cx.local_identity(&dir).is_ok_and(|its| its == *identity)
            && let Some(dir) = dir.to_str()
        {
            return dir.to_owned();
        }
    }
    identity.to_string()
}

/// Reads the package a session recorded, under the identity it was created with: the digest is
/// the reference, since no name need refer to the package any more.
///
/// # Errors
///
/// `package_missing` when the store no longer has the package, whose step starts a new session
/// on the session's `backend` with what `repeated` gives of the resume; `store_corrupt` when it
/// cannot be read, with the steps that bring the session's agent back to it, then the same step;
/// and the other errors of reading it.
pub(super) fn load_stored(
    cx: &Context,
    agent: &AgentRef,
    backend: (Backend, &VmOptions),
    repeated: Repeated,
) -> Result<Agent, OpError> {
    let digest = agent.package_digest;
    let store = cx.store()?;
    // Built only for the two errors that give it, so a record it reads never hides another error.
    // The user runs it in place of the resume, so it keeps the resume's configuration choice.
    let new_session = || -> Result<Remediation, OpError> {
        Ok(Remediation {
            command: pandra_command_elsewhere(
                cx,
                new_session_args(
                    &new_session_reference(&store, agent)?,
                    None,
                    backend,
                    repeated,
                ),
            ),
            needs_user: false,
            description: repeated.describe(
                "start a new session of the agent",
                "dry-run a new session of the agent",
            ),
        })
    };
    let Some(stored) = store.package(&digest)? else {
        return Err(OpError::new(
            ErrorCode::PackageMissing,
            format!(
                "the package {digest} of {} is no longer in the store, so the session cannot be resumed",
                Untrusted(&agent.identity.to_string())
            ),
        )
        .with_details(json!({ "package_digest": digest, "agent": agent.identity }))
        .with_remediation(new_session()?));
    };
    let package = match stored.read() {
        Ok(package) => package,
        Err(error @ StoreError::Corrupt { .. }) => {
            let reached = Reached::Resumed {
                identity: &agent.identity,
                new_session: new_session()?,
            };
            return Err(unreadable_error(cx, &stored, reached, error));
        }
        Err(error) => return Err(error.into()),
    };
    Ok(Agent::Stored(
        // A resume installs nothing, so what holds the session's package decides nothing.
        StoredAgent {
            identity: agent.identity.clone(),
            reference: resumed_reference(cx, agent)?,
            package: stored,
            held_by: HeldBy::Installed,
        },
        Box::new(package),
    ))
}

/// The reference a new session of `agent`'s identity runs: the identity, which runs a Git
/// repository's default branch or a local name, but for an OCI identity, which `run` takes only
/// with a tag, the first tag that holds the session's package, else the record's one tag, else
/// the placeholder `TAG`.
///
/// # Errors
///
/// The errors of reading the identity's reference record.
fn new_session_reference(store: &Store, agent: &AgentRef) -> Result<String, OpError> {
    let identity = &agent.identity;
    if !matches!(identity, Identity::Oci(_)) {
        return Ok(command_reference(identity));
    }
    let record = store.reference_record(identity)?;
    let held = record.as_ref().and_then(|record| {
        record
            .holders(&agent.package_digest)
            .into_iter()
            .find(|holder| !holder.is_pinned())
            .map(|holder| holder.command_text())
    });
    if let Some(reference) = held {
        return Ok(reference);
    }
    let tag = record
        .as_ref()
        .and_then(|record| record.installed.as_ref())
        .and_then(|held| held.key.strip_prefix("tag:"));
    Ok(match tag {
        Some(tag) => format!("{}:{tag}", command_reference(identity)),
        None => format!("{}:TAG", command_reference(identity)),
    })
}

/// The words of a `run` of `identity` that starts a new session in place of a resumed one, with
/// `--target` when given, on the session's backend: a VM session's new session runs in a VM too,
/// with the VM options the resume was given. It repeats what `repeated` gives of the resume.
pub(super) fn new_session_args(
    identity: &str,
    target: Option<&str>,
    (backend, vm): (Backend, &VmOptions),
    repeated: Repeated,
) -> Vec<String> {
    let mut args = vec!["run".to_owned(), identity.to_owned()];
    if let Some(target) = target {
        args.extend(["--target".to_owned(), target.to_owned()]);
    }
    if backend == Backend::Vm {
        args.extend(["--backend".to_owned(), "vm".to_owned()]);
        args.extend(vm.args());
    }
    args.extend(repeated.args().map(str::to_owned));
    args.extend(["--prompt".to_owned(), "...".to_owned()]);
    args
}
