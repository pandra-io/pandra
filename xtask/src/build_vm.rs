//! `cargo xtask build-vm [--release]`: builds Pandra and its Linux guest from the checkout's
//! commit, and signs the host's binary with the virtualization entitlement on macOS, so the
//! build runs a VM with no `[vm] guest`: it finds the guest where Cargo put it.

use std::fs;
use std::io::{self, BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{cargo, exit_status, say, sign, workspace_root};

/// The guest's target.
const GUEST_TARGET: &str = "aarch64-unknown-linux-musl";

/// The guest's name beside the host, where the host also looks for it.
const BESIDE: &str = "pandra-guest";

/// Builds the host and the guest with the commit `git rev-parse HEAD` gives, which both binaries
/// then carry and the host matches the guest by; `options` is empty or `--release`.
pub(crate) fn build_vm(options: &[String]) -> Result<(), u8> {
    let profile: &[&str] = match options {
        [] => &[],
        [option] if option == "--release" => &["--release"],
        _ => {
            say("usage: cargo xtask build-vm [--release]");
            return Err(crate::USAGE_EXIT_CODE);
        }
    };
    let root = workspace_root();
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output();
    let commit = match head {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => {
            say("build-vm: cannot read the checkout's commit with `git rev-parse HEAD`");
            return Err(1);
        }
    };
    let host = build(&["build"], profile, &commit)?;
    let guest = build(&["zigbuild", "--target", GUEST_TARGET], profile, &commit)?;
    let marker = format!("pandra-build-id:{}:{commit};", env!("CARGO_PKG_VERSION"));
    for binary in [&host, &guest] {
        holds_marker(binary, marker.as_bytes())?;
    }
    // The host looks beside itself and in the guest target's directory of its own target
    // directory; a configured host target puts the host one level deeper, so the guest goes
    // beside it.
    let looked_at = host
        .parent()
        .and_then(|profile_dir| Some((profile_dir.parent()?, profile_dir.file_name()?)))
        .map(|(target, name)| target.join(GUEST_TARGET).join(name).join("pandra"));
    let guest = if looked_at.as_deref() == Some(guest.as_path()) {
        guest
    } else {
        let beside = host.with_file_name(BESIDE);
        if let Err(error) = place(&guest, &beside) {
            say(&format!(
                "build-vm: cannot copy {} to {}: {error}",
                guest.display(),
                beside.display()
            ));
            return Err(1);
        }
        beside
    };
    if cfg!(target_os = "macos") {
        sign::sign(Some(&host.to_string_lossy()))?;
    }
    say(&format!(
        "build-vm: built {} and its guest {}",
        host.display(),
        guest.display()
    ));
    Ok(())
}

/// Runs `cargo <build> -p pandra-cli --bin pandra` with `profile` and the commit, and returns the
/// executable Cargo reports, wherever its configuration put it.
fn build(build: &[&str], profile: &[&str], commit: &str) -> Result<PathBuf, u8> {
    let package = ["-p", "pandra-cli", "--bin", "pandra", "--locked"];
    say(&format!(
        "$ PANDRA_BUILD_COMMIT={commit} cargo {} {} {}",
        build.join(" "),
        package.join(" "),
        profile.join(" ")
    ));
    let child = Command::new(cargo())
        .args(build)
        .args(package)
        .args(profile)
        .arg("--message-format=json-render-diagnostics")
        .env("PANDRA_BUILD_COMMIT", commit)
        .current_dir(workspace_root())
        .stdout(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            say(&format!("xtask: cannot run cargo: {error}"));
            return Err(1);
        }
    };
    let mut executable = None;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if message["reason"] == "compiler-artifact"
                && message["target"]["name"] == "pandra"
                && let Some(path) = message["executable"].as_str()
            {
                executable = Some(PathBuf::from(path));
            }
        }
    }
    exit_status(child.wait(), "cargo")?;
    executable.ok_or_else(|| {
        say("build-vm: cargo reported no pandra executable");
        1
    })
}

/// Fails unless `binary` holds `marker`, which the host matches its guest by.
fn holds_marker(binary: &Path, marker: &[u8]) -> Result<(), u8> {
    let bytes = match fs::read(binary) {
        Ok(bytes) => bytes,
        Err(error) => {
            say(&format!(
                "build-vm: cannot read {}: {error}",
                binary.display()
            ));
            return Err(1);
        }
    };
    if bytes.windows(marker.len()).any(|window| window == marker) {
        Ok(())
    } else {
        say(&format!(
            "build-vm: {} does not hold its build marker {}",
            binary.display(),
            String::from_utf8_lossy(marker)
        ));
        Err(1)
    }
}

/// Copies `guest` to `beside` through a temporary file in the same directory renamed over it, so
/// a link already at `beside` is replaced and its target left alone. The temporary file is made
/// new, so a link left at its name is never followed either.
fn place(guest: &Path, beside: &Path) -> io::Result<()> {
    let temporary = beside.with_file_name(format!(".{BESIDE}.{}", std::process::id()));
    // Removes a link or a file left at the name, never what a link points to.
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let copied = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut to| {
            let mut from = fs::File::open(guest)?;
            io::copy(&mut from, &mut to)?;
            let mode = from.metadata()?.permissions();
            to.set_permissions(mode)
        })
        .and_then(|()| fs::rename(&temporary, beside));
    if copied.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    copied
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use pandra_test_support::TempDir;

    use super::place;

    #[test]
    fn placing_the_guest_replaces_a_link_and_spares_its_target() {
        let temp = TempDir::new();
        let guest = temp.path().join("guest");
        let target = temp.path().join("target");
        let beside = temp.path().join("pandra-guest");
        fs::write(&guest, b"the guest").expect("write");
        fs::write(&target, b"the link's target").expect("write");
        symlink(&target, &beside).expect("link");

        place(&guest, &beside).expect("placed");

        assert_eq!(fs::read(&target).expect("read"), b"the link's target");
        assert!(fs::symlink_metadata(&beside).expect("stat").is_file());
        assert_eq!(fs::read(&beside).expect("read"), b"the guest");
    }

    #[test]
    fn placing_the_guest_spares_the_target_of_a_link_at_the_temporary_name() {
        let temp = TempDir::new();
        let guest = temp.path().join("guest");
        let target = temp.path().join("target");
        let beside = temp.path().join("pandra-guest");
        fs::write(&guest, b"the guest").expect("write");
        fs::write(&target, b"the link's target").expect("write");
        symlink(
            &target,
            temp.path()
                .join(format!(".pandra-guest.{}", std::process::id())),
        )
        .expect("link");

        place(&guest, &beside).expect("placed");

        assert_eq!(fs::read(&target).expect("read"), b"the link's target");
        assert_eq!(fs::read(&beside).expect("read"), b"the guest");
    }
}
