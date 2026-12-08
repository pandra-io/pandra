//! The Agent Client Protocol endpoint: `pandra run REF --acp` serves ACP v1 on standard input and
//! output, so an editor drives a packaged agent through Pandra's sessions.
//!
//! [`message`] holds the protocol's messages as Pandra's own serde types, [`connection`] the
//! newline-delimited JSON-RPC connection they travel over, and [`serve`] the endpoint, which
//! serves the sessions of one agent as Pandra's conversations.

pub mod connection;
mod endpoint;
pub mod message;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use endpoint::serve;
