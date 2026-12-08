//! The scan's walk: the folders, manifests, and files the harness loads its items from.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use pandra_config::ValueSpec;
use pandra_harness::{ItemKind, McpFile};
use serde::Deserialize;
use serde_json::value::RawValue;

use pandra_package::Untrusted;

use super::read::{Found, Listed, MAX_INHERITS, ObjectKeys, Place, Scan};
use crate::Context;
use crate::run::vm::env::GUEST_USER;

/// `name` as the file system finds it when the harness opens it by name: in any case on macOS,
/// whose default file system ignores case, and as written elsewhere.
fn as_opened(name: &str) -> String {
    if cfg!(target_os = "macos") {
        pandra_package::hfs_key(name)
    } else {
        name.to_owned()
    }
}

/// Which list of items a name joins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Skills,
    Rules,
    Agents,
    Plugins,
    Hooks,
}

/// A manifest: the items its entries name and the manifests it inherits.
#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    entries: Vec<ManifestEntry>,
    #[serde(default)]
    inherits: Vec<Inherited>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    path: String,
    #[serde(default)]
    include_only: Vec<String>,
}

#[derive(Deserialize)]
struct Inherited {
    path: String,
}

/// An MCP configuration file: only its servers' names are read.
#[derive(Deserialize)]
struct McpConfig {
    #[serde(rename = "mcpServers", default)]
    servers: ObjectKeys,
}

