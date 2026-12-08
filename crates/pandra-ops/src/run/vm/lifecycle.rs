//! The VM's lifecycle as every entry point runs it, each step doing nothing for a host run: the
//! parts before the run begins, the session's disk, the announcement right after the session's,
//! and the stop before the run's end.

use pandra_protocol::{Event, RunVm, SessionId};

use crate::run::Run;
use crate::run::prepare::PreparedRun;
use crate::vm::ensure_vm_assets;
use crate::{Context, OpError};

/// Makes a VM run's parts present, downloading what is missing, before the run begins, so a part
/// that cannot be had leaves no record.
///
/// # Errors
///
/// The errors of [`ensure_vm_assets`]: `vm_asset_missing`, `vm_image_unsupported`, and the
/// downloads' and the stores'.
pub(crate) async fn ready_vm(cx: &Context, prepared: &mut PreparedRun<'_>) -> Result<(), OpError> {
    let plan = prepared.plan;
    if let Some(vm) = plan.backend.vm() {
        prepared.vm = Some(ensure_vm_assets(cx, &vm.assets).await?);
    }
    Ok(())
}

/// Reports the VM a run on the VM backend starts, right after the session's event and before a
/// `--detach` hand-over, and records it in the run's record.
///
/// # Errors
///
/// `io_error` when the run's record cannot be written.
///
/// # Panics
///
/// When the run does not own `session`, or a VM run's session has no disk.
pub(crate) fn announce_vm(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    prepared: &PreparedRun<'_>,
) -> Result<(), OpError> {
    let Some(plan) = prepared.plan.backend.vm() else {
        return Ok(());
    };
    let disk = run
        .session(session)
        .vm
        .clone()
        .expect("a VM run's session has its disk");
    let shown = crate::vm::shown_image(&disk.image).to_owned();
    let resources = &plan.resources;
    cx.emit(Event::VmStarted {
        network: plan.network.session_network(),
        image: shown,
        cpus: resources.cpus,
        memory: resources.memory,
    });
    run.set_vm(Some(RunVm {
        image: disk.image,
        image_digest: disk.image_digest,
        kernel: plan.assets.pinned_kernel(),
        cpus: resources.cpus,
        memory: resources.memory,
        network: plan.network.preset,
        allow_hosts: plan.network.added_hosts(),
        publish: plan
            .network
            .publish
            .iter()
            .map(ToString::to_string)
            .collect(),
    }))
}
