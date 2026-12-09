//! Which installation of the harness a run, a resume, a dry run, and `agent list` use, and what
//! each does when the selection finds none: the selection's sources, the issue of each problem
//! with the step that fixes it, and the `--version` probe they share.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_backend::{CaptureSpec, ExitStatus};
use pandra_config::{Configuration, HarnessDownloads, HarnessPin, Located, Location, SetBy};
use pandra_fs::{Cancelled, NetworkMode, error_chain, find_program};
use pandra_harness::managed::{
    Expected, ManagedHarness, ManagedHarnesses, Pin, Platform, ReleaseVersion, Releases, Selected,
    SelectionInput, SelectionProblem, VendorBuild, release_version, select_installation,
};
use pandra_harness::{Adapter, HarnessVersion, LaunchArg, VersionProblem};
use pandra_package::Escaped;
use pandra_protocol::{
    CommandLine, ErrorCode, HarnessKind, InstallationSource, Issue, IssueCode, PlannedInstallation,
};
use serde_json::json;

use super::plan::{PlannedHarness, PreflightMode};
use crate::harness::{
    Offer, install_version, may_offer, newest_stable, offer_install, stop_pinning,
};
use crate::remedy::pandra_command;
use crate::{Context, OpError, Remediation};

/// How long `--version` may take before the harness counts as unreadable.
const VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The most bytes of `--version` output that are read; a version is one short line.
const VERSION_MAX_BYTES: usize = 64 * 1024;

/// What selects the installation: `--harness-version`, and the configuration's pin.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HarnessSources<'a> {
    /// `--harness-version`.
    pub(crate) flag: Option<&'a ReleaseVersion>,
    /// The configuration's `version` or `path`.
    pub(crate) pin: Option<&'a HarnessPin>,
    /// The configuration the pin is in, against whose file a `path` resolves.
    pub(crate) config: Option<&'a Configuration>,
}

/// What selection decided, with where the configuration set the pin that decided it.
#[derive(Debug, Clone)]
pub(crate) struct Selection {
    /// The installation, or why there is none.
    pub(crate) result: Result<Selected, SelectionProblem>,
    /// The `version` or `path` key that selected it; `None` when the flag or nothing did.
    pub(crate) pin_at: Option<Location>,
    /// What asked for an installation, as a plan shows it; `None` for `PATH` or the newest.
    pub(crate) chosen_by: Option<ChosenBy>,
}

/// The version or path asked for, and the flag or setting that asked: the dry run's Harness row.
#[derive(Debug, Clone)]
pub(crate) struct ChosenBy {
    /// The version asked for.
    pub(crate) version: Option<String>,
    /// The program asked for, as written.
    pub(crate) path: Option<String>,
    /// The flag or the key.
    pub(crate) set_by: SetBy,
}

/// Why a missing pinned version is not downloaded now, as `details.reason` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MissingReason {
    /// `[harnesses] downloads = "manual"`.
    Manual,
    /// Network access is off.
    Offline,
    /// The download failed, with the error's message.
    DownloadFailed(String),
}

impl MissingReason {
    fn wire(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Offline => "offline",
            Self::DownloadFailed(_) => "download_failed",
        }
    }
}

/// Parses a configured `version`: the configuration reader takes any text, so this is the one
/// check that it is an exact release.
///
/// # Errors
///
/// The `configuration_invalid` issue at the key's file and line.
pub(crate) fn pinned_version(
    kind: HarnessKind,
    written: &Located<String>,
) -> Result<ReleaseVersion, Issue> {
    release_version(&written.value).map_err(|_| {
        let key = format!("harnesses.{}.version", kind.as_str());
        Issue {
            code: IssueCode::ConfigurationInvalid,
            message: format!(
                "{key} must be an exact version, such as 2.1.317 ({}:{})",
                Escaped(written.at.file.display()),
                written.at.line
            ),
            details: Some(json!({
                "key": key,
                "file": written.at.file.to_string_lossy(),
                "line": written.at.line,
            })),
        }
    })
}

