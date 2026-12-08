//! Claude Code's release bucket: its builds, the `stable` pointer, and the manifest check.

use pandra_harness::managed::{Arch, ArtifactDigest, Libc, Os, Platform, release_version};
use pandra_harness_claude::release::{
    Expected, ReleaseError, build, parse_pointer, verify_manifest,
};

/// A build's extra variables.
type Env = &'static [(&'static str, &'static str)];
/// What a row expects of the error.
type Check = fn(&ReleaseError) -> bool;

/// The manifest Claude Code's bucket served for 2.1.311 (see `releases/README.md`).
const MANIFEST: &str = include_str!("../releases/2.1.311/manifest.json");

#[test]
fn builds_per_platform() {
    let musl_env: Env = &[("USE_BUILTIN_RIPGREP", "0")];
    let rows: [(Os, Arch, &str, Env); 6] = [
        (Os::MacOs, Arch::Aarch64, "darwin-arm64", &[]),
        (Os::MacOs, Arch::X86_64, "darwin-x64", &[]),
        (Os::Linux(Libc::Glibc), Arch::X86_64, "linux-x64", &[]),
        (Os::Linux(Libc::Glibc), Arch::Aarch64, "linux-arm64", &[]),
        (
            Os::Linux(Libc::Musl),
            Arch::X86_64,
            "linux-x64-musl",
            musl_env,
        ),
        (
            Os::Linux(Libc::Musl),
            Arch::Aarch64,
            "linux-arm64-musl",
            musl_env,
        ),
    ];
    for (os, arch, name, env) in rows {
        let found = build(Platform { os, arch }).expect("every named platform has a build");
        assert_eq!(
            (found.name, found.entry, found.env),
            (name, "claude", env),
            "{name}"
        );
    }
}

#[test]
fn pointer_parses_one_version_line() {
    let version = parse_pointer(b"2.1.311\n").expect("one version line");
    assert_eq!(version.as_str(), "2.1.311");
    let rows: [(&str, &[u8]); 4] = [
        ("65 bytes", &[b'1'; 65]),
        ("two lines", b"2.1.311\n2.1.310\n"),
        ("a pre-release", b"2.1.311-beta.1\n"),
        ("not UTF-8", b"\xff\n"),
    ];
    for (name, body) in rows {
        assert!(
            matches!(parse_pointer(body), Err(ReleaseError::Pointer { .. })),
            "{name}"
        );
    }
}

/// The recorded manifest with one change made by `edit`.
fn edited(edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
    let mut value: serde_json::Value =
        serde_json::from_str(MANIFEST).expect("the recording is JSON");
    edit(&mut value);
    serde_json::to_vec(&value).expect("a value serializes")
}

#[test]
fn verify_manifest_checks_everything() {
    let version = release_version("2.1.311").expect("a release");
    let linux = build(Platform {
        os: Os::Linux(Libc::Glibc),
        arch: Arch::X86_64,
    })
    .expect("linux-x64");
    // The literal is the linux-x64 checksum of the recording, 86dc1fcc...8489ada.
    assert_eq!(
        verify_manifest(&version, linux, MANIFEST.as_bytes()).expect("the real manifest passes"),
        Expected {
            digest: ArtifactDigest::Sha256([
                0x86, 0xdc, 0x1f, 0xcc, 0x69, 0x49, 0x81, 0x59, 0xea, 0xf1, 0x5f, 0x44, 0x66, 0x13,
                0xe8, 0x47, 0x01, 0x0f, 0x90, 0x36, 0xbf, 0xbb, 0xdf, 0xfd, 0x4c, 0x49, 0x35, 0x0b,
                0xe8, 0x48, 0x9a, 0xda
            ]),
            size: Some(293_776_752),
            artifact_url: None,
        }
    );

    let rows: [(&str, Vec<u8>, Check); 8] = [
        (
            "another version",
            edited(|v| v["version"] = "2.1.310".into()),
            |e| matches!(e, ReleaseError::ManifestVersion { found, requested } if found == "2.1.310" && requested == "2.1.311"),
        ),
        (
            "no platform entry",
            edited(|v| {
                v["platforms"]
                    .as_object_mut()
                    .expect("platforms")
                    .remove("linux-x64");
            }),
            |e| {
                matches!(
                    e,
                    ReleaseError::PlatformMissing {
                        platform: "linux-x64"
                    }
                )
            },
        ),
        (
            "uppercase checksum",
            edited(|v| {
                v["platforms"]["linux-x64"]["checksum"] =
                    "86DC1FCC69498159EAF15F446613E847010F9036BFBBDFFD4C49350BE8489ADA".into();
            }),
            |e| matches!(e, ReleaseError::ManifestEntry { .. }),
        ),
        (
            "size one past 512 MiB",
            edited(|v| {
                v["platforms"]["linux-x64"]["size"] = (512u64 * 1024 * 1024 + 1).into();
            }),
            |e| matches!(e, ReleaseError::ManifestEntry { .. }),
        ),
        (
            "size zero",
            edited(|v| {
                v["platforms"]["linux-x64"]["size"] = 0.into();
            }),
            |e| matches!(e, ReleaseError::ManifestEntry { .. }),
        ),
        (
            "another binary",
            edited(|v| {
                v["platforms"]["linux-x64"]["binary"] = "claude.exe".into();
            }),
            |e| matches!(e, ReleaseError::ManifestEntry { .. }),
        ),
        (
            "no version",
            edited(|v| {
                v.as_object_mut().expect("an object").remove("version");
            }),
            |e| matches!(e, ReleaseError::ManifestVersion { .. }),
        ),
        ("not JSON", b"<Error/>".to_vec(), |e| {
            matches!(e, ReleaseError::ManifestJson(_))
        }),
    ];
    for (name, manifest, expected) in rows {
        let error = verify_manifest(&version, linux, &manifest).expect_err(name);
        assert!(expected(&error), "{name}: {error:?}");
    }
}
