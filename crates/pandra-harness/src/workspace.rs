//! What a harness loads from a workspace on its own: the folders a run's preflight scans, so the
//! user hears of the MCP servers the workspace adds and of the plugins named like the agent's own.

use std::path::PathBuf;

/// The folders and files a harness loads from each directory of a workspace and from each
/// directory its arguments add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceCustomizations {
    /// The folder that holds the rest, in each spelling the harness reads, such as `.agents`.
    pub folders: &'static [&'static str],
    /// The skills: folders, each a skill.
    pub skills: ItemSource,
    /// The rules: Markdown files, named by their stems.
    pub rules: ItemSource,
    /// The agents: Markdown files, named by their stems.
    pub agents: ItemSource,
    /// The plugins: folders, each a plugin.
    pub plugins: ItemSource,
    /// The file whose top-level keys name the hooks.
    pub hooks: &'static str,
    /// The file whose `mcpServers` keys name the MCP servers the harness starts.
    pub mcp: &'static str,
    /// The file of the workspace root that names another folder the harness reads as the
    /// workspace's.
    pub personal: Option<PersonalFolder>,
    /// What the names of Pandra's own rule files and hooks start with.
    pub own_prefix: Option<&'static str>,
    /// The name of the plugin Pandra gives the run's skills in, which a namespace of that name,
    /// in any case, shares ([`Self::plugin_of`]).
    pub own_plugin: Option<&'static str>,
    /// The harness options that add a directory, given as `OPTION DIR` or `OPTION=DIR`.
    pub add_dir_options: &'static [&'static str],
}

impl WorkspaceCustomizations {
    /// A harness that loads nothing from a workspace that the scan would report.
    pub const NONE: WorkspaceCustomizations = WorkspaceCustomizations {
        folders: &[],
        skills: ItemSource::NONE,
        rules: ItemSource::NONE,
        agents: ItemSource::NONE,
        plugins: ItemSource::NONE,
        hooks: "",
        mcp: "",
        personal: None,
        own_prefix: None,
        own_plugin: None,
        add_dir_options: &[],
    };

    /// The plugin that holds the skills of `namespace`: [`Self::own_plugin`] for a namespace of
    /// its name in any case, since two plugin folders whose names differ only in case are one
    /// folder on a file system that ignores case, and otherwise the namespace.
    #[must_use]
    pub fn plugin_of<'a>(&self, namespace: &'a str) -> &'a str {
        match self.own_plugin {
            Some(own) if namespace.eq_ignore_ascii_case(own) => own,
            _ => namespace,
        }
    }
}

/// Where one kind of item comes from, inside each spelling of the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemSource {
    /// The folder whose entries are items.
    pub folder: &'static str,
    /// The manifest whose `entries` name more items.
    pub manifest: &'static str,
    /// What an item is.
    pub kind: ItemKind,
}

impl ItemSource {
    const NONE: ItemSource = ItemSource {
        folder: "",
        manifest: "",
        kind: ItemKind::Markdown,
    };
}

/// What one item of a kind is on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// A folder, named by its name; a folder that holds one of `markers` is a single item where a
    /// manifest names it, and otherwise a folder of items.
    Folder {
        /// The entries that make a folder an item, such as a skill's `SKILL.md`.
        markers: &'static [&'static str],
    },
    /// A Markdown file, named by its stem.
    Markdown,
}

/// The file of the workspace root, and its key, that names a folder read as the workspace's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersonalFolder {
    /// The file, relative to the workspace root.
    pub file: &'static str,
    /// The key whose string names the folder, relative to the workspace root unless absolute.
    pub key: &'static str,
    /// The environment variable whose value replaces `{user}` in the folder's name.
    pub user_var: &'static str,
}

/// What a workspace scan found: the names of the items the harness would load on its own, to be
/// kept out, without the plugins named like one of the agent's, which stay in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceItems {
    /// The skills' names.
    pub skills: Vec<String>,
    /// The rules' names.
    pub rules: Vec<String>,
    /// The agents' names.
    pub agents: Vec<String>,
    /// The plugins' names.
    pub plugins: Vec<String>,
    /// The hooks' names.
    pub hooks: Vec<String>,
    /// Each MCP configuration file found.
    pub mcp_files: Vec<McpFile>,
    /// False when the scan may have missed something: a bound stopped it, a folder, a manifest,
    /// or a file it should read could not be read, such as a personal folder whose user is
    /// unknown, or a plugin stays in whose contents it does not read.
    pub complete: bool,
}

impl WorkspaceItems {
    /// The result of a scan that read nothing because there was nothing to read.
    pub const NONE: WorkspaceItems = WorkspaceItems {
        skills: Vec::new(),
        rules: Vec::new(),
        agents: Vec::new(),
        plugins: Vec::new(),
        hooks: Vec::new(),
        mcp_files: Vec::new(),
        complete: true,
    };
}

/// An MCP configuration file of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpFile {
    /// Where the file is.
    pub path: PathBuf,
    /// The servers it names; `None` when it could not be read.
    pub servers: Option<Vec<String>>,
}