/// Selects the installation of `adapter`'s harness from the sources, the program on `PATH`, and
/// the managed harnesses. Reads the file system only.
///
/// # Errors
///
/// The `configuration_invalid` issue of a pinned `version` that is not an exact release.
pub(crate) fn select(
    cx: &Context,
    adapter: &dyn Adapter,
    sources: &HarnessSources<'_>,
) -> Result<Selection, Issue> {
    let kind = adapter.kind();
    let (pin, pin_at) = match sources.pin {
        Some(HarnessPin::Version(written)) => (
            Some(Pin::Version(pinned_version(kind, written)?)),
            Some(written.at.clone()),
        ),
        Some(HarnessPin::Path(written)) => {
            let path = sources.config.map_or_else(
                || written.value.clone(),
                |config| config.resolve_path_in(&written.value, cx.dirs().home()),
            );
            (Some(Pin::Path(path)), Some(written.at.clone()))
        }
        None => (None, None),
    };
    let on_path = find_program(adapter.program_name(), cx.env_vars());
    let managed = managed_harnesses(cx, adapter);
    let result = select_installation(&SelectionInput {
        flag_version: sources.flag,
        pin: pin.as_ref(),
        on_path: on_path.as_deref(),
        managed: &managed,
    });
    // The flag selects over the configuration, which then decided nothing.
    let chosen_by = match (sources.flag, sources.pin) {
        (Some(flag), _) => Some(ChosenBy {
            version: Some(flag.as_str().to_owned()),
            path: None,
            set_by: SetBy::Flag("--harness-version"),
        }),
        (None, Some(HarnessPin::Version(pin))) => Some(ChosenBy {
            version: Some(pin.value.clone()),
            path: None,
            set_by: SetBy::Harness {
                kind,
                at: pin.at.clone(),
            },
        }),
        (None, Some(HarnessPin::Path(pin))) => Some(ChosenBy {
            version: None,
            path: Some(pin.value.to_string_lossy().into_owned()),
            set_by: SetBy::Harness {
                kind,
                at: pin.at.clone(),
            },
        }),
        (None, None) => None,
    };
    Ok(Selection {
        result,
        pin_at: pin_at.filter(|_| sources.flag.is_none()),
        chosen_by,
    })
}

/// The issue of a selection problem and the step that fixes it. `reason` is why a missing pinned
/// version is not downloaded now, `None` in a command's warning; `at` is where the pin is set.
pub(crate) fn selection_issue(
    cx: &Context,
    kind: HarnessKind,
    problem: &SelectionProblem,
    reason: Option<&MissingReason>,
    at: Option<&Location>,
) -> (Issue, Vec<Remediation>) {
    let name = kind.as_str();
    match problem {
        SelectionProblem::NotInstalled => (
            Issue {
                code: IssueCode::HarnessNotFound,
                message: format!("{name} is not installed"),
                details: Some(json!({ "harness": name })),
            },
            vec![install_step(cx, name, None, None, "install it")],
        ),
        SelectionProblem::PinnedVersionMissing { version } => {
            let why = match reason {
                Some(MissingReason::Manual) => "; [harnesses] downloads is manual".to_owned(),
                Some(MissingReason::Offline) => "; network access is off".to_owned(),
                Some(MissingReason::DownloadFailed(message)) => {
                    format!("; downloading it failed: {message}")
                }
                None => String::new(),
            };
            let mut details = json!({ "harness": name, "version": version.as_str() });
            if let Some(reason) = reason {
                details["reason"] = reason.wire().into();
            }
            (
                Issue {
                    code: IssueCode::HarnessVersionNotInstalled,
                    message: format!("{name} {} is not installed{why}", version.as_str()),
                    details: Some(details),
                },
                match (reason, at) {
                    // Installing the version again would fail the same way: leave the pin
                    // instead. A version only `--harness-version` named has no pin to leave, so
                    // no step changes the cause.
                    (Some(MissingReason::DownloadFailed(_)), Some(_)) => unpin_steps(cx, kind),
                    (Some(MissingReason::DownloadFailed(_)), None) => Vec::new(),
                    _ => vec![install_step(cx, name, Some(version), None, "install it")],
                },
            )
        }
        SelectionProblem::PinnedPathMissing { path } => (
            Issue {
                code: IssueCode::HarnessPathMissing,
                message: format!(
                    "{name} path {} is not an executable file",
                    Escaped(path.display())
                ),
                details: Some(json!({
                    "harness": name,
                    "path": path.to_string_lossy(),
                    "file": at.map(|at| at.file.to_string_lossy()),
                    "line": at.map(|at| at.line),
                })),
            },
            vec![Remediation {
                command: pandra_command(cx, ["harness", "use", name, "--path", "PATH"]),
                needs_user: true,
                description: "set the path of an installed program".to_owned(),
            }],
        ),
    }
}

