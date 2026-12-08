//! The microVM backend's machine, and what a Pandra build pins for it.
//!
//! The machine runs a Linux guest through Virtualization.framework on macOS; elsewhere the same
//! API says the host cannot run one. The pins name the kernel, the guest's Pandra, and the base
//! image, each an OCI reference by digest to a package of the repository owner's `ghcr.io`
//! namespace. This crate knows nothing of sessions, harnesses, or rules.

mod config;
mod console;
#[cfg(target_os = "macos")]
mod delegate;
mod error;
#[cfg(target_os = "macos")]
mod framework;
mod machine;
mod pins;
#[cfg(target_os = "macos")]
mod queue;
#[cfg(feature = "failpoints")]
mod scripted;
#[cfg(any(target_os = "macos", feature = "failpoints"))]
mod stop;
#[cfg(not(target_os = "macos"))]
mod stub;

use std::sync::OnceLock;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    config::{HostLimits, KERNEL_COMMAND_LINE, MachineConfig, Share, check_kernel_image},
    console::CONSOLE_TAIL_BYTES,
    error::{ConfigPart, StopOutcome, StopReason, UnsupportedReason, VmError},
    pins::{OciPin, VmPins},
};

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    machine::{Machine, Started},
    platform::{check_supported, host_limits},
};

/// The backend this build runs machines with.
#[cfg(target_os = "macos")]
use framework as platform;
#[cfg(not(target_os = "macos"))]
use stub as platform;

#[cfg(feature = "failpoints")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use scripted::{MachineScript, ScriptedStart, ScriptedStop};

/// The repository whose owner's packages every pin must name.
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// The guest's reference, from `PANDRA_GUEST_IMAGE`, which a release build sets.
const GUEST_IMAGE: Option<&str> = option_env!("PANDRA_GUEST_IMAGE");
const _: () = assert!(
    pins::guest_image_is_valid(GUEST_IMAGE, REPOSITORY),
    "PANDRA_GUEST_IMAGE must be ghcr.io/<the repository's owner>/pandra-guest@sha256:<64 lowercase hexadecimal digits>"
);

/// The pins, parsed once.
///
/// # Panics
///
/// When a committed PIN file does not parse, which the test `pins_parse` rules out.
pub fn pins() -> &'static VmPins {
    static PINS: OnceLock<VmPins> = OnceLock::new();
    PINS.get_or_init(|| {
        pins::parse(
            REPOSITORY,
            include_str!("../../../vm/kernel/PIN"),
            include_str!("../../../vm/base/PIN"),
            GUEST_IMAGE,
        )
        .expect("the committed PIN files parse")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_parse() {
        let pins = pins();

        assert!(
            pins.kernel.reference.contains("/vm-kernel@sha256:"),
            "{pins:?}"
        );
        assert!(pins.base_image.contains("/vm-base@sha256:"), "{pins:?}");
        let built = include_str!("../../../vm/kernel/VERSION")
            .lines()
            .find_map(|line| line.strip_prefix("version="));
        assert_eq!(
            Some(pins.kernel.version),
            built,
            "vm/kernel/PIN's version is VERSION's"
        );
    }
}
