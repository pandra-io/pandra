//! Codex's releases on GitHub as functions without I/O: the newest stable version from the
//! repository's latest release, the package of each platform, the checksum file that verifies it,
//! and the checks of the unpacked package's own description.
//!
//! What GitHub serves is untrusted: the checksum file's line gives the digest every later check
//! trusts, and the package must describe the version and target it was installed as.

use pandra_harness::managed::{
    Arch, Expected, ExpectedError, Os, PackageLayout, Platform, ReleaseFiles, ReleaseHosts,
    ReleaseVersion, Releases, VendorBuild, github, release_version,
};
use pandra_package::Untrusted;
use serde::Deserialize;

/// The repository's path on GitHub.
const REPOSITORY: &str = "openai/codex";

/// The prefix of the repository's release tags, such as `rust-v0.167.1`.
const TAG_PREFIX: &str = "rust-v";

/// The release's checksum file, with one line per asset.
const SUMS: &str = "codex-package_SHA256SUMS";

/// The largest package downloaded: 0.167.1's are up to about 200 MB.
const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;

/// The program in the package.
const ENTRY: &str = "bin/codex";

/// The package's own description.
const PACKAGE_JSON: &str = "codex-package.json";

/// The oldest release with a checksum file of its packages, which Pandra needs to verify one.
const OLDEST_VERIFIABLE: &str = "0.133.0";

/// Codex's releases.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexReleases;

/// What `codex-package.json` says that the install checks.
#[derive(Deserialize)]
struct PackageJson {
    version: String,
    target: String,
    entrypoint: String,
}

impl Releases for CodexReleases {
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

    /// The musl build on every Linux: it runs on glibc systems too, as Codex's own installer
    /// chooses it.
    fn build(&self, platform: Platform) -> Option<VendorBuild> {
        let name = match (platform.os, platform.arch) {
            (Os::MacOs, Arch::Aarch64) => "aarch64-apple-darwin",
            (Os::MacOs, Arch::X86_64) => "x86_64-apple-darwin",
            (Os::Linux(_), Arch::X86_64) => "x86_64-unknown-linux-musl",
            (Os::Linux(_), Arch::Aarch64) => "aarch64-unknown-linux-musl",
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
        let artifact_name = format!("codex-package-{}.tar.gz", build.name);
        ReleaseFiles {
            checksums_url: format!("{base}/{SUMS}"),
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
            required: &["bin/codex-code-mode-host", "codex-path/rg"],
            manifest: Some(PACKAGE_JSON),
        }
    }

    /// The package must describe the version and target it was installed as, and name the
    /// program the run starts: an older release's package served under this version's name is
    /// refused.
    fn check_package(
        &self,
        package_json: &[u8],
        version: &ReleaseVersion,
        build: VendorBuild,
    ) -> Result<(), String> {
        let package: PackageJson = serde_json::from_slice(package_json)
            .map_err(|_| format!("{PACKAGE_JSON} is not the package description Codex writes"))?;
        let mismatch = |what: &str, found: &str, wanted: &str| {
            format!(
                "{PACKAGE_JSON} names {what} {}, not {wanted}",
                Untrusted(found)
            )
        };
        if package.version != version.as_str() {
            return Err(mismatch("version", &package.version, version.as_str()));
        }
        if package.target != build.name {
            return Err(mismatch("target", &package.target, build.name));
        }
        if package.entrypoint != build.entry {
            return Err(mismatch("entrypoint", &package.entrypoint, build.entry));
        }
        Ok(())
    }

    fn oldest_verifiable(&self) -> Option<ReleaseVersion> {
        Some(release_version(OLDEST_VERIFIABLE).expect("a release version"))
    }

    fn max_artifact_bytes(&self) -> u64 {
        MAX_ARTIFACT_BYTES
    }
}
