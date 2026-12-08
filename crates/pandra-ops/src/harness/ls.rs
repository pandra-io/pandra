//! `pandra harness list`: every managed harness and every harness program on `PATH` or at a
//! pinned path, with its version, whether this Pandra supports it, and whether runs use it. The
//! network is never contacted.

use std::cmp::Ordering;
use std::path::PathBuf;

use pandra_fs::find_program;
use pandra_harness::managed::{ManagedHarnesses, Platform, Selected, SelectionProblem};
use pandra_harness::{Adapter, HarnessVersion, VersionProblem};
use pandra_protocol::{
    HarnessEntry, HarnessKind, HarnessListDocument, InUse, InstallationSource, RemediationStep,
    SCHEMA_VERSION, SupportReason, SupportStatus,
};

use super::adapter_for;
use super::install::{configured_selection, probe_env};
use super::rm::{missing_pin, stop_pinning};
use crate::config::load::load;
use crate::run::installation;
use crate::{Context, OpError};

/// The headings of the table `pandra harness list` prints, in the order of [`harness_cells`].
pub const HARNESS_COLUMNS: [&str; 6] = [
    "HARNESS",
    "VERSION",
    "SOURCE",
    "PLATFORM",
    "PANDRA SUPPORT",
    "IN USE",
];

/// The cells of `entry`'s row under [`HARNESS_COLUMNS`]: the harness, its version or `unknown`,
/// where it comes from, the platform of another platform's installation or `-`, whether this
/// Pandra supports it and why not, and whether runs use it.
///
/// The cells are not escaped: the version is what a program printed and the platform a
/// directory's name, and whoever shows the row escapes them for its medium.
pub fn harness_cells(entry: &HarnessEntry) -> [String; 6] {
    let support = match (entry.support.reason, &entry.support.needs) {
        (None, _) => "yes".to_owned(),
        (Some(SupportReason::TooOld), Some(needs)) => format!("no (needs {needs})"),
        (Some(SupportReason::TooOld), None) => "no".to_owned(),
        (Some(SupportReason::KnownBroken), _) => "no (known broken)".to_owned(),
        (Some(SupportReason::VersionUnknown), _) => "no (version unknown)".to_owned(),
    };
    let in_use = match entry.in_use {
        InUse::Yes => "yes",
        InUse::Pinned => "yes (pinned)",
        InUse::No => "no",
    };
    [
        entry.harness.as_str().to_owned(),
        entry.version.as_deref().unwrap_or("unknown").to_owned(),
        source_name(entry.source).to_owned(),
        entry.platform.clone().unwrap_or_else(|| "-".to_owned()),
        support,
        in_use.to_owned(),
    ]
}

/// Where an installation comes from, as `pandra harness list` names it.
pub fn source_name(source: InstallationSource) -> &'static str {
    match source {
        InstallationSource::Managed => "managed",
        InstallationSource::SearchPath => "PATH",
        InstallationSource::PinnedPath => "path",
    }
}

/// One installation before it is shown: its version as read, for the order.
struct Found {
    source: InstallationSource,
    path: PathBuf,
    version: Option<HarnessVersion>,
    /// Another platform's installation, which runs on this machine never use.
    platform: Option<Platform>,
}

/// `pandra harness list`.
///
/// # Errors
///
/// The configuration's errors, and cancellation while a `--version` runs.
pub async fn harness_ls(cx: &Context) -> Result<HarnessListDocument, OpError> {
    let config = load(cx)?;
    let mut document = HarnessListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        harnesses: Vec::new(),
        warnings: Vec::new(),
    };
    for kind in HarnessKind::ALL {
        // Only the harnesses with an adapter in this build are listed.
        let Some(adapter) = adapter_for(kind) else {
            continue;
        };
        let program = adapter.program_name();
        // The selection says which entry runs use; a pin that names nothing is a warning.
        let selection = match configured_selection(cx, adapter, config.configuration()) {
            Ok(selection) => Some(selection),
            Err(issue) => {
                document.warnings.push(issue);
                None
            }
        };
        let mut found = managed(cx, adapter);
        let env = probe_env(cx, adapter.releases());
        let mut programs = Vec::new();
        if let Some(path) = find_program(program, cx.env_vars()) {
            programs.push((InstallationSource::SearchPath, path));
        }
        if let Some(selection) = &selection {
            match &selection.result {
                // A `path` setting is listed when it selects a program.
                Ok(Selected::PinnedPath { path }) => {
                    programs.push((InstallationSource::PinnedPath, path.clone()));
                }
                Err(problem @ SelectionProblem::PinnedPathMissing { .. }) => {
                    let (issue, _) = installation::selection_issue(
                        cx,
                        kind,
                        problem,
                        None,
                        selection.pin_at.as_ref(),
                    );
                    document.warnings.push(issue);
                }
                // A pin that every run downloads, or fails on, is said as `harness install` says it.
                Err(SelectionProblem::PinnedVersionMissing { version }) => {
                    document.warnings.push(missing_pin(
                        cx,
                        kind,
                        version,
                        selection.pin_at.as_ref(),
                        config.configuration(),
                    ));
                }
                _ => {}
            }
        }
        for (source, path) in programs {
            let version = installation::read_version(cx, adapter, &path, &env)
                .await?
                .ok();
            found.push(Found {
                source,
                path,
                version,
                platform: None,
            });
        }
        found.sort_by(order);
        let selected = selection
            .and_then(|selection| selection.result.ok())
            .map(|selected| in_place_of_unsupported(cx, adapter, selected, &found));
        for entry in found {
            let support = support_of(adapter, entry.version.as_ref());
            document.harnesses.push(HarnessEntry {
                harness: kind,
                version: entry.version.as_ref().map(|v| v.as_str().to_owned()),
                in_use: in_use(selected.as_ref(), &entry),
                source: entry.source,
                path: entry.path.to_string_lossy().into_owned(),
                platform: entry.platform.and_then(Platform::name).map(str::to_owned),
                remediation: steps_of(cx, kind, entry.source, &support),
                support,
            });
        }
    }
    Ok(document)
}

