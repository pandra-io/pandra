//! The lines `add` and `lock` print about the files outside a skill's directory that the skill
//! refers to, which are not in the agent.

use std::fmt::Write as _;

use pandra_package::Untrusted;
use pandra_protocol::SkillTools;

use crate::render::column_width;

/// After a blank line, each reference of `skills` to a file outside the skill's directory, a
/// skill's count of the ones not listed, and how to fix them; nothing when there are none.
pub(crate) fn outside_text(skills: &[SkillTools]) -> String {
    let referring: Vec<&SkillTools> = skills
        .iter()
        .filter(|skill| !skill.refers_outside.is_empty())
        .collect();
    if referring.is_empty() {
        return String::new();
    }
    let rows: Vec<(String, String, String)> = referring
        .iter()
        .flat_map(|skill| {
            skill.refers_outside.iter().map(|reference| {
                (
                    Untrusted(&skill.name).to_string(),
                    format!("{}:{}", Untrusted(&reference.file), reference.line),
                    Untrusted(&reference.target).to_string(),
                )
            })
        })
        .collect();
    let names = column_width(rows.iter().map(|row| row.0.as_str()));
    let places = column_width(rows.iter().map(|row| row.1.as_str()));
    let mut text = String::from(
        "\nThese skills refer to files outside their own directory, which are not in the agent:\n",
    );
    for (name, place, target) in &rows {
        let _ = writeln!(text, "  {name:names$}  {place:places$}  {target}");
    }
    for skill in referring.iter().filter(|skill| skill.more_outside > 0) {
        let _ = writeln!(
            text,
            "  {} more in {}",
            skill.more_outside,
            Untrusted(&skill.name)
        );
    }
    text.push_str(
        "    Copy such a file into the skill, or name it by its path from the repository root.\n",
    );
    text
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{OutsideReference, SkillTools};

    use super::outside_text;

    #[test]
    fn outside_links_are_aligned_and_a_skill_past_the_limit_counts_the_rest() {
        let skill = |name: &str, references: &[(&str, u32, &str)], more| SkillTools {
            name: name.to_owned(),
            allowed_tools: Vec::new(),
            removed_hooks: Vec::new(),
            refers_outside: (references.iter())
                .map(|(file, line, target)| OutsideReference {
                    file: (*file).to_owned(),
                    line: *line,
                    target: (*target).to_owned(),
                })
                .collect(),
            more_outside: more,
        };
        let skills = [
            skill("review", &[("SKILL.md", 8, "../docs/a.md")], 0),
            skill("plain", &[], 0),
            skill(
                "demo:lint",
                &[("references/rules.md", 12, "${CLAUDE_PLUGIN_ROOT}/x")],
                3,
            ),
        ];

        assert_eq!(
            outside_text(&skills),
            "
These skills refer to files outside their own directory, which are not in the agent:
  review     SKILL.md:8              ../docs/a.md
  demo:lint  references/rules.md:12  ${CLAUDE_PLUGIN_ROOT}/x
  3 more in demo:lint
    Copy such a file into the skill, or name it by its path from the repository root.
"
        );
    }
}
