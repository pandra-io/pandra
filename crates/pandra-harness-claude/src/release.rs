//! Claude Code's official release bucket as functions without I/O: the paths of its pointer,
//! manifests, and binaries, the build of each platform, and the checks of what the bucket serves.
//!
//! The bucket's bytes are untrusted: a manifest must name the version it was fetched for, and the
//! digest and size it gives are what every later check of the download trusts.

use pandra_harness::managed::{
    Arch, ArtifactDigest, BuildStep, ExpectedError, Libc, Os, PackageLayout, Platform,
    ReleaseFiles, ReleaseHosts, ReleaseVersion, Releases, StepCommand, release_version,
};
use pandra_package::{Digest, Untrusted};

/// The host of the official release bucket.
pub const HOST: &str = "https://downloads.claude.ai";
/// The bucket's path on its host, which every path below is relative to.
pub const BUCKET: &str = "claude-code-releases";
/// The path of the newest stable version's pointer, relative to the bucket.
pub const STABLE_POINTER: &str = "stable";
/// The largest pointer body read: a version on one line.
pub const MAX_POINTER_BYTES: u64 = 64;
/// The largest manifest read.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// The largest binary a manifest may announce.
pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

/// The variables the musl builds need: they use the system's `rg`, which Alpine installs.
const MUSL_ENV: &[(&str, &str)] = &[("USE_BUILTIN_RIPGREP", "0")];

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the public path of these items"
)]
pub use pandra_harness::managed::{Expected, VendorBuild};

/// Why a pointer or manifest from the bucket is refused.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    /// The `stable` pointer is not one exact version on one line.
    #[error("the release pointer is not a version: {}", Untrusted(.text))]
    Pointer {
        /// The body, cut to the pointer's bound and decoded lossily.
        text: String,
    },
    /// The manifest does not parse.
    #[error("the manifest is not valid JSON")]
    ManifestJson(#[source] serde_json::Error),
    /// The manifest is another version's.
    #[error("the manifest is for version {}, not {requested}", Untrusted(.found))]
    ManifestVersion {
        /// The version the manifest names, or `(missing)`.
        found: String,
        /// The version it was fetched for.
        requested: String,
    },
    /// The manifest has no entry for the platform.
    #[error("the manifest has no entry for {platform}")]
    PlatformMissing {
        /// The platform's name in the bucket.
        platform: &'static str,
    },
    /// The platform's entry breaks a rule.
    #[error("the manifest entry for {platform} is malformed: {reason}")]
    ManifestEntry {
        /// The platform's name in the bucket.
        platform: &'static str,
        /// The rule it breaks.
        reason: &'static str,
    },
}

/// The build Claude Code publishes for `platform`; `None` where it publishes none.
pub fn build(platform: Platform) -> Option<VendorBuild> {
    let (name, env): (&'static str, &'static [(&'static str, &'static str)]) =
        match (platform.os, platform.arch) {
            (Os::MacOs, Arch::Aarch64) => ("darwin-arm64", &[]),
            (Os::MacOs, Arch::X86_64) => ("darwin-x64", &[]),
            (Os::Linux(Libc::Glibc), Arch::X86_64) => ("linux-x64", &[]),
            (Os::Linux(Libc::Glibc), Arch::Aarch64) => ("linux-arm64", &[]),
            (Os::Linux(Libc::Musl), Arch::X86_64) => ("linux-x64-musl", MUSL_ENV),
            (Os::Linux(Libc::Musl), Arch::Aarch64) => ("linux-arm64-musl", MUSL_ENV),
        };
    Some(VendorBuild {
        name,
        entry: "claude",
        env,
    })
}

/// Reads the `stable` pointer: one exact version, optionally ended by a line break.
///
/// # Errors
///
/// [`ReleaseError::Pointer`] for a body over [`MAX_POINTER_BYTES`], one that is not UTF-8, or one
/// that is not one `MAJOR.MINOR.PATCH` line.
pub fn parse_pointer(body: &[u8]) -> Result<ReleaseVersion, ReleaseError> {
    let refused = || {
        // The first `MAX_POINTER_BYTES` bytes, counted without a conversion to `usize`.
        let shown: Vec<u8> = body
            .iter()
            .zip(0..MAX_POINTER_BYTES)
            .map(|(byte, _)| *byte)
            .collect();
        ReleaseError::Pointer {
            text: String::from_utf8_lossy_owned(shown),
        }
    };
    if u64::try_from(body.len()).map_or(true, |len| len > MAX_POINTER_BYTES) {
        return Err(refused());
    }
    let text = std::str::from_utf8(body).map_err(|_| refused())?;
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    release_version(line).map_err(|_| refused())
}

/// The manifest's path relative to the bucket: `<version>/manifest.json`.
pub fn manifest_path(version: &ReleaseVersion) -> String {
    format!("{}/manifest.json", version.as_str())
}

