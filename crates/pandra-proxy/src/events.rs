//! What the proxy reports about connections it could not serve.

use std::fmt;

use crate::{Origin, Placeholder};

/// Receives what the proxy noticed about single requests and connections; the run turns them
/// into warnings, and a rejected login into a read of the host's token.
pub trait ProxyEvents: Send + Sync + fmt::Debug {
    /// One connection failed or was redirected to another origin.
    fn connection_failed(&self, failure: ConnectionFailure);

    /// The upstream answered `401` to a request in which the proxy replaced `placeholder`;
    /// reported once for each placeholder the request carried.
    fn credential_rejected(&self, _placeholder: &Placeholder) {}

    /// A request to `host`, on a connection the proxy decrypted, carried a placeholder of this
    /// proxy that is not bound there; it was passed on unchanged. Reported once per request.
    fn placeholder_misplaced(&self, _host: &str) {}
}

/// A connection the proxy could not serve as asked. It never holds a header value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionFailure {
    /// The harness's TLS with Pandra's certificate, the upstream request, or the tunnel failed;
    /// `reason` says which.
    Failed {
        /// Where the connection was going.
        origin: Origin,
        /// What failed, with the cause the proxy saw.
        reason: String,
    },
    /// A response redirected a substitution origin's request to another origin, which the
    /// harness follows with the placeholder only.
    CrossOriginRedirect {
        /// The origin that answered.
        origin: Origin,
        /// The redirect's target, without its query.
        location: String,
    },
}
