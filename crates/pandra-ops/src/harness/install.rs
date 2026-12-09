//! Installing managed harness versions: one exact version from the vendor's releases, checked
//! against the digest (and size, when published) of the release's checksum file or manifest, run
//! once with `--version`, and moved into place with one rename; and `pandra harness install`.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use pandra_backend::{BackendError, CaptureSpec, Captured, ExitStatus, capture_bounded};
use pandra_config::{ConfigRead, Configuration, HarnessPin};
use pandra_fs::{Cancelled, LockDir, NamedLock, NetworkMode};
use pandra_harness::managed::{
    Expected, ExpectedError, ManagedHarness, ManagedHarnesses, PackageLayout, Platform,
    ReleaseFiles, ReleaseHosts, ReleaseVersion, Releases, Selected, SelectionProblem, Staging,
    VendorBuild, unpack_tar_gz,
};
use pandra_harness::{Adapter, VersionProblem};
use pandra_http::{DownloadRequest, HttpClient, HttpError};
use pandra_protocol::{
    ErrorCode, Event, HarnessInUse, HarnessInstallDocument, HarnessKind, HarnessPinLocation,
    InstallationSource, InstalledHarness, Issue, IssueCode, LockKind, Phase, SCHEMA_VERSION,
};
use serde_json::json;

use super::adapter_for;
use super::rm::missing_pin;
use crate::config::load::load;
use crate::net::{LOCKS_DIR, Net};
use crate::remedy::adapter_step;
use crate::run::installation::{
    self, HarnessSources, Selection, install_command, install_step, pinned_version,
};
use crate::{Context, OpError, Remediation};

/// How long the post-install `--version` may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// The most bytes of its output that are read.
const CHECK_MAX_BYTES: usize = 64 * 1024;

/// The largest description of a package read, such as Codex's `codex-package.json`.
const MAX_PACKAGE_JSON_BYTES: u64 = 64 * 1024;

/// How often the check starts a program the kernel calls busy, and how long it waits between.
const BUSY_ATTEMPTS: u32 = 5;
const BUSY_WAIT: Duration = Duration::from_millis(50);

/// A version `install_version` installed, or found installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installed {
    /// The installation.
    pub(crate) installation: ManagedHarness,
    /// Whether it was installed before the call.
    pub(crate) existed: bool,
    /// The warning of a version older than the adapter supports.
    pub(crate) warnings: Vec<Issue>,
}

/// A harness and, optionally, the exact version to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTarget {
    /// The harness.
    pub kind: HarnessKind,
    /// The version; `None` for the newest stable release.
    pub version: Option<ReleaseVersion>,
}

/// What `pandra harness install` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRequest {
    /// The harnesses to install; empty for the versions the configuration pins.
    pub targets: Vec<HarnessTarget>,
    /// The platform to install them for, `--platform`; `None` for this machine's.
    pub platform: Option<Platform>,
}

/// The hosts downloads come from: the vendor's, or under the `failpoints` feature a test's one
/// server for every vendor.
pub(crate) fn release_hosts(cx: &Context, releases: &dyn Releases) -> ReleaseHosts {
    #[cfg(feature = "failpoints")]
    if let Some(base) = cx.harness_releases_base() {
        return ReleaseHosts {
            api: base.to_owned(),
            downloads: base.to_owned(),
        };
    }
    let _ = cx;
    releases.hosts()
}

/// Rounds a size in bytes to the nearest 10 MB, as the question shows it.
pub(crate) fn round_mb(bytes: u64) -> u64 {
    bytes.saturating_add(5_000_000) / 10_000_000 * 10
}

/// The adapter of a harness Pandra installs, and its releases.
///
/// # Panics
///
/// Never: every harness has an adapter that installs it (the registry's tests check).
fn installable(harness: HarnessKind) -> (&'static dyn Adapter, &'static dyn Releases) {
    let adapter = adapter_for(harness).expect("every harness has an adapter");
    let releases = adapter
        .releases()
        .expect("every adapter installs its harness");
    (adapter, releases)
}