/// The steps that leave a pinned version that cannot be downloaded: remove the pin, then
/// install the newest release.
pub(crate) fn unpin_steps(cx: &Context, kind: HarnessKind) -> Vec<Remediation> {
    vec![
        stop_pinning(cx, kind),
        install_step(cx, kind.as_str(), None, None, "install the newest release"),
    ]
}

/// `pandra harness install NAME[@VERSION]`.
pub(crate) fn install_step(
    cx: &Context,
    name: &str,
    version: Option<&ReleaseVersion>,
    platform: Option<Platform>,
    description: &str,
) -> Remediation {
    let target = version.map_or_else(
        || name.to_owned(),
        |version| format!("{name}@{}", version.as_str()),
    );
    Remediation {
        command: install_command(cx, &target, platform),
        needs_user: false,
        description: description.to_owned(),
    }
}

/// `pandra harness install TARGET`, with `--platform` for another platform's build.
pub(crate) fn install_command(
    cx: &Context,
    target: &str,
    platform: Option<Platform>,
) -> CommandLine {
    let mut args = vec!["harness", "install", target];
    if let Some(platform) = platform.and_then(Platform::name) {
        args.extend(["--platform", platform]);
    }
    pandra_command(cx, args)
}

/// The `harness_version_unsupported` issue of a managed version, with the step that leaves it:
/// unpinning when a version pin selected it, else installing the newest release. `claude update`
/// would update another installation.
pub(crate) fn managed_version_check(
    cx: &Context,
    adapter: &dyn Adapter,
    version: &HarnessVersion,
    chosen: Chosen,
) -> Result<(), (Issue, Vec<Remediation>)> {
    let Err(problem) = adapter.version_policy().check(version) else {
        return Ok(());
    };
    let name = adapter.kind().as_str();
    let step = if chosen == Chosen::ByPin {
        stop_pinning(cx, adapter.kind())
    } else {
        install_step(cx, name, None, None, "install the newest release")
    };
    Err((unsupported(adapter, version, &problem), vec![step]))
}

/// What chose a managed version, which decides the step that leaves an unsupported one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chosen {
    /// A version pin or `--harness-version`.
    ByPin,
    /// Being the newest installed.
    AsNewest,
}

/// The issue of a version the adapter does not run.
fn unsupported(adapter: &dyn Adapter, version: &HarnessVersion, problem: &VersionProblem) -> Issue {
    let program = adapter.program_name();
    Issue {
        code: IssueCode::HarnessVersionUnsupported,
        message: format!("`{program}` {version} cannot run agents: {problem}"),
        details: Some(json!({ "program": program, "version": version.as_str() })),
    }
}

/// What a selection comes to when nothing is downloaded or run: the dry run's and `agent list`'s
/// answer, which must agree with what the run does.
#[derive(Debug)]
pub(crate) enum Local {
    /// The installation, which a dry run plans from without running it.
    Ready(Selected),
    /// A supported pinned version a run would download at its start.
    DownloadsAtStart(ReleaseVersion),
    /// What stops the run.
    Problem(Issue, Vec<Remediation>),
}