/// The binary's path relative to the bucket: `<version>/<platform>/claude`.
pub fn artifact_path(version: &ReleaseVersion, build: VendorBuild) -> String {
    format!("{}/{}/{}", version.as_str(), build.name, build.entry)
}

/// Checks a manifest fetched for `version` and returns what it says about `build`'s binary.
///
/// The caller bounds the manifest by [`MAX_MANIFEST_BYTES`] before reading it. Fields the check
/// does not use are ignored.
///
/// # Errors
///
/// A [`ReleaseError`] naming the first rule the manifest breaks.
pub fn verify_manifest(
    version: &ReleaseVersion,
    build: VendorBuild,
    manifest: &[u8],
) -> Result<Expected, ReleaseError> {
    let value: serde_json::Value =
        serde_json::from_slice(manifest).map_err(ReleaseError::ManifestJson)?;
    // The version binds the manifest to the URL it was fetched from, so an older release's
    // manifest served at this version's path is refused.
    if value["version"].as_str() != Some(version.as_str()) {
        return Err(ReleaseError::ManifestVersion {
            found: value["version"].as_str().unwrap_or("(missing)").to_owned(),
            requested: version.as_str().to_owned(),
        });
    }
    let platform = build.name;
    let Some(entry) = value["platforms"][platform].as_object() else {
        return Err(ReleaseError::PlatformMissing { platform });
    };
    let malformed = |reason| ReleaseError::ManifestEntry { platform, reason };
    if entry.get("binary").and_then(serde_json::Value::as_str) != Some(build.entry) {
        return Err(malformed("binary is not claude"));
    }
    let digest: Digest = entry
        .get("checksum")
        .and_then(serde_json::Value::as_str)
        .and_then(|checksum| format!("sha256:{checksum}").parse().ok())
        .ok_or_else(|| malformed("checksum is not 64 lowercase hex digits"))?;
    let size = entry
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .filter(|size| (1..=MAX_ARTIFACT_BYTES).contains(size))
        .ok_or_else(|| malformed("size out of range"))?;
    Ok(Expected {
        digest: ArtifactDigest::Sha256(*digest.as_bytes()),
        size: Some(size),
        artifact_url: None,
    })
}

/// Claude Code's bucket as the adapter's [`Releases`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeReleases;

/// What Claude Code's musl builds need from the system, as its setup documentation lists it.
const MUSL_RUNTIME: BuildStep = BuildStep {
    command: StepCommand::Program(&["apk", "add", "libgcc", "libstdc++", "ripgrep"]),
    description: "install the libraries Claude Code's musl build needs",
};

impl Releases for ClaudeReleases {
    fn hosts(&self) -> ReleaseHosts {
        ReleaseHosts {
            api: HOST.to_owned(),
            downloads: HOST.to_owned(),
        }
    }

    fn stable_url(&self, hosts: &ReleaseHosts, _build: VendorBuild) -> String {
        format!("{}/{BUCKET}/{STABLE_POINTER}", hosts.api)
    }

    fn max_pointer_bytes(&self) -> u64 {
        MAX_POINTER_BYTES
    }

    fn parse_pointer(&self, body: &[u8]) -> Result<ReleaseVersion, String> {
        parse_pointer(body).map_err(|error| error.to_string())
    }

    fn build(&self, platform: Platform) -> Option<VendorBuild> {
        build(platform)
    }

    fn release(
        &self,
        hosts: &ReleaseHosts,
        version: &ReleaseVersion,
        build: VendorBuild,
    ) -> ReleaseFiles {
        let bucket = format!("{}/{BUCKET}", hosts.downloads);
        ReleaseFiles {
            checksums_url: format!("{bucket}/{}", manifest_path(version)),
            artifact_url: format!("{bucket}/{}", artifact_path(version, build)),
            artifact_name: build.entry.to_owned(),
        }
    }

    fn max_manifest_bytes(&self) -> u64 {
        MAX_MANIFEST_BYTES
    }

    fn expected(
        &self,
        _files: &ReleaseFiles,
        version: &ReleaseVersion,
        build: VendorBuild,
        checksums: &[u8],
    ) -> Result<Expected, ExpectedError> {
        Ok(verify_manifest(version, build, checksums).map_err(|error| error.to_string())?)
    }

    fn layout(&self) -> PackageLayout {
        PackageLayout::File
    }

    fn oldest_verifiable(&self) -> Option<ReleaseVersion> {
        None
    }

    fn max_artifact_bytes(&self) -> u64 {
        MAX_ARTIFACT_BYTES
    }

    fn missing_runtime_step(&self, build: VendorBuild) -> Option<BuildStep> {
        (build.env == MUSL_ENV).then_some(MUSL_RUNTIME)
    }
}
