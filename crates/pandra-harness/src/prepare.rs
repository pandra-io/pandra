//! Preparing a package's skills for every harness: what would run commands, add MCP servers, or
//! name a plugin that the agent's definition does not declare is removed, and each removal is
//! listed; skills that have a namespace are placed in a plugin folder of that name.

use std::collections::{BTreeMap, BTreeSet};

use pandra_package::{
    FileMode, Manifest, Namespace, Node, Package, PackagePath, PathError, SkillError, SkillName,
    SkillRef, Tree, TreeError, Untrusted, namespaced_path, qualified_skill_name,
    skill_front_matter, strip_hooks, to_canonical_vec,
};
use serde_json::{Value, json};

use crate::adapter::{FileRole, HomeEntry, PrepareInput, RoleRef};

/// The generation's file that holds a run's instructions, where an adapter that writes them
/// points its harness.
pub const INSTRUCTIONS_MD: &str = "instructions.md";

/// The directory of a package's skills, which the prepared tree keeps.
const SKILLS: &str = "skills";

/// A skill's main file, whose front matter can register hooks.
const SKILL_MD: &str = "SKILL.md";

/// Codex's file of a skill, which can add MCP servers; no harness gets it.
const OPENAI_YAML: &str = "agents/openai.yaml";

/// The directory of the plugin folders in a prepared tree, one per namespace.
const PLUGINS_DIR: &str = "plugins";

/// The directory of a plugin folder that holds its `plugin.json`. Claude Code reads a plugin's
/// name there, and Codex does too in a folder that has no `.codex-plugin`.
const PLUGIN_MANIFEST_DIR: &str = ".claude-plugin";

/// The beginning of the name a namespace's plugin folder has in a harness home's `skills/`. A
/// skill name has no `_`, so the name never meets a skill's own link.
const PLUGIN_LINK_PREFIX: &str = "plugin_";

/// The file of a plugin folder's manifest directory that names the plugin.
const PLUGIN_JSON: &str = "plugin.json";

/// The directories that make a harness read the folder around them as a plugin: Claude Code
/// reads the first and Codex all three. Anywhere in a skill, one would give the skills below it
/// another namespace than the package's, and on Claude Code its own hooks, agents, and MCP
/// servers; no harness gets them.
const PLUGIN_MANIFEST_DIRS: [&str; 3] = [PLUGIN_MANIFEST_DIR, ".codex-plugin", ".cursor-plugin"];

/// A package's skills, ready to be part of an asset generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSkills {
    /// Every skill's files: a skill without a namespace at `skills/<name>/...`, as the package
    /// has it, and a skill with one at `plugins/<namespace>/skills/<name>/...`, beside the
    /// `plugins/<namespace>/.claude-plugin/plugin.json` that names the namespace.
    pub tree: Tree,
    /// The skills directly under `skills/` in `tree`: the manifest's skills without a namespace,
    /// in its order, then those added with [`add`](Self::add); adapters link these one by one.
    pub names: Vec<SkillName>,
    /// What preparation removed, skill by skill in the manifest's order.
    pub removals: Vec<SkillRemoval>,
}

impl PreparedSkills {
    /// Adds a skill that is not the package's, as `skills/<name>/<path>` for each of `files`, its
    /// `SKILL.md` among them, so adapters place the whole directory as they place the package's
    /// skills.
    ///
    /// # Errors
    ///
    /// The tree's errors, such as for the name of a skill under `skills/`. A skill that has a
    /// namespace is not there, so its name does not collide; callers check names against the
    /// manifest, as `wants_pandra_skill` does.
    ///
    /// # Panics
    ///
    /// When a path of `files` is not a relative path of the package format; callers pass the
    /// paths of a skill Pandra ships.
    pub fn add(&mut self, name: SkillName, files: &[(&str, &[u8])]) -> Result<(), TreeError> {
        for (relative, contents) in files {
            let path = PackagePath::try_new(&format!("{SKILLS}/{name}/{relative}"))
                .expect("a skill's file makes a package path");
            self.tree
                .insert_file(path, contents.to_vec(), FileMode::Regular)?;
        }
        self.names.push(name);
        Ok(())
    }

