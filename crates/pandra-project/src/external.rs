//! The content of a build's external sources, and its charges against the build's one budget.

use std::path::PathBuf;

use pandra_fs::{Budget, WalkError};
use pandra_package::{Digest, Limits, Materialized, Namespace, Node, Package, SkillName, Tree};

use crate::error::{BuildError, Limit};
use crate::plugin::hooks::PluginHooks;
use crate::staleness::ComponentRef;

/// What an agent takes from one external plugin: its skills, each a name and its files, and the
/// plugin's whole tree with the hooks taken from it, when the agent takes its hooks.
pub(crate) type HeldPlugin = (
    Namespace,
    Vec<(SkillName, Tree)>,
    Option<(Tree, PluginHooks)>,
);

/// The materialized content of the pinned Git and HTTPS sources, verified against the lockfile
/// by whoever fetched it: the skills, and the parts that take the places external sources keep
/// in the instructions and the prompt.
///
/// All of it counts against one budget of the package limits as it is added, so a definition
/// that repeats a large source at many places fails before it holds a copy for each.
#[derive(Debug)]
pub struct ExternalContent {
    content: Vec<(ComponentRef, Materialized)>,
    /// What each external plugin gives the agent, by the plugin's name.
    plugins: Vec<HeldPlugin>,
    /// The package of the definition's base, its digest, and the files a local base was built
    /// from.
    base: Option<(Package, Digest, Vec<PathBuf>)>,
    budget: Budget,
}

impl Default for ExternalContent {
    fn default() -> Self {
        Self::within(Limits::default())
    }
}

impl ExternalContent {
    /// No external content, which suffices for a definition without external sources.
    pub fn none() -> Self {
        Self::default()
    }

    /// No content yet, to be held within `limits`.
    pub fn within(limits: Limits) -> Self {
        Self {
            content: Vec::new(),
            plugins: Vec::new(),
            base: None,
            budget: Budget::new(limits.max_entries, limits.max_bytes),
        }
    }

    /// Adds the content of `component`, replacing what it had.
    ///
    /// # Errors
    ///
    /// [`BuildError::Limits`] when the content added so far exceeds the limits; the content
    /// is then not kept.
    pub fn insert(
        &mut self,
        component: ComponentRef,
        content: Materialized,
    ) -> Result<(), BuildError> {
        charge_materialized(&content, &mut self.budget)?;
        self.content.retain(|(known, _)| *known != component);
        self.content.push((component, content));
        Ok(())
    }

    /// Adds what an agent takes from the external plugin `name`, replacing what it had: each
    /// skill's name and its files, with the skill's directory as the root, and, when the agent
    /// takes the plugin's hooks, the plugin's whole tree with those hooks. The whole tree is
    /// charged once, and the skills, which lie in it, are not charged again.
    ///
    /// # Errors
    ///
    /// [`BuildError::Limits`] when the content added so far exceeds the limits.
    pub fn insert_plugin(
        &mut self,
        name: Namespace,
        skills: Vec<(SkillName, Tree)>,
        whole: Option<(Tree, PluginHooks)>,
    ) -> Result<(), BuildError> {
        charge_plugin(&skills, whole.as_ref(), &mut self.budget)?;
        self.plugins.retain(|(known, _, _)| *known != name);
        self.plugins.push((name, skills, whole));
        Ok(())
    }

    /// Sets the package of the definition's base, whatever its source, with its digest.
    /// `local_files` are the files a local base's project was built from, and empty for a
    /// fetched base; they count as packaged local files of this project.
    ///
    /// # Errors
    ///
    /// [`BuildError::Limits`] when the content added so far exceeds the limits.
    pub fn set_base(
        &mut self,
        package: Package,
        digest: Digest,
        local_files: Vec<PathBuf>,
    ) -> Result<(), BuildError> {
        charge_tree(package.tree(), &mut self.budget)?;
        self.base = Some((package, digest, local_files));
        Ok(())
    }

