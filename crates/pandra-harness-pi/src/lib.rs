//! Pi as a Pandra harness: the adapter that prepares and launches it in RPC mode, isolated from
//! the user's and the project's Pi configuration but with the user's login, and the codec for its
//! RPC protocol.
//!
//! Nothing here does I/O or draws random numbers: harness output arrives as lines, host files as
//! their contents, and the submission IDs come from the caller.

mod adapter;
mod codec;
mod guest_login;
mod launch;
mod mcp;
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
    adapter::Pi,
    codec::{CodecStart, PiCodec},
};
