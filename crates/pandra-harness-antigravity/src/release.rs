//! Antigravity CLI's releases as functions without I/O: the update server's manifest per
//! platform, which names only the newest version, its archive's URL, and the archive's SHA-512.
//!
//! The manifest is untrusted: its version must be the one asked for, its digest is the one the
//! archive is checked against, and its archive URL must lie under Google's download prefix.

use pandra_harness::managed::{
    Arch, ArtifactDigest, Expected, ExpectedError, Libc, Os, PackageLayout, Platform, ReleaseFiles,
    ReleaseHosts, ReleaseVersion, Releases, VendorBuild, release_version,
};
use pandra_package::{Untrusted, decode_lower_hex};

/// The update server, which serves one manifest per platform.
const API: &str = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app";

/// Where the archives are downloaded from.
const DOWNLOADS: &str = "https://storage.googleapis.com";

/// The path under the download host that every archive lies below.
const ARCHIVE_PREFIX: &str = "/antigravity-public/antigravity-cli/";

/// The largest manifest read: three short fields.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// The largest archive downloaded; 1.5.24's is about 101 MiB.
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

/// The program inside the archive.
const ENTRY: &str = "antigravity";

/// Antigravity CLI's update server, as the adapter's [`Releases`].
#[derive(Debug, Clone, Copy, Default)]
pub struct AntigravityReleases;

/// The releases the Antigravity CLI adapter installs from.
pub static ANTIGRAVITY_RELEASES: AntigravityReleases = AntigravityReleases;

/// The manifest's three fields, each checked.
struct Manifest {
    version: ReleaseVersion,
    url: String,
    sha512: [u8; 64],
}

/// Reads a manifest: a JSON object with a `version` that is `MAJOR.MINOR.PATCH`, a string `url`,
/// and a `sha512` of 128 lowercase hex digits.
fn manifest(body: &[u8]) -> Result<Manifest, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "the release manifest is not JSON".to_owned())?;
    let text = value["version"]
        .as_str()
        .ok_or_else(|| "the release manifest has no version".to_owned())?;
    let version = release_version(text).map_err(|_| {
        format!(
            "the release manifest's version {} is not MAJOR.MINOR.PATCH",
            Untrusted(text)
        )
    })?;
    let url = value["url"]
        .as_str()
        .ok_or_else(|| "the release manifest has no url".to_owned())?
        .to_owned();
    let sha512 = value["sha512"]
        .as_str()
        .and_then(decode_lower_hex::<64>)
        .ok_or_else(|| {
            "the release manifest's sha512 is not 128 lowercase hex digits".to_owned()
        })?;
    Ok(Manifest {
        version,
        url,
        sha512,
    })
}

impl Releases for AntigravityReleases {
    fn hosts(&self) -> ReleaseHosts {
        ReleaseHosts {
            api: API.to_owned(),
            downloads: DOWNLOADS.to_owned(),
        }
    }

    /// The build's manifest, which names the newest version.
    fn stable_url(&self, hosts: &ReleaseHosts, build: VendorBuild) -> String {
        format!("{}/manifests/{}.json", hosts.api, build.name)
    }

    fn max_pointer_bytes(&self) -> u64 {
        MAX_MANIFEST_BYTES
    }

    fn parse_pointer(&self, body: &[u8]) -> Result<ReleaseVersion, String> {
        manifest(body).map(|manifest| manifest.version)
    }

    fn build(&self, platform: Platform) -> Option<VendorBuild> {
        let name = match (platform.os, platform.arch) {
            (Os::MacOs, Arch::Aarch64) => "darwin_arm64",
            (Os::MacOs, Arch::X86_64) => "darwin_amd64",
            (Os::Linux(Libc::Glibc), Arch::X86_64) => "linux_amd64",
            (Os::Linux(Libc::Glibc), Arch::Aarch64) => "linux_arm64",
            (Os::Linux(Libc::Musl), Arch::X86_64) => "linux_amd64_musl",
            (Os::Linux(Libc::Musl), Arch::Aarch64) => "linux_arm64_musl",
        };
        Some(VendorBuild {
            name,
            entry: ENTRY,
            env: &[],
        })
    }

    /// The build's manifest; the archive's URL is only the manifest's, so it is empty here.
    fn release(
        &self,
        hosts: &ReleaseHosts,
        _version: &ReleaseVersion,
        build: VendorBuild,
    ) -> ReleaseFiles {
        ReleaseFiles {
            checksums_url: self.stable_url(hosts, build),
            artifact_url: String::new(),
            artifact_name: String::new(),
        }
    }

    fn max_manifest_bytes(&self) -> u64 {
        MAX_MANIFEST_BYTES
    }

    /// The manifest's digest and archive URL when it describes `version`; the server offers
    /// only the newest version, so another is [`ExpectedError::NotOffered`].
    fn expected(
        &self,
        _files: &ReleaseFiles,
        version: &ReleaseVersion,
        _build: VendorBuild,
        checksums: &[u8],
    ) -> Result<Expected, ExpectedError> {
        let manifest = manifest(checksums)?;
        if manifest.version != *version {
            return Err(ExpectedError::NotOffered {
                newest: manifest.version,
            });
        }
        Ok(Expected {
            digest: ArtifactDigest::Sha512(Box::new(manifest.sha512)),
            size: None,
            artifact_url: Some(manifest.url),
        })
    }

    /// Accepts a URL under `{downloads}/antigravity-public/antigravity-cli/` whose rest holds
    /// only letters, digits, `-`, `_`, `.`, and `/`, and no `..` segment, so neither an encoded
    /// dot, a backslash, a query, nor a fragment can lead the request elsewhere.
    fn check_artifact_url(&self, hosts: &ReleaseHosts, url: &str) -> Result<(), String> {
        let refused = || {
            format!(
                "the release manifest's archive URL {} is not under {}{ARCHIVE_PREFIX}",
                Untrusted(url),
                hosts.downloads
            )
        };
        let rest = url
            .strip_prefix(hosts.downloads.as_str())
            .and_then(|rest| rest.strip_prefix(ARCHIVE_PREFIX))
            .ok_or_else(refused)?;
        let plain = rest
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'/'));
        if !plain || rest.split('/').any(|segment| segment == "..") {
            return Err(refused());
        }
        Ok(())
    }

    fn layout(&self) -> PackageLayout {
        PackageLayout::TarGz {
            required: &[],
            manifest: None,
        }
    }

    fn oldest_verifiable(&self) -> Option<ReleaseVersion> {
        None
    }

    fn max_artifact_bytes(&self) -> u64 {
        MAX_ARTIFACT_BYTES
    }
}
