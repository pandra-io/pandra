//! Package validation: a tree whose files match its manifest (specification sections 2, 3, and 4.2).

use std::collections::BTreeSet;

use crate::MAX_BYTES;
use crate::archive::{ArchiveError, Limits};
use crate::display::Untrusted;
use crate::hook::{AGENTS, HOOKS_DIR, HookRun, PLUGINS, hook_dir};
use crate::manifest::{Manifest, ManifestError};
use crate::mcp::bundle::{self, BundleError};
use crate::mcp::{RegistryEntryError, verify_registry_entry};
use crate::names::{Namespace, SkillName};
use crate::path::{PackagePath, PathError};
use crate::plugin_view::{mcp_json, plugin_json};
use crate::skill::{SkillError, skill_name};
use crate::tree::{File, FileMode, Node, Tree, TreeError};

/// The manifest's path.
const MANIFEST: &str = "agent.json";

/// The Agent Plugins manifest's path.
const PLUGIN_JSON: &str = "plugin.json";

/// The Agent Plugins MCP configuration's path.
const MCP_JSON: &str = "mcp.json";

/// The path of the instructions in a package.
pub const INSTRUCTIONS: &str = "instructions.md";

/// The prompt's path.
const PROMPT: &str = "prompt.md";

/// The skills' directory.
const SKILLS: &str = "skills";

/// The directory of the stored registry entries and the bundled servers.
const MCP: &str = "mcp";

/// The directory below which a consumer that presents skill namespaces places a namespace's
/// skills (section 3.1).
const NAMESPACE_ROOT: &str = "plugins";

/// The top-level entries a package may hold besides its license and notice files (section 2).
const COMPONENTS: [&str; 8] = [
    MANIFEST,
    INSTRUCTIONS,
    PROMPT,
    SKILLS,
    MCP,
    HOOKS_DIR,
    PLUGIN_JSON,
    MCP_JSON,
];

/// The beginnings of the names of license and notice files.
const LICENSE_PREFIXES: [&str; 4] = ["LICENSE", "LICENCE", "COPYING", "NOTICE"];

/// The directory of license texts, each named by its license identifier, as REUSE stores them.
const LICENSES: &str = "LICENSES";

/// The extensions a license text under `LICENSES/` may have besides none; REUSE writes `.txt`.
const LICENSE_TEXT_EXTENSIONS: [&str; 2] = [".txt", ".md"];

/// The beginning of a license identifier that the SPDX License List does not define.
const LICENSE_REF: &str = "LicenseRef-";

/// Reports whether `node` is a regular file that is not executable.
fn is_regular_file(node: &Node) -> bool {
    matches!(node, Node::File(file) if file.mode() == FileMode::Regular)
}

/// Reports whether the top-level entry `node` named `name` may be in a package: one of
/// [`COMPONENTS`], the directory [`LICENSES`], or a regular file that is not executable and whose
/// name starts with one of [`LICENSE_PREFIXES`].
///
/// The comparison is exact, so it also rejects every other spelling of these names, such as
/// `MCP.json` or `Skills`, which a case-insensitive file system would open in their place.
fn is_allowed_top_level(name: &str, node: &Node) -> bool {
    COMPONENTS.contains(&name)
        || (name == LICENSES && matches!(node, Node::Directory))
        || (is_regular_file(node) && is_license_file_name(name))
}

