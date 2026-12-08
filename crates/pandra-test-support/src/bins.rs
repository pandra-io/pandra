//! The workspace's own binaries, for tests that start them as separate processes.

use std::env;
use std::path::PathBuf;

/// The workspace binary `name`, such as `pandra`, from the target directory of the running test.
///
/// `cargo xtask test` builds the workspace's binaries before any test runs, so they match the
/// sources and features the tests were built from.
///
/// # Panics
///
/// When the binary is missing, naming `cargo xtask test`, or the running test binary cannot be
/// found. A `build.build-dir` configured apart from the target directory also leaves the binary
/// out of reach.
pub fn workspace_bin(name: &str) -> PathBuf {
    let test_binary = env::current_exe().expect("the running test binary");
    // Cargo puts the workspace's binaries in `<target-dir>/<profile>` and test binaries below
    // `<build-dir>/<profile>`, in a layout it keeps internal and changes between versions. The
    // build directory is the target directory unless configured apart, so the profile directory
    // is the nearest one above the test binary that holds `name`.
    test_binary
        .ancestors()
        .skip(1)
        .map(|dir| dir.join(name))
        .find(|binary| binary.is_file())
        .unwrap_or_else(|| {
            panic!(
                "{name} is missing from the directories above {}: run the tests with \
                 `cargo xtask test`, which builds the workspace's binaries first, and with \
                 Cargo's build directory left at the target directory",
                test_binary.display()
            )
        })
}
