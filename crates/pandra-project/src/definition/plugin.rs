//! The `[plugins.<name>]` tables: a plugin's source and the skills it takes or leaves out.

use pandra_package::{Namespace, SkillName};

use super::PluginEntry;
use super::parse::{Field, Walker, find};
use super::source::{refuse_browser_page, source};

/// The keys of a `[plugins.<name>]` table: a source, what to leave out, and whether to take
/// the hooks.
const PLUGIN_KEYS: &[&str] = &[
    "path",
    "git",
    "url",
    "tag",
    "branch",
    "rev",
    "sha256",
    "exclude-skills",
    "skills",
    "hooks",
];

/// Validates `[plugins]`: every key is a namespace and every value a source table with
/// optional `skills` or `exclude-skills`.
pub(super) fn plugins(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<PluginEntry> {
    let Some(plugins) = walker.table(field) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for plugin in walker.entries(&plugins.path, plugins.table) {
        let name = walker.key_name::<Namespace>(&plugin);
        let Some(at) = walker.table(&plugin) else {
            continue;
        };
        let fields = walker.fields(&at.path, at.table, PLUGIN_KEYS);
        let source = if refuse_browser_page(walker, &fields) {
            None
        } else {
            source(walker, &at, &fields, "needs `path`, `git`, or `url`")
        };
        let mut lists = [None, None];
        for (list, key) in lists.iter_mut().zip(["exclude-skills", "skills"]) {
            if let Some(field) = find(&fields, key) {
                *list = Some((field, walker.exclusions(field, SkillName::clone)));
            }
        }
        let [excluded, listed] = lists;
        let hooks = find(&fields, "hooks").and_then(|field| {
            let take = walker.boolean(field)?;
            Some((take, walker.locate(field.key_offset())))
        });
        if let (Some(_), Some((field, _))) = (&excluded, &listed) {
            walker.invalid_key(
                field,
                "cannot be given with `exclude-skills`; a table names the skills it takes or those it leaves out",
            );
        }
        let (exclude_skills, skills) = match (excluded, listed) {
            (Some((_, None)), _) | (_, Some((_, None))) => continue,
            (excluded, listed) => (
                excluded.and_then(|(_, names)| names),
                listed.and_then(|(_, names)| names),
            ),
        };
        if let (Some(name), Some(source)) = (name, source) {
            let location = walker.locate(at.offset);
            found.push(PluginEntry {
                name,
                source,
                exclude_skills,
                skills,
                hooks,
                location,
            });
        }
    }
    found
}
