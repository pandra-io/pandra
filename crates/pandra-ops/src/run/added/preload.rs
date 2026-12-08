//! The skills a run preloads: each entry of `preload-skills` matched against the skills the run
//! installs, and the text that puts their `SKILL.md` into the agent's instructions.

use std::collections::BTreeMap;

use pandra_config::SetBy;
use pandra_harness::{Adapter, PreparedSkill, prepare_skill};
use pandra_package::{
    Digest, File, FileMode, Namespace, Package, PackagePath, SkillName, SkillRef, Tree, Untrusted,
};
use pandra_protocol::{ErrorCode, Issue, IssueCode, PlannedPreload, RecordedPreload};
use pandra_state::SessionRecord;
use serde_json::json;

use super::SKILL_MD;
use crate::approval::SkillNamespaces;
use crate::problems::issue;
use crate::run::NewPreload;
use crate::run::prepare::preparation_failed;
use crate::session::session_label;
use crate::skill::{PandraSkill, SKILL_DIRECTORY, SKILL_MD as PANDRA_SKILL_MD};
use crate::{Context, OpError};

/// The sentence before the blocks: without it, an agent can load a preloaded skill again, which
/// sends the skill a second time with every later request.
const PRELOAD_NOTE: &str = "The skills below are preloaded: each block holds the whole SKILL.md \
     of an installed skill, so the skill is already loaded. Do not load it again or read its \
     SKILL.md.";

/// The skills a run preloads, and the entries it does not install.
#[derive(Debug, Clone, Default)]
pub(crate) struct Preloads {
    /// Each preloaded skill, with its namespace, and the size of the `SKILL.md` its block holds,
    /// in the order of its name.
    pub(crate) skills: Vec<PlannedPreload>,
    /// The entries no skill of the run matches, as written.
    pub(crate) missing: Vec<SkillRef>,
    /// The note, then the blocks of the skills, each a blank line apart; `None` without skills.
    pub(crate) text: Option<String>,
}

impl Preloads {
    /// The preloads a resume of `record` passes: the skills its record names, with the text the
    /// session kept, which no entry of the configuration changes.
    ///
    /// # Errors
    ///
    /// `record_invalid` naming the session when its record names preloads whose text is missing
    /// or is not as long as the record says, and `io_error` when it cannot be read.
    pub(crate) fn of_session(cx: &Context, record: &SessionRecord) -> Result<Self, OpError> {
        let Some(recorded) = &record.preload else {
            return Ok(Self::default());
        };
        let text = cx
            .sessions()?
            .kept_preload(&record.id, recorded.bytes)?
            .ok_or_else(|| {
                OpError::new(
                    ErrorCode::RecordInvalid,
                    format!(
                        "session {} records preloaded skills, but the text it kept of them is \
                         missing",
                        session_label(record)
                    ),
                )
            })?;
        Ok(Self {
            skills: recorded.skills.clone(),
            missing: Vec::new(),
            text: Some(text),
        })
    }

    /// What a new session keeps of these preloads: its record's part and the text; `None`
    /// without skills.
    pub(crate) fn kept(&self) -> Option<NewPreload> {
        let text = self.text.clone()?;
        let record = RecordedPreload {
            skills: self.skills.clone(),
            bytes: u64::try_from(text.len()).unwrap_or(u64::MAX),
            sha256: Digest::sha256(text.as_bytes()).hex(),
        };
        Some(NewPreload { record, text })
    }

    /// What a dry run shows: each preloaded skill with its size, then each entry not found.
    pub(crate) fn planned(&self) -> Vec<PlannedPreload> {
        let missing = self.missing.iter().map(|entry| PlannedPreload {
            name: entry.to_string(),
            bytes: None,
        });
        self.skills.iter().cloned().chain(missing).collect()
    }
}

/// The `preload_skill_not_found` warning for each entry of `preloads` the run does not install,
/// when the agent's table or the guild member's chose the list; an entry of `[defaults]` is
/// skipped without one, since most agents lack some of the skills `[defaults]` names.
pub(super) fn not_found(preloads: &Preloads, origin: &SetBy) -> Vec<Issue> {
    if !matches!(origin, SetBy::Agent { .. } | SetBy::Member { .. }) {
        return Vec::new();
    }
    preloads
        .missing
        .iter()
        .map(|entry| {
            let name = entry.to_string();
            issue(
                IssueCode::PreloadSkillNotFound,
                format!(
                    "skill {} to preload was skipped: the run does not install it",
                    Untrusted(&name)
                ),
                json!({"skill": name}),
            )
        })
        .collect()
}

