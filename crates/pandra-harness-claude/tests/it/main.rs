//! The crate's integration tests, one module per area, built as one test binary.

mod adapter;
mod codec;
mod console_key;
mod credential;
mod guest_login;
mod mcp_json;
mod record;
mod release;

use std::collections::BTreeMap;

use pandra_fs::EnvVars;
use pandra_harness::{Adapter, LaunchDescription, LaunchInput};
use pandra_harness_claude::ClaudeCode;
use pandra_protocol::{PermissionMode, SessionId};

/// The session every launch here starts.
fn session() -> SessionId {
    SessionId::from_random_bytes([0x11; 16])
}

/// The input of a headless launch of a new session in `permission` mode that asks for nothing
/// else.
fn new_session<'a>(
    permission: PermissionMode,
    env: &'a EnvVars,
    host_files: &'a BTreeMap<&'static str, Vec<u8>>,
) -> LaunchInput<'a> {
    LaunchInput {
        permission,
        env,
        host_files,
        ..LaunchInput::test()
    }
}

/// The description of the driven launch of `input`.
fn launch(input: &LaunchInput<'_>) -> LaunchDescription {
    ClaudeCode::new()
        .launch(input)
        .expect("launched")
        .into_driven()
        .expect("a driven launch")
        .0
}
