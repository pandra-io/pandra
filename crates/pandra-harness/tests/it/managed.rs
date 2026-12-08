//! Managed harnesses: which versions they take and which platform build they install.

#[cfg(target_os = "linux")]
use std::fs;

#[cfg(target_os = "linux")]
use pandra_harness::managed::Libc;
use pandra_harness::managed::{Arch, Os, ParsePlatformError, Platform, release_version};
#[cfg(target_os = "linux")]
use pandra_test_support::TempDir;

/// The loader file name of Pandra's own architecture, as Alpine and Debian name it.
#[cfg(target_os = "linux")]
fn arch_name() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    }
}

#[cfg(target_os = "linux")]
#[test]
fn platform_detection_reads_the_musl_libc() {
    let musl_libc = format!("lib/libc.musl-{}.so.1", arch_name());
    let musl_loader = format!("lib/ld-musl-{}.so.1", arch_name());
    let rows: [(&str, &[&str], Os); 3] = [
        ("alpine", &[musl_libc.as_str()], Os::Linux(Libc::Musl)),
        (
            "debian with the musl package",
            &[musl_loader.as_str()],
            Os::Linux(Libc::Glibc),
        ),
        ("nothing", &[], Os::Linux(Libc::Glibc)),
    ];
    for (name, files, expected) in rows {
        let root = TempDir::new();
        for file in files {
            let path = root.path().join(file);
            fs::create_dir_all(path.parent().expect("a file has a parent")).expect("create lib");
            fs::write(&path, b"").expect("write the file");
        }
        let platform = Platform::detect(root.path()).expect("Linux is a known platform");
        assert_eq!(platform.os, expected, "{name}");
    }
}

#[test]
fn release_versions_are_x_y_z() {
    assert_eq!(
        release_version("2.1.311").map(|version| version.as_str().to_owned()),
        Ok("2.1.311".to_owned())
    );
    for text in [
        "2.1.311-beta.1",
        "2.1.311+build.5",
        "2.1",
        "v2.1.311",
        "2.1.0311",
    ] {
        assert!(release_version(text).is_err(), "{text} is not a release");
    }
}

#[test]
fn platform_names() {
    assert_eq!("linux-arm64".parse::<Platform>(), Ok(Platform::LINUX_ARM64));
    for refused in ["linux", "macos-arm64"] {
        assert_eq!(
            refused.parse::<Platform>(),
            Err(ParsePlatformError),
            "{refused}"
        );
    }
    assert_eq!(Platform::LINUX_ARM64.name(), Some("linux-arm64"));
    let mac = Platform {
        os: Os::MacOs,
        arch: Arch::Aarch64,
    };
    assert_eq!(mac.name(), None);
}