impl Scan<'_> {
    /// Keeps the item `name` of `which`, found at `path`, to be excluded, and notes it when it
    /// takes a name of Pandra's own: a rule or hook of Pandra's prefix, or a plugin named like
    /// Pandra's. A plugin named like one of the agent's is noted and left in instead, since `agy`
    /// applies an exclusion to every plugin of its name, the agent's included, and it marks the
    /// scan incomplete, since its servers are not read.
    fn add(&mut self, which: Which, name: &str, path: &Path) {
        if !self.spend_names(1) {
            return;
        }
        let custom = self.custom;
        let taken = match which {
            Which::Rules | Which::Hooks => custom
                .own_prefix
                .is_some_and(|prefix| name.starts_with(prefix)),
            Which::Plugins => custom.own_plugin == Some(name),
            Which::Skills | Which::Agents => false,
        };
        if taken {
            self.taken.push((path.to_path_buf(), name.to_owned()));
        } else if which == Which::Plugins && self.own_plugins.iter().any(|own| own == name) {
            self.incomplete(format!(
                "it does not read what the workspace's plugin {} brings",
                Untrusted(name)
            ));
            self.shared.push((path.to_path_buf(), name.to_owned()));
            return;
        }
        let names = match which {
            Which::Skills => &mut self.items.skills,
            Which::Rules => &mut self.items.rules,
            Which::Agents => &mut self.items.agents,
            Which::Plugins => &mut self.items.plugins,
            Which::Hooks => &mut self.items.hooks,
        };
        names.push(name.to_owned());
    }

    /// Scans each spelling of the folder in `dir`, a manifest's relative paths resolved from
    /// `base`.
    pub(super) fn scan_dir(&mut self, dir: &Place, base: &Place) {
        for folder in self.custom.folders {
            if let Some((spelling, Found::Dir)) = self.resolve(&dir.join(folder)) {
                self.scan_spelling(&spelling, base);
            }
        }
    }

    fn scan_spelling(&mut self, spelling: &Place, base: &Place) {
        let custom = self.custom;
        let entries: BTreeMap<String, (Place, Listed)> = self
            .list(spelling)
            .into_iter()
            .filter_map(|(place, listed)| Some((as_opened(place.name()?), (place, listed))))
            .collect();
        let found = |scan: &mut Self, name: &str| {
            let (place, listed) = entries.get(&as_opened(name))?;
            scan.found(place, *listed)
        };
        let sources = [
            (Which::Skills, custom.skills),
            (Which::Rules, custom.rules),
            (Which::Agents, custom.agents),
            (Which::Plugins, custom.plugins),
        ];
        for (which, source) in sources {
            if let Some((folder, Found::Dir)) = found(self, source.folder) {
                self.folder_items(which, source.kind, &folder);
            }
            if let Some((file, Found::File)) = found(self, source.manifest) {
                self.manifest(which, source.kind, &file, base, 0);
            }
        }
        if let Some((file, Found::File)) = found(self, custom.hooks)
            && let Some(ObjectKeys(hooks)) = self.read_json::<ObjectKeys>(&file)
        {
            for name in &hooks {
                self.add(Which::Hooks, name, &file.path);
            }
        }
        if let Some((place, listed)) = entries.get(&as_opened(custom.mcp)) {
            self.mcp_file(place, *listed);
        }
    }

    /// The MCP configuration file listed at `place`: the servers it names, charged as names, or
    /// no servers known when it cannot be read, such as through a link that leads out of its
    /// root, which the harness follows.
    fn mcp_file(&mut self, place: &Place, listed: Listed) {
        let servers = match self.found(place, listed) {
            Some((file, Found::File)) => self
                .read_json::<McpConfig>(&file)
                .map(|config| config.servers.0)
                .filter(|servers| self.spend_names(servers.len())),
            None if listed == Listed::Link => None,
            Some((_, Found::Dir)) | None => return,
        };
        self.items.mcp_files.push(McpFile {
            path: place.path.clone(),
            servers,
        });
    }

    /// The items in the folder `folder`, one level deep.
    fn folder_items(&mut self, which: Which, kind: ItemKind, folder: &Place) {
        for (place, listed) in self.list(folder) {
            if let Some((place, found)) = self.found(&place, listed) {
                self.single_item(which, kind, &place, found);
            }
        }
    }

    /// The item `place` is, when it is one of `kind`, named by the name it was listed under.
    fn single_item(&mut self, which: Which, kind: ItemKind, place: &Place, found: Found) {
        let Some(name) = place.name() else {
            return;
        };
        match (kind, found) {
            (ItemKind::Folder { .. }, Found::Dir) => self.add(which, name, &place.path),
            (ItemKind::Markdown, Found::File) => {
                if let Some(stem) = name.strip_suffix(".md") {
                    self.add(which, stem, &place.path);
                }
            }
            _ => {}
        }
    }

    /// The items the manifest `file` names and those of the manifests it inherits, `depth`
    /// manifests below the first.
    fn manifest(&mut self, which: Which, kind: ItemKind, file: &Place, base: &Place, depth: usize) {
        let Some(manifest) = self.read_json::<Manifest>(file) else {
            return;
        };
        for entry in manifest.entries {
            let Some((place, found)) = self.path_of(base, &entry.path) else {
                continue;
            };
            self.manifest_entry(which, kind, &place, found);
            for item in entry.include_only {
                let Some(place) = self.relative(&place, Path::new(&item)) else {
                    continue;
                };
                if let Some((place, found)) = self.resolve(&place) {
                    self.single_item(which, kind, &place, found);
                }
            }
        }
        for inherited in manifest.inherits {
            if depth + 1 > MAX_INHERITS {
                self.incomplete(format!("a manifest inherits more than {MAX_INHERITS} deep"));
                break;
            }
            let Some((file, Found::File)) = self.path_of(base, &inherited.path) else {
                continue;
            };
            let folder = file.path.parent().map_or_default(Path::to_path_buf);
            let spelling = folder
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| self.custom.folders.contains(&name));
            let base_dir = if spelling {
                folder.parent().map_or_default(Path::to_path_buf)
            } else {
                folder
            };
            let base = match &file.in_commit {
                Some(_) => self.top_place().join_below(&base_dir),
                None => Place {
                    path: base_dir,
                    root: file.root.clone(),
                    in_commit: None,
                    target: None,
                },
            };
            self.manifest(which, kind, &file, &base, depth + 1);
        }
    }

    /// What a manifest's entry at `place` gives: the folder itself where it holds one of the
    /// kind's markers or is a Markdown file, and otherwise its items one level deep.
    fn manifest_entry(&mut self, which: Which, kind: ItemKind, place: &Place, found: Found) {
        match (kind, found) {
            (ItemKind::Folder { markers }, Found::Dir) => {
                let single = markers
                    .iter()
                    .any(|marker| self.resolve(&place.join(marker)).is_some());
                if single {
                    self.single_item(which, kind, place, found);
                } else {
                    self.folder_items(which, kind, place);
                }
            }
            (ItemKind::Markdown, Found::Dir) => self.folder_items(which, kind, place),
            (_, Found::File) => self.single_item(which, kind, place, found),
        }
    }

    /// The path a manifest names: absolute as given, else resolved from `base` and, when nothing
    /// is there, from the project's root.
    fn path_of(&mut self, base: &Place, path: &str) -> Option<(Place, Found)> {
        let path = Path::new(path);
        if path.is_absolute() {
            return self.resolve(&Place::named(path.to_path_buf()));
        }
        if let Some(place) = self.relative(base, path)
            && let Some(found) = self.resolve(&place)
        {
            return Some(found);
        }
        self.top.as_ref()?;
        let top = self.top_place();
        let place = self.relative(&top, path)?;
        self.resolve(&place)
    }

    /// The value the harness gets for the variable `name`: in a VM run the value `--env` passes,
    /// then the configuration's, then the guest user's in a guest, then the user's own; `None`
    /// when it has none, and an error when it comes from a secret, which the checks do not read.
    fn run_var(&self, cx: &Context, name: &str) -> Result<Option<String>, ()> {
        let flag = self
            .guest
            .and_then(|guest| guest.0.iter().find(|(flag, _)| flag == name));
        if let Some((_, value)) = flag {
            return Ok(value.to_str().map(str::to_owned));
        }
        if let Some(var) = self.environment.iter().rev().find(|var| var.name == name) {
            return match &var.value.value {
                ValueSpec::Literal(text) => Ok(Some(text.clone())),
                ValueSpec::Secret { .. } => Err(()),
            };
        }
        if self.removals.iter().any(|removed| removed == name) {
            return Ok(None);
        }
        if self.guest.is_some() {
            return Ok(matches!(name, "USER" | "LOGNAME").then(|| GUEST_USER.to_owned()));
        }
        Ok(cx
            .env_vars()
            .get(name)
            .and_then(OsStr::to_str)
            .map(str::to_owned))
    }

    /// The personal folder the project root's configuration names, scanned as the workspace's.
    pub(super) fn personal(&mut self, cx: &Context) {
        let Some(personal) = self.custom.personal else {
            return;
        };
        let top = self.top_place();
        let Some((file, Found::File)) = self.resolve(&top.join_relative(personal.file)) else {
            return;
        };
        let Some(config) = self.read_json::<BTreeMap<String, Box<RawValue>>>(&file) else {
            return;
        };
        let Some(dir) = config
            .get(personal.key)
            .and_then(|value| serde_json::from_str::<String>(value.get()).ok())
        else {
            return;
        };
        let dir = if dir.contains("{user}") {
            let user = match self.run_var(cx, personal.user_var) {
                Ok(Some(user)) => user,
                Ok(None) => {
                    self.incomplete(format!(
                        "{} names {{user}}, and {} has no value",
                        personal.key, personal.user_var
                    ));
                    return;
                }
                Err(()) => {
                    self.incomplete(format!(
                        "{} names {{user}}, and {} comes from a secret",
                        personal.key, personal.user_var
                    ));
                    return;
                }
            };
            dir.replace("{user}", &user)
        } else {
            dir
        };
        let place = if Path::new(&dir).is_absolute() {
            Some(Place::named(PathBuf::from(dir)))
        } else {
            self.relative(&top, Path::new(&dir))
        };
        if let Some(place) = place {
            self.scan_dir(&place, &top);
        }
    }
}
