//! What a running VM was approved to reach: the plan it started with, the plans of the presets it
//! may widen to, and the destinations approved for its session while it runs, which the rules
//! gain at once.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::str::FromStr as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as Atomic};

use pandra_harness::{HarnessRequest, RequestAnswer};
use pandra_net::{Destination, HostPattern, Refusal, RefusalReason, Rules};
use pandra_package::Untrusted;
use pandra_protocol::{NetworkPreset, NetworkSection};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::RunEgress;
use crate::OpError;
use crate::policy::{PolicyCall, PolicyChange, PolicyHandler, narrowing};
use crate::run::driver::requests::RelayedRequest;
use crate::run::vm::network::{
    DestinationSource, HOST_ALIAS_NAME, NetworkPlan, PlannedDestination, network_section,
};

/// The tool a permission request about a refused destination names.
pub(crate) const NETWORK_PERMISSION_TOOL: &str = "pandra:network";

/// The most permission requests about refused destinations that wait for an answer at once;
/// the destinations refused past them are only reported.
pub(crate) const MAX_WAITING_DESTINATIONS: usize = 16;

/// Who is asked about a refused destination, and where an allow goes.
#[derive(Debug)]
struct Asking {
    relay: mpsc::Sender<RelayedRequest>,
    handler: PolicyHandler,
    /// The requests that wait for an answer.
    waiting: Arc<AtomicUsize>,
    /// Each destination asked about, so a name refused at lookup and then on its port is asked
    /// once; at most one per destination the run's record of refusals keeps.
    asked: HashSet<Destination>,
}

/// A running VM's policy: the plan its rules were built from, the wider presets' plans, the
/// host's addresses its rules leave out, and what was approved since.
#[derive(Debug, Default)]
pub(super) struct EgressPolicy {
    /// The plan in effect; `None` before the start keeps it.
    plan: Option<NetworkPlan>,
    /// The plan of each preset wider than the run's first, or why it cannot be planned.
    wider: Vec<(NetworkPreset, Result<NetworkPlan, OpError>)>,
    /// The host's addresses at the start, which no server's destination may name.
    host_addrs: Vec<Ipv4Addr>,
    /// The destinations approved during the run, in the order approved, each once.
    approved: Vec<Destination>,
    /// The same destinations, for a lookup that does not scan them.
    approved_index: HashSet<Destination>,
    /// Who is asked about a refused destination; nobody without [`RunEgress::ask_through`].
    asking: Option<Asking>,
}

