//! Antigravity CLI (`agy`) as a Pandra harness.
//!
//! Nothing here does I/O: release metadata arrives as bytes, and the caller makes the requests.

mod adapter;
mod codec;
mod effort;
mod launch;
mod mcp;
mod prepare;
mod protocol;
mod record;
pub mod release;
mod rules;
mod tools;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    adapter::Antigravity,
    codec::AntigravityCodec,
    launch::{AcpStart, SessionStart, WorkspaceServers},
};