/// Reports whether `name` is the name of a top-level license or notice file: it starts with
/// `LICENSE`, `LICENCE`, `COPYING`, or `NOTICE`, spelled exactly so (section 2).
pub fn is_license_file_name(name: &str) -> bool {
    LICENSE_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Reports whether `name` is the name of a license text under `LICENSES/`: a license identifier of
/// the SPDX License List or `LicenseRef-` followed by characters from `[A-Za-z0-9.-]`, spelled
/// exactly, followed by `.txt`, `.md`, or nothing.
pub fn is_license_text_name(name: &str) -> bool {
    is_license_id(name)
        || LICENSE_TEXT_EXTENSIONS
            .iter()
            .filter_map(|extension| name.strip_suffix(extension))
            .any(is_license_id)
}

/// Reports whether `id` is a license or exception identifier of the SPDX License List that
/// license expressions use, spelled exactly as the list spells it, deprecated ones such as
/// `GPL-2.0+` included, or [`LICENSE_REF`] followed by one or more characters from
/// `[A-Za-z0-9.-]`.
///
/// The list, not the identifier grammar alone, decides, because the grammar also admits names
/// such as `CLAUDE` and `AGENTS`, whose `.md` files harnesses load as instructions.
fn is_license_id(id: &str) -> bool {
    match id.strip_prefix(LICENSE_REF) {
        Some(reference) => {
            !reference.is_empty()
                && reference
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        }
        // The tables, not `spdx::license_id`, which ignores a trailing `+` and so would admit
        // invented names such as `MIT+`.
        None => {
            spdx::identifiers::LICENSES
                .iter()
                .any(|license| license.name == id)
                || spdx::identifiers::EXCEPTIONS
                    .iter()
                    .any(|exception| exception.name == id)
        }
    }
}

/// Why a tree is not a valid package.
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    /// The archive could not be read.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// There is no `agent.json` file.
    #[error("agent.json is missing or not a file")]
    NoManifest,
    /// `agent.json` is not a valid manifest.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// A component file is not a regular file.
    #[error("{} must be a file", Untrusted(.path))]
    NotFile {
        /// The path.
        path: String,
    },
    /// A component root or directory is not a directory.
    #[error("{} must be a directory", Untrusted(.path))]
    NotDirectory {
        /// The path.
        path: String,
    },
    /// The manifest lists a skill that has no directory.
    #[error(
        "skill {} is listed but skills/{} does not exist",
        Untrusted(.name),
        Untrusted(.name)
    )]
    MissingSkill {
        /// The skill's name.
        name: SkillName,
    },
    /// A directory under `skills/` is not listed in the manifest.
    #[error("skills/{} is not listed in the manifest", Untrusted(.name))]
    UnlistedSkill {
        /// The directory's name.
        name: String,
    },
    /// A skill's `SKILL.md` is invalid; the reason is the source.
    #[error("skill {} has an invalid SKILL.md", Untrusted(.name))]
    Skill {
        /// The skill's directory name.
        name: String,
        /// The reason.
        #[source]
        source: SkillError,
    },
    /// A skill's `SKILL.md` names a different skill than its directory.
    #[error(
        "skill {} has SKILL.md named {}",
        Untrusted(.directory),
        Untrusted(.name)
    )]
    SkillNameMismatch {
        /// The directory's name.
        directory: String,
        /// The name in the front matter.
        name: SkillName,
    },
    /// A path of a skill that has a namespace is not a package path once the directory of its
    /// namespace is in front of it, so a consumer could not place the skill there.
    #[error(
        "{} with {NAMESPACE_ROOT}/{}/ in front is not a package path",
        Untrusted(.path),
        Untrusted(.namespace)
    )]
    NamespacedPath {
        /// The namespace of the skill the path belongs to.
        namespace: Namespace,
        /// The path, as the package has it.
        path: String,
    },
    /// A server with `registry` has no `mcp/<name>/server.json`.
    #[error(
        "MCP server {} has a registry entry but mcp/{}/server.json is missing",
        Untrusted(.name),
        Untrusted(.name)
    )]
    MissingRegistryEntry {
        /// The server's name.
        name: String,
    },
    /// The stored registry entry of a server does not match the manifest; the reason is the
    /// source.
    #[error(
        "MCP server {} does not match its stored registry entry",
        Untrusted(.name)
    )]
    RegistryEntry {
        /// The server's name.
        name: String,
        /// The reason.
        #[source]
        source: RegistryEntryError,
    },
    /// A top-level entry is not one a package holds.
    #[error(
        "top-level entry {} is not allowed: a package holds only agent.json, instructions.md, prompt.md, skills/, mcp/, hooks/, plugin.json, mcp.json, LICENSES/, and regular non-executable files whose names start with LICENSE, LICENCE, COPYING, or NOTICE",
        Untrusted(.path)
    )]
    UnexpectedTopLevel {
        /// The entry's name.
        path: String,
    },
    /// An entry under `LICENSES/` is not a license text: a regular file that is not executable,
    /// named by a license identifier with `.txt`, `.md`, or no extension.
    #[error(
        "{} is not allowed under LICENSES/, which holds only regular non-executable files named <id>.txt, <id>.md, or <id>, where <id> is an SPDX license or exception identifier or LicenseRef- followed by letters, digits, `.`, or `-`",
        Untrusted(.path)
    )]
    UnexpectedLicensesEntry {
        /// The path.
        path: String,
    },
    /// An entry under `mcp/` is not `mcp/<name>/server.json` or its directory.
    #[error(
        "{} is not allowed under mcp/, which stores only <name>/server.json",
        Untrusted(.path)
    )]
    UnexpectedMcpEntry {
        /// The path.
        path: String,
    },
    /// `mcp.json` is present without `plugin.json`.
    #[error("mcp.json is present without plugin.json")]
    McpJsonWithoutPluginJson,
    /// The manifest derives a view file that the tree does not have.
    #[error("{path} is missing but the manifest derives it")]
    MissingViewFile {
        /// The path.
        path: &'static str,
    },
    /// A view file differs from the one the manifest derives, or the manifest derives none.
    #[error("{path} differs from the view derived from the manifest")]
    ViewMismatch {
        /// The path.
        path: &'static str,
    },
    /// The content given to [`Package::assemble`] already has a file the assembly writes.
    #[error("{path} is written by the assembly and must not be in the content")]
    GeneratedFilePresent {
        /// The path.
        path: &'static str,
    },
    /// A generated file could not be added to the tree.
    #[error(transparent)]
    Tree(#[from] TreeError),
    /// An entry under `hooks/` is not a directory of `hooks/agents/` or `hooks/plugins/`, or below
    /// one.
    #[error(
        "{} is not allowed under hooks/, which holds only the directories agents/<name>/ and plugins/<name>/",
        Untrusted(.path)
    )]
    HooksEntry {
        /// The path.
        path: String,
    },
    /// The file a hook runs is missing, a directory, or not executable.
    #[error("{} must be an executable file, which a hook runs", Untrusted(.path))]
    HookFile {
        /// The path.
        path: String,
    },
    /// A directory under `hooks/agents/` that no hook's `path` lies in, or one under
    /// `hooks/plugins/` that no hook's `plugin` names.
    #[error("{} belongs to no hook of the manifest", Untrusted(.path))]
    HookDirectoryUnused {
        /// The directory's path.
        path: String,
    },
    /// A plugin's hook whose directory `hooks/plugins/<plugin>/` is missing.
    #[error(
        "plugin {} has a hook but hooks/plugins/{}/ is missing",
        Untrusted(.plugin),
        Untrusted(.plugin)
    )]
    HookDirectoryMissing {
        /// The plugin's name.
        plugin: Namespace,
    },
    /// A directory under `mcp/` belongs to no server with a registry entry or a bundle.
    #[error(
        "mcp/{} is not a server of the manifest that has a registry entry or a bundle",
        Untrusted(.name)
    )]
    UnknownMcpDirectory {
        /// The directory's name.
        name: String,
    },
    /// A bundled server has no `mcp/<name>/manifest.json`.
    #[error(
        "MCP server {} is bundled but mcp/{}/manifest.json is missing",
        Untrusted(.name),
        Untrusted(.name)
    )]
    MissingBundle {
        /// The server's name.
        name: String,
    },
    /// A bundled server's directory does not have the digest the manifest records.
    #[error(
        "mcp/{} does not have the digest that MCP server {} records",
        Untrusted(.name),
        Untrusted(.name)
    )]
    BundleDigest {
        /// The server's name.
        name: String,
    },
    /// A bundled server's directory breaks a rule of section 4.5; the rule is the source.
    #[error("bundled MCP server {}: {source}", Untrusted(.name))]
    Bundle {
        /// The server's name.
        name: String,
        /// The rule.
        source: BundleError,
    },
    /// The manifests of the bundled servers keep more than the bound of a whole package in
    /// memory, as many short values do.
    #[error("the manifests of the bundled MCP servers keep more than {max} bytes in memory")]
    BundlesTooLarge {
        /// The bound, [`MAX_BYTES`].
        max: u64,
    },
}

