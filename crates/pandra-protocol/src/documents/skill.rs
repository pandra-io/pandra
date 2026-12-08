//! The documents of `pandra skill`.

use serde::{Deserialize, Serialize};

use crate::Issue;

/// What `pandra skill --dir DIR --json` or `--harness NAME --json` prints: where each file of
/// Pandra's skill went, and whether it changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SkillDocument::example()))]
pub struct SkillDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The skill's absolute directory: `pandra` in the directory `--dir` names, or in the one where
    /// the harness `--harness` names reads the user's skills.
    pub directory: String,
    /// Each file of the skill, `SKILL.md` first.
    pub files: Vec<SkillFile>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// One file that `pandra skill` wrote or found current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillFile {
    /// The file's absolute path, under `directory`.
    pub path: String,
    /// Whether the file was written; `false` when it already held the same bytes.
    pub written: bool,
}

#[cfg(feature = "schema")]
impl SkillDocument {
    fn example() -> Self {
        let file = |path: &str, written| SkillFile {
            path: format!("/home/me/.claude/skills/pandra/{path}"),
            written,
        };
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            directory: "/home/me/.claude/skills/pandra".to_owned(),
            files: vec![
                file("SKILL.md", true),
                file("references/running.md", false),
                file("references/quests.md", false),
                file("references/creating.md", true),
                file("references/configuring.md", false),
                file("references/yourself.md", false),
            ],
            warnings: Vec::new(),
        }
    }
}
