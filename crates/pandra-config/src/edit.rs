//! Format-preserving edits to the configuration file: a value is replaced with its comments and
//! spacing, a new part goes after the other parts of its section, and the file is replaced
//! atomically next to its target, so a link to it stays a link.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use pandra_fs::{ConfigLock, write_atomic};
use toml_edit::{Decor, DocumentMut, InlineTable, Item, Key, RawString, Table, TableLike, Value};

use crate::key_path::KeyPath;
use crate::model::quoted;
use crate::read::{SECTIONS, item_json, not_toml, read_text};
use crate::{ConfigError, ConfigOrigin, ConfigPath, ConfigProblem, Configuration, HeaderTemplate};

pub(crate) mod list;
mod remove;

/// The first line of a configuration file Pandra creates, naming its JSON Schema.
pub const SCHEMA_LINE: &str = "#:schema https://pandra.io/schemas/config/v0.schema.json";

/// The mode of a configuration file Pandra creates.
const FILE_MODE: u32 = 0o600;

/// The inline table `{ secret = "<name>" }`, or `{ secret = "<name>", format = "<template>" }`
/// with a header template, formatted as the specification writes it.
pub fn secret_ref(name: &str, format: Option<&HeaderTemplate>) -> Value {
    let mut table = InlineTable::new();
    table.insert("secret", Value::from(name));
    if let Some(format) = format {
        table.insert("format", Value::from(format.as_str()));
    }
    table.fmt();
    Value::InlineTable(table)
}

/// A list of strings on one line, `["a", "b"]`.
pub fn string_list(items: &[String]) -> Value {
    let mut array: toml_edit::Array = items.iter().map(String::as_str).collect();
    array.fmt();
    Value::Array(array)
}

/// An edit that the document's shape does not allow.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    /// A parent of the key holds a value, not a table.
    #[error("a parent of the key is not a table")]
    NotATable {
        /// The parent's dotted key.
        key: String,
    },
    /// The key is an array of tables.
    #[error("the key is an array of tables, which the configuration never uses")]
    ArrayOfTables {
        /// The dotted key.
        key: String,
    },
    /// The key holds something other than a list of strings.
    #[error("the key does not hold a list of strings")]
    NotAList {
        /// The dotted key.
        key: String,
    },
}

/// What a save did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The file written: the link's target when the configuration file is a link.
    pub path: PathBuf,
    /// Whether the file was created.
    pub created: bool,
    /// Whether the text differs from what was read.
    pub changed: bool,
}

/// The start of `text` that is [`SCHEMA_LINE`] on its own line and the line endings after it, or
/// nothing.
fn schema_header(text: &str) -> &str {
    let Some(rest) = text
        .strip_prefix(SCHEMA_LINE)
        .filter(|rest| rest.starts_with('\n') || rest.starts_with("\r\n"))
    else {
        return "";
    };
    let blank = rest.len() - rest.trim_start_matches(['\r', '\n']).len();
    &text[..SCHEMA_LINE.len() + blank]
}

/// Format-preserving edits to the configuration file, made under the configuration lock.
#[derive(Debug)]
pub struct ConfigEditor {
    /// The file written: the final target when the selected path is a link.
    path: PathBuf,
    /// The path as selected, against whose directory relative paths resolve, as a read does.
    named: PathBuf,
    document: DocumentMut,
    original: String,
    created: bool,
    /// The text before the document: [`SCHEMA_LINE`] and the blank lines after it, kept apart so
    /// that removing the first table never takes the line with it; empty without the line, and
    /// after a whole text replaces the document.
    header: String,
    create_dir: Option<PathBuf>,
    mode: u32,
    home: PathBuf,
    /// The keys given to [`set`](Self::set) and [`insert_table`](Self::insert_table) since
    /// [`open`](Self::open).
    written: Vec<KeyPath>,
}

