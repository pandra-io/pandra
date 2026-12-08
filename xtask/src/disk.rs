//! Frees disk space before a build: when the file system that holds the build output is nearly
//! full, removes the workspace crates' build output and keeps the third-party crates', so the
//! next build rebuilds only the workspace. Cargo keeps the output of each earlier version of a
//! workspace crate next to the current one, so a `target/` that checks many trees outgrows a
//! session's disk allowance.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::{cargo, say, workspace_root};

/// The free space, in KiB, below which [`make_room`] cleans: a clean full check takes about
/// 4 GB of build output, with room to spare.
const LOW_KIB: u64 = 6 * 1024 * 1024;

/// Removes the workspace crates' build output, xtask's own included, when less than
/// [`LOW_KIB`] is free on the file system of the build directory, saying so before and after.
/// Says nothing when enough is free, and one line when the free space cannot be read; it never
/// fails the command.
pub(crate) fn make_room() {
    let (dir, before) = match free_space() {
        Ok(found) => found,
        Err(reason) => {
            say(&format!("xtask: skipping the free-space check: {reason}"));
            return;
        }
    };
    if before >= LOW_KIB {
        return;
    }
    say(&format!(
        "xtask: only {} free on the disk of {}; removing the workspace crates' build output (cargo clean --workspace)",
        gib(before),
        dir.display()
    ));
    let cleaned = Command::new(cargo())
        .args(["clean", "--workspace", "--quiet"])
        .current_dir(workspace_root())
        .status();
    match cleaned {
        Ok(status) if status.success() => match free_space() {
            Ok((_, after)) => say(&format!("xtask: {} free after the clean", gib(after))),
            Err(reason) => say(&format!(
                "xtask: cannot read the free space after the clean: {reason}"
            )),
        },
        Ok(status) => say(&format!(
            "xtask: cargo clean failed ({status}); building anyway"
        )),
        Err(error) => say(&format!("xtask: cannot run cargo clean: {error}")),
    }
}

/// The build directory Cargo uses for this workspace, and the KiB free on its file system.
fn free_space() -> Result<(PathBuf, u64), String> {
    let metadata = Command::new(cargo())
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(workspace_root())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run cargo metadata: {error}"))?;
    if !metadata.status.success() {
        return Err(format!("cargo metadata failed ({})", metadata.status));
    }
    let dir = build_directory(&metadata.stdout).ok_or("cargo metadata names no build directory")?;
    // A fresh checkout has no build directory yet; its file system is the nearest parent's.
    let existing = dir
        .ancestors()
        .find(|path| path.exists())
        .unwrap_or(Path::new("/"));
    let df = Command::new("df")
        .arg("-Pk")
        .arg(existing)
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run df: {error}"))?;
    if !df.status.success() {
        return Err(format!("df failed ({})", df.status));
    }
    let free = available_kib(&String::from_utf8_lossy(&df.stdout))
        .ok_or("df printed no available space")?;
    Ok((dir, free))
}

/// The directory where Cargo puts the intermediate build output, from `cargo metadata` JSON:
/// `build_directory`, which `build.build-dir` can set apart from the target directory, or
/// `target_directory` where Cargo does not report it.
pub(crate) fn build_directory(metadata: &[u8]) -> Option<PathBuf> {
    let metadata: Value = serde_json::from_slice(metadata).ok()?;
    let field = |key| metadata.get(key).and_then(Value::as_str);
    field("build_directory")
        .or_else(|| field("target_directory"))
        .map(PathBuf::from)
}

/// The KiB available in the output of `df -Pk`: the fourth field of its second line, whose fields
/// POSIX fixes.
pub(crate) fn available_kib(df: &str) -> Option<u64> {
    df.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
}

/// `kib` in GiB with one decimal, rounded down, as `4.2 GiB`.
fn gib(kib: u64) -> String {
    let tenths = kib * 10 / (1024 * 1024);
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{available_kib, build_directory};

    #[test]
    fn the_available_space_is_read_from_posix_df_output() {
        let rows = [
            (
                "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda 264212084 18850912 21465040 47% /\n",
                Some(21_465_040),
            ),
            ("df: /missing: No such file or directory\n", None),
        ];
        for (output, available) in rows {
            assert_eq!(available_kib(output), available, "{output}");
        }
    }

    #[test]
    fn the_build_directory_is_preferred_to_the_target_directory() {
        let rows = [
            (
                r#"{"target_directory":"/w/target","build_directory":"/w/build"}"#,
                Some("/w/build"),
            ),
            (r#"{"target_directory":"/w/target"}"#, Some("/w/target")),
            (r#"{"packages":[]}"#, None),
        ];
        for (metadata, dir) in rows {
            assert_eq!(
                build_directory(metadata.as_bytes()),
                dir.map(PathBuf::from),
                "{metadata}"
            );
        }
    }
}
