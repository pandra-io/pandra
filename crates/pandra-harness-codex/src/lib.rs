//! Codex as a Pandra harness: the adapter that prepares and launches `codex app-server`, isolated
//! from the user's and the project's Codex configuration but with the user's login, and the codec
//! for the app server's JSON-RPC protocol.
//!
//! Nothing here does I/O or draws random numbers: harness output arrives as lines, host files as
//! their contents, and the submission IDs come from the caller.

mod adapter;
mod codec;
mod config;
mod guest_login;
mod hooks;
mod items;
mod mcp;
mod protocol;
mod record;
mod relay;
mod release;
mod schema;
mod tools;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    adapter::{CODEX, Codex, OWNED_ARGS},
    codec::{CodecStart, CodexCodec},
    relay::{MAX_CLIENT_MESSAGE_BYTES, MAX_REWRITTEN_MESSAGE_BYTES},
    release::CodexReleases,
};
