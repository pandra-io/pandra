//! `pandra harness remove`: removes one managed harness under the install lock, and keeps the
//! pin, warning when the configuration still pins the version.

use pandra_config::{Configuration, HarnessDownloads, Location};
use pandra_harness::managed::{ManagedHarnesses, Platform, ReleaseVersion};
use pandra_package::Escaped;
use pandra_protocol::{
    ErrorCode, HarnessKind, HarnessRemoveDocument, Issue, IssueCode, SCHEMA_VERSION,
};
use serde_json::json;

use super::install::install_lock;
use crate::config::load::load;
use crate::remedy::pandra_command;
use crate::run::installation::downloads_of;
use crate::{Context, OpError, Remediation};

/// `pandra harness remove NAME@VERSION`, of the installation for `platform`, this machine's when
/// `None`. It does not look for runs that use the version: a running harness keeps its open
/// program file, and a later run finds the version missing. A pin names this machine's
/// installation, so another platform's removal warns of none.
///
/// # Errors
///
/// `harness_installation_not_found` for a version that is not installed, and the errors of the
/// lock, the configuration, and the removal.
pub async fn harness_rm(
    cx: &Context,
    harness: HarnessKind,
    version: &ReleaseVersion,
    platform: Option<Platform>,
) -> Result<HarnessRemoveDocument, OpError> {
    let name = harness.as_str();
    let config = load(cx)?;
    let _lock = install_lock(cx).await?;
    let removed = ManagedHarnesses::new(cx.dirs()).remove(harness, version, platform)?;
    if !removed {
        // The program on `PATH` or a pinned file is the user's, not Pandra's to remove.
        return Err(OpError::new(
            ErrorCode::HarnessInstallationNotFound,
            format!("{name} {} is not a managed harness", version.as_str()),
        )
        .with_remediation(Remediation {
            command: pandra_command(cx, ["harness", "list"]),
            needs_user: false,
            description: "list the installations".to_owned(),
        }));
    }
    let mut warnings = Vec::new();
    let pinned = config
        .configuration()
        .and_then(|config| config.harness_settings(harness))
        .and_then(|settings| settings.version.as_ref())
        .filter(|pinned| platform.is_none() && pinned.value == version.as_str());
    if let Some(pinned) = pinned {
        let next = format!("{} again", next_run(config.configuration()));
        let file = pinned.at.file.to_string_lossy();
        warnings.push(Issue {
            code: IssueCode::HarnessVersionNotInstalled,
            message: format!(
                "{}:{} still pins {name} {}; {next}",
                Escaped(file.as_ref()),
                pinned.at.line,
                version.as_str()
            ),
            details: Some(json!({
                "harness": name,
                "version": version.as_str(),
                "file": file,
                "line": pinned.at.line,
                "next": next,
                "remediation": steps(&[stop_pinning(cx, harness)]),
            })),
        });
    }
    Ok(HarnessRemoveDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        harness,
        version: version.as_str().to_owned(),
        platform: platform.and_then(Platform::name).map(str::to_owned),
        warnings,
    })
}

/// What the next run does about a pinned version that is not installed, by the setting a run
/// decides it with: downloads it, or under `downloads = "manual"` fails.
pub(crate) fn next_run(config: Option<&Configuration>) -> &'static str {
    match downloads_of(config) {
        HarnessDownloads::Automatic => "the next run downloads it",
        HarnessDownloads::Manual => "the next run fails until you install it",
    }
}

/// The warning that the pinned `version` of `harness` is not installed, with what the next run
/// does: at `at`, the pin's file and line, as `harness install` names another version's pin, and
/// without it as `harness use` reports the pin it just wrote.
pub(crate) fn missing_pin(
    cx: &Context,
    harness: HarnessKind,
    version: &ReleaseVersion,
    at: Option<&Location>,
    config: Option<&Configuration>,
) -> Issue {
    let name = harness.as_str();
    let next = next_run(config);
    let mut details = json!({ "harness": name, "version": version.as_str(), "next": next });
    let install = |description: &str| Remediation {
        command: pandra_command(
            cx,
            [
                "harness",
                "install",
                &format!("{name}@{}", version.as_str()),
            ],
        ),
        needs_user: false,
        description: description.to_owned(),
    };
    let message = if let Some(at) = at {
        let file = at.file.to_string_lossy();
        details["file"] = file.as_ref().into();
        details["line"] = at.line.into();
        details["remediation"] = steps(&[install("install it"), stop_pinning(cx, harness)]);
        format!(
            "{}:{} pins {name} {}, which is not installed; {next}",
            Escaped(file.as_ref()),
            at.line,
            version.as_str()
        )
    } else {
        details["remediation"] = steps(&[install("install it now")]);
        format!("{name} {} is not installed; {next}", version.as_str())
    };
    Issue {
        code: IssueCode::HarnessVersionNotInstalled,
        message,
        details: Some(details),
    }
}

/// The step that removes `harness`'s pin, on the configuration file this command used.
pub(crate) fn stop_pinning(cx: &Context, harness: HarnessKind) -> Remediation {
    Remediation {
        command: pandra_command(cx, ["harness", "unuse", harness.as_str()]),
        needs_user: false,
        description: "stop pinning it".to_owned(),
    }
}

/// `steps` as a warning's `details.remediation`, which the CLI shows each on its own lines.
fn steps(steps: &[Remediation]) -> serde_json::Value {
    serde_json::to_value(steps.iter().map(Remediation::step).collect::<Vec<_>>())
        .expect("steps serialize")
}