/// The adapter of `harness`, its releases, and its build for `platform`, this machine's when
/// `None`, checked before any request.
fn adapter_and_build(
    cx: &Context,
    harness: HarnessKind,
    platform: Option<Platform>,
) -> Result<(&'static dyn Adapter, &'static dyn Releases, VendorBuild), OpError> {
    let (adapter, releases) = installable(harness);
    let platform = platform.or_else(|| Platform::detect(Path::new("/")));
    let build = platform
        .and_then(|platform| releases.build(platform))
        .ok_or_else(|| {
            let steps = platform.map_or(&[][..], |platform| {
                releases.unsupported_platform_steps(platform)
            });
            steps.iter().fold(
                OpError::new(
                    ErrorCode::HarnessPlatformUnsupported,
                    format!("no {} build for this platform", harness.as_str()),
                ),
                |error, step| error.with_remediation(adapter_step(cx, step)),
            )
        })?;
    Ok((adapter, releases, build))
}

/// Installs one exact version; `pandra harness install`, a run's first use of a pin, and
/// `pandra sync` call this. Before any request it checks that the harness can be installed, that
/// the version is not known to be incompatible, the platform, and whether it is installed.
///
/// # Errors
///
/// `harness_version_unsupported`, `harness_platform_unsupported`,
/// `offline_unavailable`, `harness_download_failed`, `harness_verification_failed`, and the
/// errors of the lock and the store.
pub(crate) async fn install_version(
    cx: &Context,
    harness: HarnessKind,
    version: &ReleaseVersion,
    platform: Option<Platform>,
) -> Result<Installed, OpError> {
    install_release(cx, harness, version, None, platform).await
}

/// Installs the newest stable release [`newest_stable`] found, with the checksum or manifest it
/// already read and checked, so the install downloads only the artifact.
///
/// # Errors
///
/// As [`install_version`].
pub(crate) async fn install_newest(
    cx: &Context,
    harness: HarnessKind,
    (version, expected): &(ReleaseVersion, Expected),
    platform: Option<Platform>,
) -> Result<Installed, OpError> {
    install_release(cx, harness, version, Some(expected.clone()), platform).await
}

/// [`install_version`], with `known` what the release's checksum file or manifest says when the
/// caller already read and checked it. For another `platform` the program is not run: its
/// digest is the whole check.
async fn install_release(
    cx: &Context,
    harness: HarnessKind,
    version: &ReleaseVersion,
    known: Option<Expected>,
    platform: Option<Platform>,
) -> Result<Installed, OpError> {
    let name = harness.as_str();
    let (adapter, releases, build) = adapter_and_build(cx, harness, platform)?;
    let warnings = policy_warnings(adapter, harness, version)?;
    let store = ManagedHarnesses::new(cx.dirs());
    let found = |installation| Installed {
        installation,
        existed: true,
        warnings: warnings.clone(),
    };
    if let Some(installation) = store.installed(harness, version, build.entry, platform) {
        return Ok(found(installation));
    }
    if cx.network() == NetworkMode::Offline {
        return Err(OpError::new(
            ErrorCode::OfflineUnavailable,
            format!(
                "{name} {} is not installed, and network access is off",
                version.as_str()
            ),
        )
        .with_details(json!({ "what": format!("{name} {}", version.as_str()) }))
        .with_remediation(install_step(
            cx,
            name,
            Some(version),
            platform,
            "install it while online",
        )));
    }
    let _lock = install_lock(cx).await?;
    // Another installer may have finished while this one waited.
    if let Some(installation) = store.installed(harness, version, build.entry, platform) {
        return Ok(found(installation));
    }
    let staging = download_checked(
        cx,
        (harness, version, platform),
        (releases, build),
        &store,
        known,
    )
    .await?;
    let installation = staging.complete(build.entry)?;
    Ok(Installed {
        installation,
        existed: false,
        warnings,
    })
}

/// Takes the lock every install and `pandra harness remove` hold.
pub(crate) async fn install_lock(cx: &Context) -> Result<NamedLock, OpError> {
    let mut locks = LockDir::open(&cx.dirs().data_dir().join(LOCKS_DIR))?;
    Ok(locks
        .named(ManagedHarnesses::LOCK_NAME, || {
            cx.emit(Event::LockWait {
                lock: LockKind::HarnessInstall,
            });
        })
        .await?)
}

