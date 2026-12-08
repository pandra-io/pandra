//! The setup of an attached launch: a short process of the harness's server, started where the
//! server runs and from its description, which the run drives with the setup's codec until it is
//! ready and then stops, before the server and the client start. Codex's trusts the agent's hooks.

use pandra_backend::{ProcessSpec, launch};
use pandra_harness::Codec;
use pandra_protocol::{ErrorCode, Origin};

use super::{driver_limits, failure_steps, launch_failed};
use crate::run::Run;
use crate::run::driver::Controller;
use crate::run::plan::RunPlan;
use crate::run::vm::start::{VmRun, guest_setup_spec};
use crate::{Context, OpError};

/// Runs the setup of `spec` with `codec` until it is ready, in `vm` when the run has one, and
/// stops it. The setup's launch writes the run's private directory and the launch's files, on
/// which the server then starts.
///
/// # Errors
///
/// `interrupted` when the run is stopping, and `hook_trust_failed` for every other failure, from
/// the guest's launch that cannot be written to a setup that exits, breaks its protocol, reports
/// a failure, or is not ready in time; the setup is stopped in each case.
pub(super) async fn run_setup(
    cx: &Context,
    run: &Run,
    (spec, vm): (ProcessSpec, Option<&VmRun>),
    codec: Box<dyn Codec>,
    plan: &RunPlan,
) -> Result<(), OpError> {
    let failed = |error: OpError| {
        if error.code() == ErrorCode::Interrupted {
            return error;
        }
        OpError::new(
            ErrorCode::HookTrustFailed,
            format!(
                "Pandra could not trust the agent's hooks in {}: {}",
                plan.harness.adapter.display_name(),
                error.message()
            ),
        )
        .with_origin(Origin::Harness)
    };
    let spec = match vm {
        Some(vm) => guest_setup_spec(vm, spec).map_err(failed)?,
        None => spec,
    };
    let process = launch(&spec).map_err(|error| failed(launch_failed(&error)))?;
    let (controller, _) = Controller::open(cx, run, process, codec, driver_limits(cx))
        .await
        .map_err(|error| failed(error.into_op_error(&failure_steps(plan, None))))?;
    // The setup is done once it is ready; how it ends after that changes nothing.
    let _ = controller.close(cx).await;
    Ok(())
}
