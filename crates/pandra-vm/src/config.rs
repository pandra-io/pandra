//! What a machine is made of, and the checks that run before the framework sees it.

use std::fs::File;
use std::io::{self, Read as _};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use crate::error::{ConfigPart, VmError};

/// The kernel's command line: the kernel passes what follows `--` to `/init` as its arguments, so
/// the RAM disk's Pandra runs `__guest init`.
pub const KERNEL_COMMAND_LINE: &str = "console=hvc0 quiet panic=-1 -- __guest init";

/// Where an arm64 Linux `Image` keeps its magic number, and the magic itself (`ARMd`), as the
/// kernel's `Documentation/arch/arm64/booting.rst` gives them.
const IMAGE_MAGIC_OFFSET: usize = 0x38;
const IMAGE_MAGIC: &[u8; 4] = b"ARMd";
/// The bytes of the kernel's head that hold the magic.
const IMAGE_HEAD_BYTES: u64 = 0x3C;

/// One mebibyte, the unit the framework's memory sizes are whole multiples of.
const MIB: u64 = 1 << 20;

/// A machine to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineConfig {
    /// The uncompressed arm64 kernel `Image`.
    pub kernel: PathBuf,
    /// The initial RAM disk.
    pub initrd: PathBuf,
    /// The kernel's command line, [`KERNEL_COMMAND_LINE`] outside tests.
    pub command_line: String,
    /// The virtual CPUs, clamped to what the host allows.
    pub cpus: u32,
    /// The memory in bytes, rounded up to whole MiB and clamped to what the host allows.
    pub memory_bytes: u64,
    /// The raw disk image the guest boots from.
    pub disk: PathBuf,
    /// The tag of the one virtiofs device, which the guest mounts by.
    pub share_tag: String,
    /// The directories the device shares, each under its name.
    pub shares: Vec<Share>,
    /// Whether the machine gets a network device on a datagram socket pair.
    pub network: bool,
}

/// A host directory the guest sees under `name` on the virtiofs device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// The directory's name on the device.
    pub name: String,
    /// The host directory.
    pub path: PathBuf,
    /// Whether the guest may only read it, enforced by the host's side of the device.
    pub read_only: bool,
}

/// What the host allows a machine, and what it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostLimits {
    /// The framework's range of virtual CPUs.
    pub cpus: RangeInclusive<u32>,
    /// The framework's range of memory, in bytes.
    pub memory_bytes: RangeInclusive<u64>,
    /// The host's CPU cores.
    pub host_cpus: u32,
    /// The host's memory, in bytes.
    pub host_memory_bytes: u64,
}

impl HostLimits {
    /// `cpus` and `memory_bytes` as the framework takes them: memory rounded up to whole MiB, then
    /// both moved into their ranges.
    #[must_use]
    pub fn clamp(&self, cpus: u32, memory_bytes: u64) -> (u32, u64) {
        let rounded = memory_bytes.div_ceil(MIB).saturating_mul(MIB);
        (
            cpus.clamp(*self.cpus.start(), *self.cpus.end()),
            rounded.clamp(*self.memory_bytes.start(), *self.memory_bytes.end()),
        )
    }
}

/// Checks that `kernel` is an uncompressed arm64 Linux `Image`, which the framework boots, rather
/// than a compressed kernel, whose refusal by the framework does not say why.
///
/// # Errors
///
/// [`VmError::KernelNotAnImage`] when the file is too short or has no `ARMd` magic, and
/// [`VmError::InvalidConfig`] for the kernel when it cannot be read.
pub fn check_kernel_image(kernel: &Path) -> Result<(), VmError> {
    let unreadable = |error: io::Error| VmError::InvalidConfig {
        part: ConfigPart::Kernel,
        message: format!("cannot read {}: {error}", kernel.display()),
    };
    let mut head = Vec::new();
    File::open(kernel)
        .and_then(|file| file.take(IMAGE_HEAD_BYTES).read_to_end(&mut head))
        .map_err(unreadable)?;
    if head.get(IMAGE_MAGIC_OFFSET..) == Some(IMAGE_MAGIC.as_slice()) {
        Ok(())
    } else {
        Err(VmError::KernelNotAnImage {
            path: kernel.to_path_buf(),
        })
    }
}