    /// Adds `skill` as `skills/<name>/`, with its file modes, in place of a skill of that name
    /// there, the package's included; its name is listed once, where a replaced skill had it.
    ///
    /// # Panics
    ///
    /// When a path of `skill` is too long for the package format below `skills/<name>/`;
    /// [`prepare_skill`] refuses such a skill.
    pub fn add_skill(&mut self, skill: &PreparedSkill) {
        let dir = format!("{SKILLS}/{}", skill.name);
        let mut tree = Tree::new();
        for (path, node) in self.tree.iter() {
            if !is_at_or_below(path.as_str(), &dir) {
                copy(&mut tree, path.clone(), node);
            }
        }
        for (path, node) in skill.files.iter() {
            let target = PackagePath::try_new(&format!("{dir}/{path}"))
                .expect("prepare_skill refused a path that does not fit below skills/<name>/");
            copy(&mut tree, target, node);
        }
        self.tree = tree;
        if !self.names.contains(&skill.name) {
            self.names.push(skill.name.clone());
        }
    }
}

/// Inserts `node` at `path` of `tree`, a copy of an entry of another tree.
fn copy(tree: &mut Tree, path: PackagePath, node: &Node) {
    let inserted = match node {
        Node::Directory => tree.insert_dir(path),
        Node::File(file) => tree.insert_file(path, file.contents().to_vec(), file.mode()),
    };
    inserted.expect("entries of a valid tree do not collide in a tree of their own");
}

/// A skill that is not the package's, prepared as a package's skill is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSkill {
    /// The skill.
    pub name: SkillName,
    /// Its files at their paths below its directory, `SKILL.md` among them, without what
    /// preparation removed.
    pub files: Tree,
    /// What preparation removed.
    pub removals: Vec<SkillRemoval>,
}

/// Something preparation removed from a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillRemoval {
    /// The `hooks` entry of the skill's `SKILL.md` front matter.
    Hooks {
        /// The skill.
        skill: SkillName,
        /// The hook events it registered, in order.
        events: Vec<String>,
    },
    /// The skill's `agents/openai.yaml`, with anything below it.
    OpenAiYaml {
        /// The skill.
        skill: SkillName,
    },
    /// The skill's `.claude-plugin`, `.codex-plugin`, and `.cursor-plugin` directories, at any
    /// depth, with anything below them: each would make a harness load the directory around it
    /// as a plugin of its own, under its own name.
    PluginManifest {
        /// The skill.
        skill: SkillName,
    },
}

/// Why package content cannot be prepared for a harness.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    /// A skill's `SKILL.md` cannot be prepared; the reason is the source.
    #[error("skill {} cannot be prepared for the harness", Untrusted(.skill))]
    Skill {
        /// The skill.
        skill: SkillName,
        /// The reason.
        #[source]
        source: SkillError,
    },
    /// A skill's path does not fit the package format below `skills/<name>/`.
    #[error("skill {} has a path that is too long: {source}", Untrusted(.skill))]
    Path {
        /// The skill.
        skill: SkillName,
        /// The reason.
        #[source]
        source: PathError,
    },
}

