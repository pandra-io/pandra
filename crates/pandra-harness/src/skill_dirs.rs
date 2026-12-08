//! The directories a run gave the harness to load skills from, which decide whether a call that
//! reads a `SKILL.md` loads a skill.

use std::{collections::BTreeMap, path::PathBuf};

use crate::{RoleRef, prepare};

/// Where a skill directory comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillDirOrigin {
    /// A directory the adapter names, by its role and its path in it.
    Role(RoleRef),
    /// The user's own skill directory, such as `~/.agents/skills`.
    User,
}

/// The directories a run gave the harness to load skills from, each with its origin.
///
/// They are kept as a tree of path components, so a path is compared with them one component at a
/// time, with one map lookup per component of the path. An empty component, as in `a//b`, and `.`
/// are passed over, in a directory and in a path alike.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillDirs {
    root: Node,
}

/// No directories, for an input that borrows them.
pub(crate) static NONE: SkillDirs = SkillDirs {
    root: Node {
        children: BTreeMap::new(),
        origins: Vec::new(),
    },
};

/// A component of a directory's path: the components below it, and the origins of the directories
/// it ends, more than one when two of them have the same path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Node {
    children: BTreeMap<String, Node>,
    origins: Vec<SkillDirOrigin>,
}

impl SkillDirs {
    /// Returns the directories `dirs`, each with its origin. A directory that is not absolute or
    /// not UTF-8 is left out, since every path a harness gives is an absolute JSON string.
    pub fn new(dirs: impl IntoIterator<Item = (PathBuf, SkillDirOrigin)>) -> SkillDirs {
        let mut root = Node::default();
        for (dir, origin) in dirs {
            let Some(dir) = dir.to_str().filter(|dir| dir.starts_with('/')) else {
                continue;
            };
            let node = dir
                .split('/')
                .filter(|component| names_a_dir(component))
                .fold(&mut root, |node, component| {
                    node.children.entry(component.to_owned()).or_default()
                });
            if !node.origins.contains(&origin) {
                node.origins.push(origin);
            }
        }
        SkillDirs { root }
    }

    /// Returns the components of `path` after the directory the adapter named `dir`, passing over
    /// empty ones and `.` as the comparison does, when `path` lies below it, also when it lies
    /// below another directory inside that one. `None` for a relative path, a path with a `..`
    /// component, and a path below no such directory.
    pub fn below<'p>(
        &self,
        dir: &RoleRef,
        path: &'p str,
    ) -> Option<impl Iterator<Item = &'p str> + use<'p>> {
        let rest = self.dirs_above(path).find_map(|(origins, rest)| {
            origins
                .iter()
                .any(|origin| matches!(origin, SkillDirOrigin::Role(role) if role == dir))
                .then_some(rest)
        })?;
        Some(rest.split('/').filter(|component| names_a_dir(component)))
    }

    /// Returns the name of the skill whose `SKILL.md` the file at `path` is, for a path that lies
    /// below one of the directories and ends in `skills/<name>/SKILL.md`, with `<name>` a valid
    /// skill name. The name carries the namespace of the plugin folder it lies in, a home's
    /// `skills/plugin_<namespace>/` or a generation's `plugins/<namespace>/`.
    pub fn skill_document(&self, path: &str) -> Option<String> {
        prepare::skill_document(path).filter(|_| self.dirs_above(path).next().is_some())
    }

    /// The origins of each directory `path` lies below, the outermost first, each with the rest of
    /// `path` after the directory and its `/`.
    fn dirs_above<'s, 'p>(
        &'s self,
        path: &'p str,
    ) -> impl Iterator<Item = (&'s [SkillDirOrigin], &'p str)> {
        let climbs = path.split('/').any(|component| component == "..");
        let mut rest = path.strip_prefix('/').filter(|_| !climbs);
        let mut node = &self.root;
        std::iter::from_fn(move || {
            loop {
                let (component, after) = rest?.split_once('/')?;
                rest = Some(after);
                if !names_a_dir(component) {
                    continue;
                }
                node = node.children.get(component)?;
                if !node.origins.is_empty() {
                    return Some((node.origins.as_slice(), after));
                }
            }
        })
    }
}

/// Whether the path component `component` goes down a directory: an empty one, as in `a//b`, and
/// `.` stay where they are.
fn names_a_dir(component: &str) -> bool {
    !component.is_empty() && component != "."
}