/// What `selection` comes to without a download or a program started.
pub(crate) fn local_outcome(
    cx: &Context,
    adapter: &dyn Adapter,
    selection: Selection,
    downloads: HarnessDownloads,
) -> Local {
    let kind = adapter.kind();
    match selection.result {
        Ok(Selected::Managed {
            installation,
            pinned,
        }) => {
            match managed_version_check(
                cx,
                adapter,
                installation.version.as_ref(),
                if pinned {
                    Chosen::ByPin
                } else {
                    Chosen::AsNewest
                },
            ) {
                Ok(()) => Local::Ready(Selected::Managed {
                    installation,
                    pinned,
                }),
                Err((issue, steps)) => Local::Problem(issue, steps),
            }
        }
        Ok(selected) => Local::Ready(selected),
        Err(SelectionProblem::PinnedVersionMissing { version }) => {
            if let Some(reason) = missing_reason(cx, downloads) {
                let problem = SelectionProblem::PinnedVersionMissing { version };
                let (issue, steps) =
                    selection_issue(cx, kind, &problem, Some(&reason), selection.pin_at.as_ref());
                return Local::Problem(issue, steps);
            }
            // A run would download it, then refuse an unsupported version.
            match managed_version_check(cx, adapter, version.as_ref(), Chosen::ByPin) {
                Ok(()) => Local::DownloadsAtStart(version),
                Err((issue, steps)) => Local::Problem(issue, steps),
            }
        }
        Err(problem) => {
            let (issue, steps) =
                selection_issue(cx, kind, &problem, None, selection.pin_at.as_ref());
            Local::Problem(issue, steps)
        }
    }
}

/// Why a missing version cannot be downloaded now; `None` when a run would download it.
pub(crate) fn missing_reason(cx: &Context, downloads: HarnessDownloads) -> Option<MissingReason> {
    if downloads == HarnessDownloads::Manual {
        Some(MissingReason::Manual)
    } else if cx.network() == NetworkMode::Offline {
        Some(MissingReason::Offline)
    } else {
        None
    }
}

/// `[harnesses] downloads`, automatic without a configuration.
pub(crate) fn downloads_of(config: Option<&Configuration>) -> HarnessDownloads {
    config.map_or(
        HarnessDownloads::Automatic,
        Configuration::harness_downloads,
    )
}

/// The program of a managed version of `adapter`'s harness, relative to its directory: the
/// entry of this platform's build (Codex's `bin/codex`), else the adapter's program name.
pub(crate) fn managed_entry(adapter: &dyn Adapter) -> &'static str {
    platform_build(adapter.releases()).map_or_else(|| adapter.program_name(), |build| build.entry)
}

/// The program of an installation of `adapter`'s harness for the VM backend's guest, relative to
/// its directory: the entry of the vendor's `linux-arm64` build, else the adapter's program name.
pub(crate) fn linux_entry(adapter: &dyn Adapter) -> &'static str {
    adapter
        .releases()
        .and_then(|releases| releases.build(Platform::LINUX_ARM64))
        .map_or_else(|| adapter.program_name(), |build| build.entry)
}

/// The variables the build of this platform needs on top of the adapter's, such as the musl
/// build's `USE_BUILTIN_RIPGREP=0`.
pub(crate) fn build_env(releases: Option<&dyn Releases>) -> Vec<(String, String)> {
    platform_build(releases).map_or_default(|build| {
        build
            .env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    })
}

/// The build of this platform among `releases`, when the adapter downloads its harness and this
/// platform has one.
fn platform_build(releases: Option<&dyn Releases>) -> Option<VendorBuild> {
    releases
        .zip(Platform::detect(Path::new("/")))
        .and_then(|(releases, platform)| releases.build(platform))
}

/// The managed versions of `adapter`'s harness; none when the store cannot be listed.
fn managed_harnesses(cx: &Context, adapter: &dyn Adapter) -> Vec<ManagedHarness> {
    ManagedHarnesses::new(cx.dirs())
        .list(adapter.kind(), managed_entry(adapter), None)
        .unwrap_or_default()
}