impl ConfigEditor {
    /// Opens the file `path` selects, under `lock`. A missing file is an empty document that
    /// [`save`](Self::save) creates; its missing directory is created at the default location and
    /// refused for a named file. `home` expands `~/` when the document is validated.
    ///
    /// # Errors
    ///
    /// [`ConfigError::DirectoryMissing`] for a named file in a missing directory,
    /// [`ConfigError::NotAFile`] when the path is not a regular file, [`ConfigError::Invalid`]
    /// when the file is too large, starts with a byte order mark, or is not UTF-8 TOML, and
    /// [`ConfigError::Io`] when reading fails.
    pub fn open(path: &ConfigPath, home: &Path, _lock: &ConfigLock) -> Result<Self, ConfigError> {
        Self::open_to_check(path, home)
    }

    /// Opens the file `path` selects as [`open`](Self::open) does, without the lock, for an
    /// editor whose changes are only validated, never saved: [`save`](Self::save) takes the lock.
    ///
    /// # Errors
    ///
    /// As [`open`](Self::open).
    pub fn open_to_check(path: &ConfigPath, home: &Path) -> Result<Self, ConfigError> {
        let named = path.path();
        let io_error = |source| ConfigError::Io {
            path: named.to_owned(),
            source,
        };
        let empty = |path: PathBuf, create_dir| Self {
            path,
            named: named.to_owned(),
            document: DocumentMut::new(),
            original: String::new(),
            created: true,
            header: format!("{SCHEMA_LINE}\n\n"),
            create_dir,
            mode: FILE_MODE,
            home: home.to_owned(),
            written: Vec::new(),
        };
        let file = match fs::symlink_metadata(named) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let parent = named.parent().unwrap_or(Path::new("/"));
                if parent.is_dir() {
                    return Ok(empty(named.to_owned(), None));
                }
                if path.origin() == ConfigOrigin::Default {
                    return Ok(empty(named.to_owned(), Some(parent.to_owned())));
                }
                return Err(ConfigError::DirectoryMissing {
                    path: named.to_owned(),
                });
            }
            Err(error) => return Err(io_error(error)),
            // The rename replaces the link's target, so the link stays.
            Ok(metadata) if metadata.file_type().is_symlink() => {
                fs::canonicalize(named).map_err(io_error)?
            }
            Ok(_) => named.to_owned(),
        };
        let metadata = fs::metadata(&file).map_err(io_error)?;
        if !metadata.is_file() {
            return Err(ConfigError::NotAFile { path: file });
        }
        let invalid = |kind| {
            ConfigError::Invalid(ConfigProblem {
                path: file.clone(),
                kind,
            })
        };
        let original = read_text(&file).map_err(io_error)?.map_err(invalid)?;
        // Parsed whole first, so an error's line counts the schema line too.
        DocumentMut::from_str(&original).map_err(|error| invalid(not_toml(&original, &error)))?;
        let header = schema_header(&original).to_owned();
        let document = DocumentMut::from_str(&original[header.len()..])
            .map_err(|error| invalid(not_toml(&original, &error)))?;
        Ok(Self {
            path: file,
            named: named.to_owned(),
            document,
            original,
            created: false,
            header,
            create_dir: None,
            mode: metadata.permissions().mode() & 0o777,
            home: home.to_owned(),
            written: Vec::new(),
        })
    }

    /// The document's text, as [`save`](Self::save) writes it.
    pub fn text(&self) -> String {
        let document = self.document.to_string();
        if self.header.is_empty() {
            return document;
        }
        // The header ends with the blank lines it was read with, so a table that moves to the
        // top after an edit brings no blank lines of its own.
        format!(
            "{}{}",
            self.header,
            document.trim_start_matches(['\r', '\n'])
        )
    }

    /// Replaces the whole document with `text`, as written, which [`save`](Self::save) then
    /// validates and writes.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when `text` is not TOML.
    pub fn replace_text(&mut self, text: &str) -> Result<(), ConfigError> {
        self.document = DocumentMut::from_str(text).map_err(|error| {
            ConfigError::Invalid(ConfigProblem {
                path: self.path.clone(),
                kind: not_toml(text, &error),
            })
        })?;
        self.header.clear();
        Ok(())
    }

    /// The text as it was read; empty for a file that does not exist yet.
    pub fn original(&self) -> &str {
        &self.original
    }

    /// The item at `key`.
    pub fn get(&self, key: &KeyPath) -> Option<&Item> {
        let (leaf, parents) = key.0.split_last()?;
        let mut table: &dyn TableLike = self.document.as_table();
        for segment_text in parents {
            table = table.get(segment_text)?.as_table_like()?;
        }
        table.get(leaf)
    }

    /// The item at `key` as JSON: a table is an object.
    pub fn get_json(&self, key: &KeyPath) -> Option<serde_json::Value> {
        self.get(key).and_then(item_json)
    }

    /// Sets the value at `key`. Missing tables are created: a part (`[targets.NAME]`,
    /// `[secrets.NAME]`, `[agents."ID"]`, ...) and the sections `[defaults.env]`,
    /// `[harnesses.KIND.env]`, and `[harnesses.KIND.settings]` as headers after the other parts of
    /// their section, keys inside a part as dotted keys. An existing value is replaced in place
    /// with its comments and spacing.
    ///
    /// # Errors
    ///
    /// [`EditError`] when a parent of the key is a value or an array of tables.
    ///
    /// # Panics
    ///
    /// Never: a missing table is inserted before it is looked up.
    pub fn set(&mut self, key: &KeyPath, value: Value) -> Result<(), EditError> {
        self.written.push(key.clone());
        self.put(key, value)
    }

    /// Every key given to [`set`](Self::set) and [`insert_table`](Self::insert_table) since
    /// [`open`](Self::open), in order: a problem at one of them is in a document never saved.
    #[must_use]
    pub fn written(&self) -> &[KeyPath] {
        &self.written
    }

    /// [`set`](Self::set) without recording the key.
    fn put(&mut self, key: &KeyPath, value: Value) -> Result<(), EditError> {
        let Some((leaf, parents)) = key.0.split_last() else {
            return Ok(());
        };
        // A file of comments alone, as a removal can leave it, keeps them above what is written:
        // toml_edit writes the trailing text after every table.
        if self.document.as_table().is_empty()
            && let Some(comments) = self.document.trailing().as_str()
            && !comments.is_empty()
        {
            let comments = comments.to_owned();
            prepend(self.document.as_table_mut().decor_mut(), &comments);
            self.document.set_trailing("");
        }
        let header = header_index(&key.0);
        // Only one header is created per key, so the place is worked out once, before the walk.
        // A table only implied by the headers inside it, such as `[defaults]` by `[defaults.env]`,
        // gets its own header once a key goes in it.
        let new_position = match self.get(&KeyPath(key.0[..=header].to_vec())) {
            None => Some(place_table(self.document.as_table_mut(), &key.0[..=header])),
            Some(Item::Table(table)) if table.is_implicit() && !table.is_dotted() => {
                Some(place_table(self.document.as_table_mut(), &key.0[..=header]))
            }
            Some(_) => None,
        };
        let mut table: &mut dyn TableLike = self.document.as_table_mut();
        // Inside an inline table, new tables are inline too.
        let mut inline = false;
        for (index, segment_text) in parents.iter().enumerate() {
            if table.get(segment_text).is_none() {
                let created = if inline {
                    Item::Value(Value::InlineTable(InlineTable::new()))
                } else {
                    let mut created = Table::new();
                    match index.cmp(&header) {
                        Ordering::Less => created.set_implicit(true),
                        Ordering::Greater => {
                            created.set_implicit(true);
                            created.set_dotted(true);
                        }
                        Ordering::Equal => {
                            if let Some(placement) = &new_position {
                                placement.apply(&mut created);
                            }
                        }
                    }
                    Item::Table(created)
                };
                if index == 1 && matches!(key.0[0].as_str(), "agents" | "allowed-servers") {
                    if let toml_edit::Entry::Vacant(entry) =
                        table.entry_format(&identity_key(segment_text))
                    {
                        entry.insert(created);
                    }
                } else {
                    table.insert(segment_text, created);
                }
            }
            let parent_key = || KeyPath(key.0[..=index].to_vec()).to_string();
            let item = table
                .get_mut(segment_text)
                .expect("the table was inserted above");
            if item.is_array_of_tables() {
                return Err(EditError::ArrayOfTables { key: parent_key() });
            }
            if index == header
                && let Item::Table(implied) = &mut *item
                && implied.is_implicit()
                && !implied.is_dotted()
            {
                implied.set_implicit(false);
                if let Some(placement) = &new_position {
                    placement.apply(implied);
                }
            }
            inline = inline || item.is_inline_table();
            table = item
                .as_table_like_mut()
                .ok_or_else(|| EditError::NotATable { key: parent_key() })?;
        }
        match table.get_mut(leaf) {
            Some(Item::Value(existing)) => {
                let mut value = value;
                value.decor_mut().clone_from(existing.decor());
                *existing = value;
            }
            Some(Item::ArrayOfTables(_)) => {
                return Err(EditError::ArrayOfTables {
                    key: key.to_string(),
                });
            }
            Some(other) => *other = Item::Value(value),
            None => {
                table.insert(leaf, Item::Value(value));
            }
        }
        Ok(())
    }

    /// Sets the table at `key` to the keys of `value`, replacing every key it had. A table the
    /// file writes under a header or as dotted keys keeps its place and form; a key it keeps keeps
    /// its comments and place, a key it no longer has goes, and a new one comes last. An inline
    /// table is replaced in place as [`set`](Self::set) replaces a value, and a missing one is
    /// written as `set` writes it. A value equal to the one the file holds, its TOML type
    /// included, is left as the file writes it, with the comments inside it.
    ///
    /// # Errors
    ///
    /// The errors of [`set`](Self::set).
    ///
    /// # Panics
    ///
    /// Never: the table is looked up before it is changed.
    pub fn set_table(&mut self, key: &KeyPath, value: InlineTable) -> Result<(), EditError> {
        match self.get(key) {
            Some(Item::Value(old)) if same_value(old, &Value::InlineTable(value.clone())) => {
                return Ok(());
            }
            Some(Item::Table(_)) => {}
            _ => return self.set(key, Value::InlineTable(value)),
        }
        self.written.push(key.clone());
        let table =
            table_at(self.document.as_table_mut(), &key.0).expect("the table was found above");
        let gone: Vec<String> = table
            .iter()
            .map(|(name, _)| name.to_owned())
            .filter(|name| !value.contains_key(name))
            .collect();
        for name in gone {
            table.remove(&name);
        }
        for (name, new) in &value {
            let mut new = new.clone();
            if let Some(Item::Value(old)) = table.get_mut(name) {
                if same_value(old, &new) {
                    continue;
                }
                new.decor_mut().clone_from(old.decor());
                *old = new;
            } else {
                new.decor_mut().clear();
                table.insert(name, Item::Value(new));
            }
        }
        Ok(())
    }

    /// Adds `key` as an empty part, such as `[mcp.NAME]`, unless something is there already.
    ///
    /// # Errors
    ///
    /// The errors of [`set`](Self::set).
    pub fn insert_table(&mut self, key: &KeyPath) -> Result<(), EditError> {
        self.written.push(key.clone());
        if self.get(key).is_some() {
            return Ok(());
        }
        // A key inside makes the header where `set` would put one; then the key goes.
        self.put(&key.join(&KeyPath::new(["-"])), Value::from(true))?;
        if let Some(table) = table_at(self.document.as_table_mut(), &key.0) {
            table.remove("-");
        }
        Ok(())
    }

    /// Copies the part at `from`, such as `[targets.a]`, to `to`, which must not exist: every key
    /// with the comments around it, in either form the source is written, a header table placed
    /// as a new part of its section. Returns whether `from` was there.
    ///
    /// # Errors
    ///
    /// The errors of [`set`](Self::set).
    pub fn copy_table(&mut self, from: &KeyPath, to: &KeyPath) -> Result<bool, EditError> {
        let Some((leaf, parents)) = to.0.split_last() else {
            return Ok(false);
        };
        match self.get(from).cloned() {
            Some(Item::Table(source)) => {
                self.insert_table(to)?;
                let copy = table_at(self.document.as_table_mut(), parents)
                    .and_then(|parent| parent.get_mut(leaf))
                    .and_then(Item::as_table_mut)
                    .ok_or_else(|| EditError::NotATable {
                        key: to.to_string(),
                    })?;
                let position = copy.position();
                let keys: Vec<&str> = source.iter().map(|(key, _)| key).collect();
                for (key, item) in keys.into_iter().filter_map(|key| source.get_key_value(key)) {
                    let mut item = item.clone();
                    // A header inside the part follows the copy, not the source.
                    set_positions(&mut item, position);
                    copy.insert_formatted(key, item);
                }
                Ok(true)
            }
            Some(Item::Value(value)) => {
                self.set(to, value)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Empties the table at `key`, keeping its place, form, and comments, when there is one, so
    /// that keys written into it rewrite it in place.
    pub fn clear_table(&mut self, key: &KeyPath) {
        if let Some(table) = table_at(self.document.as_table_mut(), &key.0) {
            table.clear();
        }
    }

    /// Validates the text as it was read, before any edit: where a problem the file already had
    /// is in the file.
    ///
    /// # Errors
    ///
    /// The [`ConfigProblem`] of the text.
    pub fn validate_original(&self) -> Result<Configuration, ConfigProblem> {
        crate::parse_text(&self.named, &self.original, &self.home)
    }

    /// Validates the document as it stands.
    ///
    /// # Errors
    ///
    /// The [`ConfigProblem`] of the text.
    pub fn validate(&self) -> Result<Configuration, ConfigProblem> {
        crate::parse_text(&self.named, &self.text(), &self.home)
    }

    /// Validates the document and writes it atomically next to its target: mode 0600 for a new
    /// file, the existing mode otherwise; a missing directory of the default location is created
    /// first, with mode 0700. `lock` shows that the caller holds the configuration lock.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when the document breaks a rule, and [`ConfigError::Write`] when
    /// writing fails; the file is unchanged then.
    pub fn save(self, _lock: &ConfigLock) -> Result<Saved, ConfigError> {
        let text = self.text();
        self.validate().map_err(ConfigError::Invalid)?;
        if let Some(dir) = &self.create_dir {
            pandra_fs::create_private_dirs(dir).map_err(|source| ConfigError::Write {
                path: dir.clone(),
                source,
            })?;
        }
        write_atomic(&self.path, text.as_bytes(), self.mode).map_err(|error| {
            let path = error.path().to_owned();
            ConfigError::Write {
                path,
                source: io::Error::other(error),
            }
        })?;
        // The new file was created through the umask, which can narrow the mode being kept.
        fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode)).map_err(
            |source| ConfigError::Write {
                path: self.path.clone(),
                source,
            },
        )?;
        Ok(Saved {
            changed: text != self.original,
            path: self.path,
            created: self.created,
        })
    }
}

