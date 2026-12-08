//! Obtaining the package of the agent a definition builds on, its base, and of that base's own
//! base in turn.

mod report;

use std::path::{Path, PathBuf};

use pandra_fs::Budget;
use pandra_package::{AgentName, Digest, Escaped, Package, Untrusted};
use pandra_project::{
    BuildError, ComponentRef, DEFINITION_FILE, ExternalContent, GUILD_LOCKFILE, GitRef, LOCKFILE,
    Location, Project, Source, SourceInput, charge_content, charge_tree, resolve_local_dir,
};
use pandra_protocol::{
    CommandLine, ErrorCode, Event, GitReference, GitUrl, IssueCode, OciReference,
};
use pandra_state::{FetchHolder, RemoteRef};

use crate::error::over_budget;
use crate::error::require_utf8;
use crate::net::Net;
use crate::project::{LockfileMode, build_chained, step_in};
use crate::pull::{
    DeferredRecord, Fetched, LockedAgentPin, Recording, digest_mismatch, pull_git, pull_oci,
};
use crate::sources::{upgrade_remedy, want_ref};
use crate::store::finish;
use crate::unreadable::Reached;
use crate::{Context, OpError, Remediation};

pub(crate) use report::{
    base_changes, base_document, base_report_of, base_update, inherited, lock_base, reported_base,
};

/// The most bases a chain may have below the project a command runs on.
const MAX_BASES: usize = 4;

/// The directories of the projects being built, outermost first.
#[derive(Debug, Clone, Default)]
pub(crate) struct BuildChain(Vec<PathBuf>);

impl BuildChain {
    /// The chain with `dir`, a canonical project directory, added.
    ///
    /// # Errors
    ///
    /// `base_cycle` when `dir` is already in the chain.
    pub(crate) fn entering(&self, dir: &Path) -> Result<Self, OpError> {
        if self.0.iter().any(|known| known == dir) {
            let chain = self
                .0
                .iter()
                .map(PathBuf::as_path)
                .chain([dir])
                .map(|dir| Escaped(dir.display()).to_string())
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(OpError::new(
                ErrorCode::BaseCycle,
                format!("the chain of bases comes back to a project it started from: {chain}"),
            ));
        }
        let mut chain = self.clone();
        chain.0.push(dir.to_owned());
        Ok(chain)
    }

    /// Refuses a base the last project of the chain declares at `source` when it would be one
    /// base too many, so a fetched repository cannot make a chain as deep as its entries allow.
    ///
    /// # Errors
    ///
    /// `base_chain_too_deep` when the chain already has [`MAX_BASES`] bases.
    fn check_depth(&self, source: &Source) -> Result<(), OpError> {
        // The first directory is the project the command runs on; the others are bases.
        if self.0.len() <= MAX_BASES {
            return Ok(());
        }
        let chain = self
            .0
            .iter()
            .map(|dir| Escaped(dir.display()).to_string())
            .chain([Untrusted(&source.shown()).to_string()])
            .collect::<Vec<_>>()
            .join(" -> ");
        Err(OpError::new(
            ErrorCode::BaseChainTooDeep,
            format!("the chain of bases is deeper than {MAX_BASES}: {chain}"),
        ))
    }
}

/// Which package of an agent to obtain. A local project is always built as it is on disk.
#[derive(Debug, Clone, Copy)]
pub(crate) enum AgentPin<'a> {
    /// Resolve the source's tag, branch, or default branch now.
    Latest,
    /// Build a Git project at this commit, which a ref was just resolved to.
    Commit(&'a str),
    /// What the lockfile records: the commit of a Git project, and the package's digest.
    Locked {
        /// The commit of a Git project.
        revision: Option<&'a str>,
        /// The package's digest.
        digest: &'a Digest,
    },
}

/// An agent's package with what pins it.
#[derive(Debug)]
pub(crate) struct ObtainedAgent {
    /// The package.
    pub(crate) package: Package,
    /// The package's digest.
    pub(crate) digest: Digest,
    /// The commit a Git project was built from.
    pub(crate) revision: Option<String>,
    /// The files a local project was built from; empty for a fetched agent.
    pub(crate) local_files: Vec<PathBuf>,
    /// The record of a fetch, which the store holds only once the caller writes it: a refused
    /// update of the base leaves the store as it was.
    pub(crate) record: Option<DeferredRecord>,
}

