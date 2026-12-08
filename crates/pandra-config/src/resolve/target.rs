//! The target a run selects, and the implicit target a differing flag or profile drops.

use pandra_protocol::ValueOriginKind;

use super::{ResolveError, Resolved, RunInputs, SetBy, agent_origin, target_origin};
use crate::{Configuration, Located, Location, Target, providers_for};

/// An implicit target that a differing flag or a guild profile's harness left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedTarget {
    /// The target's name.
    pub name: String,
    /// Where the target was selected: the agent's `target` or `defaults.target`.
    pub at: Location,
    /// What dropped it: `--harness`, `--provider`, or a guild profile's `harness`.
    pub by: SetBy,
}

/// A selected target: its name, its definition, and where it was selected.
pub(super) struct Selected<'c> {
    pub(super) name: &'c str,
    pub(super) target: &'c Target,
    pub(super) origin: SetBy,
}

impl Selected<'_> {
    /// The origin of a value the target writes at `at`.
    pub(super) fn origin_at(&self, at: &Location) -> SetBy {
        target_origin(self.name, at)
    }

    /// A value the target writes, with its origin.
    pub(super) fn resolved<T: Clone>(&self, value: &Located<T>) -> Resolved<T> {
        Resolved::new(value.value.clone(), self.origin_at(&value.at))
    }
}

/// The recorded target on resume, else `--target`, else the agent's, else
/// `defaults.target`; an implicit one is dropped when `--harness`, `--provider`, or a profile's harness
/// differs from it.
pub(super) fn select_target<'c>(
    config: Option<&'c Configuration>,
    request: &RunInputs<'_>,
) -> Result<(Option<Selected<'c>>, Option<DroppedTarget>), ResolveError> {
    if let Some(recorded) = request.resume {
        let Some(name) = recorded.target else {
            return Ok((None, None));
        };
        let (name, target) = config
            .and_then(|config| config.targets.get_key_value(name))
            .ok_or_else(|| ResolveError::RecordedTargetMissing {
                name: name.to_owned(),
            })?;
        return Ok((
            Some(Selected {
                name,
                target: &target.value,
                origin: SetBy::Session,
            }),
            None,
        ));
    }
    if let Some(name) = request.target {
        let (name, target) = config
            .and_then(|config| config.targets.get_key_value(name))
            .ok_or_else(|| ResolveError::TargetNotFound {
                name: name.to_owned(),
            })?;
        if let Some((flag, flag_value, target_value)) = differing_flag(&target.value, request) {
            return Err(ResolveError::TargetConflict {
                target: name.clone(),
                flag,
                flag_value,
                target_value,
            });
        }
        return Ok((
            Some(Selected {
                name,
                target: &target.value,
                origin: SetBy::Flag("--target"),
            }),
            None,
        ));
    }
    let implicit = config
        .and_then(|config| config.implicit_target(request.identity))
        .map(|(name, from)| {
            let origin = match from {
                ValueOriginKind::Agent => agent_origin(request.identity, &name.at),
                _ => SetBy::Defaults(name.at.clone()),
            };
            (name, origin)
        });
    let Some((name, origin)) = implicit else {
        return Ok((None, None));
    };
    // Validation refuses a reference to an undefined target, so a missing one selects nothing.
    let Some(target) = config.and_then(|config| config.target(&name.value)) else {
        return Ok((None, None));
    };
    let by = differing_flag(&target.value, request)
        .map(|(flag, _, _)| SetBy::Flag(flag))
        .or_else(|| super::profile::drops(&target.value, request));
    if let Some(by) = by {
        let dropped = DroppedTarget {
            name: name.value.clone(),
            at: name.at.clone(),
            by,
        };
        return Ok((None, Some(dropped)));
    }
    Ok((
        Some(Selected {
            name: &name.value,
            target: &target.value,
            origin,
        }),
        None,
    ))
}

/// The first of `--harness` and `--provider` that differs from `target`, with both values; a
/// harness's only provider counts as no provider.
fn differing_flag(
    target: &Target,
    request: &RunInputs<'_>,
) -> Option<(&'static str, String, String)> {
    let kind = target.harness.value;
    if let Some(harness) = request.harness
        && harness != kind
    {
        return Some(("--harness", harness.to_string(), kind.to_string()));
    }
    let own = |provider: &str| match providers_for(kind) {
        [only] if *only == provider => None,
        _ => Some(provider.to_owned()),
    };
    let provider = request.provider?;
    let written = target.provider.as_ref().map(|p| p.value.as_str());
    (own(provider) != written.and_then(own)).then(|| {
        let target_value = written.map_or_else(
            || match providers_for(kind) {
                [only] => (*only).to_owned(),
                _ => "none".to_owned(),
            },
            str::to_owned,
        );
        ("--provider", provider.to_owned(), target_value)
    })
}