/// The largest position of a table below `table`, or 0.
fn last_position(table: &Table) -> isize {
    table
        .iter()
        .flat_map(|(_, item)| tables_of(item))
        .map(|inner| inner.position().unwrap_or(0).max(last_position(inner)))
        .max()
        .unwrap_or(0)
}

/// The position for a new header table at `path` below `root`, the document's root table, with
/// the headers from there on moved down one: after the last header that shares the longest start
/// with it, so `[targets.b]` follows the other targets and `[harnesses.pi.env]` follows
/// `[harnesses.pi.settings]`, or above the headers inside it; a section the file does not have
/// yet goes where the specification's example puts it among the others. Every command that adds
/// a table to the file places it so. The comments above the header now below it stay above the
/// new one up to their last blank line, as a removal leaves them, so a note at the top of the
/// file stays there and only the block that touches that header stays with it.
pub fn place_table(root: &mut Table, path: &[String]) -> Placement {
    let mut headers = Vec::new();
    collect_headers(root, &mut Vec::new(), &mut headers);
    let shared = |other: &[String]| {
        path.iter()
            .zip(other)
            .take_while(|(left, right)| left == right)
            .count()
    };
    let longest = headers.iter().map(|(other, _)| shared(other)).max();
    // A table the file has headers inside of, such as `[defaults]` beside `[defaults.env]`, goes
    // above them.
    let inner = headers
        .iter()
        .filter(|(other, _)| other.starts_with(path))
        .map(|(_, position)| *position)
        .min();
    let position = match longest {
        _ if inner.is_some() => inner,
        Some(longest) if longest > 0 => headers
            .iter()
            .filter(|(other, _)| shared(other) == longest)
            .map(|(_, position)| position + 1)
            .max(),
        _ => {
            let rank = section_rank(&path[0]);
            headers
                .iter()
                .filter(|(other, _)| section_rank(&other[0]) > rank)
                .map(|(_, position)| *position)
                .min()
        }
    };
    let Some(position) = position else {
        return Placement {
            position: last_position(root) + 1,
            comments: None,
        };
    };
    shift_positions(root, position);
    let mut comments = None;
    if let Some(next) = table_at_position(root, position + 1) {
        let decor = next.decor_mut();
        if let Some(prefix) = decor.prefix().and_then(RawString::as_str) {
            let kept = kept_lines(prefix);
            let own = &prefix[kept.as_ref().map_or(0, String::len)..];
            // The header now below the new one may start right after the line above it, as the
            // file's first header or in a file written without blank lines; a blank line keeps
            // the two apart.
            if !own.starts_with(['\r', '\n']) {
                let own = format!("\n{own}");
                decor.set_prefix(own);
            }
            comments = kept;
        }
    }
    Placement { position, comments }
}

