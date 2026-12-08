//! Pandra's own skill: printed by `pandra skill`, written by its `--dir` and `--harness`, and added
//! to every run, which it tells how to run other agents and which agent it is.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pandra_fs::{FsError, write_atomic};
use pandra_harness::PreparedSkills;
use pandra_package::SkillName;
use pandra_protocol::{ErrorCode, HarnessKind, SCHEMA_VERSION, SkillDocument, SkillFile};
use serde_json::Value;

use crate::harness::adapter_for;
use crate::session::ancestry::is_nested;
use crate::{Context, OpError, absolute_path};

/// Pandra's skill, the repository's `skills/pandra/` as it is: each file by its path inside the
/// skill's directory, `SKILL.md` first. `SKILL.md` names the others, which an agent reads only for
/// the task they cover, so running agents and creating them each cost only their own file.
pub const SKILL_FILES: [(&str, &str); 6] = [
    ("SKILL.md", include_str!("../../../skills/pandra/SKILL.md")),
    (
        "references/running.md",
        include_str!("../../../skills/pandra/references/running.md"),
    ),
    (
        "references/quests.md",
        include_str!("../../../skills/pandra/references/quests.md"),
    ),
    (
        "references/creating.md",
        include_str!("../../../skills/pandra/references/creating.md"),
    ),
    (
        "references/configuring.md",
        include_str!("../../../skills/pandra/references/configuring.md"),
    ),
    (
        "references/yourself.md",
        include_str!("../../../skills/pandra/references/yourself.md"),
    ),
];

/// The skill's `SKILL.md`, which `pandra skill` prints.
pub const SKILL_MD: &str = SKILL_FILES[0].1;

/// The skill's name, which is also the directory it goes in: harnesses find a skill by its
/// directory's name.
pub const SKILL_DIRECTORY: &str = "pandra";

/// The mode of the written skill: a plain file anyone may read.
const SKILL_FILE_MODE: u32 = 0o644;

/// The key the environment's identity gets when a run has Pandra's skill.
const PANDRA_SKILL_SETTING: &str = "pandra_skill";

/// Whether a run's harness home gets Pandra's own skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PandraSkill {
    /// The package has no skill of that name.
    Include,
    /// The package has its own `pandra` skill.
    Omit,
}

/// Whether a run of a package with `skills` gets Pandra's own skill: at every depth, since it also
/// tells a run at the maximum depth which agent it is, and never over a package's own skill of that
/// name, which harnesses compare exactly.
pub(crate) fn wants_pandra_skill(skills: &[SkillName]) -> PandraSkill {
    if skills.iter().any(|skill| skill.as_str() == SKILL_DIRECTORY) {
        PandraSkill::Omit
    } else {
        PandraSkill::Include
    }
}

impl PandraSkill {
    /// Adds the skill to a run's prepared skills, for `Include`, so the adapter places it as it
    /// places the package's.
    pub(crate) fn add_to(self, skills: &mut PreparedSkills) {
        if self == Self::Include {
            let name: SkillName = SKILL_DIRECTORY.parse().expect("`pandra` is a skill name");
            let files = SKILL_FILES.map(|(path, contents)| (path, contents.as_bytes()));
            skills
                .add(name, &files)
                .expect("a valid package has `skills/pandra` only when it lists that skill");
        }
    }

    /// Marks the settings an environment's identity hashes, for `Include`: a home with the skill
    /// differs from one without, on every harness.
    pub(crate) fn mark(self, settings: &mut BTreeMap<String, Value>) {
        if self == Self::Include {
            settings.insert(PANDRA_SKILL_SETTING.to_owned(), Value::Bool(true));
        }
    }
}

/// `pandra skill --dir DIR`: writes each of the skill's files into `DIR/pandra/`, creating the
/// directories, unless the file holds the same bytes already. Links on the way are followed, as
/// the user named the directory; each file is replaced, never written in place, and other files in
/// `DIR/pandra` stay.
///
/// # Errors
///
/// `io_error` when a directory cannot be created or a file cannot be written; the files before it
/// are written.
pub fn write_skill(cx: &Context, dir: &Path) -> Result<SkillDocument, OpError> {
    let directory = absolute_path(cx, dir).join(SKILL_DIRECTORY);
    let mut files = Vec::with_capacity(SKILL_FILES.len());
    for (relative, contents) in SKILL_FILES {
        let path = directory.join(relative);
        // A joined relative path always has a parent; the skill's directory stands in otherwise.
        let parent = path.parent().unwrap_or(&directory);
        fs::create_dir_all(parent).map_err(|source| FsError::Io {
            operation: "create the directory",
            path: parent.to_path_buf(),
            source,
        })?;
        let written = !holds(&path, contents.as_bytes());
        if written {
            write_atomic(&path, contents.as_bytes(), SKILL_FILE_MODE)?;
        }
        files.push(SkillFile {
            path: path.display().to_string(),
            written,
        });
    }
    Ok(SkillDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        directory: directory.display().to_string(),
        files,
        warnings: Vec::new(),
    })
}

/// `pandra skill --harness NAME`: writes the skill as [`write_skill`] does into the directory where
/// `harness` reads the user's own skills, outside any run, since that directory belongs to the
/// user's own harness configuration.
///
/// # Errors
///
/// `nested_refused` in a nested invocation, before anything is written; otherwise those of
/// [`write_skill`].
///
/// # Panics
///
/// Never in practice: every harness kind has an adapter in this build.
pub fn install_skill(cx: &Context, harness: HarnessKind) -> Result<SkillDocument, OpError> {
    if is_nested(cx) {
        return Err(OpError::new(
            ErrorCode::NestedRefused,
            "a nested run cannot install Pandra's skill into a harness; ask the user to run this \
             command",
        ));
    }
    let adapter = adapter_for(harness).expect("every harness kind has an adapter");
    write_skill(cx, &adapter.user_skill_dir(cx.env_vars(), cx.dirs().home()))
}

/// Whether `path` is, or links to, a regular file with exactly `expected`, so a linked copy that
/// is current stays a link. Anything else, a FIFO included, is replaced without being read.
fn holds(path: &Path, expected: &[u8]) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || usize::try_from(metadata.len()).ok() != Some(expected.len()) {
        return false;
    }
    fs::read(path).is_ok_and(|bytes| bytes == expected)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::SKILL_FILES;

    /// The paths of the files under `dir`, relative to `root`, with `/` between segments.
    fn files_below(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("read the skill's directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                files_below(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).expect("below the root");
                found.push(relative.to_str().expect("a UTF-8 path").replace('\\', "/"));
            }
        }
    }

    /// A file added to the repository's skill reaches the binary, so `SKILL.md` never names a
    /// reference that runs and `pandra skill --dir` lack.
    #[test]
    fn every_file_of_the_skill_is_embedded() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/pandra");
        let mut found = Vec::new();
        files_below(&root, &root, &mut found);
        found.sort();
        let mut embedded: Vec<&str> = SKILL_FILES.iter().map(|(path, _)| *path).collect();
        embedded.sort_unstable();
        assert_eq!(found, embedded);
    }
}
