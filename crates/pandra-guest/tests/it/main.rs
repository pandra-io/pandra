//! The crate's integration tests, one module per area, built as one test binary.

mod boot;
mod launch;
#[cfg(target_os = "linux")]
mod steps;
