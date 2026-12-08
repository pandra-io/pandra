//! Codex's releases on GitHub: the files of each platform's build, the checksum line that
//! verifies the package, the package's own description, and the oldest verifiable version.

use std::fs;
use std::path::Path;

use pandra_harness::Adapter;
use pandra_harness::managed::{
    Arch, ArtifactDigest, Expected, Libc, Os, PackageLayout, Platform, ReleaseFiles, ReleaseHosts,
    Releases, release_version,
};
use pandra_harness_codex::CODEX;

fn releases() -> &'static dyn Releases {
    CODEX.releases().expect("Codex has managed releases")
}

fn sums() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/releases/0.167.1/codex-package_SHA256SUMS");
    fs::read(path).expect("the recorded checksum file")
}

#[test]
fn each_platform_gets_its_package() {
    let hosts = releases().hosts();
    let version = release_version("0.167.1").expect("version");
    let sums =
        "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package_SHA256SUMS";
    let rows = [
        (
            Os::MacOs,
            Arch::Aarch64,
            "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-aarch64-apple-darwin.tar.gz",
            "codex-package-aarch64-apple-darwin.tar.gz",
        ),
        (
            Os::MacOs,
            Arch::X86_64,
            "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-x86_64-apple-darwin.tar.gz",
            "codex-package-x86_64-apple-darwin.tar.gz",
        ),
        (
            Os::Linux(Libc::Glibc),
            Arch::X86_64,
            "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-x86_64-unknown-linux-musl.tar.gz",
            "codex-package-x86_64-unknown-linux-musl.tar.gz",
        ),
        (
            Os::Linux(Libc::Musl),
            Arch::X86_64,
            "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-x86_64-unknown-linux-musl.tar.gz",
            "codex-package-x86_64-unknown-linux-musl.tar.gz",
        ),
        (
            Os::Linux(Libc::Glibc),
            Arch::Aarch64,
            "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-aarch64-unknown-linux-musl.tar.gz",
            "codex-package-aarch64-unknown-linux-musl.tar.gz",
        ),
        (
            Os::Linux(Libc::Musl),
            Arch::Aarch64,
            "https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-aarch64-unknown-linux-musl.tar.gz",
            "codex-package-aarch64-unknown-linux-musl.tar.gz",
        ),
    ];
    for (os, arch, artifact_url, artifact_name) in rows {
        let build = releases().build(Platform { os, arch }).expect("a build");

        let files = releases().release(&hosts, &version, build);

        assert_eq!(build.entry, "bin/codex", "{artifact_name}");
        assert_eq!(
            files,
            ReleaseFiles {
                checksums_url: sums.to_owned(),
                artifact_url: artifact_url.to_owned(),
                artifact_name: artifact_name.to_owned(),
            },
            "{artifact_name}"
        );
        assert_eq!(
            releases().stable_url(&hosts, build),
            "https://api.github.com/repos/openai/codex/releases/latest",
            "{artifact_name}"
        );
    }
    assert_eq!(
        hosts,
        ReleaseHosts {
            api: "https://api.github.com".to_owned(),
            downloads: "https://github.com".to_owned(),
        }
    );
}

#[test]
fn the_checksum_line_of_the_platforms_package_is_expected() {
    let version = release_version("0.167.1").expect("version");
    let linux = Platform {
        os: Os::Linux(Libc::Glibc),
        arch: Arch::X86_64,
    };
    let build = releases().build(linux).expect("a build");
    let files = releases().release(&releases().hosts(), &version, build);

    let expected = releases().expected(&files, &version, build, &sums());

    assert_eq!(
        expected,
        Ok(Expected {
            digest: ArtifactDigest::Sha256([
                0xa9, 0x45, 0xdf, 0x3d, 0xf8, 0x3e, 0x84, 0x9d, 0xd7, 0xb7, 0x47, 0x87, 0xe2, 0x7f,
                0x8a, 0x45, 0x9c, 0x19, 0x46, 0xb0, 0xe3, 0xaf, 0xe3, 0xdc, 0x8e, 0xef, 0x8a, 0x8d,
                0x18, 0x45, 0xfd, 0x4f,
            ]),
            size: None,
            artifact_url: None,
        })
    );
}

#[test]
fn the_package_describes_the_version_and_build_it_was_installed_as() {
    let version = release_version("0.167.1").expect("version");
    let build = releases()
        .build(Platform {
            os: Os::Linux(Libc::Glibc),
            arch: Arch::X86_64,
        })
        .expect("a build");
    let package = |version: &str, target: &str, entrypoint: &str| {
        format!(
            r#"{{"layoutVersion":1,"version":"{version}","target":"{target}","variant":"codex","entrypoint":"{entrypoint}"}}"#
        )
    };
    let rows = [
        (
            "as installed",
            package("0.167.1", "x86_64-unknown-linux-musl", "bin/codex"),
            true,
        ),
        (
            "another version",
            package("0.166.0", "x86_64-unknown-linux-musl", "bin/codex"),
            false,
        ),
        (
            "another target",
            package("0.167.1", "aarch64-unknown-linux-musl", "bin/codex"),
            false,
        ),
        (
            "another entry",
            package("0.167.1", "x86_64-unknown-linux-musl", "bin/sh"),
            false,
        ),
        ("not JSON", "{".to_owned(), false),
    ];
    for (name, json, accepted) in rows {
        let checked = releases().check_package(json.as_bytes(), &version, build);
        assert_eq!(checked.is_ok(), accepted, "{name}: {checked:?}");
    }
    assert_eq!(
        releases().layout(),
        PackageLayout::TarGz {
            required: &["bin/codex-code-mode-host", "codex-path/rg"],
            manifest: Some("codex-package.json"),
        }
    );
}

#[test]
fn the_newest_version_comes_from_its_tag() {
    let parsed = releases().parse_pointer(br#"{"tag_name":"rust-v0.167.1","name":"0.167.1"}"#);

    assert_eq!(parsed, Ok(release_version("0.167.1").expect("version")));
}