/// Copies the skills of `package` into a tree of their own, with `hooks` removed from every
/// `SKILL.md` front matter, every `agents/openai.yaml` left out, and every plugin manifest
/// directory (`.claude-plugin`, `.codex-plugin`, `.cursor-plugin`) left out wherever it is in a
/// skill, and lists what was removed. A skill that has a namespace is placed in the plugin folder
/// of its namespace, `plugins/<namespace>/skills/<name>/`, whose generated
/// `.claude-plugin/plugin.json` holds only the namespace's name; every other skill stays at
/// `skills/<name>/` and is listed in `names`.
///
/// All of them run commands or add MCP servers that the agent's definition does not declare, so
/// every harness gets the skills without them; `allowed-tools` stays. Everything else is copied as
/// it is, modes and nested `SKILL.md` files included.
///
/// # Errors
///
/// Returns [`PrepareError::Skill`], naming the first skill in the manifest's order that fails,
/// when its `hooks` cannot be removed safely or its front matter cannot be read for its hook
/// events.
///
/// # Panics
///
/// Never in practice: the copied entries come from a valid package, whose reader checked the paths
/// of its namespaced skills, so none of them collides or is too long.
pub fn prepare_skills(package: &Package) -> Result<PreparedSkills, PrepareError> {
    let source = package.tree();
    let mut removals = Vec::new();
    let mut rewritten = BTreeMap::new();
    let mut dropped = Vec::new();
    let manifest = package.manifest();
    for skill in &manifest.skills {
        let stripped = strip_skill(source, skill, &format!("{SKILLS}/{skill}/"))?;
        removals.extend(stripped.removals);
        rewritten.extend(stripped.rewritten);
        dropped.extend(stripped.dropped);
    }

    let namespaces = manifest.skill_namespaces();
    let mut tree = Tree::new();
    for (path, node) in source.iter() {
        let text = path.as_str();
        let Some(below_skills) = text
            .strip_prefix(SKILLS)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            continue;
        };
        if dropped.iter().any(|dropped| is_at_or_below(text, dropped)) {
            continue;
        }
        let skill = below_skills
            .split_once('/')
            .map_or(below_skills, |(skill, _)| skill);
        let target = match namespaces.get(skill) {
            Some(namespace) => namespaced_path(namespace, path)
                .expect("the package reader checked the namespaced paths"),
            None => path.clone(),
        };
        let inserted = match node {
            Node::Directory => tree.insert_dir(target),
            Node::File(file) => {
                let contents = rewritten
                    .remove(text)
                    .unwrap_or_else(|| file.contents().to_vec());
                tree.insert_file(target, contents, file.mode())
            }
        };
        inserted.expect("entries of a valid tree do not collide in a tree of their own");
    }
    for namespace in manifest.namespaces.keys() {
        let path = format!("{PLUGINS_DIR}/{namespace}/{PLUGIN_MANIFEST_DIR}/{PLUGIN_JSON}");
        let path = PackagePath::try_new(&path).expect("a namespace makes a package path");
        let contents = to_canonical_vec(&json!({"name": namespace.as_str()}))
            .expect("an object with one string serializes");
        tree.insert_file(path, contents, FileMode::Regular)
            .expect("a plugin folder holds only `skills/` before its manifest is written");
    }
    let names = manifest
        .skills
        .iter()
        .filter(|skill| !namespaces.contains_key(skill.as_str()))
        .cloned()
        .collect();
    Ok(PreparedSkills {
        tree,
        names,
        removals,
    })
}

/// Prepares `files`, the files of the skill `name` below its directory, as [`prepare_skills`]
/// prepares a package's skill: `hooks` removed from its `SKILL.md` front matter, and its
/// `agents/openai.yaml` and plugin manifest directories left out, each listed in `removals`.
///
/// # Errors
///
/// [`PrepareError::Skill`] when its `hooks` cannot be removed safely or its front matter cannot
/// be read for its hook events, and [`PrepareError::Path`] when one of its paths does not fit
/// the package format below `skills/<name>/`, where [`PreparedSkills::add_skill`] places it.
///
/// # Panics
///
/// Never in practice: the entries come from one tree, so none of them collides.
pub fn prepare_skill(name: &SkillName, files: &Tree) -> Result<PreparedSkill, PrepareError> {
    let Stripped {
        removals,
        mut rewritten,
        dropped,
    } = strip_skill(files, name, "")?;
    let mut tree = Tree::new();
    for (path, node) in files.iter() {
        let text = path.as_str();
        if dropped.iter().any(|dropped| is_at_or_below(text, dropped)) {
            continue;
        }
        PackagePath::try_new(&format!("{SKILLS}/{name}/{text}")).map_err(|source| {
            PrepareError::Path {
                skill: name.clone(),
                source,
            }
        })?;
        match (node, rewritten.remove(text)) {
            (Node::File(file), Some(contents)) => tree
                .insert_file(path.clone(), contents, file.mode())
                .expect("entries of a valid tree do not collide in a tree of their own"),
            _ => copy(&mut tree, path.clone(), node),
        }
    }
    Ok(PreparedSkill {
        name: name.clone(),
        files: tree,
        removals,
    })
}