/// The policy's warning of a version older than the adapter supports, or its refusal of one
/// known to be incompatible.
fn policy_warnings(
    adapter: &dyn Adapter,
    harness: HarnessKind,
    version: &ReleaseVersion,
) -> Result<Vec<Issue>, OpError> {
    let name = harness.as_str();
    let oldest = adapter.releases().and_then(Releases::oldest_verifiable);
    if let Some(oldest) = oldest.filter(|oldest| version < oldest) {
        return Err(OpError::new(
            ErrorCode::HarnessVersionUnsupported,
            format!(
                "{name} {} cannot be installed: Pandra verifies {name} releases from {} on",
                version.as_str(),
                oldest.as_str()
            ),
        ));
    }
    match adapter.version_policy().check(version.as_ref()) {
        Ok(()) => Ok(Vec::new()),
        Err(VersionProblem::Incompatible) => Err(OpError::new(
            ErrorCode::HarnessVersionUnsupported,
            format!(
                "{name} {} is known to be incompatible with Pandra and cannot be installed",
                version.as_str()
            ),
        )),
        Err(VersionProblem::TooOld { lower_bound }) => Ok(vec![Issue {
            code: IssueCode::HarnessVersionUnsupported,
            message: format!(
                "{name} {} is older than {lower_bound}, the oldest version Pandra supports; runs will refuse it",
                version.as_str()
            ),
            details: Some(json!({
                "harness": name,
                "version": version.as_str(),
                "lower_bound": lower_bound.as_str(),
            })),
        }]),
    }
}

/// Fetches and checks the checksum file or manifest unless `known` already holds what it says,
/// downloads the artifact into a new staging directory against its digest (and size), and runs it
/// once; the staging directory is removed on any failure. A `known` read earlier is as good as a
/// second read: the artifact is checked against it, so a release that changed in between fails
/// that check.
async fn download_checked(
    cx: &Context,
    (harness, version, platform): (HarnessKind, &ReleaseVersion, Option<Platform>),
    (releases, build): (&dyn Releases, VendorBuild),
    store: &ManagedHarnesses,
    known: Option<Expected>,
) -> Result<Staging, OpError> {
    let name = harness.as_str();
    let files = releases.release(&release_hosts(cx, releases), version, build);
    let net = Net::new(cx);
    let http = net.http()?;
    let expected = match known {
        Some(expected) => expected,
        None => {
            checksums(
                cx,
                http,
                &files,
                (harness, version),
                (releases, build),
                platform,
            )
            .await?
        }
    };
    let staging = store.stage(harness, version, platform)?;
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(format!(
            "{name} {}{}",
            version.as_str(),
            platform
                .and_then(Platform::name)
                .map_or_else(String::new, |platform| format!(" ({platform})"))
        )),
    });
    let entry = staging.dir().join(build.entry);
    let release = (harness, version, releases);
    match releases.layout() {
        PackageLayout::File => {
            download_artifact(cx, http, &files, &expected, &entry, release).await?;
            fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).map_err(|source| {
                OpError::from(pandra_fs::FsError::Io {
                    operation: "make the harness executable",
                    path: entry.clone(),
                    source,
                })
            })?;
        }
        PackageLayout::TarGz { required, manifest } => {
            let archive = staging.download_path();
            download_artifact(cx, http, &files, &expected, &archive, release).await?;
            // Unpacked only now, after the digest matched.
            unpack_tar_gz(&archive, staging.dir()).map_err(|error| {
                verification_failed(harness, version, &pandra_fs::error_chain(&error))
            })?;
            check_package(
                &staging,
                (harness, version),
                (releases, build),
                required,
                manifest,
            )?;
        }
    }
    // Another platform's program cannot run here.
    if platform.is_none() {
        post_install_check(cx, harness, version, &entry, (releases, build)).await?;
    }
    Ok(staging)
}