/// Where the `SKILL.md` of a skill the run installs comes from.
enum Installed<'a> {
    /// The package's skill of that name.
    Package,
    /// A Pandra-level skill, which the run installs in place of the package's of its name.
    PandraLevel(&'a PreparedSkill),
    /// Pandra's own skill.
    Own,
}

/// The skills of `names` that the run installs: the package's, the Pandra-level ones of `added`
/// over the package's of their names, and Pandra's own when `skill` includes it. Each entry is
/// matched with [`SkillRef::matches`]; the blocks name a skill as `adapter`'s harness shows it,
/// with its namespace without an adapter, and give the path of its `SKILL.md` that `adapter`
/// gives.
///
/// # Errors
///
/// `package_invalid` when the `SKILL.md` of a preloaded package skill cannot be prepared, as the
/// run's preparation would fail on it.
pub(super) fn preloads(
    names: &[SkillRef],
    package: &Package,
    added: &[PreparedSkill],
    skill: PandraSkill,
    adapter: Option<&dyn Adapter>,
) -> Result<Preloads, OpError> {
    let manifest = package.manifest();
    let skill_namespaces = manifest.skill_namespaces();
    let mut installed: BTreeMap<&str, (Option<&Namespace>, Installed<'_>)> = manifest
        .skills
        .iter()
        .map(|name| {
            let namespace = skill_namespaces.get(name.as_str()).copied();
            (name.as_str(), (namespace, Installed::Package))
        })
        .collect();
    for prepared in added {
        installed.insert(
            prepared.name.as_str(),
            (None, Installed::PandraLevel(prepared)),
        );
    }
    if skill == PandraSkill::Include {
        installed.insert(SKILL_DIRECTORY, (None, Installed::Own));
    }
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for entry in names {
        match installed.get(entry.name.as_str()) {
            Some((namespace, source)) if entry.matches(&entry.name, *namespace) => {
                let file = skill_file(&entry.name, source, package)?;
                let skill = SkillRef {
                    namespace: namespace.cloned(),
                    name: entry.name.clone(),
                };
                found.push((skill, file));
            }
            _ => missing.push(entry.clone()),
        }
    }
    found.sort_by_cached_key(|(skill, _)| skill.to_string());
    let mut blocks: Vec<String> = found
        .iter()
        .map(|(skill, file)| {
            let shown =
                adapter.map_or_else(|| skill.to_string(), |adapter| adapter.shown_skill(skill));
            let path = adapter
                .and_then(|adapter| adapter.preloaded_skill_path(skill))
                .map_or_default(|path| format!("<path>{path}</path>\n"));
            format!("<skill>\n<name>{shown}</name>\n{path}{file}\n</skill>")
        })
        .collect();
    Ok(Preloads {
        skills: found
            .iter()
            .map(|(skill, file)| PlannedPreload {
                name: skill.to_string(),
                bytes: Some(u64::try_from(file.len()).unwrap_or(u64::MAX)),
            })
            .collect(),
        missing,
        text: (!blocks.is_empty()).then(|| {
            blocks.insert(0, PRELOAD_NOTE.to_owned());
            blocks.join("\n\n")
        }),
    })
}

/// The `SKILL.md` the run installs for the skill `name` from `source`.
fn skill_file(
    name: &SkillName,
    source: &Installed<'_>,
    package: &Package,
) -> Result<String, OpError> {
    Ok(match source {
        Installed::Own => PANDRA_SKILL_MD.to_owned(),
        Installed::PandraLevel(prepared) => text_of(prepared.files.file(SKILL_MD)),
        Installed::Package => {
            // Prepared alone, as the run's preparation prepares the skill's `SKILL.md`.
            let Some(file) = package.tree().file(&format!("skills/{name}/{SKILL_MD}")) else {
                return Ok(String::new());
            };
            let mut tree = Tree::new();
            let path = PackagePath::try_new(SKILL_MD).expect("`SKILL.md` is a package path");
            tree.insert_file(path, file.contents().to_vec(), FileMode::Regular)
                .expect("an empty tree takes one file");
            let prepared = prepare_skill(name, &tree).map_err(|error| {
                preparation_failed(&error, &SkillNamespaces::from_manifest(package.manifest()))
            })?;
            text_of(prepared.files.file(SKILL_MD))
        }
    })
}

/// The text of `file`, empty without one.
fn text_of(file: Option<&File>) -> String {
    file.map_or_default(|file| String::from_utf8_lossy(file.contents()).into_owned())
}
