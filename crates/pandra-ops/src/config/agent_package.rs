//! The agent a configuration command names: its identity, the package it selects, and that
//! package's manifest, for a project as its build has it and for a stored package.

use std::path::Path;

use pandra_fs::Budget;
use pandra_package::{Digest, Manifest, Package, Untrusted};
use pandra_project::{SourceInput, charge_tree};
use pandra_protocol::{Event, Identity, Reference};
use pandra_state::Store;

use crate::agent::CodeCompared;
use crate::agents::BuildChain;
use crate::approval::subject_for;
use crate::error::over_budget;
use crate::error::require_utf8;
use crate::project::{BuiltProject, LockfileMode, build_chained};
use crate::remedy::config_read_command;
use crate::resolve::{
    ResolvedAgent, StepTaker, identity_of_reference, local_path, select_agent_package,
    with_reference_steps_for,
};
use crate::run::approval::package_approval_of;
use crate::store::read_package_file_bounded;
use crate::unreadable::{Reached, read_package};
use crate::{Context, OpError};

/// The agent a configuration command's `--agent` names: its configuration identity, the package
/// it selects, and that package's manifest.
pub(crate) struct AgentPackage {
    /// The identity the agent's settings are keyed by.
    pub(crate) identity: Identity,
    /// A project's canonical directory or a package file's canonical path, which a worktree's
    /// identity is not; `None` for a stored package.
    pub(crate) project: Option<String>,
    /// The digest of the selected package.
    pub(crate) digest: Digest,
    /// The selected package's manifest.
    pub(crate) manifest: Manifest,
    /// Whether the selected package has instructions, the file `instructions.md`.
    pub(crate) has_instructions: bool,
    /// Whether a run compares its bundled servers' code, as a run of it decides.
    pub(crate) code: CodeCompared,
}

/// The package of the project in `dir`, as `built`, the build of it, has it.
pub(crate) fn project_package(
    cx: &Context,
    dir: &Path,
    built: &BuiltProject,
) -> Result<AgentPackage, OpError> {
    Ok(AgentPackage {
        identity: cx.local_identity(dir)?,
        project: Some(require_utf8(dir)?.to_owned()),
        digest: built.artifact.digest(),
        manifest: built.package.manifest().clone(),
        has_instructions: built.package.has_instructions(),
        code: CodeCompared::No,
    })
}

/// The agent `reference` names: a project is built from its directory as `agent inspect` builds
/// it, a package file is read and verified in memory, and a stored package is selected without
/// fetching.
pub(crate) async fn agent_package(cx: &Context, reference: &str) -> Result<AgentPackage, OpError> {
    agent_package_in(cx, reference, &mut cx.read_budget()).await
}

/// [`agent_package`] with every read charged to `budget`: a stored package's tree and a package
/// file's, and a project's build, so the packages an operation reads together stay within one
/// bound.
///
/// # Errors
///
/// The errors of [`agent_package`], and `package_too_large`, naming the agent, when `budget` has
/// too little left.
pub(crate) async fn agent_package_in(
    cx: &Context,
    reference: &str,
    budget: &mut Budget,
) -> Result<AgentPackage, OpError> {
    let charge = |package: &Package, budget: &mut Budget| {
        charge_tree(package.tree(), budget)
            .map_err(|error| over_budget(error, &format!("the agent {}", Untrusted(reference))))
    };
    if let Ok(Reference::LocalPath(path)) = Reference::parse(reference) {
        match local_path(cx, &path)? {
            ResolvedAgent::Project { dir } => {
                let built = Box::pin(build_chained(
                    cx,
                    &dir,
                    LockfileMode::Frozen,
                    SourceInput::Discover,
                    None,
                    &BuildChain::default(),
                    budget,
                ))
                .await?;
                return project_package(cx, &dir, &built);
            }
            ResolvedAgent::PackageFile { path } => {
                let read = read_package_file_bounded(&path)?;
                charge(&read.package, budget)?;
                return Ok(AgentPackage {
                    identity: cx.local_identity(&path)?,
                    project: Some(require_utf8(&path)?.to_owned()),
                    digest: read.artifact.digest(),
                    manifest: read.package.manifest().clone(),
                    has_instructions: read.package.has_instructions(),
                    // Its digest approves it, so a run of it compares the code.
                    code: CodeCompared::Yes,
                });
            }
            ResolvedAgent::Stored(_) | ResolvedAgent::Remote { .. } => {}
        }
    }
    let identity = identity_of_reference(cx, reference)?;
    let agent = select_agent_package(cx, reference)?;
    let reached = Reached::Agent {
        identity: &agent.identity,
        reference,
    };
    let package = read_package(cx, &agent.package, reached)?;
    charge(&package, budget)?;
    let subject = subject_for(&agent, &Store::read_only(cx.dirs()).names()?);
    Ok(AgentPackage {
        code: CodeCompared::of(&agent.identity, package_approval_of(subject.as_ref())),
        identity,
        project: None,
        digest: *agent.package.digest(),
        manifest: package.manifest().clone(),
        has_instructions: package.has_instructions(),
    })
}

/// [`agent_package`] for `pandra config setup`, whose refusal of `reference` gives as its step the
/// same setup with the reference the error names. A guided setup can allow servers, which only the
/// user decides. The phase of the agent's build ends with it, so a setup that ends later does not
/// end in that phase.
pub(crate) async fn setup_package(cx: &Context, reference: &str) -> Result<AgentPackage, OpError> {
    let package = agent_package(cx, reference).await.map_err(|error| {
        let step = |reference: &str| config_read_command(cx, ["setup", reference]);
        with_reference_steps_for(error, step, StepTaker::User)
    })?;
    cx.emit(Event::PhaseEnded);
    Ok(package)
}