/// Checks an unpacked package: the entry and each of `required` are regular files, and the
/// vendor's description of the package, when it has one, passes the vendor's check.
fn check_package(
    staging: &Staging,
    (harness, version): (HarnessKind, &ReleaseVersion),
    (releases, build): (&dyn Releases, VendorBuild),
    required: &[&str],
    manifest: Option<&str>,
) -> Result<(), OpError> {
    let refused = |why: String| verification_failed(harness, version, &why);
    for file in std::iter::once(build.entry).chain(required.iter().copied()) {
        if !file_inside(staging.dir(), file) {
            return Err(refused(format!("the package has no file {file}")));
        }
    }
    let Some(manifest) = manifest else {
        return Ok(());
    };
    let path = staging.dir().join(manifest);
    let read = file_inside(staging.dir(), manifest).then(|| {
        fs::File::open(&path).and_then(|file| pandra_fs::read_capped(file, MAX_PACKAGE_JSON_BYTES))
    });
    let bytes = match read {
        Some(Ok(Some(bytes))) => bytes,
        Some(Ok(None)) => {
            return Err(refused(format!(
                "the package's {manifest} is larger than {MAX_PACKAGE_JSON_BYTES} bytes"
            )));
        }
        None | Some(Err(_)) => {
            return Err(refused(format!("the package has no readable {manifest}")));
        }
    };
    releases
        .check_package(&bytes, version, build)
        .map_err(refused)
}

/// Whether `file` in the unpacked package `dir` is a regular file inside it: neither it nor a
/// directory on its way is a link that leaves the package.
fn file_inside(dir: &Path, file: &str) -> bool {
    let path = dir.join(file);
    fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
        && fs::canonicalize(&path)
            .ok()
            .zip(fs::canonicalize(dir).ok())
            .is_some_and(|(path, dir)| path.starts_with(dir))
}

/// Downloads the artifact to `to` against its expected digest, and size when published, else the
/// vendor's bound.
async fn download_artifact(
    cx: &Context,
    http: &HttpClient,
    files: &ReleaseFiles,
    expected: &Expected,
    to: &Path,
    (harness, version, releases): (HarnessKind, &ReleaseVersion, &dyn Releases),
) -> Result<(), OpError> {
    let name = harness.as_str();
    let url = expected
        .artifact_url
        .as_ref()
        .unwrap_or(&files.artifact_url);
    http.download_to_file(
        &DownloadRequest {
            url,
            max_bytes: expected
                .size
                .unwrap_or_else(|| releases.max_artifact_bytes()),
            expected: Some(expected.digest.clone()),
            netrc: None,
        },
        to,
        cx.cancel(),
        &mut |received, _| {
            cx.emit(Event::Transfer {
                received,
                total: expected.size,
            });
        },
    )
    .await
    .map_err(|error| match error {
        // A body that matches the digest is the published bytes, so its length needs no check.
        HttpError::DigestMismatch { .. } => verification_failed(
            harness,
            version,
            &format!(
                "the downloaded {name} {} does not match the published digest",
                version.as_str()
            ),
        ),
        HttpError::TooLarge { limit } => verification_failed(
            harness,
            version,
            &format!(
                "the downloaded {name} {} is larger than {limit} bytes",
                version.as_str()
            ),
        ),
        other => download_failed(harness, Some(version), url, other),
    })?;
    Ok(())
}

/// Runs a harness's `--version` probe, `spec`: the program, stopped at the first byte past its
/// bound, or under the `failpoints` feature a test's
/// [version fixture](crate::testing::version_fixture) read in its place.
pub(crate) async fn version_capture(
    cx: &Context,
    spec: &CaptureSpec,
) -> Result<Captured, BackendError> {
    #[cfg(feature = "failpoints")]
    if cx.harness_version_probe_files() {
        return read_version_fixture(spec);
    }
    let _ = cx;
    capture_bounded(spec).await
}

