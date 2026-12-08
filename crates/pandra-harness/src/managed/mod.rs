//! Managed harnesses: harness versions Pandra downloads, checks, and keeps under its data
//! directory, and the platform that decides which build of a harness they hold.

pub mod github;
mod platform;
mod releases;
mod select;
mod store;
mod unpack;

use std::str::FromStr;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the public path of these items"
)]
pub use {
    pandra_http::ArtifactDigest,
    platform::{Arch, Libc, Os, ParsePlatformError, Platform},
    releases::{
        BuildStep, Expected, ExpectedError, PackageLayout, ReleaseFiles, ReleaseHosts, Releases,
        StepCommand, VendorBuild,
    },
    select::{Pin, Selected, SelectionInput, SelectionProblem, select_installation},
    store::{ManagedHarness, ManagedHarnesses, Staging},
    unpack::{UnpackError, unpack_tar_gz},
};

use crate::{HarnessVersion, VersionError};

/// A validated managed version: `MAJOR.MINOR.PATCH` in decimal without leading zeros, with no
/// pre-release or build suffix.
///
/// The text becomes a directory name under the data directory and a path of the release URL, so
/// it is parsed here once and carried in this type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseVersion(HarnessVersion);

impl FromStr for ReleaseVersion {
    type Err = VersionError;

    fn from_str(text: &str) -> Result<Self, VersionError> {
        let version = HarnessVersion::from_str(text)?;
        // `HarnessVersion` accepts `-` and `+` suffixes, and leading zeros, which compare equal to
        // the version without them; a managed version has neither, so equal versions have one
        // directory name and one URL.
        let leading_zero = text
            .split('.')
            .any(|part| part.len() > 1 && part.starts_with('0'));
        if text.contains(['-', '+']) || leading_zero {
            return Err(VersionError {
                text: text.to_owned(),
            });
        }
        Ok(Self(version))
    }
}

impl ReleaseVersion {
    /// The version as `MAJOR.MINOR.PATCH`.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<HarnessVersion> for ReleaseVersion {
    fn as_ref(&self) -> &HarnessVersion {
        &self.0
    }
}

/// Parses a managed harness's version.
///
/// # Errors
///
/// Returns a [`VersionError`] when `text` is not `MAJOR.MINOR.PATCH`.
pub fn release_version(text: &str) -> Result<ReleaseVersion, VersionError> {
    text.parse()
}