/// The launch variables of the harness's build, after the adapter's.
pub(crate) fn launch_env(harness: &PlannedHarness) -> Vec<(OsString, LaunchArg)> {
    harness
        .extra_env
        .iter()
        .map(|(name, value)| (name.into(), LaunchArg::Text(value.into())))
        .collect()
}

/// What the harness step of a preflight planned.
#[derive(Debug, Default)]
pub(crate) struct HarnessPlan {
    /// The harness, when it can run.
    pub(crate) harness: Option<PlannedHarness>,
    /// The installation a dry run shows.
    pub(crate) installation: Option<PlannedInstallation>,
    /// A dry run's note that the run would download a version at its start.
    pub(crate) at_start: Option<String>,
    /// What stops the harness from running, with the steps that fix it.
    pub(crate) problem: Option<(Issue, Vec<Remediation>)>,
    /// What asked for the installation, which a dry run shows.
    pub(crate) chosen_by: Option<ChosenBy>,
    /// The install a run makes once every check passed; `harness` is then the version it
    /// installs, at the path it will have.
    pub(crate) pending: Option<PendingInstall>,
}

/// An install a run defers to the last step before its first change, so that a run any check
/// refuses downloads nothing.
#[derive(Debug)]
pub(crate) struct PendingInstall {
    adapter: &'static dyn Adapter,
    version: ReleaseVersion,
    /// How the person agreed: asked then, or already.
    consent: InstallConsent,
    /// What asked for the version.
    wanted: Wanted,
}

/// What asked a run to install a version.
#[derive(Debug)]
enum Wanted {
    /// The newest release, for a run with nothing installed, with what its manifest says, read
    /// and checked when the run looked it up, so the install does not read it again.
    Newest(Expected),
    /// A version pin, with where it is set.
    Pinned(Option<Location>),
}

impl PendingInstall {
    /// The problem of a run that installs nothing: the harness, or its pinned version, is not
    /// installed; `reason` says why when it is known, and `why` follows the newest's message.
    pub(crate) fn missing(
        &self,
        cx: &Context,
        reason: Option<&MissingReason>,
        why: &str,
    ) -> (Issue, Vec<Remediation>) {
        let kind = self.adapter.kind();
        match &self.wanted {
            Wanted::Pinned(pin_at) => {
                let problem = SelectionProblem::PinnedVersionMissing {
                    version: self.version.clone(),
                };
                selection_issue(cx, kind, &problem, reason, pin_at.as_ref())
            }
            Wanted::Newest(_) => not_installed(cx, kind, why),
        }
    }
}

impl HarnessPlan {
    /// The plan of a harness that can run, or of what stops it.
    fn of(found: Result<PlannedHarness, (Issue, Vec<Remediation>)>) -> HarnessPlan {
        match found {
            Ok(harness) => HarnessPlan {
                harness: Some(harness),
                ..HarnessPlan::default()
            },
            Err(problem) => HarnessPlan {
                problem: Some(problem),
                ..HarnessPlan::default()
            },
        }
    }
}

/// Whether a run may install a harness that is not installed, once its checks so far pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallConsent {
    /// Ask, as a run's offer to install a harness does.
    Ask,
    /// The person already picked the harness to install: install it without asking.
    Given,
    /// A check before the harness's refused the run: install nothing.
    Withheld,
}