impl RunEgress {
    fn approvals(&self) -> std::sync::MutexGuard<'_, EgressPolicy> {
        self.approvals
            .lock()
            .expect("the policy's lock is not poisoned")
    }

    /// Keeps `plan`, the network the VM starts with, the `wider` presets' plans, and the host's
    /// addresses the rules leave out, for the reports and changes of the run's policy.
    pub(crate) fn keep_plan(
        &self,
        plan: NetworkPlan,
        wider: Vec<(NetworkPreset, Result<NetworkPlan, OpError>)>,
        host_addrs: Vec<Ipv4Addr>,
    ) {
        let mut policy = self.approvals();
        policy.plan = Some(plan);
        policy.wider = wider;
        policy.host_addrs = host_addrs;
    }

    /// The network in effect: the plan's, with the destinations approved during the run after
    /// it.
    pub(crate) fn section(&self) -> NetworkSection {
        let policy = self.approvals();
        let mut plan = policy.plan.clone().unwrap_or_else(|| NetworkPlan {
            preset: NetworkPreset::default(),
            destinations: Vec::new(),
            publish: Vec::new(),
        });
        plan.add_approved(&policy.approved);
        network_section(&plan)
    }

    /// Allows each of `destinations` in `rules` at once, and keeps it for the report and for a
    /// later change of the preset.
    pub(crate) fn approve(&self, rules: &Rules, destinations: &[Destination]) {
        let mut policy = self.approvals();
        for destination in destinations {
            if policy.approved_index.insert(destination.clone()) {
                rules.allow(destination.clone());
                policy.approved.push(destination.clone());
            }
        }
    }

    /// Takes each of `destinations` back from what was approved for the session, in the plan in
    /// effect, the wider presets' plans, and the approvals made during the run, and replaces
    /// `rules` with the rest in one step; a destination another source lists stays allowed.
    /// A destination taken back is asked about again when it is refused.
    pub(crate) fn revoke(&self, rules: &Rules, destinations: &[Destination]) {
        let removed: HashSet<&Destination> = destinations.iter().collect();
        let mut policy = self.approvals();
        let policy = &mut *policy;
        let kept = |planned: &PlannedDestination| {
            !(planned.source == DestinationSource::Approved
                && removed.contains(&planned.destination))
        };
        let plans = policy.plan.iter_mut().chain(
            policy
                .wider
                .iter_mut()
                .filter_map(|(_, plan)| plan.as_mut().ok()),
        );
        for plan in plans {
            plan.destinations.retain(kept);
        }
        policy
            .approved
            .retain(|destination| !removed.contains(destination));
        for destination in destinations {
            policy.approved_index.remove(destination);
            if let Some(asking) = &mut policy.asking {
                asking.asked.remove(destination);
            }
        }
        let Some(plan) = &policy.plan else {
            return;
        };
        let mut plan = plan.clone();
        plan.add_approved(&policy.approved);
        let (scope, destinations) = plan.rule_parts(&policy.host_addrs);
        rules.replace(scope, destinations);
    }

    /// The plan of `preset` with every destination approved during the run, which the run of
    /// `session` may change to; changes nothing.
    ///
    /// # Errors
    ///
    /// `usage_error` for a preset narrower than the one in effect, and the error of a wider
    /// preset whose plan failed.
    ///
    /// # Panics
    ///
    /// Before [`keep_plan`](Self::keep_plan).
    pub(crate) fn widened(
        &self,
        preset: NetworkPreset,
        session: &str,
    ) -> Result<NetworkPlan, OpError> {
        let policy = self.approvals();
        let own = policy.plan.as_ref().expect("the start keeps the plan");
        let mut plan = match preset.cmp(&own.preset) {
            Ordering::Less => return Err(narrowing(session, own.preset)),
            Ordering::Equal => own.clone(),
            Ordering::Greater => policy
                .wider
                .iter()
                .find(|(wider, _)| *wider == preset)
                .map(|(_, planned)| planned.clone())
                .expect("every wider preset is planned")?,
        };
        plan.add_approved(&policy.approved);
        Ok(plan)
    }

    /// Asks `relay` about each destination refused from now on that allowing would fix, and
    /// sends an allow to `handler`, as `policy allow host` does; the first call sets them.
    pub(crate) fn ask_through(&self, relay: mpsc::Sender<RelayedRequest>, handler: PolicyHandler) {
        self.approvals().asking.get_or_insert_with(|| Asking {
            relay,
            handler,
            waiting: Arc::new(AtomicUsize::new(0)),
            asked: HashSet::new(),
        });
    }

    /// Asks about `refusal`, a destination refused for the first time in the run, when someone
    /// is asked, allowing it would fix it, and fewer than [`MAX_WAITING_DESTINATIONS`] requests
    /// wait; a full or closed relay, or no runtime, leaves it only reported. Only an allow sends
    /// anything to the handler.
    pub(super) fn ask(&self, refusal: &Refusal) {
        use RefusalReason::{NameNotAllowed, NotAllowed, NotResolved, ServerNameNotAllowed};
        if !matches!(
            refusal.reason,
            NameNotAllowed | NotAllowed | NotResolved | ServerNameNotAllowed
        ) {
            return;
        }
        let port = refusal.port.unwrap_or(443);
        let Ok(destination) = Destination::from_str(&format!("{}:{port}", refusal.host)) else {
            return;
        };
        // The host's loopback is reached only by a port the user names, never by an answer.
        if refusal.host == HOST_ALIAS_NAME
            || !matches!(
                destination.host(),
                HostPattern::Name(_) | HostPattern::Ip(_)
            )
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut policy = self.approvals();
        let Some(asking) = &mut policy.asking else {
            return;
        };
        if asking.asked.contains(&destination) {
            return;
        }
        let taken = asking
            .waiting
            .try_update(Atomic::SeqCst, Atomic::SeqCst, |waiting| {
                (waiting < MAX_WAITING_DESTINATIONS).then_some(waiting + 1)
            });
        if taken.is_err() {
            return;
        }
        let (answer, answered) = oneshot::channel();
        let request = RelayedRequest {
            request: HarnessRequest::Permission {
                tool: NETWORK_PERMISSION_TOOL.to_owned(),
                title: format!(
                    "Allow network access to {}:{port}",
                    Untrusted(&refusal.host)
                ),
                input: Some(json!({ "host": refusal.host, "port": port })),
                call: None,
                session_scope: true,
            },
            answer,
        };
        if asking.relay.try_send(request).is_err() {
            asking.waiting.fetch_sub(1, Atomic::SeqCst);
            return;
        }
        asking.asked.insert(destination.clone());
        let (handler, waiting) = (asking.handler.clone(), Arc::clone(&asking.waiting));
        drop(policy);
        runtime.spawn(async move {
            let allowed = matches!(answered.await, Ok(RequestAnswer::Allow { .. }));
            waiting.fetch_sub(1, Atomic::SeqCst);
            if allowed {
                let (answer, applied) = oneshot::channel();
                let change = PolicyChange::AllowHosts(vec![destination]);
                // The answer is kept until it comes, so the run carries the call out.
                if handler.send(PolicyCall { change, answer }).await.is_ok() {
                    let _ = applied.await;
                }
            }
        });
    }

    /// Replaces the rules with those of `plan`, in one step, and keeps it as the plan in effect.
    pub(crate) fn set_preset(&self, rules: &Rules, plan: NetworkPlan) {
        let mut policy = self.approvals();
        let (scope, destinations) = plan.rule_parts(&policy.host_addrs);
        rules.replace(scope, destinations);
        policy.plan = Some(plan);
    }
}

#[cfg(test)]
mod tests;
