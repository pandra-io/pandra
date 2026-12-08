//! Claude Code as a Pandra harness: the adapter that prepares and launches it, isolated from the
//! user's and the project's configuration but with the user's login, and the codec for its stream
//! JSON protocol.
//!
//! Nothing here does I/O or draws random numbers: harness output arrives as lines, host files as
//! their contents, and the submission IDs come from the caller.

mod adapter;
mod codec;
mod console_key;
mod cost_state;
mod credential;
mod env;
mod guest_login;
mod mcp_json;
mod messages;
mod record;
pub mod release;
mod schema;
mod settings;
mod tools;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    adapter::{ClaudeCode, OWNED_ARGS},
    codec::{ClaudeCodec, CodecConfig},
    env::PROVIDER_SETTINGS_ENV,
};