/// What preparing one skill changes.
struct Stripped {
    /// What was removed, in the order [`SkillRemoval`]'s variants are listed.
    removals: Vec<SkillRemoval>,
    /// The `SKILL.md` without its `hooks`, by its path, when it had them.
    rewritten: BTreeMap<String, Vec<u8>>,
    /// The paths left out, each with anything below it.
    dropped: Vec<String>,
}

/// What preparing the skill `skill`, whose directory in `source` is `skill_dir` (with its
/// trailing `/`, or empty when `source` is the skill's own tree), changes.
fn strip_skill(
    source: &Tree,
    skill: &SkillName,
    skill_dir: &str,
) -> Result<Stripped, PrepareError> {
    let mut removals = Vec::new();
    let mut rewritten = BTreeMap::new();
    let mut dropped = Vec::new();
    let skill_md = format!("{skill_dir}{SKILL_MD}");
    if let Some(file) = source.file(&skill_md) {
        let fail = |source: SkillError| PrepareError::Skill {
            skill: skill.clone(),
            source,
        };
        if let Some(stripped) = strip_hooks(file.contents()).map_err(fail)? {
            let front_matter = skill_front_matter(file.contents()).map_err(fail)?;
            removals.push(SkillRemoval::Hooks {
                skill: skill.clone(),
                events: front_matter.hook_events().to_vec(),
            });
            rewritten.insert(skill_md, stripped);
        }
    }
    // In any letter case, since a case-insensitive file system opens `Agents/OpenAI.YAML`
    // under the name Codex asks for: compared under the Unicode default case folding the
    // package format uses for its own collisions, which allow one spelling per directory.
    // A skill name and `skills/` fold to themselves.
    let wanted = format!("{skill_dir}{OPENAI_YAML}");
    let openai_yaml = source
        .iter()
        .find(|(path, _)| path.as_str().starts_with(skill_dir) && path.fold_key() == wanted)
        .map(|(path, _)| path.as_str());
    if let Some(openai_yaml) = openai_yaml {
        removals.push(SkillRemoval::OpenAiYaml {
            skill: skill.clone(),
        });
        dropped.push(openai_yaml.to_owned());
    }
    let manifests = plugin_manifest_dirs(source, skill_dir);
    if !manifests.is_empty() {
        removals.push(SkillRemoval::PluginManifest {
            skill: skill.clone(),
        });
        dropped.extend(manifests.into_iter().map(str::to_owned));
    }
    Ok(Stripped {
        removals,
        rewritten,
        dropped,
    })
}

/// The plugin manifest directories below `skill_dir` in `source`: at any depth, since Codex takes
/// the deepest plugin root above a skill, and in any letter case, since a case-insensitive file
/// system opens `.Claude-Plugin` under the name a harness asks for: compared under the Unicode
/// default case folding the package format uses for its own collisions, to which the names in
/// `PLUGIN_MANIFEST_DIRS` fold unchanged. Every directory of a tree is an entry of its own.
fn plugin_manifest_dirs<'a>(source: &'a Tree, skill_dir: &str) -> Vec<&'a str> {
    source
        .iter()
        .filter(|(path, node)| {
            matches!(node, Node::Directory) && path.as_str().starts_with(skill_dir)
        })
        .filter(|(path, _)| {
            let folded = path.fold_key();
            let name = folded
                .rsplit_once('/')
                .map_or(folded.as_str(), |(_, name)| name);
            PLUGIN_MANIFEST_DIRS.contains(&name)
        })
        .map(|(path, _)| path.as_str())
        .collect()
}