/// Obtains the package of the base at `source`, which `project`'s `[base]` at `location` declares
/// (or will, for `add --base`), and charges what it reads to `budget`, the operation's one
/// source-reading budget, once: a package read whole, a checkout, or a local base's own files. A local base of a project that is confined is built confined to the
/// same boundary.
///
/// # Errors
///
/// `base_cycle`; `digest_mismatch` when a locked agent's package has another digest; the
/// errors of `pull_git` and `fetch_remote`; the errors of building a local project, naming its
/// directory; and `package_too_large` when what it reads exceeds what `budget` has left.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a part of the request"
)]
pub(crate) async fn obtain_agent(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    source: &Source,
    location: Location,
    pin: AgentPin<'_>,
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<ObtainedAgent, OpError> {
    chain.check_depth(source)?;
    let obtained = match source {
        // A base built here charges its own files and the sources it reads.
        Source::Local { path } => obtain_local(cx, project, path, location, chain, budget).await?,
        Source::Git { .. } | Source::Oci { .. } => {
            let (fetched, package) = fetch_agent(
                cx,
                net,
                source,
                pin,
                chain,
                budget,
                FetchFor::Base(project.dir()),
            )
            .await?;
            fetched.emit_warnings(cx);
            ObtainedAgent {
                package,
                digest: fetched.digest,
                revision: fetched.commit,
                local_files: Vec::new(),
                record: fetched.deferred,
            }
        }
        Source::Https { .. } => unreachable!("[base] takes no url"),
    };
    Ok(obtained)
}

/// Fetches the package of the remote agent at `source`, a Git or OCI source, as `pin` says, into
/// the store or from it, and charges what it reads to `budget`, the operation's one
/// source-reading budget, once: a checkout as the pull reads it, and a package read whole here.
/// `fetch_for` names the agent in a budget error, and for a base gives a Git pull's error the
/// step that pins the base again. A base's fetch is recorded only once the caller accepts it,
/// with the returned `deferred`, since its update can still be refused; a member's is recorded
/// at once, as `pull` records it. The fetch's warnings are the caller's to show.
///
/// # Errors
///
/// `digest_mismatch` when a locked agent's package has another digest; the errors of `pull_git`
/// and `pull_oci`; and `package_too_large` when what it reads exceeds what `budget` has left.
///
/// # Panics
///
/// For a local source or a download, which are not agents a pull fetches.
pub(crate) async fn fetch_agent(
    cx: &Context,
    net: &Net<'_>,
    source: &Source,
    pin: AgentPin<'_>,
    chain: &BuildChain,
    budget: &mut Budget,
    fetch_for: FetchFor<'_>,
) -> Result<(Fetched, Package), OpError> {
    let (lockfile, recording, holder) = fetch_for.recording()?;
    // A base is named by its source as the definition writes it.
    let shown = matches!(fetch_for, FetchFor::Base(_)).then(|| source.shown());
    let subject = || match fetch_for {
        FetchFor::Base(_) => format!("the base {}", Untrusted(&source.shown())),
        FetchFor::Member { name, .. } => format!("the member {name}"),
    };
    let (mut fetched, charged) = match source {
        Source::Git { url, path, git_ref } => {
            let reference = git_reference(url, path.as_deref(), git_ref.as_ref(), pin);
            let declared = git_ref
                .as_ref()
                .map(|git_ref| want_ref(Some(git_ref)))
                .transpose()?;
            let locked = match pin {
                AgentPin::Locked { digest, .. } => Some(LockedAgentPin {
                    digest,
                    declared: declared.as_ref(),
                    lockfile,
                }),
                AgentPin::Latest | AgentPin::Commit(_) => None,
            };
            let recorded = recorded_key(git_ref.as_ref(), &reference);
            // `pull_git` refuses a package of another digest than the locked one before it
            // writes anything for it.
            let fetched = Box::pin(pull_git(
                cx,
                net,
                &reference,
                locked,
                recorded,
                shown.as_deref(),
                chain,
                budget,
                recording,
                &holder,
                |package, budget| {
                    charge_tree(package.tree(), budget)
                        .map_err(|error| over_budget(error, &subject()))
                },
            ))
            .await
            .map_err(|error| match fetch_for {
                FetchFor::Base(dir) => git_base_error(cx, dir, error, source),
                FetchFor::Member { .. } => error,
            })?;
            // The pull charged a checkout it built, and admitted a package the store held.
            (fetched, true)
        }
        Source::Oci { reference, .. } => {
            let reference = oci_reference(reference, pin);
            let mut charged = false;
            // Charged before the pull keeps a package it reads, so a refused one leaves
            // nothing; a package the store holds is charged below.
            let admit = |package: &Package| {
                charged = true;
                charge_tree(package.tree(), budget).map_err(|error| over_budget(error, &subject()))
            };
            let fetched = Box::pin(pull_oci(
                cx,
                net,
                &reference,
                shown.as_deref(),
                recording,
                &holder,
                admit,
            ))
            .await?;
            // The pull fetches by the locked digest; checked here too, as for a Git agent.
            if let AgentPin::Locked { digest, .. } = pin
                && fetched.digest != *digest
            {
                return Err(digest_mismatch(
                    &source.shown(),
                    &fetched.digest,
                    digest,
                    lockfile,
                ));
            }
            (fetched, charged)
        }
        Source::Local { .. } | Source::Https { .. } => {
            unreachable!("only a Git or OCI agent is fetched")
        }
    };
    finish(fetched.pending.take());
    let written = source.shown();
    let reached = Reached::Fetched {
        reference: &written,
    };
    let package = fetched.take_package(cx, reached)?;
    if !charged {
        charge_tree(package.tree(), budget).map_err(|error| over_budget(error, &subject()))?;
    }
    Ok((fetched, package))
}

/// What [`fetch_agent`] fetches an agent for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FetchFor<'a> {
    /// The base of the project in this directory, pinned by its `pandra.lock`.
    Base(&'a Path),
    /// A member of a guild, pinned by the guild's lockfile.
    Member {
        /// The member's name.
        name: &'a AgentName,
        /// The canonical path of the guild's lockfile, as [`canonical_lockfile`] gives it.
        lockfile: &'a Path,
    },
}

impl FetchFor<'_> {
    /// The name of the lockfile that pins the agent, when its fetch is recorded, and the pin.
    fn recording(self) -> Result<(&'static str, Recording, FetchHolder), OpError> {
        Ok(match self {
            Self::Base(dir) => (
                LOCKFILE,
                Recording::OnAccept,
                FetchHolder::Pin {
                    lockfile: canonical_lockfile(dir, LOCKFILE)?,
                },
            ),
            Self::Member { lockfile, .. } => (
                GUILD_LOCKFILE,
                Recording::Now,
                FetchHolder::Pin {
                    lockfile: lockfile.to_path_buf(),
                },
            ),
        })
    }
}