/// The managed installations of `adapter`'s harness, this machine's and those for the VM
/// backend's guest; none of a kind whose store cannot be listed.
fn managed(cx: &Context, adapter: &dyn Adapter) -> Vec<Found> {
    let store = ManagedHarnesses::new(cx.dirs());
    [
        (installation::managed_entry(adapter), None),
        (
            installation::linux_entry(adapter),
            Some(Platform::LINUX_ARM64),
        ),
    ]
    .into_iter()
    .flat_map(|(entry, platform)| {
        store
            .list(adapter.kind(), entry, platform)
            .unwrap_or_default()
            .into_iter()
            .map(move |installation| Found {
                source: InstallationSource::Managed,
                path: installation.entry,
                version: Some(installation.version.as_ref().clone()),
                platform,
            })
    })
    .collect()
}

/// The steps of an entry: a pinned file that runs refuse is left by removing the pin, since
/// Pandra does not update a file it did not install.
fn steps_of(
    cx: &Context,
    kind: HarnessKind,
    source: InstallationSource,
    support: &SupportStatus,
) -> Vec<RemediationStep> {
    if source == InstallationSource::PinnedPath && !support.supported {
        vec![stop_pinning(cx, kind).step()]
    } else {
        Vec::new()
    }
}

/// What runs use for `selected`: a program on `PATH` whose version the adapter does not run is
/// passed over for the newest managed harness it does run, as a run's lookup does.
fn in_place_of_unsupported(
    cx: &Context,
    adapter: &dyn Adapter,
    selected: Selected,
    found: &[Found],
) -> Selected {
    let Selected::SearchPath { path } = &selected else {
        return selected;
    };
    let unsupported = found.iter().any(|entry| {
        entry.source == InstallationSource::SearchPath
            && entry.path == *path
            && entry
                .version
                .as_ref()
                .is_some_and(|version| adapter.version_policy().check(version).is_err())
    });
    match installation::newest_supported(cx, adapter) {
        Some(installation) if unsupported => Selected::Managed {
            installation,
            pinned: false,
        },
        _ => selected,
    }
}

/// Whether this Pandra supports `version`, `None` when it cannot be read.
fn support_of(adapter: &dyn Adapter, version: Option<&HarnessVersion>) -> SupportStatus {
    let refused = |reason, needs| SupportStatus {
        supported: false,
        reason: Some(reason),
        needs,
    };
    let Some(version) = version else {
        return refused(SupportReason::VersionUnknown, None);
    };
    match adapter.version_policy().check(version) {
        Ok(()) => SupportStatus {
            supported: true,
            reason: None,
            needs: None,
        },
        Err(VersionProblem::TooOld { lower_bound }) => {
            refused(SupportReason::TooOld, Some(format!("{lower_bound}+")))
        }
        Err(VersionProblem::Incompatible) => refused(SupportReason::KnownBroken, None),
    }
}

/// Whether runs use `entry`: `pinned` when a version pin selects it; a `path` setting is `yes`,
/// since its source already says so. Another platform's installation is never the one selected.
fn in_use(selected: Option<&Selected>, entry: &Found) -> InUse {
    match selected {
        Some(Selected::Managed {
            installation,
            pinned,
        }) if entry.source == InstallationSource::Managed && installation.entry == entry.path => {
            if *pinned {
                InUse::Pinned
            } else {
                InUse::Yes
            }
        }
        Some(Selected::PinnedPath { path })
            if entry.source == InstallationSource::PinnedPath && *path == entry.path =>
        {
            InUse::Yes
        }
        Some(Selected::SearchPath { path })
            if entry.source == InstallationSource::SearchPath && *path == entry.path =>
        {
            InUse::Yes
        }
        _ => InUse::No,
    }
}

/// Newest version first, unreadable versions last, then `managed`, `PATH`, `path`, and this
/// machine's installation before another platform's.
fn order(a: &Found, b: &Found) -> Ordering {
    let rank = |source: InstallationSource| match source {
        InstallationSource::Managed => 0,
        InstallationSource::SearchPath => 1,
        InstallationSource::PinnedPath => 2,
    };
    match (&a.version, &b.version) {
        (Some(x), Some(y)) => y.cmp(x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
    .then_with(|| rank(a.source).cmp(&rank(b.source)))
    .then_with(|| a.platform.is_some().cmp(&b.platform.is_some()))
}