/// Where [`place_table`] puts a new header table: its position, and the comments that stay
/// above it.
#[derive(Debug)]
pub struct Placement {
    position: isize,
    comments: Option<String>,
}

impl Placement {
    /// Gives `table` its position and the comments above it.
    pub fn apply(&self, table: &mut Table) {
        table.set_position(Some(self.position));
        if let Some(comments) = &self.comments {
            table.decor_mut().set_prefix(comments.clone());
        }
    }

    /// The position the table takes.
    pub fn position(&self) -> isize {
        self.position
    }
}

/// The key of an agent's identity, written as a quoted basic string, as the specification does,
/// even where TOML would take it bare or as a literal string.
pub fn identity_key(identity: &str) -> Key {
    Key::parse(&quoted(identity))
        .ok()
        .and_then(|mut keys| keys.pop())
        .unwrap_or_else(|| Key::new(identity))
}

/// Where `section` stands in [`SECTIONS`]; a name it lacks comes last.
fn section_rank(section: &str) -> usize {
    SECTIONS
        .iter()
        .position(|known| *known == section)
        .unwrap_or(SECTIONS.len())
}

/// The path and position of every header below `table`, which is at `path`.
fn collect_headers(table: &Table, path: &mut Vec<String>, headers: &mut Vec<(Vec<String>, isize)>) {
    for (name, item) in table {
        path.push(name.to_owned());
        for inner in tables_of(item) {
            if let Some(position) = inner
                .position()
                .filter(|_| !inner.is_implicit() && !inner.is_dotted())
            {
                headers.push((path.clone(), position));
            }
            collect_headers(inner, path, headers);
        }
        path.pop();
    }
}

