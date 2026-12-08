//! Rewriting a lockfile that an older Pandra wrote: each kept component read again at its pin,
//! checked against every digest its entry records, and its entry built from what was read.

use pandra_fs::Budget;
use pandra_package::Materialized;
use pandra_project::{ComponentRef, LockPlan, Lockfile, Pin, Project, pinned_components};
use pandra_protocol::Issue;

use crate::mcp_registry::{not_found_step, registry_content, registry_pin};
use crate::net::Net;
use crate::sources::{pinned_content, source_pin};
use crate::{Context, OpError};

/// A component of an older lockfile read again at its pin.
#[derive(Debug)]
pub(super) struct Reread {
    /// The component.
    pub(super) component: ComponentRef,
    /// Its pin, built from what was read.
    pub(super) pin: Pin,
    /// The content it fetched, to keep in the source store once the update's refusals are past.
    pub(super) fetched: Option<Materialized>,
}

/// When an older Pandra wrote `project`'s lockfile, reads each component of `plan.keep` that
/// `pinned`, what the command pinned itself, lacks again at its lockfile entry's pin, so that the
/// lockfile is written in the current version, keeping every pin: the skills, instructions, and
/// prompt in the definition's order, then the registry MCP servers in the lockfile's order, each
/// within what is left of `budget` and charged to it. It keeps nothing, and returns the warnings
/// of the registry entries it fetched.
///
/// # Errors
///
/// `digest_mismatch` when what a pin names now differs from what its entry records,
/// `package_too_large` past `budget`, and the errors of fetching, naming the source.
pub(super) async fn reread_kept(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    plan: &LockPlan,
    pinned: &[(ComponentRef, Pin)],
    budget: &mut Budget,
) -> Result<(Vec<Reread>, Vec<Issue>), OpError> {
    let (definition, lockfile) = (project.definition(), project.lockfile());
    let mut rereads = Vec::new();
    let mut warnings = Vec::new();
    if lockfile.and_then(Lockfile::older_version).is_none() {
        return Ok((rereads, warnings));
    }
    let kept = |component: &ComponentRef| {
        plan.keep.contains(component) && !pinned.iter().any(|(known, _)| known == component)
    };
    for (component, source, pin) in pinned_components(definition, lockfile) {
        let Some(pin) = pin.filter(|_| kept(&component)) else {
            continue;
        };
        cx.cancel().check()?;
        let read = pinned_content(cx, net, project.dir(), &component, source, &pin, budget).await?;
        rereads.push(Reread {
            pin: source_pin(pin.revision, &read.content),
            fetched: read.fetched.then_some(read.content),
            component,
        });
    }
    for locked in lockfile.map_or(&[][..], |lockfile| lockfile.mcp_servers.as_slice()) {
        let component = ComponentRef::McpServer {
            name: locked.name.clone(),
        };
        if !kept(&component) {
            continue;
        }
        cx.cancel().check()?;
        let step = not_found_step(cx, project.dir(), definition, &locked.name);
        let read =
            registry_content(cx, net, locked, project.dir(), step, &mut warnings, budget).await?;
        rereads.push(Reread {
            pin: registry_pin(
                read.content.digest(),
                locked.version.clone(),
                locked.method.clone(),
            ),
            fetched: read.fetched.then_some(read.content),
            component,
        });
    }
    Ok((rereads, warnings))
}

/// The pins the lockfile is written with: `pins`, what the update pinned, and those `rereads`
/// read again; with the content the rereads fetched, to keep once the update's refusals are past.
pub(super) fn with_rereads(
    pins: &[(ComponentRef, Pin)],
    rereads: Vec<Reread>,
) -> (Vec<(ComponentRef, Pin)>, Vec<Materialized>) {
    let mut written = pins.to_vec();
    let mut fetched = Vec::new();
    for reread in rereads {
        written.push((reread.component, reread.pin));
        fetched.extend(reread.fetched);
    }
    (written, fetched)
}
