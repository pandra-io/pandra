//! The control socket's policy methods: `allow_hosts`, `remove_hosts`, `set_network`, and
//! `policy`, which the task of the run that uses a session's VM answers.

use pandra_protocol::{
    ControlErrorCode, ControlFailure, ControlMethod, ControlRequest, ControlResponse, ErrorObject,
    MAX_CONTROL_MESSAGE_BYTES, NetworkPreset, PolicyDocument, RequestKey, ResponseEnvelope, RunId,
};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::{ControlClient, ControlError, REQUEST_TIMEOUT, failed, mismatched, run_not_found};
use crate::OpError;
use crate::policy::{PolicyCall, PolicyChange, parse_destinations};
use crate::run::registry::RunRegistry;

/// The methods a server answers after `hello` while one of its runs has a policy handler.
pub(super) const POLICY_METHODS: [ControlMethod; 4] = [
    ControlMethod::AllowHosts,
    ControlMethod::RemoveHosts,
    ControlMethod::SetNetwork,
    ControlMethod::Policy,
];

/// The longest string ID of a policy request, in bytes of its text: the answer echoes the ID
/// whole, so its bound keeps the part of the answer that is never cut bounded.
const MAX_POLICY_REQUEST_ID_BYTES: usize = 128;

/// Hands the policy request `request` to the task of the run it names and waits at most
/// [`REQUEST_TIMEOUT`] for its answer: `invalid_request` with the ID `null` for a string ID past
/// [`MAX_POLICY_REQUEST_ID_BYTES`], checked first, and `invalid_request` naming the first
/// destination that does not parse; `run_not_found` when this owner has no such run, the run has
/// no policy handler, or it does not answer; `failed` with the operation's error when the run
/// could not carry the change out.
///
/// # Panics
///
/// For a request of another method.
pub(super) async fn call_policy(
    id: Option<RequestKey>,
    request: ControlRequest,
    registry: &RunRegistry,
) -> ResponseEnvelope {
    if id.as_ref().is_some_and(too_long) {
        let message = format!(
            "a request ID of the policy methods is at most {MAX_POLICY_REQUEST_ID_BYTES} bytes"
        );
        return failed(None, ControlErrorCode::InvalidRequest, message);
    }
    let (run, change) = match request {
        ControlRequest::AllowHosts {
            run_id,
            destinations,
        } => (
            run_id,
            parse_destinations(&destinations)
                .map(PolicyChange::AllowHosts)
                .map_err(|error| error.to_string()),
        ),
        ControlRequest::RemoveHosts {
            run_id,
            destinations,
        } => (
            run_id,
            parse_destinations(&destinations)
                .map(PolicyChange::RemoveHosts)
                .map_err(|error| error.to_string()),
        ),
        ControlRequest::SetNetwork { run_id, preset } => {
            (run_id, Ok(PolicyChange::Network(preset)))
        }
        ControlRequest::Policy { run_id } => (run_id, Ok(PolicyChange::Show)),
        other => unreachable!("{:?} is not a policy method", other.method()),
    };
    let change = match change {
        Ok(change) => change,
        Err(message) => return failed(id, ControlErrorCode::InvalidRequest, message),
    };
    let Some(handler) = registry
        .get(&run)
        .and_then(|control| control.policy_handler())
    else {
        return run_not_found(id, &run);
    };
    let asked = async {
        let (answer, answered) = oneshot::channel();
        handler.send(PolicyCall { change, answer }).await.ok()?;
        answered.await.ok()
    };
    match timeout(REQUEST_TIMEOUT, asked).await {
        Ok(Some(Ok(mut document))) => {
            fit_answer(id.as_ref(), &mut document);
            ResponseEnvelope {
                id,
                outcome: Ok(ControlResponse::Policy(Box::new(document))),
            }
        }
        Ok(Some(Err(error))) => fit_failure(id.as_ref(), &error),
        Ok(None) | Err(_) => run_not_found(id, &run),
    }
}

/// Leaves out of `document` what would make its answer to the request `id` longer than
/// [`MAX_CONTROL_MESSAGE_BYTES`]: refused destinations from the end, then the network's
/// destinations from the end, each counted in its list's count. The part never cut (the ID, the
/// fixed fields, and the published ports) is taken from the budget first, and every entry is
/// measured once, so the work is linear in the entries.
fn fit_answer(id: Option<&RequestKey>, document: &mut PolicyDocument) {
    let mut destinations = document
        .network
        .as_mut()
        .map_or_default(|network| std::mem::take(&mut network.destinations));
    let mut refused = std::mem::take(&mut document.refused.destinations);
    let counted = (
        document.destinations_beyond_limit,
        document.refused.refused_beyond_limit,
    );
    // Each count at its widest, so whatever is added to it below still fits.
    document.destinations_beyond_limit = u64::MAX;
    document.refused.refused_beyond_limit = u64::MAX;
    let fixed = ResponseEnvelope {
        id: id.cloned(),
        outcome: Ok(ControlResponse::Policy(Box::new(document.clone()))),
    }
    .to_line()
    .len();
    let mut left = MAX_CONTROL_MESSAGE_BYTES.saturating_sub(fixed);
    let kept_destinations = keep_within(&destinations, &mut left);
    // Every refusal goes before any destination the VM may reach.
    let kept_refused = if kept_destinations == destinations.len() {
        keep_within(&refused, &mut left)
    } else {
        0
    };
    let beyond = |kept: usize, all: usize| u64::try_from(all - kept).unwrap_or(u64::MAX);
    document.destinations_beyond_limit = counted
        .0
        .saturating_add(beyond(kept_destinations, destinations.len()));
    document.refused.refused_beyond_limit = counted
        .1
        .saturating_add(beyond(kept_refused, refused.len()));
    destinations.truncate(kept_destinations);
    refused.truncate(kept_refused);
    if let Some(network) = document.network.as_mut() {
        network.destinations = destinations;
    }
    document.refused.destinations = refused;
}