/// A tree that is a valid package: its files match its manifest.
///
/// `plugin.json` and `mcp.json`, when present, equal the view derived from the manifest; they are
/// never loaded as configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    tree: Tree,
    manifest: Manifest,
    manifest_bytes: Vec<u8>,
}

impl Package {
    /// Checks that `tree` is a package.
    ///
    /// Checks `agent.json`; that `instructions.md` and `prompt.md` are files and `skills`,
    /// `mcp`, and `hooks` directories; that the directories under `skills/` are exactly the listed skills,
    /// each with a `SKILL.md` that names the skill and has a description, and, when the skill has a
    /// namespace, only paths that are still package paths below `plugins/<namespace>/`; and that
    /// `mcp/` holds a verified `server.json` for each server with `registry`, the directory of
    /// each server with `bundle` with its digest and a valid `manifest.json`, whose parsed forms
    /// keep together at most [`MAX_BYTES`] in memory, and nothing else; that `hooks/` holds only
    /// directories of `agents/` and `plugins/`, each belonging to a hook, and every file an agent's
    /// own hook runs, executable; that
    /// the top level holds nothing else but license and notice files and a `LICENSES` directory of
    /// license texts named by their identifiers; and that the Agent Plugins view is absent, or
    /// `plugin.json` (and `mcp.json` when a server qualifies) equals what the manifest derives.
    ///
    /// # Errors
    ///
    /// Returns the [`PackageError`] for the first problem found.
    pub fn from_tree(tree: Tree) -> Result<Self, PackageError> {
        let manifest_file = tree.file(MANIFEST).ok_or(PackageError::NoManifest)?;
        let manifest_bytes = manifest_file.contents().to_vec();
        let mut manifest = Manifest::from_bytes(&manifest_bytes)?;
        let bundled: BTreeSet<&str> = manifest
            .mcp_servers
            .iter()
            .filter(|(_, server)| server.bundle.is_some())
            .map(|(name, _)| name.as_str())
            .collect();

        // One pass over the entries finds the component roots and their children.
        let mut skill_dirs = BTreeSet::new();
        let mut mcp_dirs = BTreeSet::new();
        let mut hook_dirs = BTreeSet::new();
        for (path, node) in tree.iter() {
            let path = path.as_str();
            let mut segments = path.split('/');
            let (top, child, deeper) = (segments.next(), segments.next(), segments.next());
            if child.is_none() && !is_allowed_top_level(path, node) {
                return Err(PackageError::UnexpectedTopLevel { path: path.into() });
            }
            // Only files are allowed under `LICENSES/`, so an entry deeper than its children is
            // never reached: path order visits the directory that holds it, and rejects it, first.
            if top == Some(LICENSES) && child.is_some() {
                let allowed = is_regular_file(node) && child.is_some_and(is_license_text_name);
                if !allowed {
                    return Err(PackageError::UnexpectedLicensesEntry { path: path.into() });
                }
            }
            // Below a bundled server's directory, any entry is one of its files.
            if top == Some(MCP) && child.is_some_and(|name| !bundled.contains(name)) {
                let allowed = matches!(
                    (deeper, segments.next(), node),
                    (None, _, Node::Directory) | (Some("server.json"), None, Node::File(_))
                );
                if !allowed {
                    return Err(PackageError::UnexpectedMcpEntry { path: path.into() });
                }
            }
            if let (Some(HOOKS_DIR), Some(kind)) = (top, child) {
                // `hooks/<kind>` and `hooks/<kind>/<name>` are directories; anything goes below.
                let allowed = match (deeper, segments.clone().next(), node) {
                    (None, _, Node::Directory) => matches!(kind, AGENTS | PLUGINS),
                    (Some(_), None, Node::Directory) => hook_dirs.insert(path),
                    (Some(_), Some(_), _) => true,
                    _ => false,
                };
                if !allowed {
                    return Err(PackageError::HooksEntry { path: path.into() });
                }
            }
            match (top, child, deeper, node) {
                (Some(INSTRUCTIONS | PROMPT), None, _, Node::Directory) => {
                    return Err(PackageError::NotFile { path: path.into() });
                }
                (Some(SKILLS | MCP | HOOKS_DIR), None, _, Node::File(_))
                | (Some(SKILLS | MCP), Some(_), None, Node::File(_)) => {
                    return Err(PackageError::NotDirectory { path: path.into() });
                }
                (Some(SKILLS), Some(name), None, Node::Directory) => {
                    skill_dirs.insert(name);
                }
                (Some(MCP), Some(name), None, Node::Directory) => {
                    mcp_dirs.insert(name);
                }
                _ => {}
            }
        }

        check_skills(&tree, &manifest, &skill_dirs)?;
        check_namespaced_paths(&tree, &manifest)?;
        drop(bundled);
        check_mcp(&tree, &mut manifest, &mcp_dirs)?;
        check_hooks(&tree, &manifest, &hook_dirs)?;
        check_view(&tree, &manifest)?;
        Ok(Self {
            tree,
            manifest,
            manifest_bytes,
        })
    }

