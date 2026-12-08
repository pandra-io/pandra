//! What an ACP session on the VM backend changes: the client's MCP servers are left out, since
//! they are programs and connections of the client's computer, and the client is asked about the
//! destinations the VM refuses.

use pandra_package::Untrusted;
use pandra_protocol::{Issue, IssueCode};
use serde_json::json;

use crate::run::Run;
use crate::run::driver::requests::Requests;
use crate::run::mcp::launch::ClientServer;
use crate::run::plan::RunPlan;

/// The client's servers a session launches: all of them for a host plan; none for a VM plan,
/// with the `runtime_mcp_not_supported_in_vm` warning when there were any.
pub(crate) fn client_servers(
    plan: &RunPlan,
    servers: Vec<ClientServer>,
) -> (Vec<ClientServer>, Option<Issue>) {
    if plan.backend.vm().is_none() || servers.is_empty() {
        return (servers, None);
    }
    let shown: Vec<String> = servers
        .iter()
        .map(|server| format!("\"{}\"", Untrusted(server.name.as_str())))
        .collect();
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    let issue = Issue {
        code: IssueCode::RuntimeMcpNotSupportedInVm,
        message: format!(
            "MCP servers the client provides are not started in a VM: {}",
            shown.join(", ")
        ),
        details: Some(json!({ "servers": names })),
    };
    (Vec::new(), Some(issue))
}

/// Hands the client's relay and the run's policy handler to the egress of the run's VM, when it
/// has one, so a destination the VM refuses asks the client.
pub(crate) fn ask_client(run: &Run, requests: &Requests) {
    let Requests::Relay(relay) = requests else {
        return;
    };
    let Some((_, egress)) = run.vm().and_then(|vm| vm.network()) else {
        return;
    };
    if let Some(handler) = run.control().policy_handler() {
        egress.ask_through(relay.clone(), handler);
    }
}
