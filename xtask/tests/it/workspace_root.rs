//! Which checkout the xtask binary reads.

use std::fs;
use std::process::Command;

use pandra_test_support::TempDir;

/// A `target/` copied from another checkout holds an xtask Cargo does not rebuild, so the binary
/// reads the checkout that `cargo run` names in `CARGO_MANIFEST_DIR`, not the one it was built in.
#[test]
fn reads_the_checkout_cargo_names_at_run_time() {
    let checkout = TempDir::new();
    let src = checkout.path().join("crates/planted/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("lib.rs"),
        "const PLANTED: &str = \"a later release\";\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("deferred-phrases")
        .env("CARGO_MANIFEST_DIR", checkout.path().join("xtask"))
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("crates/planted/src/lib.rs:1: const PLANTED: &str = \"a later release\";"),
        "stderr: {stderr}"
    );
}