    /// Builds a package from a manifest and the content files, adding `agent.json` and the Agent
    /// Plugins view (`plugin.json`, and `mcp.json` when a server qualifies), and checks the result
    /// with [`Package::from_tree`].
    ///
    /// This is the producer entry point: `content` holds everything else a package stores.
    ///
    /// # Errors
    ///
    /// Returns [`PackageError::GeneratedFilePresent`] when `content` already has `agent.json`,
    /// `plugin.json`, or `mcp.json`, and the errors of [`Package::from_tree`] otherwise, including
    /// an invalid manifest.
    ///
    /// The size of the result is not checked: a tree may hold files of up to
    /// [`MAX_FILE_BYTES`](crate::MAX_FILE_BYTES) each, more than a consumer reads with the default
    /// [`Limits`]. Before publishing the package, the caller checks the length of
    /// [`Package::to_archive`] and the number of entries of [`Package::tree`] against the `Limits`
    /// its consumers use.
    ///
    /// # Panics
    ///
    /// Never in practice: the paths it writes are constants that are valid package paths.
    pub fn assemble(manifest: &Manifest, mut content: Tree) -> Result<Self, PackageError> {
        for path in [MANIFEST, PLUGIN_JSON, MCP_JSON] {
            if content.get(path).is_some() {
                return Err(PackageError::GeneratedFilePresent { path });
            }
        }
        let mut add = |path: &'static str, bytes: Vec<u8>| {
            let path = PackagePath::try_new(path).expect("a component path is a package path");
            content.insert_file(path, bytes, FileMode::Regular)
        };
        add(MANIFEST, manifest.to_bytes())?;
        add(PLUGIN_JSON, plugin_json(manifest))?;
        if let Some(bytes) = mcp_json(manifest) {
            add(MCP_JSON, bytes)?;
        }
        Self::from_tree(content)
    }

    /// Reads a package archive with [`Tree::from_archive`] and checks it with [`Package::from_tree`].
    ///
    /// # Errors
    ///
    /// Returns [`PackageError::Archive`] when the archive cannot be read, and the errors of
    /// [`Package::from_tree`] otherwise.
    pub fn from_archive(bytes: &[u8], limits: &Limits) -> Result<Self, PackageError> {
        Self::from_tree(Tree::from_archive(bytes, limits)?)
    }

    /// Returns the parsed manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Reports whether the package has instructions, the file `instructions.md`.
    pub fn has_instructions(&self) -> bool {
        self.instructions().is_some()
    }

    /// Returns the package's instructions, the file `instructions.md`, if it has any.
    pub fn instructions(&self) -> Option<&[u8]> {
        self.tree.file(INSTRUCTIONS).map(File::contents)
    }

    /// Returns the package's prompt, the file `prompt.md`, if it has one.
    pub fn prompt(&self) -> Option<&[u8]> {
        self.tree.file(PROMPT).map(File::contents)
    }

    /// Returns the bytes of `agent.json`.
    pub fn manifest_bytes(&self) -> &[u8] {
        &self.manifest_bytes
    }

    /// Returns the package contents.
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// Writes the package as its canonical archive ([`Tree::to_archive`]).
    pub fn to_archive(&self) -> Vec<u8> {
        self.tree.to_archive()
    }
}

