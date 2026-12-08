//! `cargo xtask sign [PATH]`: signs a development build ad hoc with the virtualization
//! entitlement, which a binary needs before it can start a VM, as the release workflow signs a
//! release.

use std::process::Command;

use crate::{exit_status, say, workspace_root};

/// The program that signs, never looked up on `PATH`.
const CODESIGN: &str = "/usr/bin/codesign";
/// The identifier the release workflow signs with.
const IDENTIFIER: &str = "io.pandra.pandra";
/// The entitlements file, relative to the workspace root.
const ENTITLEMENTS: &str = "vm/entitlements.plist";
/// The entitlement, as `codesign --display --xml` shows it granted, without whitespace.
const GRANTED: &str = "<key>com.apple.security.virtualization</key><true/>";

/// Signs `path`, `target/debug/pandra` of the workspace by default, then checks that its
/// signature shows the entitlement.
pub(crate) fn sign(path: Option<&str>) -> Result<(), u8> {
    if !cfg!(target_os = "macos") {
        say("sign: codesign exists only on macOS");
        return Err(1);
    }
    let root = workspace_root();
    let binary = path.map_or_else(|| root.join("target/debug/pandra"), Into::into);
    say(&format!(
        "$ {CODESIGN} --force --sign - ... {}",
        binary.display()
    ));
    exit_status(
        Command::new(CODESIGN)
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                IDENTIFIER,
                "--entitlements",
            ])
            .arg(root.join(ENTITLEMENTS))
            .arg(&binary)
            .status(),
        "codesign",
    )?;
    let shown = Command::new(CODESIGN)
        .args(["--display", "--entitlements", "-", "--xml"])
        .arg(&binary)
        .output();
    let granted = shown.is_ok_and(|output| {
        let compact: String = String::from_utf8_lossy(&output.stdout)
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        compact.contains(GRANTED)
    });
    if granted {
        Ok(())
    } else {
        say(&format!(
            "sign: {} does not have com.apple.security.virtualization",
            binary.display()
        ));
        Err(1)
    }
}
