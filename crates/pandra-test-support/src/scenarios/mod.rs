//! The fake harness's scenario builders, one module per harness.

mod antigravity;
mod claude_code;
mod codex;
mod pi;

use crate::fake_harness::{Scenario, Step};

/// Wraps `steps` in a [`Scenario`] reporting `version`.
pub(super) fn scenario(version: &str, steps: Vec<Step>) -> Scenario {
    Scenario {
        version: version.to_owned(),
        steps,
    }
}

/// Appends `WaitEof` and `Exit(0)` to `steps` and wraps them in a [`Scenario`] reporting
/// `version`.
pub(super) fn finish(version: &str, mut steps: Vec<Step>) -> Scenario {
    steps.extend([Step::WaitEof, Step::Exit(0)]);
    scenario(version, steps)
}

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's list of its scenario builders, which the crate root re-exports with a glob"
)]
pub use {
    antigravity::AGY_SESSION,
    claude_code::{Reply, background_tasks, follow_up, hook_callback, local_agent, local_bash},
    codex::{CODEX_THREAD, Steer, codex_hook_trust},
    pi::Queued,
};

/// The steps Claude Code's scenarios are made of, for a test that builds a scenario of its own.
pub mod claude_steps {
    #[expect(
        clippy::pub_use,
        clippy::useless_attribute,
        reason = "the public path of these items"
    )]
    pub use super::claude_code::{assistant_text, expect_message, init, lifecycle, named_result};
}