/// Checks that the skill directories are the manifest's skills and each `SKILL.md` agrees.
fn check_skills(
    tree: &Tree,
    manifest: &Manifest,
    dirs: &BTreeSet<&str>,
) -> Result<(), PackageError> {
    let listed: BTreeSet<&str> = manifest.skills.iter().map(SkillName::as_str).collect();
    if let Some(name) = dirs.difference(&listed).next() {
        return Err(PackageError::UnlistedSkill {
            name: (*name).into(),
        });
    }
    for name in &manifest.skills {
        if !dirs.contains(name.as_str()) {
            return Err(PackageError::MissingSkill { name: name.clone() });
        }
        let in_skill = |source| PackageError::Skill {
            name: name.to_string(),
            source,
        };
        let path = format!("skills/{name}/SKILL.md");
        let file = tree.file(&path).ok_or(PackageError::NotFile { path })?;
        let declared = skill_name(file.contents()).map_err(in_skill)?;
        if declared != *name {
            return Err(PackageError::SkillNameMismatch {
                directory: name.to_string(),
                name: declared,
            });
        }
    }
    Ok(())
}

/// The path a harness's plugin folder gives the file `path` of a skill in `namespace`
/// (`plugins/<namespace>/<path>`), where `path` starts with `skills/<name>/`.
///
/// # Errors
///
/// [`PathError`] when that path is not a package path, which is when it is too long.
pub fn namespaced_path(
    namespace: &Namespace,
    path: &PackagePath,
) -> Result<PackagePath, PathError> {
    PackagePath::try_new(&format!("{NAMESPACE_ROOT}/{namespace}/{path}"))
}