/// Reads the program of `spec` as a version fixture, which prints what follows its header. A
/// file without the header, such as a real program a test left in place, fails the probe instead
/// of passing its text off as the version.
#[cfg(feature = "failpoints")]
fn read_version_fixture(spec: &CaptureSpec) -> Result<Captured, BackendError> {
    let failed = |source: io::Error| BackendError::Spawn {
        program: spec.program.clone(),
        source,
    };
    let bytes = fs::read(&spec.program).map_err(failed)?;
    let stdout = bytes
        .strip_prefix(crate::testing::VERSION_FIXTURE_HEADER)
        .ok_or_else(|| {
            failed(io::Error::new(
                io::ErrorKind::InvalidData,
                "the file is no version fixture",
            ))
        })?;
    Ok(Captured {
        status: ExitStatus::Code(0),
        stdout: stdout.to_vec(),
        overflowed: false,
    })
}

/// Runs the checked download once with `--version`: a build that cannot load on this machine
/// fails here, and the staging directory is removed with it.
async fn post_install_check(
    cx: &Context,
    harness: HarnessKind,
    version: &ReleaseVersion,
    entry: &Path,
    (releases, build): (&dyn Releases, VendorBuild),
) -> Result<(), OpError> {
    let spec = CaptureSpec {
        program: entry.to_path_buf(),
        args: vec!["--version".into()],
        env: probe_env(cx, Some(releases)),
        dir: None,
        timeout: CHECK_TIMEOUT,
        max_output: CHECK_MAX_BYTES,
    };
    let mut attempts = 0;
    let captured = loop {
        let captured = tokio::select! {
            captured = version_capture(cx, &spec) => captured,
            () = cx.cancel().cancelled() => return Err(Cancelled.into()),
        };
        // Another thread's child, between its fork and its exec, can still hold the file this
        // process just wrote, and the kernel then refuses to run it for a moment.
        let busy = matches!(&captured, Err(BackendError::Spawn { source, .. })
            if source.kind() == io::ErrorKind::ExecutableFileBusy);
        attempts += 1;
        if !busy || attempts == BUSY_ATTEMPTS {
            break captured;
        }
        tokio::time::sleep(BUSY_WAIT).await;
    };
    let reason = match captured {
        // The overflow comes first: a program can exit 0 before its overflow is read.
        Ok(captured) if captured.overflowed => {
            format!("it printed more than {} KiB", CHECK_MAX_BYTES / 1024)
        }
        Ok(captured) if captured.status == ExitStatus::Code(0) => return Ok(()),
        Ok(captured) => match captured.status {
            ExitStatus::Code(code) => format!("it ended with exit status {code}"),
            ExitStatus::Signal(signal) => format!("it was killed by signal {signal}"),
        },
        Err(error) => pandra_fs::error_chain(&error),
    };
    let mut error = OpError::new(
        ErrorCode::HarnessPlatformUnsupported,
        format!(
            "{} {} cannot run here: {reason}",
            harness.as_str(),
            version.as_str()
        ),
    );
    if let Some(step) = releases.missing_runtime_step(build) {
        error = error.with_remediation(adapter_step(cx, &step));
    }
    Err(error)
}

/// The environment of a `--version` that no run's environment surrounds: the snapshot's
/// `PATH`, `HOME`, and `TMPDIR`, and the variables the platform's build needs.
pub(crate) fn probe_env(
    cx: &Context,
    releases: Option<&dyn Releases>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = ["PATH", "HOME", "TMPDIR"]
        .into_iter()
        .filter_map(|name| {
            cx.env_vars()
                .get(name)
                .map(|value| (name.into(), value.to_owned()))
        })
        .collect();
    env.extend(
        installation::build_env(releases)
            .into_iter()
            .map(|(name, value)| (name.into(), value.into())),
    );
    env
}