/// The ID an answer echoes: `None` for a string past [`MAX_POLICY_REQUEST_ID_BYTES`], whose echo
/// could pass one control message; the request it named is then refused, or was refused already.
pub(super) fn echoed(id: Option<RequestKey>) -> Option<RequestKey> {
    id.filter(|id| !too_long(id))
}

/// Whether `id` is a string past [`MAX_POLICY_REQUEST_ID_BYTES`].
fn too_long(id: &RequestKey) -> bool {
    matches!(id, RequestKey::String(text) if text.len() > MAX_POLICY_REQUEST_ID_BYTES)
}

/// The `failed` answer to the request `id` with the operation's `error`, within one control
/// message: an error object that would pass it loses its details, then its issues, then its
/// message, and keeps its code.
fn fit_failure(id: Option<&RequestKey>, error: &OpError) -> ResponseEnvelope {
    let mut object = error.to_error_object();
    let fits = |object: &ErrorObject| {
        let envelope = ResponseEnvelope {
            id: id.cloned(),
            outcome: Err(ControlFailure {
                error: Some(Box::new(object.clone())),
                ..ControlFailure::new(ControlErrorCode::Failed, object.message.clone())
            }),
        };
        (envelope.to_line().len() <= MAX_CONTROL_MESSAGE_BYTES).then_some(envelope)
    };
    let cuts: [fn(&mut ErrorObject); 3] = [
        |object| object.details = None,
        |object| object.issues.clear(),
        |object| "the run's answer did not fit one control message".clone_into(&mut object.message),
    ];
    for cut in cuts {
        if let Some(envelope) = fits(&object) {
            return envelope;
        }
        cut(&mut object);
    }
    fits(&object).expect("an error without its details, issues, and message fits")
}

/// How many of `entries`, from the first, fit in `left` bytes, each with the comma before it,
/// taking what they use from `left`.
fn keep_within<T: serde::Serialize>(entries: &[T], left: &mut usize) -> usize {
    let mut kept = 0;
    for entry in entries {
        let len = serde_json::to_vec(entry)
            .expect("a policy document's entries are JSON")
            .len()
            + 1;
        if len > *left {
            break;
        }
        *left -= len;
        kept += 1;
    }
    kept
}

impl ControlClient {
    /// Whether the owner listed `method` in its answer to `hello`.
    pub fn serves(&self, method: ControlMethod) -> bool {
        self.methods.iter().any(|name| name == method.as_str())
    }

    /// Asks the owner of `run` to allow `destinations` for the session of its VM, waiting at most
    /// 10 seconds, and returns the policy in effect afterwards.
    ///
    /// # Errors
    ///
    /// [`ControlError::Failed`] with the owner's error when it could not allow them,
    /// [`ControlError::RunNotFound`] when it has no such run or the run's VM takes no policy
    /// call, [`ControlError::Protocol`] when it refused a destination, and the errors of a
    /// request as for [`connect`](Self::connect).
    pub async fn allow_hosts(
        &mut self,
        run: &RunId,
        destinations: &[String],
    ) -> Result<PolicyDocument, ControlError> {
        self.policy_request(ControlRequest::AllowHosts {
            run_id: *run,
            destinations: destinations.to_vec(),
        })
        .await
    }

    /// Asks the owner of `run` to take `destinations` back from what was approved for the session
    /// of its VM, and returns the policy in effect afterwards.
    ///
    /// # Errors
    ///
    /// As for [`allow_hosts`](Self::allow_hosts).
    pub async fn remove_hosts(
        &mut self,
        run: &RunId,
        destinations: &[String],
    ) -> Result<PolicyDocument, ControlError> {
        self.policy_request(ControlRequest::RemoveHosts {
            run_id: *run,
            destinations: destinations.to_vec(),
        })
        .await
    }

    /// Asks the owner of `run` to set the network preset of its VM to `preset`.
    ///
    /// # Errors
    ///
    /// As for [`allow_hosts`](Self::allow_hosts).
    pub async fn set_network(
        &mut self,
        run: &RunId,
        preset: NetworkPreset,
    ) -> Result<PolicyDocument, ControlError> {
        self.policy_request(ControlRequest::SetNetwork {
            run_id: *run,
            preset,
        })
        .await
    }

    /// Asks the owner of `run` what its VM may reach and what it refused.
    ///
    /// # Errors
    ///
    /// As for [`allow_hosts`](Self::allow_hosts).
    pub async fn policy(&mut self, run: &RunId) -> Result<PolicyDocument, ControlError> {
        self.policy_request(ControlRequest::Policy { run_id: *run })
            .await
    }

    async fn policy_request(
        &mut self,
        request: ControlRequest,
    ) -> Result<PolicyDocument, ControlError> {
        match self.request(request).await? {
            ControlResponse::Policy(document) => Ok(*document),
            _ => Err(mismatched()),
        }
    }
}

#[cfg(test)]
mod tests;