/// The canonical path of the lockfile `file` in the directory `dir`: the canonical directory
/// joined with the file name, since the file may not exist yet when its first pin is recorded.
///
/// # Errors
///
/// `io_error` when the directory cannot be canonicalized, and `path_invalid` when its canonical
/// path is not UTF-8, which a record cannot hold.
pub(crate) fn canonical_lockfile(dir: &Path, file: &str) -> Result<PathBuf, OpError> {
    let canonical = std::fs::canonicalize(dir).map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot read {}: {error}", Escaped(dir.display())),
        )
    })?;
    Ok(PathBuf::from(require_utf8(&canonical)?).join(file))
}

/// The Git reference a Git agent is fetched at, with the ref [`pinned_ref`] gives.
fn git_reference(
    url: &GitUrl,
    path: Option<&str>,
    git_ref: Option<&GitRef>,
    pin: AgentPin<'_>,
) -> GitReference {
    GitReference {
        repository: url.clone(),
        subdir: path.map(str::to_owned),
        git_ref: pinned_ref(git_ref, pin),
    }
}

/// The OCI reference an OCI agent is fetched at: by the locked digest when `pin` has one.
fn oci_reference(reference: &OciReference, pin: AgentPin<'_>) -> OciReference {
    match pin {
        AgentPin::Locked { digest, .. } => OciReference {
            digest: Some(*digest),
            ..reference.clone()
        },
        AgentPin::Latest | AgentPin::Commit(_) => reference.clone(),
    }
}

/// The key a fetch of the Git agent `reference` is recorded under, when it is not the one the
/// fetch is spelled by: the declared tag or branch, or the default branch, as the lockfile names
/// it, also when the fetch is by the locked commit, so a pin's row shows the reference its
/// lockfile names. A name that reads back as a commit is recorded in the spelling that keeps it
/// a tag or a branch (`refs/tags/NAME`), as a fetch that resolves it records it.
fn recorded_key(git_ref: Option<&GitRef>, reference: &GitReference) -> Option<RemoteRef> {
    let named = |name: Option<String>| {
        RemoteRef::of_git(&GitReference {
            git_ref: name,
            ..reference.clone()
        })
    };
    match git_ref {
        Some(GitRef::Tag(name) | GitRef::Branch(name)) => {
            let key = named(Some(name.clone()));
            Some(if key.is_pinned() {
                named(pinned_ref(git_ref, AgentPin::Latest))
            } else {
                key
            })
        }
        None => Some(RemoteRef::DefaultBranch),
        Some(GitRef::Rev(_)) => None,
    }
}

