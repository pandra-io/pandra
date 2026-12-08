//! Pandra's hooks extension for Pi, tested with Node's test runner against a stub of Pi's API.

use std::path::Path;
use std::process::Command;

#[test]
fn the_hooks_extension_passes_its_tests() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let output = Command::new("node")
        .args(["--test", "pandra-hooks.test.js"])
        .current_dir(&assets)
        .output()
        .expect("node runs");

    assert!(
        output.status.success(),
        "node --test failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
