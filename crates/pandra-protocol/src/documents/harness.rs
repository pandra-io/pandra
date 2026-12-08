//! The documents of `pandra harness`.

use serde::{Deserialize, Serialize};

use super::InstallationSource;
use crate::{HarnessKind, Issue, RemediationStep};

/// What `pandra harness list --json` prints: one entry per installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The installations, by harness, then version from the newest, then source.
    pub harnesses: Vec<HarnessEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// One installation of a harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessEntry {
    /// The harness.
    pub harness: HarnessKind,
    /// The version, or `null` when it cannot be read.
    pub version: Option<String>,
    /// Where the installation comes from.
    pub source: InstallationSource,
    /// The program a run starts.
    pub path: String,
    /// `linux-arm64` for an installation for the VM backend's guest, `null` for this machine's.
    pub platform: Option<String>,
    /// Whether this Pandra supports the version.
    pub support: SupportStatus,
    /// Whether runs use this installation now.
    pub in_use: InUse,
    /// The steps that leave an installation runs cannot use, such as a pinned file this Pandra
    /// does not support; empty otherwise.
    pub remediation: Vec<RemediationStep>,
}

/// Whether this Pandra supports an installation's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SupportStatus {
    /// Whether runs accept the version.
    pub supported: bool,
    /// Why not, or `null` when it is supported.
    pub reason: Option<SupportReason>,
    /// The versions that would be supported, such as `2.1.285+`, or `null`.
    pub needs: Option<String>,
}

/// Why a version is not supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SupportReason {
    /// Older than the oldest version the adapter supports.
    TooOld,
    /// Known not to work with Pandra.
    KnownBroken,
    /// The version cannot be read.
    VersionUnknown,
}

/// Whether runs use an installation now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InUse {
    /// Runs use it.
    Yes,
    /// Runs use it because a version pin selects it.
    Pinned,
    /// Runs use another installation.
    No,
}

/// What `pandra harness install --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessInstallDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The versions installed, or found installed already.
    pub installed: Vec<InstalledHarness>,
    /// The installation runs use now, per installed harness.
    pub uses: Vec<HarnessInUse>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A managed version `harness install` installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InstalledHarness {
    /// The harness.
    pub harness: HarnessKind,
    /// The version.
    pub version: String,
    /// The installation's entry file.
    pub path: String,
    /// `linux-arm64` for an installation for the VM backend's guest, `null` for this machine's.
    pub platform: Option<String>,
    /// Whether the version was installed before the command.
    pub already_installed: bool,
}

/// The installation runs of a harness use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessInUse {
    /// The harness.
    pub harness: HarnessKind,
    /// The version, or `null` when it cannot be read.
    pub version: Option<String>,
    /// Where the installation comes from.
    pub source: InstallationSource,
    /// The program a run starts.
    pub path: String,
    /// The version pin or `path` setting that selects it, or `null` for `PATH` and the newest
    /// managed version.
    pub setting: Option<HarnessPinLocation>,
}

/// Where the configuration sets a harness's pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessPinLocation {
    /// The configuration file.
    pub file: String,
    /// The line of the key.
    pub line: u32,
}

/// What `pandra harness remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The harness whose installation was removed.
    pub harness: HarnessKind,
    /// The removed version.
    pub version: String,
    /// `linux-arm64` for an installation for the VM backend's guest, `null` for this machine's.
    pub platform: Option<String>,
    /// Problems that do not stop the command, such as a pin of the removed version.
    pub warnings: Vec<Issue>,
}

/// What `pandra harness use --json` prints: the pin in effect after the command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessUseDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The pin, or `null` when the harness is not pinned.
    pub pin: Option<HarnessPinRecord>,
    /// Problems that do not stop the command, such as a version that is not installed.
    pub warnings: Vec<Issue>,
}

/// What `pandra harness unuse --json` prints: the pin the command removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessUnuseDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The pin removed, or `null` when the harness had none.
    pub removed: Option<HarnessPinRecord>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A harness's pin as the configuration has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HarnessPinRecord {
    /// The pinned version, or `null`.
    pub version: Option<String>,
    /// The program a `path` setting names, or `null`.
    pub path: Option<String>,
    /// The configuration file.
    pub file: String,
    /// The line of the key.
    pub line: u32,
}
