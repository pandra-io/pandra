//! Pi's releases on GitHub: the archive of each platform and its digest in `SHA256SUMS`.

use pandra_harness::managed::{
    Arch, ArtifactDigest, Libc, Os, Platform, ReleaseFiles, Releases, StepCommand, release_version,
};
use pandra_harness_pi::release::PI_RELEASES;

/// The `SHA256SUMS` of Pi 1.5.2's release (see `releases/README.md`).
const SUMS: &[u8] = include_bytes!("../releases/1.5.2/SHA256SUMS");

#[test]
fn archives_per_platform() {
    let version = release_version("1.5.2").expect("a version");
    let hosts = PI_RELEASES.hosts();
    let base = "https://github.com/earendil-works/pi/releases/download/v1.5.2";
    let rows = [
        (Os::MacOs, Arch::Aarch64, "pi-darwin-arm64.tar.gz"),
        (Os::MacOs, Arch::X86_64, "pi-darwin-x64.tar.gz"),
        (Os::Linux(Libc::Glibc), Arch::X86_64, "pi-linux-x64.tar.gz"),
        (
            Os::Linux(Libc::Glibc),
            Arch::Aarch64,
            "pi-linux-arm64.tar.gz",
        ),
    ];
    for (os, arch, archive) in rows {
        let build = PI_RELEASES
            .build(Platform { os, arch })
            .expect("a build for the platform");
        assert_eq!(build.entry, "pi/pi", "{archive}");
        assert_eq!(
            PI_RELEASES.release(&hosts, &version, build),
            ReleaseFiles {
                checksums_url: format!("{base}/SHA256SUMS"),
                artifact_url: format!("{base}/{archive}"),
                artifact_name: archive.to_owned(),
            },
            "{archive}"
        );
    }
}

#[test]
fn the_digest_is_the_archives_line() {
    let version = release_version("1.5.2").expect("a version");
    let build = PI_RELEASES
        .build(Platform {
            os: Os::Linux(Libc::Glibc),
            arch: Arch::X86_64,
        })
        .expect("a build");
    let files = PI_RELEASES.release(&PI_RELEASES.hosts(), &version, build);
    let expected = PI_RELEASES
        .expected(&files, &version, build, SUMS)
        .expect("the file lists the archive");
    assert_eq!(
        expected.digest,
        ArtifactDigest::Sha256([
            0x81, 0x1c, 0x6f, 0x2c, 0x9e, 0x7a, 0xae, 0xe2, 0x52, 0xb5, 0x40, 0x42, 0x52, 0xe5,
            0x56, 0xfb, 0x71, 0x3a, 0xa2, 0x09, 0xc1, 0xf7, 0xf9, 0x24, 0x22, 0x6a, 0xa7, 0x7d,
            0x4e, 0xf7, 0x0c, 0xb5,
        ])
    );
    assert_eq!(expected.size, None);
}

#[test]
fn musl_has_no_build_and_points_to_npm() {
    for arch in [Arch::X86_64, Arch::Aarch64] {
        let platform = Platform {
            os: Os::Linux(Libc::Musl),
            arch,
        };
        assert_eq!(PI_RELEASES.build(platform), None, "{arch:?}");
        let steps: Vec<StepCommand> = PI_RELEASES
            .unsupported_platform_steps(platform)
            .iter()
            .map(|step| step.command)
            .collect();
        assert_eq!(
            steps,
            [
                StepCommand::Program(&["npm", "install", "-g", "@earendil-works/pi-coding-agent"]),
                StepCommand::Pandra(&["harness", "use", "pi", "--path", "PATH"]),
            ],
            "{arch:?}"
        );
    }
}