    /// The base's package, when one was set.
    pub(crate) fn base_package(&self) -> Option<&Package> {
        self.base.as_ref().map(|(package, _, _)| package)
    }

    /// The digest of the base's package, when one was set.
    pub fn base_digest(&self) -> Option<Digest> {
        self.base.as_ref().map(|(_, digest, _)| *digest)
    }

    /// The files given to `set_base` with the base, which Pandra gives only for a local base;
    /// empty without a base.
    pub(crate) fn base_files(&self) -> &[PathBuf] {
        self.base
            .as_ref()
            .map_or(&[], |(_, _, files)| files.as_slice())
    }

    /// Counts everything held, the base's package included, against `budget`.
    pub(crate) fn charge_all(&self, budget: &mut Budget) -> Result<(), BuildError> {
        for (_, external) in &self.content {
            charge_materialized(external, budget)?;
        }
        for (_, skills, whole) in &self.plugins {
            charge_plugin(skills, whole.as_ref(), budget)?;
        }
        if let Some((package, _, _)) = &self.base {
            charge_tree(package.tree(), budget)?;
        }
        Ok(())
    }

    /// What is held for the external plugin `name`.
    pub(crate) fn plugin(&self, name: &Namespace) -> Option<&HeldPlugin> {
        self.plugins.iter().find(|(known, _, _)| known == name)
    }

    /// The content of `component`.
    pub(crate) fn get(&self, component: &ComponentRef) -> Option<&Materialized> {
        self.content
            .iter()
            .find(|(known, _)| known == component)
            .map(|(_, content)| content)
    }
}

/// Counts a plugin's content against `budget`: its whole tree when there is one, which holds the
/// skills, else each skill.
fn charge_plugin(
    skills: &[(SkillName, Tree)],
    whole: Option<&(Tree, PluginHooks)>,
    budget: &mut Budget,
) -> Result<(), BuildError> {
    if let Some((tree, _)) = whole {
        return charge_tree(tree, budget);
    }
    for (_, tree) in skills {
        charge_tree(tree, budget)?;
    }
    Ok(())
}

/// Counts `content`, a file or a directory's entries and file contents, against `budget`.
///
/// # Errors
///
/// [`BuildError::Limits`] when the budget runs out.
pub fn charge_materialized(content: &Materialized, budget: &mut Budget) -> Result<(), BuildError> {
    match content {
        Materialized::File(bytes) => take(1, bytes.len(), budget),
        Materialized::Dir(tree) => charge_tree(tree, budget),
    }
}

/// Counts a directory's entries and file contents against `budget`; `pandra-ops` charges every
/// plugin tree it reads with it.
///
/// # Errors
///
/// [`BuildError::Limits`] when the budget runs out.
pub fn charge_tree(tree: &Tree, budget: &mut Budget) -> Result<(), BuildError> {
    let (entries, bytes) = tree.iter().fold((0, 0), |(entries, bytes), (_, node)| {
        let size = match node {
            Node::File(file) => file.contents().len(),
            Node::Directory => 0,
        };
        (entries + 1, bytes + size)
    });
    take(entries, bytes, budget)
}

/// Takes `entries` and `bytes` from `budget`.
fn take(entries: usize, bytes: usize, budget: &mut Budget) -> Result<(), BuildError> {
    charge_content(entries, u64::try_from(bytes).unwrap_or(u64::MAX), budget)
}

/// Counts `entries` entries of `bytes` bytes against `budget`.
///
/// # Errors
///
/// [`BuildError::Limits`] when the budget runs out.
pub fn charge_content(entries: usize, bytes: u64, budget: &mut Budget) -> Result<(), BuildError> {
    budget
        .take_content(entries, bytes)
        .map_err(|error| BuildError::Limits {
            exceeded: match error {
                WalkError::TooManyEntries { limit } => Limit::Entries(limit),
                WalkError::TooManyBytes { limit } => Limit::Bytes(limit),
                _ => unreachable!("counting content fails only when the budget runs out"),
            },
        })
}