/// Checks that every path of a skill that has a namespace is still a package path with
/// `plugins/<namespace>/` in front of it (section 3.1).
fn check_namespaced_paths(tree: &Tree, manifest: &Manifest) -> Result<(), PackageError> {
    let namespaces = manifest.skill_namespaces();
    for (path, _) in tree.iter() {
        let mut segments = path.as_str().split('/');
        let (top, skill) = (segments.next(), segments.next());
        if top != Some(SKILLS) {
            continue;
        }
        let Some(namespace) = skill.and_then(|skill| namespaces.get(skill)) else {
            continue;
        };
        if namespaced_path(namespace, path).is_err() {
            return Err(PackageError::NamespacedPath {
                namespace: Namespace::clone(namespace),
                path: path.to_string(),
            });
        }
    }
    Ok(())
}

/// Checks that `mcp/` holds a verified `server.json` for each server with `registry`, a bundle
/// with the recorded digest for each server with `bundle`, and no other directory, and attaches
/// each bundled server's method.
fn check_mcp(
    tree: &Tree,
    manifest: &mut Manifest,
    dirs: &BTreeSet<&str>,
) -> Result<(), PackageError> {
    let mut expected = BTreeSet::new();
    let mut kept = 0u64;
    for (name, server) in &mut manifest.mcp_servers {
        if let Some(bundle) = &server.bundle {
            expected.insert(name.as_str());
            let dir = format!("{MCP}/{name}");
            let Some(bundle_manifest) = tree.file(&format!("{dir}/{}", bundle::MANIFEST)) else {
                return Err(PackageError::MissingBundle {
                    name: name.to_string(),
                });
            };
            let files = tree.subtree(&dir);
            if files.digest() != bundle.digest {
                return Err(PackageError::BundleDigest {
                    name: name.to_string(),
                });
            }
            let read = bundle::parse(bundle_manifest.contents())
                .and_then(|read| read.check_files(&files).map(|()| read))
                .map_err(|source| PackageError::Bundle {
                    name: name.to_string(),
                    source,
                })?;
            kept = kept.saturating_add(read.kept_bytes());
            if kept > MAX_BYTES {
                return Err(PackageError::BundlesTooLarge { max: MAX_BYTES });
            }
            server.attach_bundle(read);
            continue;
        }
        if server.registry.is_none() {
            continue;
        }
        expected.insert(name.as_str());
        let path = format!("mcp/{name}/server.json");
        let Some(file) = tree.file(&path) else {
            return Err(PackageError::MissingRegistryEntry {
                name: name.to_string(),
            });
        };
        verify_registry_entry(server, file.contents()).map_err(|source| {
            PackageError::RegistryEntry {
                name: name.to_string(),
                source,
            }
        })?;
    }
    match dirs.difference(&expected).next() {
        Some(name) => Err(PackageError::UnknownMcpDirectory {
            name: (*name).into(),
        }),
        None => Ok(()),
    }
}