/// The ref a Git base is fetched at: the declared ref, spelled so that the pull takes it as
/// declared, or the commit `pin` names.
fn pinned_ref(git_ref: Option<&GitRef>, pin: AgentPin<'_>) -> Option<String> {
    match pin {
        AgentPin::Latest => git_ref.map(|git_ref| match git_ref {
            // Spelled so that the pull takes it as declared and never finds it ambiguous.
            GitRef::Tag(tag) => format!("refs/tags/{tag}"),
            GitRef::Branch(branch) => format!("refs/heads/{branch}"),
            GitRef::Rev(commit) => commit.clone(),
        }),
        AgentPin::Commit(revision)
        | AgentPin::Locked {
            revision: Some(revision),
            ..
        } => Some(revision.to_owned()),
        // The lockfile reader refuses a Git `[base]` without its commit.
        AgentPin::Locked { revision: None, .. } => {
            unreachable!("a locked Git base has its commit")
        }
    }
}

/// `error` of charging the base at `source` to the operation's budget.
fn base_over_budget(error: BuildError, source: &Source) -> OpError {
    over_budget(error, &format!("the base {}", Untrusted(&source.shown())))
}

/// `error` of a Git base of the project in `dir`, with the step that pins the base again where
/// that fixes it.
fn git_base_error(cx: &Context, dir: &Path, error: OpError, source: &Source) -> OpError {
    // A mismatch of a base deeper in the chain is for that base's author, who pins it.
    let own_mismatch = error.code() == ErrorCode::DigestMismatch && !error.is_of_agent();
    let message = error.message().to_owned();
    // After `agent_error`, which drops the steps of the base's own build.
    let error = agent_error(error, message);
    if own_mismatch {
        // The locked commit builds another package now, such as after a change of the package
        // format: the base is pinned again.
        return error.with_remediation(Remediation {
            command: CommandLine::new(["pandra", "lock", "--upgrade", "--base"]),
            needs_user: true,
            description: step_in(cx, dir, "pin the base again to what its ref names now"),
        });
    }
    // A pinned commit that is gone is pinned again from this project.
    upgrade_remedy(cx, dir, error, &ComponentRef::Base, source)
}