/// Moves every table below `table` at `from` or later down one position.
fn shift_positions(table: &mut Table, from: isize) {
    for (_, item) in table.iter_mut() {
        for table in tables_of_mut(item) {
            if let Some(position) = table.position().filter(|position| *position >= from) {
                table.set_position(Some(position + 1));
            }
            shift_positions(table, from);
        }
    }
}

/// The lines of `prefix` up to its last blank one, when they hold a comment.
fn kept_lines(prefix: &str) -> Option<String> {
    let lines: Vec<&str> = prefix.split_inclusive('\n').collect();
    let blank = lines.iter().rposition(|line| line.trim().is_empty())?;
    let kept: String = lines[..=blank].concat();
    kept.lines()
        .any(|line| line.trim_start().starts_with('#'))
        .then_some(kept)
}

/// Puts `comments` before the comments and blank lines `decor` already has above its item, whose
/// own leading blank lines go.
fn prepend(decor: &mut Decor, comments: &str) {
    let prefix = decor
        .prefix()
        .and_then(RawString::as_str)
        .unwrap_or_default();
    let text = format!("{comments}{}", prefix.trim_start_matches(['\r', '\n']));
    decor.set_prefix(text);
}

/// The smallest header position after `position` among the tables under `table`.
fn next_position(table: &Table, position: isize) -> Option<isize> {
    table
        .iter()
        .flat_map(|(_, item)| tables_of(item))
        .filter_map(|table| {
            let own = table.position().filter(|own| *own > position);
            own.into_iter().chain(next_position(table, position)).min()
        })
        .min()
}

