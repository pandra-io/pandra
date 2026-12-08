//! How a package becomes `agy`'s files: the generation every session of the agent environment
//! shares, and the entries of each session's home, whose `.gemini` folder a launch points `agy` at.

use std::collections::BTreeSet;

use crate::adapter::WORKSPACE;
use pandra_harness::{
    FileRole, HomeEntry, Preparation, PrepareError, PrepareInput, RoleRef, environment_identity,
    insert_instructions,
};
use pandra_package::{FileMode, Namespace, PackagePath, Tree, namespaced_path, to_canonical_vec};
use serde_json::json;

/// The generation's folder of the plugin folders, one per namespace and Pandra's own.
pub(crate) const PLUGINS: &str = "plugins";

/// The plugin Pandra gives the run's skills that have no namespace in, which `agy` lists as
/// `pandra:<skill>`, so that no workspace skill shares a name with them.
pub(crate) const OWN_PLUGIN: &str = "pandra";

/// The generation's folder of the rule files a TUI run reads its instructions from.
pub(crate) const RULES: &str = "rules";

/// The generation's empty folder, which a run without rule files links the home's rules to.
pub(crate) const NO_RULES: &str = "no-rules";

/// The home's settings file, which `agy` reads its login's provider and the user's settings from.
pub(crate) const SETTINGS_JSON: &str = ".gemini/antigravity-cli/settings.json";

/// The prepared skills' folder of the skills without a namespace, which the generation keeps
/// empty for the home's skills folder to link to.
const SKILLS: &str = "skills";

/// The home's folder of the skills `agy` loads, which holds none, so that its folder
/// `antigravity-cli`, where a launch sets keys of `settings.json`, exists.
const HOME_SKILLS: &str = ".gemini/antigravity-cli/skills";

/// The home's folder of the plugins `agy` loads, one folder per plugin.
pub(crate) const HOME_PLUGINS: &str = ".gemini/config/plugins";

/// The folder of a plugin that names it to `agy`, beside the generated `.claude-plugin`.
const PLUGIN_MANIFEST: &str = ".antigravity-plugin/plugin.json";

/// The permission bits of the home's settings file, which can name the user's Google Cloud
/// project.
const SETTINGS_MODE: u32 = 0o600;

/// The front matter that makes `agy` read a rule file in every turn.
const RULE_FRONT_MATTER: &str = "---\ntrigger: always_on\n---\n";

/// The most bytes of a rule file `agy` reads (`agy` 1.5.24); the rule files Pandra writes are
/// split to stay within it.
const MAX_RULE_BYTES: usize = 24_000;

/// What Pandra's rule files are named with: `pandra-1.md`, `pandra-2.md`, and so on.
pub(crate) const RULE_PREFIX: &str = "pandra-";

