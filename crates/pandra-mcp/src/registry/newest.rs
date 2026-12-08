//! The newest version of an MCP Registry server (mcp.md, Newest versions).

use pandra_package::is_semver;

use super::client::{VersionStatus, VersionSummary};

/// The newest version: among the versions not deleted, the highest semantic version without a
/// pre-release part (build metadata ignored, ties to the first listed); when no version is a
/// semantic version at all, the one marked latest; otherwise none, because pre-releases are taken
/// only when named.
pub fn pick_newest(versions: &[VersionSummary]) -> Option<&VersionSummary> {
    let candidates: Vec<&VersionSummary> = versions
        .iter()
        .filter(|summary| summary.status != VersionStatus::Deleted)
        .collect();
    // Numbers have no leading zero, so the longer one is larger and equal lengths compare as text.
    let mut best: Option<(&VersionSummary, [(usize, &str); 3])> = None;
    for summary in candidates
        .iter()
        .copied()
        .filter(|summary| is_semver(&summary.version))
    {
        let core = summary.version.split('+').next().unwrap_or_default();
        if core.contains('-') {
            continue;
        }
        let mut numbers = core.split('.');
        let key = [(); 3].map(|()| {
            let number = numbers.next().unwrap_or_default();
            (number.len(), number)
        });
        if best.is_none_or(|(_, best_key)| key > best_key) {
            best = Some((summary, key));
        }
    }
    if let Some((summary, _)) = best {
        return Some(summary);
    }
    if candidates.iter().any(|summary| is_semver(&summary.version)) {
        return None;
    }
    candidates.into_iter().find(|summary| summary.is_latest)
}
