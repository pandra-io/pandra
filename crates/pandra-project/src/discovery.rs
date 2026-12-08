//! Skill discovery: which directories of a source are skills, and which of them a `pandra add`
//! selects.
//!
//! Listings come from repositories and archives anyone may have written, so discovery reads only
//! the names a listing gives, never follows a link, and lists a candidate it cannot use with the
//! reason instead of failing on it.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::fmt;

use pandra_package::{Digest, ListedKind, Listing, SkillName, Untrusted};

use crate::plugin::SKILL_MD;

/// What `--skill` takes to select every skill.
const ALL: &str = "*";

/// A directory of a source that holds a `SKILL.md` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCandidate {
    /// The directory relative to the source, with `/` between segments; empty for the source
    /// itself.
    pub path: String,
    /// The skill, or why it cannot be selected.
    pub found: Result<FoundSkill, String>,
}

/// A candidate that is a valid skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundSkill {
    /// The name its `SKILL.md` gives.
    pub name: SkillName,
    /// The digest of the directory, as the lockfile pins it.
    pub digest: Digest,
}

/// Why a selector names no single skill or component.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    /// Nothing matches the selector.
    #[error("nothing matches `{}`; available: {}", Untrusted(.selector), List(.available))]
    NotFound {
        /// The selector as given.
        selector: String,
        /// What could be selected.
        available: Vec<String>,
    },
    /// Several things match the selector.
    #[error("`{}` matches several: {}", Untrusted(.selector), List(.candidates))]
    Ambiguous {
        /// The selector as given.
        selector: String,
        /// What it matches.
        candidates: Vec<String>,
    },
    /// `--base` selects the base, and the definition has none.
    #[error("pandra.toml has no `[base]`")]
    NoBase,
    /// `--prompt` selects the prompt, and the definition has none.
    #[error("pandra.toml has no prompt")]
    NoPrompt,
}

/// Shows untrusted items separated by commas.
struct List<'a>(&'a [String]);

impl fmt::Display for List<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("none");
        }
        for (index, item) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}", Untrusted(item))?;
        }
        Ok(())
    }
}

/// Finds the skill directories of a listing: every directory, hidden ones included, that holds a
/// file named `SKILL.md` and is not inside another such directory. A listing whose own root holds
/// `SKILL.md` is one skill, `[""]`. Links and gitlinks are never candidates.
pub fn find_candidates(listing: &Listing) -> Vec<String> {
    let mut dirs = BTreeSet::new();
    for entry in &listing.entries {
        if entry.kind != ListedKind::File {
            continue;
        }
        if entry.path == SKILL_MD {
            return vec![String::new()];
        }
        if let Some(dir) = entry
            .path
            .strip_suffix(SKILL_MD)
            .and_then(|dir| dir.strip_suffix('/'))
        {
            dirs.insert(dir);
        }
    }
    let mut kept: BTreeSet<&str> = BTreeSet::new();
    for dir in dirs {
        let inside = dir
            .match_indices('/')
            .any(|(slash, _)| kept.contains(&dir[..slash]));
        if !inside {
            kept.insert(dir);
        }
    }
    kept.into_iter().map(str::to_owned).collect()
}

/// Counts candidates with the same name and digest once, at the path outside dot-directories, or
/// else at the shorter path; candidates that differ in content, and invalid ones, all stay. The
/// result is sorted by path.
pub fn collapse_candidates(candidates: Vec<SkillCandidate>) -> Vec<SkillCandidate> {
    let mut kept: Vec<SkillCandidate> = Vec::new();
    // The index in `kept` of each valid skill's name and digest, so a hostile source with many
    // skills costs one lookup per candidate.
    let mut seen: HashMap<(SkillName, Digest), usize> = HashMap::new();
    for candidate in candidates {
        let Ok(found) = &candidate.found else {
            kept.push(candidate);
            continue;
        };
        match seen.entry((found.name.clone(), found.digest)) {
            Entry::Occupied(slot) => {
                let index = *slot.get();
                if preferred(&candidate.path, &kept[index].path) {
                    kept[index] = candidate;
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(kept.len());
                kept.push(candidate);
            }
        }
    }
    kept.sort_by(|a, b| a.path.cmp(&b.path));
    kept
}

/// Whether the path `a` is preferred to `b` for one skill: outside dot-directories first, then
/// shorter, then first in byte order.
fn preferred(a: &str, b: &str) -> bool {
    let hidden = |path: &str| path.split('/').any(|segment| segment.starts_with('.'));
    (hidden(a), a.len(), a) < (hidden(b), b.len(), b)
}

/// Selects the valid candidates `selectors` name: a skill's name, its path relative to the source,
/// or `*` for every valid skill. Each candidate is selected once, in path order.
///
/// # Errors
///
/// [`SelectError::NotFound`] for a selector that matches no valid candidate, listing the skills
/// and the invalid candidates with their reasons; [`SelectError::Ambiguous`] for a name that
/// several candidates share, listing their paths.
pub fn select_skills<'c>(
    candidates: &'c [SkillCandidate],
    selectors: &[String],
) -> Result<Vec<&'c SkillCandidate>, SelectError> {
    let mut selected = BTreeSet::new();
    for selector in selectors {
        let valid = candidates
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| Some((index, candidate.found.as_ref().ok()?)));
        if selector == ALL {
            selected.extend(valid.map(|(index, _)| index));
            continue;
        }
        // The source itself is listed as `.`.
        let selector_path = if selector == "." {
            ""
        } else {
            selector.as_str()
        };
        let by_path: Vec<usize> = valid
            .clone()
            .filter(|(index, _)| candidates[*index].path == selector_path)
            .map(|(index, _)| index)
            .collect();
        let matches = if by_path.is_empty() {
            valid
                .filter(|(_, found)| found.name.as_str() == selector)
                .map(|(index, _)| index)
                .collect()
        } else {
            by_path
        };
        match matches.as_slice() {
            [] => {
                return Err(SelectError::NotFound {
                    selector: selector.clone(),
                    available: describe(candidates),
                });
            }
            [index] => {
                selected.insert(*index);
            }
            _ => {
                return Err(SelectError::Ambiguous {
                    selector: selector.clone(),
                    candidates: matches
                        .iter()
                        .map(|&index| shown_path(&candidates[index].path))
                        .collect(),
                });
            }
        }
    }
    Ok(selected
        .into_iter()
        .map(|index| &candidates[index])
        .collect())
}

/// Each candidate as an error lists it: `name (path)`, or `path (reason)` when invalid.
fn describe(candidates: &[SkillCandidate]) -> Vec<String> {
    candidates
        .iter()
        .map(|candidate| {
            let path = shown_path(&candidate.path);
            match &candidate.found {
                Ok(found) => format!("{} ({path})", found.name),
                Err(reason) => format!("{path} (not a valid skill: {reason})"),
            }
        })
        .collect()
}

/// A candidate's path as users read it: `.` for the source itself.
fn shown_path(path: &str) -> String {
    if path.is_empty() {
        ".".to_owned()
    } else {
        path.to_owned()
    }
}
