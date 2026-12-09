//! The machine a managed harness runs on.

use std::fs;
use std::path::Path;
use std::str::FromStr;

/// The machine a managed harness runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platform {
    /// The operating system, with the C library on Linux.
    pub os: Os,
    /// The processor architecture.
    pub arch: Arch,
}

/// An operating system a managed harness can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    /// macOS.
    MacOs,
    /// Linux, with the C library the system uses.
    Linux(Libc),
}

/// A processor architecture a managed harness can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    /// x86-64.
    X86_64,
    /// 64-bit ARM.
    Aarch64,
}

/// The C library of a Linux system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Libc {
    /// The GNU C library.
    Glibc,
    /// musl, as on Alpine.
    Musl,
}

impl Platform {
    /// The guest's platform: Linux with glibc (the base image is Debian) on 64-bit ARM; a vendor
    /// with one Linux build for both C libraries returns it for this platform too.
    pub const LINUX_ARM64: Platform = Platform {
        os: Os::Linux(Libc::Glibc),
        arch: Arch::Aarch64,
    };

    /// The name `--platform` takes and the store's directories end in: `linux-arm64` for
    /// [`Platform::LINUX_ARM64`], `None` for every other platform.
    pub fn name(self) -> Option<&'static str> {
        (self == Self::LINUX_ARM64).then_some(LINUX_ARM64_NAME)
    }

    /// The name the release builds of Claude Code and Pi give this platform, such as
    /// `linux-x64-musl`.
    pub fn label(self) -> &'static str {
        match (self.os, self.arch) {
            (Os::MacOs, Arch::Aarch64) => "darwin-arm64",
            (Os::MacOs, Arch::X86_64) => "darwin-x64",
            (Os::Linux(Libc::Glibc), Arch::X86_64) => "linux-x64",
            (Os::Linux(Libc::Glibc), Arch::Aarch64) => "linux-arm64",
            (Os::Linux(Libc::Musl), Arch::X86_64) => "linux-x64-musl",
            (Os::Linux(Libc::Musl), Arch::Aarch64) => "linux-arm64-musl",
        }
    }

    /// Pandra's own target plus the C library found under `root` (`/` in production): musl when
    /// `lib/libc.musl-<arch>.so.1` exists, else glibc. `None` on an operating system or
    /// architecture that [`Os`] and [`Arch`] do not name.
    ///
    /// Pandra's own architecture decides, so an x86-64 Pandra under Rosetta installs the x86-64
    /// build. The file is the one Claude Code's installer checks; Debian's `musl` package installs
    /// only the loader, so such a glibc system keeps the glibc build.
    pub fn detect(root: &Path) -> Option<Platform> {
        let (arch, musl_libc) = if cfg!(target_arch = "x86_64") {
            (Arch::X86_64, "lib/libc.musl-x86_64.so.1")
        } else if cfg!(target_arch = "aarch64") {
            (Arch::Aarch64, "lib/libc.musl-aarch64.so.1")
        } else {
            return None;
        };
        let os = if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(target_os = "linux") {
            // `metadata` follows links, as Alpine's file may be one.
            if fs::metadata(root.join(musl_libc)).is_ok() {
                Os::Linux(Libc::Musl)
            } else {
                Os::Linux(Libc::Glibc)
            }
        } else {
            return None;
        };
        Some(Platform { os, arch })
    }
}

/// The name of [`Platform::LINUX_ARM64`].
const LINUX_ARM64_NAME: &str = "linux-arm64";

impl FromStr for Platform {
    type Err = ParsePlatformError;

    /// `linux-arm64`, the one platform a harness is installed for besides the host's.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text == LINUX_ARM64_NAME {
            Ok(Self::LINUX_ARM64)
        } else {
            Err(ParsePlatformError)
        }
    }
}

/// A text is not a platform a harness can be installed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the only platform is linux-arm64")]
pub struct ParsePlatformError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_the_release_builds_names() {
        let rows = [
            (Os::MacOs, Arch::Aarch64, "darwin-arm64"),
            (Os::MacOs, Arch::X86_64, "darwin-x64"),
            (Os::Linux(Libc::Glibc), Arch::X86_64, "linux-x64"),
            (Os::Linux(Libc::Glibc), Arch::Aarch64, "linux-arm64"),
            (Os::Linux(Libc::Musl), Arch::X86_64, "linux-x64-musl"),
            (Os::Linux(Libc::Musl), Arch::Aarch64, "linux-arm64-musl"),
        ];
        for (os, arch, label) in rows {
            assert_eq!(Platform { os, arch }.label(), label, "{os:?} {arch:?}");
        }
    }
}