/// `harness_download_failed` for `url`, with the status when the server answered with one;
/// `version` is `None` for the pointer to the newest release.
fn download_failed(
    harness: HarnessKind,
    version: Option<&ReleaseVersion>,
    url: &str,
    error: HttpError,
) -> OpError {
    if matches!(error, HttpError::Cancelled) {
        return Cancelled.into();
    }
    let status = match &error {
        HttpError::Status { status } => Some(*status),
        _ => None,
    };
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or(url);
    let name = harness.as_str();
    let message = match (version, status) {
        (Some(version), Some(404)) => {
            format!("{name} {} was not found at {host}", version.as_str())
        }
        (Some(version), _) => format!(
            "{name} {} could not be downloaded from {host}: {}",
            version.as_str(),
            OpError::from(error).message()
        ),
        (None, _) => format!(
            "{name}'s newest release could not be read from {host}: {}",
            OpError::from(error).message()
        ),
    };
    OpError::new(ErrorCode::HarnessDownloadFailed, message).with_details(json!({
        "harness": name,
        "version": version.map(ReleaseVersion::as_str),
        "url": url,
        "status": status,
    }))
}

/// `harness_verification_failed` with what the check found.
fn verification_failed(harness: HarnessKind, version: &ReleaseVersion, why: &str) -> OpError {
    OpError::new(
        ErrorCode::HarnessVerificationFailed,
        format!(
            "{} {} failed verification: {why}",
            harness.as_str(),
            version.as_str()
        ),
    )
}

/// Reads the newest stable version and what its checksum file or manifest says about this
/// platform's artifact (its digest, and its size when the vendor publishes it): the pointer, then
/// that file, and nothing is written. The install of a run, `harness install`, and `sync` take this
/// result and do not read the file again.
///
/// # Errors
///
/// As [`install_version`] before its download, and `offline_unavailable` before any request.
pub(crate) async fn newest_stable(
    cx: &Context,
    harness: HarnessKind,
    platform: Option<Platform>,
) -> Result<(ReleaseVersion, Expected), OpError> {
    let name = harness.as_str();
    let (_, releases, build) = adapter_and_build(cx, harness, platform)?;
    if cx.network() == NetworkMode::Offline {
        return Err(OpError::new(
            ErrorCode::OfflineUnavailable,
            format!("{name}'s newest release cannot be known offline"),
        )
        .with_details(json!({ "what": format!("{name}'s newest release") }))
        .with_remediation(Remediation {
            command: install_command(cx, &format!("{name}@VERSION"), platform),
            needs_user: true,
            description: "install an exact version once it is downloaded elsewhere".to_owned(),
        }));
    }
    let hosts = release_hosts(cx, releases);
    let net = Net::new(cx);
    let http = net.http()?;
    let pointer_url = releases.stable_url(&hosts, build);
    let pointer = http
        .download(
            &fetch(&pointer_url, releases.max_pointer_bytes()),
            cx.cancel(),
        )
        .await
        .map_err(|error| download_failed(harness, None, &pointer_url, error))?;
    let version = releases.parse_pointer(&pointer.bytes).map_err(|error| {
        OpError::new(
            ErrorCode::HarnessVerificationFailed,
            format!("{name}'s newest release is unknown: {error}"),
        )
    })?;
    let files = releases.release(&hosts, &version, build);
    let expected = checksums(
        cx,
        http,
        &files,
        (harness, &version),
        (releases, build),
        platform,
    )
    .await?;
    Ok((version, expected))
}

/// Fetches `version`'s checksum file or manifest and returns what it says about the artifact,
/// with the artifact URL it names already checked against the hosts, so a refusal downloads
/// nothing more. A manifest that offers only another version is a download failure, whose step
/// installs the newest for the same `platform`.
async fn checksums(
    cx: &Context,
    http: &HttpClient,
    files: &ReleaseFiles,
    (harness, version): (HarnessKind, &ReleaseVersion),
    (releases, build): (&dyn Releases, VendorBuild),
    platform: Option<Platform>,
) -> Result<Expected, OpError> {
    let url = &files.checksums_url;
    let fetched = http
        .download(&fetch(url, releases.max_manifest_bytes()), cx.cancel())
        .await
        .map_err(|error| download_failed(harness, Some(version), url, error))?;
    let expected = match releases.expected(files, version, build, &fetched.bytes) {
        Ok(expected) => expected,
        Err(ExpectedError::Invalid(why)) => {
            return Err(verification_failed(harness, version, &why));
        }
        Err(ExpectedError::NotOffered { newest }) => {
            let name = harness.as_str();
            return Err(OpError::new(
                ErrorCode::HarnessDownloadFailed,
                format!(
                    "{name} {} is not offered for download; the newest is {}",
                    version.as_str(),
                    newest.as_str()
                ),
            )
            .with_details(json!({
                "harness": name,
                "version": version.as_str(),
                "url": url,
                "status": null,
            }))
            .with_remediation(install_step(
                cx,
                name,
                None,
                platform,
                "install the newest release",
            )));
        }
    };
    if let Some(artifact_url) = &expected.artifact_url {
        releases
            .check_artifact_url(&release_hosts(cx, releases), artifact_url)
            .map_err(|why| verification_failed(harness, version, &why))?;
    }
    Ok(expected)
}

