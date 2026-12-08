//! Antigravity CLI's update server: one manifest per platform naming the newest version, its
//! archive's URL, and the archive's SHA-512.

use pandra_harness::managed::{
    Arch, ArtifactDigest, Expected, ExpectedError, Libc, Os, Platform, ReleaseHosts, Releases,
    VendorBuild, release_version,
};
use pandra_harness_antigravity::release::ANTIGRAVITY_RELEASES;

/// The `linux_amd64` manifest of 1.5.24 (see `releases/README.md`).
const MANIFEST: &[u8] = include_bytes!("../releases/1.5.24/linux_amd64.json");

/// The update server.
const API: &str = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app";

/// The archive the manifest names.
const ARCHIVE: &str = "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.24-5270640559783936/linux-x64/cli_linux_x64.tar.gz";

/// The archive's SHA-512, as the manifest gives it.
const ARCHIVE_SHA512: &str = "00366289579d1e30e65a8b98ffff59ede938f3c2faf0b216701e2c78f0e9b71406026a93fced86aec98746e52f4c509cf7f5a2a96831d0441de1f34da1e20fe4";

fn linux_amd64() -> VendorBuild {
    ANTIGRAVITY_RELEASES
        .build(Platform {
            os: Os::Linux(Libc::Glibc),
            arch: Arch::X86_64,
        })
        .expect("a build")
}

#[test]
fn each_platform_has_its_own_manifest() {
    let hosts = ANTIGRAVITY_RELEASES.hosts();
    let version = release_version("1.5.24").expect("a version");
    let rows = [
        (Os::MacOs, Arch::Aarch64, "darwin_arm64"),
        (Os::MacOs, Arch::X86_64, "darwin_amd64"),
        (Os::Linux(Libc::Glibc), Arch::X86_64, "linux_amd64"),
        (Os::Linux(Libc::Glibc), Arch::Aarch64, "linux_arm64"),
        (Os::Linux(Libc::Musl), Arch::X86_64, "linux_amd64_musl"),
        (Os::Linux(Libc::Musl), Arch::Aarch64, "linux_arm64_musl"),
    ];
    for (os, arch, name) in rows {
        let build = ANTIGRAVITY_RELEASES
            .build(Platform { os, arch })
            .expect("a build");
        let manifest = format!("{API}/manifests/{name}.json");
        assert_eq!(
            (
                build.entry,
                ANTIGRAVITY_RELEASES.stable_url(&hosts, build),
                ANTIGRAVITY_RELEASES
                    .release(&hosts, &version, build)
                    .checksums_url,
            ),
            ("antigravity", manifest.clone(), manifest),
            "{name}"
        );
    }
}

#[test]
fn the_manifest_names_the_newest_version() {
    assert_eq!(
        ANTIGRAVITY_RELEASES.parse_pointer(MANIFEST),
        Ok(release_version("1.5.24").expect("a version"))
    );
}

#[test]
fn the_manifest_describes_only_its_own_version() {
    let hosts = ANTIGRAVITY_RELEASES.hosts();
    let build = linux_amd64();
    let newest = release_version("1.5.24").expect("a version");
    let files = ANTIGRAVITY_RELEASES.release(&hosts, &newest, build);
    let sha512: [u8; 64] = std::array::from_fn(|index| {
        u8::from_str_radix(&ARCHIVE_SHA512[index * 2..index * 2 + 2], 16).expect("a literal byte")
    });
    assert_eq!(
        ANTIGRAVITY_RELEASES.expected(&files, &newest, build, MANIFEST),
        Ok(Expected {
            digest: ArtifactDigest::Sha512(Box::new(sha512)),
            size: None,
            artifact_url: Some(ARCHIVE.to_owned()),
        })
    );

    let older = release_version("1.5.23").expect("a version");
    let files = ANTIGRAVITY_RELEASES.release(&hosts, &older, build);
    assert_eq!(
        ANTIGRAVITY_RELEASES.expected(&files, &older, build, MANIFEST),
        Err(ExpectedError::NotOffered { newest })
    );
}

#[test]
fn a_manifest_without_a_sha512_is_invalid() {
    let version = release_version("1.5.24").expect("a version");
    let build = linux_amd64();
    let files = ANTIGRAVITY_RELEASES.release(&ANTIGRAVITY_RELEASES.hosts(), &version, build);
    let manifest = br#"{"version": "1.5.24", "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.24-1/linux-x64/cli_linux_x64.tar.gz", "sha512": "0036"}"#;
    assert!(
        matches!(
            ANTIGRAVITY_RELEASES.expected(&files, &version, build, manifest),
            Err(ExpectedError::Invalid(_))
        ),
        "a short sha512 is refused"
    );
}

#[test]
fn the_archive_url_must_lie_under_the_download_prefix() {
    let google = ANTIGRAVITY_RELEASES.hosts();
    let rows = [
        ("the manifest's archive", ARCHIVE, true),
        (
            "another host",
            "https://storage.example.com/antigravity-public/antigravity-cli/1.5.24-1/a.tar.gz",
            false,
        ),
        (
            "plain http",
            "http://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.24-1/a.tar.gz",
            false,
        ),
        (
            "outside the prefix",
            "https://storage.googleapis.com/other-bucket/antigravity-cli/1.5.24-1/a.tar.gz",
            false,
        ),
        (
            "a .. segment",
            "https://storage.googleapis.com/antigravity-public/antigravity-cli/../../other-bucket/a.tar.gz",
            false,
        ),
        (
            "an encoded .. segment",
            "https://storage.googleapis.com/antigravity-public/antigravity-cli/%2e%2e/%2E%2E/other-bucket/a.tar.gz",
            false,
        ),
        (
            "a query",
            "https://storage.googleapis.com/antigravity-public/antigravity-cli/a.tar.gz?x=1",
            false,
        ),
    ];
    for (label, url, accepted) in rows {
        assert_eq!(
            ANTIGRAVITY_RELEASES
                .check_artifact_url(&google, url)
                .is_ok(),
            accepted,
            "{label}"
        );
    }

    let local = ReleaseHosts {
        api: "http://127.0.0.1:9".to_owned(),
        downloads: "http://127.0.0.1:9".to_owned(),
    };
    assert_eq!(
        ANTIGRAVITY_RELEASES.check_artifact_url(
            &local,
            "http://127.0.0.1:9/antigravity-public/antigravity-cli/1.5.25-1/linux-x64/cli_linux_x64.tar.gz"
        ),
        Ok(())
    );
}
