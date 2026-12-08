//! What of the host a VM run's network needs, made once its secrets are bound and before its VM
//! starts: the run's secret proxy over streams, its egress, and the guest's certificate variables.

use std::ffi::OsString;
use std::sync::Arc;

use pandra_fs::{EnvVars, NetworkMode};
use pandra_guest::boot::GUEST_CA_BUNDLE;
use pandra_harness::LaunchArg;
use pandra_http::NetPolicy;
use pandra_proxy::{CA_VARIABLES, ProxyPlan, StreamProxy};
use pandra_state::SessionRecord;

use super::egress::RunEgress;
use super::publish::BoundPort;
use super::start::VmHostParts;
use crate::run::secrets::ProxyWarnings;
use crate::{Context, OpError};

/// The parts of a VM run: its proxy, built from the run's whole `plan` with the policy `merged`
/// gives, as a host run's proxy is, reporting to `events`, its egress, and the `listeners` bound
/// for its ports; and the variables that point the guest's clients at the trust bundle its
/// process 1 writes.
///
/// # Errors
///
/// The errors of reading the upstream policy and of making the proxy.
pub(crate) fn vm_host_parts(
    cx: &Context,
    (plan, merged): (ProxyPlan, &EnvVars),
    events: Arc<ProxyWarnings>,
    (listeners, session): (Vec<BoundPort>, &SessionRecord),
) -> Result<(VmHostParts, Vec<(OsString, LaunchArg)>), OpError> {
    // Online even in an offline invocation, as the host run's proxy is: offline mode limits
    // Pandra's own downloads, not the harness's requests.
    let policy = NetPolicy::from_env(merged, NetworkMode::Online)?;
    let proxy = Arc::new(StreamProxy::try_new(plan, &policy, events)?);
    let egress = Arc::new(RunEgress::new(cx, (policy, Arc::clone(&proxy)), session));
    let env = CA_VARIABLES
        .into_iter()
        .map(|name| {
            (
                OsString::from(name),
                LaunchArg::Text(GUEST_CA_BUNDLE.into()),
            )
        })
        .collect();
    Ok((
        VmHostParts {
            proxy,
            egress,
            listeners,
            tokens: Vec::new(),
        },
        env,
    ))
}