/// The harness step of a preflight, after selection: the managed version's policy, the version
/// of a program on `PATH` or at a pinned path (not in a dry run, which starts nothing), and what
/// to do about a selection problem. `env_base` is the environment the harness will have, which
/// its `--version` runs in.
pub(crate) async fn plan_harness(
    cx: &Context,
    adapter: &'static dyn Adapter,
    selection: Selection,
    (downloads, consent): (HarnessDownloads, InstallConsent),
    mode: PreflightMode,
    env_base: &[(OsString, OsString)],
) -> Result<HarnessPlan, OpError> {
    let kind = adapter.kind();
    // The question is the run's alone: nothing is installed, downloads are allowed, nothing found
    // so far refuses the run, and someone can answer or already did.
    if mode == PreflightMode::Run
        && matches!(selection.result, Err(SelectionProblem::NotInstalled))
        && missing_reason(cx, downloads).is_none()
        && match consent {
            InstallConsent::Given => true,
            InstallConsent::Ask => may_offer(cx),
            InstallConsent::Withheld => false,
        }
    {
        return plan_newest(cx, adapter, consent).await;
    }
    let pin_at = selection.pin_at.clone();
    let chosen_by = selection.chosen_by.clone();
    // One decision for the run, the dry run, and `agent list`.
    let outcome = local_outcome(cx, adapter, selection, downloads);
    if mode == PreflightMode::DryRun {
        let plan = match outcome {
            Local::Ready(selected) => dry_plan(adapter, &selected),
            Local::DownloadsAtStart(version) => {
                // The options are checked against the version the run would download.
                let entry = ManagedHarnesses::new(cx.dirs())
                    .dir(kind, &version, None)
                    .join(managed_entry(adapter));
                let at_start = format!("downloads {} {} at start", kind.as_str(), version.as_str());
                let version = version.as_ref().clone();
                HarnessPlan {
                    harness: Some(PlannedHarness::new(adapter, entry, version, Vec::new())),
                    at_start: Some(at_start),
                    ..HarnessPlan::default()
                }
            }
            Local::Problem(issue, steps) => HarnessPlan::of(Err((issue, steps))),
        };
        return Ok(HarnessPlan { chosen_by, ..plan });
    }
    let found = match outcome {
        Local::Ready(Selected::Managed { installation, .. }) => {
            Ok(planned_managed(adapter, installation))
        }
        Local::Ready(Selected::PinnedPath { path }) => {
            program_harness(cx, adapter, path, InstallationSource::PinnedPath, env_base).await?
        }
        Local::Ready(Selected::SearchPath { path }) => {
            match program_harness(cx, adapter, path, InstallationSource::SearchPath, env_base)
                .await?
            {
                // A program on `PATH` that the adapter does not run is passed over for a managed
                // installation it does run.
                Err((issue, steps)) if issue.code == IssueCode::HarnessVersionUnsupported => {
                    newest_supported(cx, adapter)
                        .map(|installation| planned_managed(adapter, installation))
                        .ok_or((issue, steps))
                }
                found => found,
            }
        }
        // A supported pinned version, downloads automatic and online: installed on first use,
        // once every check passed, and not after one refused the run.
        Local::DownloadsAtStart(version) if consent == InstallConsent::Withheld => {
            let problem = SelectionProblem::PinnedVersionMissing { version };
            Err(selection_issue(cx, kind, &problem, None, pin_at.as_ref()))
        }
        Local::DownloadsAtStart(version) => {
            return Ok(HarnessPlan {
                harness: Some(planned_download(cx, adapter, &version)),
                pending: Some(PendingInstall {
                    adapter,
                    version,
                    consent: InstallConsent::Given,
                    wanted: Wanted::Pinned(pin_at),
                }),
                ..HarnessPlan::default()
            });
        }
        Local::Problem(issue, steps) => Err((issue, steps)),
    };
    Ok(HarnessPlan::of(found))
}

/// A run with no installation on a terminal or with `--yes`: the newest release, which the run
/// asks about and installs once every check passed; a failed lookup is `harness_not_found` with
/// why.
async fn plan_newest(
    cx: &Context,
    adapter: &'static dyn Adapter,
    consent: InstallConsent,
) -> Result<HarnessPlan, OpError> {
    let kind = adapter.kind();
    let (version, expected) = match newest_stable(cx, kind, None).await {
        Ok(found) => found,
        Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
        Err(error) => {
            return Ok(HarnessPlan::of(Err(not_installed(
                cx,
                kind,
                &format!(": {}", error.message()),
            ))));
        }
    };
    if let Err(problem) = managed_version_check(cx, adapter, version.as_ref(), Chosen::AsNewest) {
        return Ok(HarnessPlan::of(Err(problem)));
    }
    Ok(HarnessPlan {
        harness: Some(planned_download(cx, adapter, &version)),
        pending: Some(PendingInstall {
            adapter,
            version,
            consent,
            wanted: Wanted::Newest(expected),
        }),
        ..HarnessPlan::default()
    })
}

