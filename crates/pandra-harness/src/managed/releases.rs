//! What a harness's vendor publishes for managed harnesses, as the adapter describes it:
//! where the releases are, which build each platform gets, and how a release is checked. The
//! functions do no I/O; `pandra-ops` makes the requests.

use pandra_http::ArtifactDigest;

use super::{Platform, ReleaseVersion};

/// What a vendor publishes for one platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VendorBuild {
    /// The platform's name in the vendor's release store, such as `linux-x64-musl`.
    pub name: &'static str,
    /// The program a run starts, relative to the installation's directory: the artifact itself
    /// for [`PackageLayout::File`], a file inside the package for [`PackageLayout::TarGz`].
    pub entry: &'static str,
    /// Variables a run of this build needs on top of the adapter's.
    pub env: &'static [(&'static str, &'static str)],
}

/// What a release's checksum file or manifest says about the build's artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    /// The artifact's digest.
    pub digest: ArtifactDigest,
    /// The artifact's size in bytes, when the vendor publishes it: a manifest does, a checksum
    /// file does not.
    pub size: Option<u64>,
    /// The artifact's URL, when the manifest names it in place of [`ReleaseFiles::artifact_url`];
    /// the caller checks it with [`Releases::check_artifact_url`] before fetching it.
    pub artifact_url: Option<String>,
}

/// Why a release's checksum file or manifest gives no [`Expected`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedError {
    /// The vendor offers only `newest` for download, not the version asked for.
    NotOffered {
        /// The version the vendor offers.
        newest: ReleaseVersion,
    },
    /// The file breaks a rule, for a message.
    Invalid(String),
}

impl From<String> for ExpectedError {
    fn from(why: String) -> Self {
        Self::Invalid(why)
    }
}

/// A step that makes a build run on this machine, such as installing its libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildStep {
    /// The command.
    pub command: StepCommand,
    /// What it does.
    pub description: &'static str,
}

/// The command of a [`BuildStep`], one argument per element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepCommand {
    /// `pandra` with these arguments, after the options that select the configuration file the
    /// failed command used, which only the caller knows.
    Pandra(&'static [&'static str]),
    /// Another program, as written.
    Program(&'static [&'static str]),
}

/// Where a vendor's releases are served from, without trailing slashes. Tests replace both with
/// one fake server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseHosts {
    /// Where the newest stable version is read: `https://api.github.com` for a vendor on GitHub.
    pub api: String,
    /// Where checksum files, manifests, and artifacts are downloaded: `https://github.com`.
    pub downloads: String,
}

/// The files of one release for one build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseFiles {
    /// The checksum file, or the manifest, that gives the artifact's digest.
    pub checksums_url: String,
    /// The artifact.
    pub artifact_url: String,
    /// The artifact's name, as the checksum file lists it.
    pub artifact_name: String,
}

/// How a release's artifact becomes an installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageLayout {
    /// The artifact is the program itself, written as the build's entry.
    File,
    /// The artifact is a gzipped tar file unpacked whole, with the build's entry inside it.
    TarGz {
        /// Files the package must hold besides the entry, relative to its root.
        required: &'static [&'static str],
        /// The package's own description, read and passed to [`Releases::check_package`].
        manifest: Option<&'static str>,
    },
}

/// A harness vendor's official releases.
pub trait Releases: Send + Sync {
    /// The official hosts.
    fn hosts(&self) -> ReleaseHosts;

    /// The URL of the newest stable version's answer for `build`; a vendor whose answer is the
    /// same for every build ignores it.
    fn stable_url(&self, hosts: &ReleaseHosts, build: VendorBuild) -> String;

    /// The largest answer for the newest stable version read.
    fn max_pointer_bytes(&self) -> u64;

    /// Reads the answer for the newest stable version.
    ///
    /// # Errors
    ///
    /// Why the body does not name one exact version, for a message.
    fn parse_pointer(&self, body: &[u8]) -> Result<ReleaseVersion, String>;

    /// The build published for `platform`, or `None`.
    fn build(&self, platform: Platform) -> Option<VendorBuild>;

    /// The files of `version` for `build`.
    fn release(
        &self,
        hosts: &ReleaseHosts,
        version: &ReleaseVersion,
        build: VendorBuild,
    ) -> ReleaseFiles;

    /// The largest checksum file or manifest read.
    fn max_manifest_bytes(&self) -> u64;

    /// Checks the checksum file or manifest fetched from `files.checksums_url` and returns what
    /// it says about the artifact.
    ///
    /// # Errors
    ///
    /// [`ExpectedError::NotOffered`] when the file describes only another version, and
    /// [`ExpectedError::Invalid`] with the first rule it breaks.
    fn expected(
        &self,
        files: &ReleaseFiles,
        version: &ReleaseVersion,
        build: VendorBuild,
        checksums: &[u8],
    ) -> Result<Expected, ExpectedError>;

    /// Checks an artifact URL that a manifest named, [`Expected::artifact_url`], against
    /// `hosts`, before it is fetched.
    ///
    /// # Errors
    ///
    /// Why the URL is refused, for a message. Every URL is refused by default, since only a
    /// vendor whose manifest names its artifact's URL accepts one.
    fn check_artifact_url(&self, _hosts: &ReleaseHosts, _url: &str) -> Result<(), String> {
        Err("the vendor's manifests name no artifact URL".to_owned())
    }

    /// How the artifact becomes an installation.
    fn layout(&self) -> PackageLayout;

    /// Checks the package's own description, the file [`PackageLayout::TarGz`] names, against
    /// the version and build it was installed as.
    ///
    /// # Errors
    ///
    /// The first rule it breaks, for a message.
    fn check_package(
        &self,
        _package_json: &[u8],
        _version: &ReleaseVersion,
        _build: VendorBuild,
    ) -> Result<(), String> {
        Ok(())
    }

    /// The oldest version whose release can be verified, or `None` when every one can; an older
    /// version is refused before any request.
    fn oldest_verifiable(&self) -> Option<ReleaseVersion>;

    /// The largest artifact downloaded.
    fn max_artifact_bytes(&self) -> u64;

    /// What makes `build` run when its first `--version` fails, such as the musl build's
    /// libraries; none by default.
    fn missing_runtime_step(&self, _build: VendorBuild) -> Option<BuildStep> {
        None
    }

    /// What a user does on `platform` when the vendor publishes no build for it, such as
    /// installing the harness another way; none by default.
    fn unsupported_platform_steps(&self, _platform: Platform) -> &'static [BuildStep] {
        &[]
    }
}