/// The generation holds the plugin folders under `plugins/`: one per namespace, with
/// `.antigravity-plugin/plugin.json` beside the generated `.claude-plugin/plugin.json`, and
/// Pandra's own, `plugins/pandra/`, with the skills that have no namespace under `skills/`. A
/// namespace named `pandra`, in any case, shares Pandra's folder, where no skill name collides,
/// since a run leaves out a Pandra-level skill named like a namespace's skill and Pandra's own
/// skill when the package has a skill of its name. With instructions, the generation holds `instructions.md`
/// with them whole, which headless and ACP runs append, and `rules/` with them as rule files for
/// a TUI run; and the empty `skills/` and `no-rules/`. The home links its skills folder to the
/// empty `skills/` and each plugin folder into the generation, and holds
/// `[harnesses.antigravity.settings]` as its `settings.json` when they are set.
///
/// # Errors
///
/// [`PrepareError::Path`] when a skill's path is too long below Pandra's plugin folder.
pub(crate) fn prepare(input: &PrepareInput<'_>) -> Result<Preparation, PrepareError> {
    let own: Namespace = OWN_PLUGIN
        .parse()
        .expect("Pandra's plugin name is a namespace");
    let top_skills = format!("{SKILLS}/");
    let mut generation = Tree::new();
    for (path, node) in input.skills.tree.iter() {
        let text = path.as_str();
        let target = if let Some(rest) = text.strip_prefix(&top_skills) {
            namespaced_path(&own, path).map_err(|source| PrepareError::Path {
                skill: first_segment(rest)
                    .parse()
                    .expect("a skill's folder is named by its skill"),
                source,
            })?
        } else if text == SKILLS {
            // The folder that moves.
            continue;
        } else {
            in_shared_folder(path)
        };
        generation
            .insert_node(target, node)
            .expect("the prepared skills' entries do not collide in their new places");
    }
    for dir in [SKILLS, NO_RULES] {
        let path = PackagePath::try_new(dir).expect("a folder name is a package path");
        generation
            .insert_dir(path)
            .expect("the generation holds these as folders, if at all");
    }
    let plugins: BTreeSet<&str> = (input.package.manifest().namespaces.keys())
        .map(|namespace| WORKSPACE.plugin_of(namespace.as_str()))
        .chain([OWN_PLUGIN])
        .collect();
    let mut home = Vec::new();
    if !input.harness_settings.is_empty() {
        home.push(HomeEntry::File {
            path: SETTINGS_JSON.to_owned(),
            contents: serde_json::to_vec(input.harness_settings).expect("a JSON object serializes"),
            mode: SETTINGS_MODE,
        });
    }
    home.push(HomeEntry::Link {
        path: HOME_SKILLS.to_owned(),
        target: RoleRef::new(FileRole::Generation, SKILLS),
    });
    for plugin in plugins {
        let folder = format!("{PLUGINS}/{plugin}");
        let path = PackagePath::try_new(&format!("{folder}/{PLUGIN_MANIFEST}"))
            .expect("a namespace makes a package path");
        let contents = to_canonical_vec(&json!({"name": plugin}))
            .expect("an object with one string serializes");
        generation
            .insert_file(path, contents, FileMode::Regular)
            .expect("a plugin folder holds no .antigravity-plugin of its own");
        home.push(HomeEntry::Link {
            path: format!("{HOME_PLUGINS}/{plugin}"),
            target: RoleRef::new(FileRole::Generation, &folder),
        });
    }
    if let Some(instructions) = &input.instructions {
        insert_instructions(&mut generation, &instructions.text);
        let parts = rule_parts(&instructions.text);
        // Padded to one width, since `agy` reads a folder's rules in byte order of their names.
        let width = parts.len().to_string().len();
        for (index, part) in parts.into_iter().enumerate() {
            let name = format!("{RULES}/{RULE_PREFIX}{:0width$}.md", index + 1);
            let path = PackagePath::try_new(&name).expect("a rule file's name is a package path");
            let mut contents = RULE_FRONT_MATTER.as_bytes().to_vec();
            contents.extend_from_slice(part);
            generation
                .insert_file(path, contents, FileMode::Regular)
                .expect("the prepared skills hold nothing under rules/");
        }
    }
    Ok(Preparation {
        settings: environment_identity(input),
        generation,
        home,
    })
}

/// `path`, moved into Pandra's plugin folder when it is below the folder of a namespace that
/// spells Pandra's plugin's name in another case.
fn in_shared_folder(path: &PackagePath) -> PackagePath {
    let mut segments = path.as_str().splitn(3, '/');
    match (segments.next(), segments.next(), segments.next()) {
        (Some(PLUGINS), Some(plugin), rest) if WORKSPACE.plugin_of(plugin) != plugin => {
            let moved = rest.map_or_else(
                || format!("{PLUGINS}/{OWN_PLUGIN}"),
                |rest| format!("{PLUGINS}/{OWN_PLUGIN}/{rest}"),
            );
            PackagePath::try_new(&moved).expect("a path that keeps its length is a package path")
        }
        _ => path.clone(),
    }
}

/// The first segment of the `/`-separated `path`.
fn first_segment(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

/// `text` in parts that each fit a rule file with its front matter, in order: each ends at a line
/// end, unless a single line is longer than a part, which is cut at a character boundary.
fn rule_parts(text: &[u8]) -> Vec<&[u8]> {
    let budget = MAX_RULE_BYTES - RULE_FRONT_MATTER.len();
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.len() > budget {
        let window = &rest[..budget];
        let end = match window.iter().rposition(|&byte| byte == b'\n') {
            Some(newline) => newline + 1,
            // A UTF-8 continuation byte starts no character.
            None => (1..=budget)
                .rev()
                .find(|&end| rest[end] & 0xC0 != 0x80)
                .unwrap_or(budget),
        };
        let (part, after) = rest.split_at(end);
        parts.push(part);
        rest = after;
    }
    if !rest.is_empty() {
        parts.push(rest);
    }
    parts
}