/// The last step before a run's first change, once every check passed: installs `pending`,
/// after the question when the person has not agreed yet. The harness installed, else the
/// problem that says it is not.
///
/// # Errors
///
/// `interrupted` while asking or downloading.
pub(crate) async fn install_pending(
    cx: &Context,
    pending: &PendingInstall,
) -> Result<Result<PlannedHarness, (Issue, Vec<Remediation>)>, OpError> {
    let kind = pending.adapter.kind();
    let installed = match &pending.wanted {
        Wanted::Pinned(_) => install_version(cx, kind, &pending.version, None)
            .await
            .map(Offer::Installed),
        Wanted::Newest(expected) => {
            let newest = (pending.version.clone(), expected.clone());
            offer_install(cx, kind, newest, pending.consent).await
        }
    };
    match installed {
        Ok(Offer::Installed(installed)) => {
            Ok(Ok(planned_managed(pending.adapter, installed.installation)))
        }
        Ok(Offer::Declined) => Ok(Err(pending.missing(cx, None, " (installation declined)"))),
        Err(error) if error.code() == ErrorCode::Interrupted => Err(error),
        Err(error) => {
            let message = error.message().to_owned();
            let why = format!(": {message}");
            Ok(Err(pending.missing(
                cx,
                Some(&MissingReason::DownloadFailed(message)),
                &why,
            )))
        }
    }
}

/// `harness_not_found` for `kind`, with `why` after its message.
fn not_installed(cx: &Context, kind: HarnessKind, why: &str) -> (Issue, Vec<Remediation>) {
    let (mut issue, steps) = selection_issue(cx, kind, &SelectionProblem::NotInstalled, None, None);
    issue.message.push_str(why);
    (issue, steps)
}

/// The harness a run will have once `version` is installed: its capabilities, at the path the
/// installation will have.
fn planned_download(
    cx: &Context,
    adapter: &'static dyn Adapter,
    version: &ReleaseVersion,
) -> PlannedHarness {
    PlannedHarness::new(
        adapter,
        ManagedHarnesses::new(cx.dirs())
            .dir(adapter.kind(), version, None)
            .join(managed_entry(adapter)),
        version.as_ref().clone(),
        build_env(adapter.releases()),
    )
}