/// The tables `item` is: itself, or each table of an array of tables.
fn tables_of(item: &Item) -> Vec<&Table> {
    match item {
        Item::Table(table) => vec![table],
        Item::ArrayOfTables(array) => array.iter().collect(),
        Item::None | Item::Value(_) => Vec::new(),
    }
}

/// The tables `item` is, to change: itself, or each table of an array of tables.
fn tables_of_mut(item: &mut Item) -> Vec<&mut Table> {
    match item {
        Item::Table(table) => vec![table],
        Item::ArrayOfTables(array) => array.iter_mut().collect(),
        Item::None | Item::Value(_) => Vec::new(),
    }
}

/// Gives every header table in `item` the position `position`.
fn set_positions(item: &mut Item, position: Option<isize>) {
    for table in tables_of_mut(item) {
        if table.position().is_some() {
            table.set_position(position);
        }
        for (_, inner) in table.iter_mut() {
            set_positions(inner, position);
        }
    }
}

/// The table under `table` whose header is at `position`.
fn table_at_position(table: &mut Table, position: isize) -> Option<&mut Table> {
    for (_, item) in table.iter_mut() {
        for table in tables_of_mut(item) {
            if table.position() == Some(position) {
                return Some(table);
            }
            if let Some(found) = table_at_position(table, position) {
                return Some(found);
            }
        }
    }
    None
}