/// Whether the XML that `codesign -d --entitlements - --xml` prints grants the virtualization
/// entitlement: its key followed by `<true/>`, with ASCII whitespace removed so a line break
/// between them does not matter.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn entitlement_granted(xml: &[u8]) -> bool {
    const GRANTED: &[u8] = b"<key>com.apple.security.virtualization</key><true/>";
    let compact: Vec<u8> = xml
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    compact
        .windows(GRANTED.len())
        .any(|window| window == GRANTED)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pandra_test_support::TempDir;

    use super::*;

    /// A row's name, the kernel's bytes or none for a missing file, and what the check gives.
    type KernelRow = (&'static str, Option<Vec<u8>>, Result<(), &'static str>);

    #[test]
    fn kernel_magic() {
        let temp = TempDir::new();
        let mut image = vec![0_u8; 0x40];
        image[0x38..0x3C].copy_from_slice(b"ARMd");
        let mut gzip = image.clone();
        gzip[..2].copy_from_slice(&[0x1f, 0x8b]);
        gzip[0x38..0x3C].copy_from_slice(&[0, 0, 0, 0]);
        let short = image[..0x3B].to_vec();
        // Another compression, such as zstd, with neither gzip's header nor the magic.
        let mut zstd = vec![0_u8; 0x40];
        zstd[..4].copy_from_slice(&[0x28, 0xb5, 0x2f, 0xfd]);
        let rows: [KernelRow; 5] = [
            ("image", Some(image), Ok(())),
            ("gzip", Some(gzip), Err("not an image")),
            ("zstd", Some(zstd), Err("not an image")),
            ("short", Some(short), Err("not an image")),
            ("missing", None, Err("unreadable")),
        ];
        for (name, contents, expected) in rows {
            let path = temp.path().join(name);
            if let Some(contents) = contents {
                fs::write(&path, contents).expect("write the kernel");
            }
            let got = match check_kernel_image(&path) {
                Ok(()) => Ok(()),
                Err(VmError::KernelNotAnImage { path: named }) if named == path => {
                    Err("not an image")
                }
                Err(VmError::InvalidConfig {
                    part: ConfigPart::Kernel,
                    ..
                }) => Err("unreadable"),
                Err(other) => panic!("{name}: {other:?}"),
            };
            assert_eq!(got, expected, "{name}");
        }
    }

    #[test]
    fn clamp() {
        const GIB: u64 = 1 << 30;
        let limits = HostLimits {
            cpus: 1..=8,
            memory_bytes: 128 * MIB..=16 * GIB,
            host_cpus: 10,
            host_memory_bytes: 32 * GIB,
        };
        let rows = [
            ("zero", (0, 0), (1, 128 * MIB)),
            ("past the range", (64, 64 * GIB), (8, 16 * GIB)),
            ("a byte past a MiB", (2, GIB + 1), (2, GIB + MIB)),
            ("inside", (4, 4 * GIB), (4, 4 * GIB)),
        ];
        for (name, (cpus, memory), expected) in rows {
            assert_eq!(limits.clamp(cpus, memory), expected, "{name}");
        }
    }

    #[test]
    fn entitlement_rows() {
        let rows: [(&str, &[u8], bool); 5] = [
            (
                "one line",
                b"<dict><key>com.apple.security.virtualization</key><true/></dict>",
                true,
            ),
            (
                "across a line break",
                b"<dict>\n\t<key>com.apple.security.virtualization</key>\n\t<true/>\n</dict>",
                true,
            ),
            (
                "false",
                b"<dict><key>com.apple.security.virtualization</key><false/></dict>",
                false,
            ),
            (
                "another key",
                b"<dict><key>com.apple.security.cs.debugger</key><true/></dict>",
                false,
            ),
            ("empty", b"", false),
        ];
        for (name, xml, expected) in rows {
            assert_eq!(entitlement_granted(xml), expected, "{name}");
        }
    }
}
