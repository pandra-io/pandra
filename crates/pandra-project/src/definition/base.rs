//! The `[base]` table: the agent a definition builds on, and what it leaves out of it.

use pandra_package::{ServerName, SkillRef};

use super::BaseEntry;
use super::parse::{Field, Walker, find};
use super::source::{base_source, refuse_archive, refuse_browser_page};

/// The keys of the `[base]` table. `url` and `sha256` are among them so that they get the
/// message about what a base is instead of `key_unknown`.
const BASE_KEYS: &[&str] = &[
    "path",
    "git",
    "oci",
    "tag",
    "branch",
    "rev",
    "url",
    "sha256",
    "exclude-skills",
    "exclude-mcp-servers",
    "exclude-instructions",
];

/// Validates `[base]`: a project or a package, and what to leave out of it.
pub(super) fn base(walker: &mut Walker<'_>, field: &Field<'_>) -> Option<BaseEntry> {
    let at = walker.table(field)?;
    let fields = walker.fields(&at.path, at.table, BASE_KEYS);
    let before = walker.problem_count();
    refuse_archive(walker, &fields, "a base");
    let source = if walker.problem_count() == before && !refuse_browser_page(walker, &fields) {
        base_source(walker, &at, &fields, "needs `path`, `git`, or `oci`")
    } else {
        None
    };
    // A skill's name is used once in an agent, so its bare and its qualified form are one skill.
    let exclude_skills = find(&fields, "exclude-skills")
        .map(|field| walker.exclusions(field, |skill: &SkillRef| skill.name.clone()));
    let exclude_mcp_servers = find(&fields, "exclude-mcp-servers")
        .map(|field| walker.exclusions(field, ServerName::clone));
    let exclude_instructions = find(&fields, "exclude-instructions")
        .filter(|field| walker.boolean(field) == Some(true))
        .map(|field| walker.locate(field.key_offset()));
    if walker.problem_count() != before {
        return None;
    }
    Some(BaseEntry {
        source: source?,
        exclude_skills: exclude_skills.flatten(),
        exclude_mcp_servers: exclude_mcp_servers.flatten(),
        exclude_instructions,
        location: walker.locate(at.offset),
    })
}
