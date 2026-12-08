//! The layer a guild profile adds to a run's settings, between the flags and the target: the
//! profile's harness acts as `--harness` does, its model applies on its own harness only, and its
//! effort on any.

use pandra_protocol::{Effort, HarnessKind};

use super::{Resolved, RunInputs, SetBy};
use crate::{Located, Location, Target};

/// One member's values of the guild profile a command applies, each where the guild file writes
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberProfile {
    /// The profile's name.
    pub name: String,
    /// The member the values are for.
    pub member: String,
    /// The harness the member runs on.
    pub harness: Option<Located<HarnessKind>>,
    /// The model, which means something only on `harness`.
    pub model: Option<Located<String>>,
    /// The effort.
    pub effort: Option<Located<Effort>>,
}

impl MemberProfile {
    /// The origin of the profile's `key`, written at `at`.
    fn origin(&self, key: &str, at: &Location) -> SetBy {
        SetBy::Profile {
            key: format!("profiles.{}.members.{}.{key}", self.name, self.member),
            at: at.clone(),
        }
    }
}

/// The profile's harness for a run that creates a session without `--harness`; a resume keeps
/// the session's harness and the flag's harness stands.
pub(super) fn harness(request: &RunInputs<'_>) -> Option<Resolved<HarnessKind>> {
    if request.resume.is_some() || request.harness.is_some() {
        return None;
    }
    let profile = request.profile?;
    let harness = profile.harness.as_ref()?;
    Some(Resolved::new(
        harness.value,
        profile.origin("harness", &harness.at),
    ))
}

/// What dropped `target`: the profile's harness when it differs from the target's.
pub(super) fn drops(target: &Target, request: &RunInputs<'_>) -> Option<SetBy> {
    harness(request)
        .filter(|harness| harness.value != target.harness.value)
        .map(|harness| harness.origin)
}

/// The profile's model when the run is on the profile's harness, `kind`: a model name means
/// something only on its harness, and a resumed session keeps its own.
pub(super) fn model(
    request: &RunInputs<'_>,
    kind: Option<HarnessKind>,
) -> Option<Resolved<String>> {
    let profile = request.profile?;
    let harness = profile.harness.as_ref()?;
    let model = profile.model.as_ref()?;
    (Some(harness.value) == kind)
        .then(|| Resolved::new(model.value.clone(), profile.origin("model", &model.at)))
}

/// The profile's effort, on whichever harness the run is.
pub(super) fn effort(request: &RunInputs<'_>) -> Option<Resolved<Effort>> {
    let profile = request.profile?;
    let effort = profile.effort.as_ref()?;
    Some(Resolved::new(
        effort.value,
        profile.origin("effort", &effort.at),
    ))
}