/// A download of release metadata, kept in memory up to `max_bytes`.
fn fetch(url: &str, max_bytes: u64) -> DownloadRequest<'_> {
    DownloadRequest {
        url,
        max_bytes,
        expected: None,
        netrc: None,
    }
}

/// `pandra harness install`: each target, or the versions the configuration pins, after
/// checking them all; then the installation runs of each harness use.
///
/// # Errors
///
/// A refused target's error before anything is installed, or the first install that fails, with the installations so far in
/// `details.installed`; `configuration_invalid` for a pinned version that is not exact.
pub async fn harness_install(
    cx: &Context,
    request: &InstallRequest,
) -> Result<HarnessInstallDocument, OpError> {
    let config = load(cx)?;
    let mut document = HarnessInstallDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        installed: Vec::new(),
        uses: Vec::new(),
        warnings: Vec::new(),
    };
    let targets = if request.targets.is_empty() {
        pinned_targets(config.configuration())?
    } else {
        request.targets.clone()
    };
    // Every target is checked before the first download, so a refused one installs nothing.
    let platform = request.platform;
    for target in &targets {
        let (adapter, _, _) = adapter_and_build(cx, target.kind, platform)?;
        if let Some(version) = &target.version {
            policy_warnings(adapter, target.kind, version)?;
        }
    }
    for target in &targets {
        let installed = match &target.version {
            Some(version) => install_version(cx, target.kind, version, platform).await,
            None => match newest_stable(cx, target.kind, platform).await {
                Ok(newest) => install_newest(cx, target.kind, &newest, platform).await,
                Err(error) => Err(error),
            },
        };
        let installed = match installed {
            Ok(installed) => installed,
            Err(error) => {
                return Err(error.with_detail(
                    "installed",
                    serde_json::to_value(&document.installed).unwrap_or_default(),
                ));
            }
        };
        document.warnings.extend(installed.warnings);
        document.installed.push(InstalledHarness {
            harness: target.kind,
            version: installed.installation.version.as_str().to_owned(),
            path: installed.installation.entry.to_string_lossy().into_owned(),
            already_installed: installed.existed,
            platform: platform.and_then(Platform::name).map(str::to_owned),
        });
    }
    // Runs on this machine use none of another platform's installations.
    if platform.is_some() {
        return Ok(document);
    }
    // Once every install is done, so two versions of one harness show the one runs use.
    for kind in HarnessKind::ALL
        .into_iter()
        .filter(|kind| targets.iter().any(|target| target.kind == *kind))
    {
        in_use(cx, kind, &config, &mut document).await?;
    }
    Ok(document)
}

/// The `[harnesses.<name>] version` of each harness, in name order, as targets.
fn pinned_targets(config: Option<&Configuration>) -> Result<Vec<HarnessTarget>, OpError> {
    let mut targets = Vec::new();
    let Some(config) = config else {
        return Ok(targets);
    };
    for kind in HarnessKind::ALL {
        let Some(written) = config
            .harness_settings(kind)
            .and_then(|settings| settings.version.as_ref())
        else {
            continue;
        };
        let version = pinned_version(kind, written).map_err(|issue| {
            OpError::new(ErrorCode::ConfigurationInvalid, issue.message.clone()).with_issue(issue)
        })?;
        targets.push(HarnessTarget {
            kind,
            version: Some(version),
        });
    }
    Ok(targets)
}