/// Checks that each hook's file is an executable file, that each plugin's hook has its directory,
/// and that every directory of `hooks/agents/` and `hooks/plugins/`, `dirs`, belongs to a hook.
fn check_hooks(
    tree: &Tree,
    manifest: &Manifest,
    dirs: &BTreeSet<&str>,
) -> Result<(), PackageError> {
    let mut used = BTreeSet::new();
    for hook in &manifest.hooks {
        let dir = hook_dir(hook);
        match &hook.run {
            HookRun::File(path) => {
                let executable = tree
                    .file(path.as_str())
                    .is_some_and(|file| file.mode() == FileMode::Executable);
                if !executable {
                    return Err(PackageError::HookFile {
                        path: path.to_string(),
                    });
                }
            }
            HookRun::Plugin { plugin, .. } => {
                if !dirs.contains(dir.as_str()) {
                    return Err(PackageError::HookDirectoryMissing {
                        plugin: plugin.clone(),
                    });
                }
            }
        }
        used.insert(dir);
    }
    match dirs.iter().find(|dir| !used.contains(**dir)) {
        Some(dir) => Err(PackageError::HookDirectoryUnused {
            path: (*dir).into(),
        }),
        None => Ok(()),
    }
}

/// Checks that the view files are absent, or are exactly what the manifest derives.
fn check_view(tree: &Tree, manifest: &Manifest) -> Result<(), PackageError> {
    let present = |path: &'static str| match tree.get(path) {
        None => Ok(None),
        Some(Node::File(file)) => Ok(Some(file.contents())),
        Some(Node::Directory) => Err(PackageError::NotFile { path: path.into() }),
    };
    let (plugin, mcp) = (present(PLUGIN_JSON)?, present(MCP_JSON)?);
    let Some(plugin) = plugin else {
        return if mcp.is_some() {
            Err(PackageError::McpJsonWithoutPluginJson)
        } else {
            Ok(())
        };
    };
    if plugin != plugin_json(manifest) {
        return Err(PackageError::ViewMismatch { path: PLUGIN_JSON });
    }
    match (mcp, mcp_json(manifest)) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(PackageError::MissingViewFile { path: MCP_JSON }),
        (Some(found), Some(derived)) if found == derived => Ok(()),
        (Some(_), _) => Err(PackageError::ViewMismatch { path: MCP_JSON }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn license_names_follow_the_package_format_exactly() {
        for (name, ok) in [
            ("LICENSE", true),
            ("LICENSE-MIT", true),
            ("NOTICE.txt", true),
            ("COPYING", true),
            ("license.md", false),
            ("README.md", false),
        ] {
            assert_eq!(is_license_file_name(name), ok, "{name}");
        }
        for (name, ok) in [
            ("MIT.txt", true),
            ("Apache-2.0", true),
            ("LicenseRef-acme.md", true),
            ("README.md", false),
            ("CLAUDE.md", false),
        ] {
            assert_eq!(is_license_text_name(name), ok, "{name}");
        }
    }
}
