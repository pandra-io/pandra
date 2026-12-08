//! Pandra's secret proxy: a loopback HTTP proxy inside the process that owns a run, which hands
//! the harness placeholders and replaces them with the real values only in the headers they belong
//! to, on requests to the origins they are bound to. Everything else passes through unchanged.
//! A VM run's proxy has no listener: it serves the guest's connections its caller hands it.

mod auth;
mod bundle;
mod ca;
mod env;
mod error;
mod events;
mod forward;
mod local;
mod plan;
mod server;
mod stream;
mod substitute;
mod tunnel;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    bundle::{BUNDLE_FILE, CA_VARIABLES},
    env::{ProxyFile, ProxyValue, ProxyVar},
    error::ProxyError,
    events::{ConnectionFailure, ProxyEvents},
    plan::{Binding, Origin, Placeholder, ProxyPlan, Scheme},
    server::RunningProxy,
    stream::{StreamProxy, dial},
};