/// Adds what runs of `kind` use now to the document, or the selection problem as a warning.
async fn in_use(
    cx: &Context,
    kind: HarnessKind,
    config: &ConfigRead,
    document: &mut HarnessInstallDocument,
) -> Result<(), OpError> {
    let Some(adapter) = adapter_for(kind) else {
        return Ok(());
    };
    let selection = match configured_selection(cx, adapter, config.configuration()) {
        Ok(selection) => selection,
        Err(issue) => {
            document.warnings.push(issue);
            return Ok(());
        }
    };
    let setting = selection.pin_at.as_ref().map(|at| HarnessPinLocation {
        file: at.file.to_string_lossy().into_owned(),
        line: at.line,
    });
    let selected = match selection.result {
        Ok(selected) => selected,
        Err(problem) => {
            let issue = match (&problem, selection.pin_at.as_ref()) {
                // Another version the configuration pins: where, and both ways out.
                (SelectionProblem::PinnedVersionMissing { version }, Some(at)) => {
                    missing_pin(cx, kind, version, Some(at), config.configuration())
                }
                _ => {
                    installation::selection_issue(
                        cx,
                        kind,
                        &problem,
                        None,
                        selection.pin_at.as_ref(),
                    )
                    .0
                }
            };
            document.warnings.push(issue);
            return Ok(());
        }
    };
    let (source, path, version, setting) = match selected {
        Selected::Managed {
            installation,
            pinned,
        } => (
            InstallationSource::Managed,
            installation.entry,
            Some(installation.version.as_str().to_owned()),
            setting.filter(|_| pinned),
        ),
        Selected::PinnedPath { path } => (InstallationSource::PinnedPath, path, None, setting),
        Selected::SearchPath { path } => (InstallationSource::SearchPath, path, None, None),
    };
    let version = match version {
        Some(version) => Some(version),
        None => installation::read_version(cx, adapter, &path, &probe_env(cx, adapter.releases()))
            .await?
            .ok()
            .map(|version| version.as_str().to_owned()),
    };
    document.uses.push(HarnessInUse {
        harness: kind,
        version,
        source,
        path: path.to_string_lossy().into_owned(),
        setting,
    });
    Ok(())
}

/// The installation of `adapter`'s harness a run selects without `--harness-version`: the one
/// `config` pins, else one on `PATH` or managed.
///
/// # Errors
///
/// The issue of a pin that names no version or path a run can use.
pub(crate) fn configured_selection(
    cx: &Context,
    adapter: &dyn Adapter,
    config: Option<&Configuration>,
) -> Result<Selection, Issue> {
    let pin = configured_pin(config, adapter.kind());
    let sources = HarnessSources {
        flag: None,
        pin: pin.as_ref(),
        config,
    };
    installation::select(cx, adapter, &sources)
}

/// The configuration's pin of `kind`, as a run resolves it: `version` before `path`.
pub(crate) fn configured_pin(
    config: Option<&Configuration>,
    kind: HarnessKind,
) -> Option<HarnessPin> {
    let settings = config?.harness_settings(kind)?;
    settings
        .version
        .clone()
        .map(HarnessPin::Version)
        .or_else(|| settings.path.clone().map(HarnessPin::Path))
}

#[cfg(test)]
mod tests {
    use pandra_test_support::TempDir;

    use super::*;

    /// A package's files count only inside it: a link on the way that leaves it does not.
    #[test]
    fn package_files_stay_inside() {
        let temp = TempDir::new();
        let (package, outside) = (temp.path().join("package"), temp.path().join("outside"));
        fs::create_dir_all(package.join("bin")).expect("create the package");
        fs::create_dir_all(&outside).expect("create the outside");
        fs::write(package.join("bin/tool"), "x").expect("write the tool");
        fs::write(outside.join("tool"), "x").expect("write the outside tool");
        std::os::unix::fs::symlink(&outside, package.join("away")).expect("link away");

        assert!(file_inside(&package, "bin/tool"));
        assert!(!file_inside(&package, "away/tool"));
        assert!(!file_inside(&package, "bin"));
    }
}