/// The home links that give a harness the plugin folders of `manifest`'s namespaces: for each,
/// `skills/plugin_<namespace>` to the generation's `plugins/<namespace>`, in namespace order.
///
/// The folder is linked as a whole: a harness that looks for a plugin's manifest above a skill's
/// resolved path finds it only then.
pub fn plugin_links(manifest: &Manifest) -> Vec<HomeEntry> {
    manifest
        .namespaces
        .keys()
        .map(|namespace| HomeEntry::Link {
            path: format!("{SKILLS}/{PLUGIN_LINK_PREFIX}{namespace}"),
            target: RoleRef::new(FileRole::Generation, &format!("{PLUGINS_DIR}/{namespace}")),
        })
        .collect()
}

/// The path of the `SKILL.md` of the installed skill `skill` below a harness home that has the
/// links of [`generation_link`] and [`plugin_links`]: `skills/<name>/SKILL.md`, or
/// `skills/plugin_<namespace>/skills/<name>/SKILL.md` for a plugin's skill.
pub fn home_skill_path(skill: &SkillRef) -> String {
    let name = &skill.name;
    match &skill.namespace {
        None => format!("{SKILLS}/{name}/{SKILL_MD}"),
        Some(namespace) => {
            format!("{SKILLS}/{PLUGIN_LINK_PREFIX}{namespace}/{SKILLS}/{name}/{SKILL_MD}")
        }
    }
}

/// Returns the name of the skill whose `SKILL.md` the file at `path` is, by the path's shape: an
/// absolute path ending in `skills/<name>/SKILL.md`, with `<name>` a valid skill name. The name
/// carries the namespace of the plugin folder it lies in, through either form a harness is given:
/// a home's `skills/plugin_<namespace>/` or a generation's `plugins/<namespace>/`. Any other path
/// gives `None`.
pub(crate) fn skill_document(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }
    let mut components = path.rsplit('/');
    if components.next()? != SKILL_MD {
        return None;
    }
    let name: SkillName = components.next()?.parse().ok()?;
    if components.next()? != SKILLS {
        return None;
    }
    let folder = components.next();
    let namespace = match (components.next(), folder) {
        (Some(SKILLS), Some(folder)) => folder.strip_prefix(PLUGIN_LINK_PREFIX),
        (Some(PLUGINS_DIR), folder) => folder,
        _ => None,
    }
    .and_then(|namespace| namespace.parse::<Namespace>().ok());
    Some(qualified_skill_name(namespace.as_ref(), &name))
}

/// Reports whether the package path `path` is `ancestor` or below it.
fn is_at_or_below(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The part of an environment's identity that a run's harness settings and features make: both,
/// as `harness_features` and `harness_settings`, when the run has either, and nothing otherwise,
/// so only a run with settings or features changes the environment's identity.
#[must_use]
pub fn environment_identity(input: &PrepareInput<'_>) -> BTreeMap<String, Value> {
    let mut identity = BTreeMap::new();
    if !input.harness_settings.is_empty() || !input.features.is_empty() {
        let features: BTreeSet<&String> = input.features.iter().collect();
        identity.insert("harness_features".to_owned(), json!(features));
        identity.insert(
            "harness_settings".to_owned(),
            Value::Object(input.harness_settings.clone().into_iter().collect()),
        );
    }
    identity
}

/// Writes the instructions `text` to [`INSTRUCTIONS_MD`] in the generation `tree`.
///
/// # Panics
///
/// When `tree` already holds something at that path, which prepared skills never do.
pub fn insert_instructions(tree: &mut Tree, text: &[u8]) {
    let path = PackagePath::try_new(INSTRUCTIONS_MD).expect("instructions.md is a package path");
    tree.insert_file(path, text.to_vec(), FileMode::Regular)
        .expect("the prepared skills hold nothing at instructions.md");
}

/// A home link at `path` to the same path in the generation.
#[must_use]
pub fn generation_link(path: String) -> HomeEntry {
    HomeEntry::Link {
        target: RoleRef::new(FileRole::Generation, &path),
        path,
    }
}