/// The newest managed version of `adapter`'s harness whose version the adapter runs, which
/// runs use in place of a program on `PATH` the adapter does not run (and `harness list` marks).
pub(crate) fn newest_supported(cx: &Context, adapter: &dyn Adapter) -> Option<ManagedHarness> {
    managed_harnesses(cx, adapter)
        .into_iter()
        .filter(|installation| {
            adapter
                .version_policy()
                .check(installation.version.as_ref())
                .is_ok()
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

/// A managed harness a run starts, its version checked already.
fn planned_managed(adapter: &'static dyn Adapter, installation: ManagedHarness) -> PlannedHarness {
    PlannedHarness::new(
        adapter,
        installation.entry,
        installation.version.as_ref().clone(),
        build_env(adapter.releases()),
    )
}

/// A dry run's harness and installation for a usable selection: the managed version, or the
/// adapter's oldest supported version for a program it does not run.
fn dry_plan(adapter: &'static dyn Adapter, selected: &Selected) -> HarnessPlan {
    let (source, path, version) = match selected {
        Selected::Managed { installation, .. } => (
            InstallationSource::Managed,
            installation.entry.clone(),
            Some(installation.version.as_ref().clone()),
        ),
        Selected::PinnedPath { path } => (InstallationSource::PinnedPath, path.clone(), None),
        Selected::SearchPath { path } => (InstallationSource::SearchPath, path.clone(), None),
    };
    let installation = PlannedInstallation {
        source,
        path: path.to_string_lossy().into_owned(),
        version: version.as_ref().map(|version| version.as_str().to_owned()),
    };
    // A dry run starts no program, not even the harness for its version: the adapter's static
    // capabilities at its oldest supported version check the options instead, except the ways
    // to talk to it, which newer versions add: those are checked once the run reads the version.
    let assumed = version.is_none();
    let version = version.unwrap_or_else(|| adapter.version_policy().lower_bound.clone());
    let mut harness = PlannedHarness::new(adapter, path, version, Vec::new());
    if assumed {
        harness.capabilities.interactions = adapter
            .capabilities(&HarnessVersion::new(u64::MAX, u64::MAX, u64::MAX))
            .interactions;
    }
    HarnessPlan {
        harness: Some(harness),
        installation: Some(installation),
        ..HarnessPlan::default()
    }
}

/// A program on `PATH` or at a pinned path (`source`), after its version was read and checked.
/// The steps of a pinned file run that file and remove the pin, since updating the program on
/// `PATH` would not change what the pin runs.
async fn program_harness(
    cx: &Context,
    adapter: &'static dyn Adapter,
    path: PathBuf,
    source: InstallationSource,
    env_base: &[(OsString, OsString)],
) -> Result<Result<PlannedHarness, (Issue, Vec<Remediation>)>, OpError> {
    let program = adapter.program_name();
    let pinned = source == InstallationSource::PinnedPath;
    let version = match read_version(cx, adapter, &path, env_base).await? {
        Ok(version) => version,
        Err(reason) => {
            let shown = if pinned {
                path.to_string_lossy().into_owned()
            } else {
                program.to_owned()
            };
            return Ok(Err((
                Issue {
                    code: IssueCode::HarnessVersionUnknown,
                    message: format!(
                        "cannot read the version of `{0}` from `{0} --version`: {reason}",
                        Escaped(&shown)
                    ),
                    details: Some(json!({ "program": program, "path": path.to_string_lossy() })),
                },
                vec![Remediation {
                    command: CommandLine::new([shown.as_str(), "--version"]),
                    needs_user: false,
                    description: "check what the installed harness prints".to_owned(),
                }],
            )));
        }
    };
    if let Err(problem) = adapter.version_policy().check(&version) {
        let step = if pinned {
            stop_pinning(cx, adapter.kind())
        } else {
            Remediation {
                command: CommandLine::new([program, "update"]),
                needs_user: true,
                description: "update the harness".to_owned(),
            }
        };
        return Ok(Err((unsupported(adapter, &version, &problem), vec![step])));
    }
    Ok(Ok(PlannedHarness::new(adapter, path, version, Vec::new())))
}

/// Reads the version of the harness at `path` from its `--version`, run in `env`; the inner error
/// says why it cannot be read.
///
/// # Errors
///
/// [`OpError`] only when the command is cancelled.
pub(crate) async fn read_version(
    cx: &Context,
    adapter: &dyn Adapter,
    path: &Path,
    env: &[(OsString, OsString)],
) -> Result<Result<HarnessVersion, String>, OpError> {
    let spec = CaptureSpec {
        program: path.to_path_buf(),
        args: vec!["--version".into()],
        env: env.to_vec(),
        dir: None,
        timeout: VERSION_TIMEOUT,
        max_output: VERSION_MAX_BYTES,
    };
    let captured = tokio::select! {
        captured = crate::harness::install::version_capture(cx, &spec) => captured,
        () = cx.cancel().cancelled() => return Err(Cancelled.into()),
    };
    let printed = match captured {
        // What it kept is a prefix, which can read as a version it is not.
        Ok(captured) if captured.overflowed => Err(format!(
            "it printed more than {} KiB",
            VERSION_MAX_BYTES / 1024
        )),
        Ok(captured) if captured.status == ExitStatus::Code(0) => Ok(captured.stdout),
        Ok(captured) => Err(format!("it ended with {:?}", captured.status)),
        Err(error) => Err(error_chain(&error)),
    };
    Ok(printed.and_then(|output| {
        adapter
            .parse_version(&output)
            .map_err(|error| error.to_string())
    }))
}
