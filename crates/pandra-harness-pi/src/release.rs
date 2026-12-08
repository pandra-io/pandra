//! Pi's official releases on GitHub as functions without I/O: the newest stable version, the
//! archive of each platform, and its digest in the release's `SHA256SUMS`.
//!
//! The release's bytes are untrusted: the archive's digest comes from the checksum file of the
//! version's own tag, and the archive must hold Pi's `package.json` beside the program.

use pandra_harness::managed::github;
use pandra_harness::managed::{
    Arch, BuildStep, Expected, ExpectedError, Libc, Os, PackageLayout, Platform, ReleaseFiles,
    ReleaseHosts, ReleaseVersion, Releases, StepCommand, VendorBuild, release_version,
};

/// The repository the releases are published in.
const REPOSITORY: &str = "earendil-works/pi";

/// The prefix of the release tags, such as `v1.5.2`.
const TAG_PREFIX: &str = "v";

/// The largest archive downloaded; Pi's are about 60 MiB.
const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// The oldest version whose release has a `SHA256SUMS` file.
const OLDEST_VERIFIABLE: &str = "0.79.4";

/// The program inside the archive.
const ENTRY: &str = "pi/pi";

/// What a user does where Pi publishes no build, such as on musl: install Pi with npm and pin
/// the program it installed.
const NPM_STEPS: &[BuildStep] = &[
    BuildStep {
        command: StepCommand::Program(&["npm", "install", "-g", "@earendil-works/pi-coding-agent"]),
        description: "install Pi with npm, which runs on this platform",
    },
    BuildStep {
        command: StepCommand::Pandra(&["harness", "use", "pi", "--path", "PATH"]),
        description: "use the installed pi, with PATH the output of `command -v pi`",
    },
];

/// Pi's releases on GitHub, as the adapter's [`Releases`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PiReleases;

/// The releases the Pi adapter installs from.
pub static PI_RELEASES: PiReleases = PiReleases;

impl Releases for PiReleases {
    fn hosts(&self) -> ReleaseHosts {
        github::hosts()
    }

    fn stable_url(&self, hosts: &ReleaseHosts, _build: VendorBuild) -> String {
        github::latest_url(hosts, REPOSITORY)
    }

    fn max_pointer_bytes(&self) -> u64 {
        github::MAX_LATEST_BYTES
    }

    fn parse_pointer(&self, body: &[u8]) -> Result<ReleaseVersion, String> {
        github::latest_tag(body, TAG_PREFIX)
    }

    /// The archives of `linux-x64`, `linux-arm64`, `darwin-x64`, and `darwin-arm64`; none for
    /// musl, whose system Pi's build does not run on.
    fn build(&self, platform: Platform) -> Option<VendorBuild> {
        let name = match (platform.os, platform.arch) {
            (Os::MacOs, Arch::Aarch64) => "darwin-arm64",
            (Os::MacOs, Arch::X86_64) => "darwin-x64",
            (Os::Linux(Libc::Glibc), Arch::X86_64) => "linux-x64",
            (Os::Linux(Libc::Glibc), Arch::Aarch64) => "linux-arm64",
            (Os::Linux(Libc::Musl), _) => return None,
        };
        Some(VendorBuild {
            name,
            entry: ENTRY,
            env: &[],
        })
    }

    fn release(
        &self,
        hosts: &ReleaseHosts,
        version: &ReleaseVersion,
        build: VendorBuild,
    ) -> ReleaseFiles {
        let base = github::download_base(&hosts.downloads, REPOSITORY, TAG_PREFIX, version);
        let artifact_name = format!("pi-{}.tar.gz", build.name);
        ReleaseFiles {
            checksums_url: format!("{base}/SHA256SUMS"),
            artifact_url: format!("{base}/{artifact_name}"),
            artifact_name,
        }
    }

    fn max_manifest_bytes(&self) -> u64 {
        github::MAX_SUMS_BYTES
    }

    fn expected(
        &self,
        files: &ReleaseFiles,
        _version: &ReleaseVersion,
        _build: VendorBuild,
        checksums: &[u8],
    ) -> Result<Expected, ExpectedError> {
        Ok(github::expected(checksums, &files.artifact_name)?)
    }

    fn layout(&self) -> PackageLayout {
        PackageLayout::TarGz {
            required: &["pi/package.json"],
            manifest: None,
        }
    }

    fn oldest_verifiable(&self) -> Option<ReleaseVersion> {
        Some(release_version(OLDEST_VERIFIABLE).expect("a version"))
    }

    fn max_artifact_bytes(&self) -> u64 {
        MAX_ARTIFACT_BYTES
    }

    fn unsupported_platform_steps(&self, _platform: Platform) -> &'static [BuildStep] {
        NPM_STEPS
    }
}