/// The table at `path` below `root`.
fn table_at<'d>(root: &'d mut dyn TableLike, path: &[String]) -> Option<&'d mut dyn TableLike> {
    let mut table = root;
    for segment_text in path {
        table = table.get_mut(segment_text)?.as_table_like_mut()?;
    }
    Some(table)
}

/// Whether `a` and `b` hold the same TOML value, of the same type, whatever their formatting and
/// comments.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(a), Value::String(b)) => a.value() == b.value(),
        (Value::Integer(a), Value::Integer(b)) => a.value() == b.value(),
        (Value::Float(a), Value::Float(b)) => a.value().to_bits() == b.value().to_bits(),
        (Value::Boolean(a), Value::Boolean(b)) => a.value() == b.value(),
        (Value::Datetime(a), Value::Datetime(b)) => a.value() == b.value(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same_value(a, b))
        }
        (Value::InlineTable(a), Value::InlineTable(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(name, a)| b.get(name).is_some_and(|b| same_value(a, b)))
        }
        _ => false,
    }
}

/// The index of the segment that is written as a header table: deeper tables are dotted keys,
/// shallower ones implicit.
fn header_index(segments: &[String]) -> usize {
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    match segments.as_slice() {
        ["harnesses", _, "env" | "settings", _, ..] | ["allowed-servers", _, _, _, ..] => 2,
        ["defaults", "env", _, ..]
        | [
            "targets" | "secrets" | "agents" | "mcp" | "harnesses",
            _,
            _,
            ..,
        ] => 1,
        _ => 0,
    }
}
