//! The host's listeners of a VM run's published ports, bound before the run begins, so a port in
//! use fails the run before anything is recorded or started.

use std::fmt::Write as _;
use std::io;
use std::net::Ipv4Addr;

use pandra_package::Escaped;
use pandra_protocol::{ErrorCode, InteractionMode, PublishSpec};
use serde_json::json;

use super::egress::raise_descriptor_limit;
use super::network::NetworkPlan;
use crate::run::plan::RunPlan;
use crate::{OpError, Remediation};

/// Binds the host's `127.0.0.1` port of each of `network`'s published ports, in order.
///
/// # Errors
///
/// `vm_port_in_use` for the first port that cannot be bound, the listeners bound before it
/// dropped, with the step that publishes the guest port on another host port when a
/// `--publish` flag alone gave the busy one; a configured port's message names its table
/// instead, and an ACP session, which has no command line of its own, gets no step.
pub(crate) fn bind_published(
    plan: &RunPlan,
    network: &NetworkPlan,
) -> Result<Vec<BoundPort>, OpError> {
    // The listeners and the guest's connections share the descriptors the raised limit gives.
    raise_descriptor_limit();
    bind_ports(&network.publish).map_err(|(busy, error)| {
        let host = busy.host_port();
        let mut message = format!("cannot bind 127.0.0.1:{host}: {error}");
        let configured = plan
            .settings
            .vm
            .ports
            .iter()
            .find(|port| port.value.host_port() == host);
        if let Some(port) = configured {
            let _ = write!(
                message,
                "; it is published by the ports of {} line {}",
                Escaped(port.at.file.display()),
                port.at.line
            );
        }
        let refusal = OpError::new(ErrorCode::VmPortInUse, message).with_details(json!({
            "host_port": host,
            "guest_port": busy.guest_port(),
        }));
        if configured.is_some() || plan.interaction == InteractionMode::Acp {
            return refusal;
        }
        refusal.with_remediation(Remediation {
            command: plan.pinned.with_published_port(busy),
            needs_user: true,
            description: "publish the guest port on another host port".to_owned(),
        })
    })
}

/// A published port's host listener, bound before the run begins.
#[derive(Debug)]
pub(crate) struct BoundPort {
    pub listener: std::net::TcpListener,
    pub guest_port: u16,
}

/// Binds `127.0.0.1:HOST_PORT` for each of `publish`, in order.
///
/// # Errors
///
/// The first spec that cannot be bound, with the bind's error; the listeners bound before it are
/// dropped.
pub(crate) fn bind_ports(
    publish: &[PublishSpec],
) -> Result<Vec<BoundPort>, (PublishSpec, io::Error)> {
    publish
        .iter()
        .map(|spec| {
            std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, spec.host_port()))
                .map(|listener| BoundPort {
                    listener,
                    guest_port: spec.guest_port(),
                })
                .map_err(|error| (*spec, error))
        })
        .collect()
}