/// Builds the local base at `path` of `project` from its own lockfile, as part of `chain`, its
/// reads charged to `budget`, the operation's.
async fn obtain_local(
    cx: &Context,
    project: &Project,
    path: &str,
    location: Location,
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<ObtainedAgent, OpError> {
    let dir = resolve_local_dir(project, path, "[base]", location)?;
    // A local base of a fetched project is as confined as that project is, and nothing looks for
    // a Git repository around it.
    let confinement = project.confinement();
    let source = match confinement {
        Some(_) => SourceInput::Given(None),
        None => SourceInput::Discover,
    };
    let built = Box::pin(build_chained(
        cx,
        &dir,
        LockfileMode::Frozen,
        source,
        confinement,
        chain,
        budget,
    ))
    .await
    .map_err(|error| {
        // A cycle's and a too deep chain's messages list the chain already.
        if matches!(
            error.code(),
            ErrorCode::BaseCycle | ErrorCode::BaseChainTooDeep
        ) {
            return error.of_agent();
        }
        let lockfile_error = matches!(
            error.code(),
            ErrorCode::LockfileMissing | ErrorCode::LockfileStale
        );
        if lockfile_error && !error.is_of_agent() {
            let message = stale_base_lockfile(&error, &dir, location);
            let error = agent_error(error, message);
            // A base inside a fetched repository is its author's to lock.
            return match confinement {
                Some(_) => error,
                None => error.with_remediation(lock_in(&dir)),
            };
        }
        let message = format!(
            "the agent at {}, which `[base]` names: {}",
            Escaped(dir.display()),
            error.message()
        );
        // A deeper `path` base's lockfile error keeps the step that locks that base, and a base
        // on disk keeps the steps that repair its sources, each of which says where it runs. A
        // base inside a fetched repository is its author's to repair.
        if lockfile_error || confinement.is_none() {
            return error.without_renames().with_message(message).of_agent();
        }
        agent_error(error, message)
    })?;
    // What the base's own build warned about, which no document of this project carries (Report
    // every item), as `pull_git` emits the warnings of a commit's build.
    for warning in &built.warnings {
        cx.emit(Event::Warning(warning.clone()));
    }
    // The base's own files; what it takes from its sources was charged as it was read. A base
    // inside a fetched repository was charged with the repository's checkout.
    if confinement.is_none() {
        let (entries, bytes) = built.local_read;
        charge_content(entries, bytes, budget).map_err(|error| {
            base_over_budget(
                error,
                &Source::Local {
                    path: path.to_owned(),
                },
            )
        })?;
    }
    Ok(ObtainedAgent {
        digest: built.artifact.digest(),
        package: built.package,
        revision: None,
        local_files: built.packaged,
        record: None,
    })
}

/// The message of `error`, the base at `dir`'s own build refusing its missing or stale lockfile:
/// which file is missing or out of date, and the `[base]` at `location` that names the base.
fn stale_base_lockfile(error: &OpError, dir: &Path, location: Location) -> String {
    let what = if error.code() == ErrorCode::LockfileMissing {
        format!("is missing, and the base's {DEFINITION_FILE} has sources it pins")
    } else {
        let differences = error
            .to_error_object()
            .issues
            .iter()
            .filter(|issue| issue.code != IssueCode::LockfileVersionOlder)
            .count();
        match differences {
            // Not a difference of the two files, such as a registry entry that is not at hand or
            // a lockfile an older Pandra wrote.
            0 => format!(
                "is out of date with the base's {DEFINITION_FILE}: {}",
                error.message()
            ),
            1 => format!("is out of date with the base's {DEFINITION_FILE} (1 difference)"),
            n => format!("is out of date with the base's {DEFINITION_FILE} ({n} differences)"),
        }
    };
    format!(
        "{DEFINITION_FILE}:{}: `[base]` names the agent at {}, whose own lockfile {} {what}",
        location.line,
        Escaped(dir.display()),
        Escaped(dir.join(LOCKFILE).display()),
    )
}

/// The step that brings the lockfile of the `path` base at `dir`, an absolute directory, up to
/// date: `pandra lock` run there, since the base is another project than the one the command ran
/// in.
fn lock_in(dir: &Path) -> Remediation {
    Remediation {
        command: CommandLine::new(["pandra", "lock"]),
        needs_user: false,
        description: format!(
            "update the base's lockfile, run in {}",
            Escaped(dir.display())
        ),
    }
}

/// Whether a fetch of a project's sources also builds a base given by `path`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalAgents {
    /// Build it, for the build that follows.
    Build,
    /// Leave it, as `sync --no-install-project` leaves the project's other local files.
    Leave,
}

/// Obtains the package of `project`'s base as its fresh lockfile pins it, a local one only with
/// [`LocalAgents::Build`], and puts it into `external`.
///
/// # Errors
///
/// The errors of [`obtain_agent`] and of [`ExternalContent::set_base`].
pub(crate) async fn obtain_inherited(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    chain: &BuildChain,
    local_agents: LocalAgents,
    external: &mut ExternalContent,
    budget: &mut Budget,
) -> Result<(), OpError> {
    let Some(entry) = project.definition().base() else {
        return Ok(());
    };
    let pin = match &entry.source {
        Source::Local { .. } if local_agents == LocalAgents::Leave => return Ok(()),
        Source::Local { .. } => AgentPin::Latest,
        _ => {
            // A fresh lockfile has the entry; without one the build reports the stale lockfile.
            let Some(locked) = project
                .lockfile()
                .and_then(|lockfile| lockfile.base.as_ref())
            else {
                return Ok(());
            };
            AgentPin::Locked {
                revision: locked.revision.as_deref(),
                digest: &locked.digest,
            }
        }
    };
    let obtained = obtain_agent(
        cx,
        net,
        project,
        &entry.source,
        entry.location,
        pin,
        chain,
        budget,
    )
    .await?;
    // A build accepts what it fetched for its pin at once, unless its project was written out of
    // a fetched commit, which is removed after the build, so no lockfile stays to pin the base.
    if let Some(record) = obtained.record
        && project.confinement().is_none()
    {
        finish(record.record(cx).await?);
    }
    external.set_base(obtained.package, obtained.digest, obtained.local_files)?;
    Ok(())
}

/// `error` of the base, with `message`, without the steps and the renames of the base's own
/// build, which would edit another project than the one the user ran the command in, and marked
/// so that no caller adds a step of its own.
fn agent_error(error: OpError, message: String) -> OpError {
    error
        .without_remediation()
        .without_renames()
        .with_message(message)
        .of_agent()
}
