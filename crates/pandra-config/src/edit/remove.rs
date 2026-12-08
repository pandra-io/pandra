//! Removing a key or a table in place, with the tables it empties, keeping the comments above
//! it that belong to the rest of the file.

use toml_edit::{InlineTable, Item, RawString, Table, TableLike, Value};

use super::{
    ConfigEditor, EditError, KeyPath, kept_lines, next_position, prepend, table_at,
    table_at_position,
};

impl ConfigEditor {
    /// Removes the value or table at `key`, and the tables that leaves empty, except
    /// `[targets.NAME]`, whose `harness` is required. Returns whether something was removed. The
    /// comments above a removed header or line stay, up to their last blank line, so `#:schema`
    /// and the file's notes survive; only the block that touches it goes with it.
    ///
    /// # Errors
    ///
    /// Never in practice; the result matches [`set`](Self::set).
    pub fn remove(&mut self, key: &KeyPath) -> Result<bool, EditError> {
        let Some(kept) = self.remove_below(key, 1) else {
            return Ok(false);
        };
        self.keep(kept);
        Ok(true)
    }

    /// Removes `key`, which lies under `part`, such as `mcp.NAME`, with the tables that leaves
    /// empty below `part`, as [`remove`](Self::remove) does, and never `part` itself: its header,
    /// the comments above it, and its form stay. An emptied `part` that the file holds only as an
    /// implicit table becomes a header of its own where the removed header was, and one written
    /// as dotted keys becomes an empty inline table in place, since TOML writes neither when
    /// empty. Returns whether something was removed.
    ///
    /// # Errors
    ///
    /// Never in practice; the result matches [`set`](Self::set).
    pub fn remove_in_part(&mut self, key: &KeyPath, part: &KeyPath) -> Result<bool, EditError> {
        let Some(mut kept) = self.remove_below(key, part.0.len() + 1) else {
            return Ok(false);
        };
        self.write_emptied(&part.0, &mut kept);
        self.keep(kept);
        Ok(true)
    }

    /// Removes `key` and the tables that leaves empty down to the depth `floor`, except
    /// `[targets.NAME]`; `None` when the file has no `key`.
    fn remove_below(&mut self, key: &KeyPath, floor: usize) -> Option<Kept> {
        let mut kept = self.take(&key.0)?;
        for depth in (floor..key.0.len()).rev() {
            let path = &key.0[..depth];
            if matches!(path, [section, _] if section == "targets") {
                break;
            }
            let empty = self
                .get(&KeyPath(path.to_vec()))
                .and_then(Item::as_table_like)
                .is_some_and(TableLike::is_empty);
            if !empty || self.keeps_header(path) {
                break;
            }
            let Some(outer) = self.take(path) else {
                break;
            };
            kept = outer.around(kept);
        }
        Some(kept)
    }

    /// Puts the comments a removal kept where its place says.
    fn keep(&mut self, kept: Kept) {
        if let Some(comments) = kept.comments {
            self.keep_comments(&kept.place, &comments);
        }
    }

    /// Gives the table at `path`, when a removal that `kept` describes left it empty, a form
    /// TOML writes: a header of its own at the removed header's place for an implicit table,
    /// taking the comments kept above that header, and `{}` in place for dotted keys, the
    /// comments then going above that line, inside an inline table as well.
    fn write_emptied(&mut self, path: &[String], kept: &mut Kept) {
        let Some((leaf, parents)) = path.split_last() else {
            return;
        };
        let header = header_above(self.document.as_table(), parents);
        let Some(parent) = table_at(self.document.as_table_mut(), parents) else {
            return;
        };
        let Some(index) = parent.iter().position(|(name, _)| name == leaf) else {
            return;
        };
        let Some(item) = parent.get_mut(leaf) else {
            return;
        };
        // Dotted keys inside an inline table, as `mcp = { a.inputs.x = 1 }`, written as `a = {}`.
        if let Item::Value(Value::InlineTable(inline)) = item {
            if inline.is_dotted() && inline.is_empty() {
                inline.set_dotted(false);
            }
            return;
        }
        let Item::Table(table) = item else {
            return;
        };
        if !table.is_empty() {
            return;
        }
        if table.is_dotted() {
            *item = Item::Value(Value::InlineTable(InlineTable::new()));
            kept.place = Place::Line {
                parents: parents.to_vec(),
                index,
                header,
            };
        } else if table.is_implicit() {
            table.set_implicit(false);
            if let Place::Header(position) = kept.place {
                table.set_position(Some(position));
                if let Some(comments) = kept.comments.take() {
                    prepend(table.decor_mut(), &comments);
                }
            }
        }
    }

    /// Whether the emptied table at `path` stays, header and comments, rather than leave its
    /// comments to read as the table before it's: a header with a comment above it that no
    /// other header follows and a line of keys precedes. An empty table means nothing; one that
    /// would make the file invalid goes all the same.
    fn keeps_header(&self, path: &[String]) -> bool {
        let Some(Item::Table(table)) = self.get(&KeyPath(path.to_vec())) else {
            return false;
        };
        let Some(position) = table.position().filter(|_| !table.is_dotted()) else {
            return false;
        };
        let commented = table
            .decor()
            .prefix()
            .and_then(RawString::as_str)
            .is_some_and(|prefix| {
                prefix
                    .lines()
                    .any(|line| line.trim_start().starts_with('#'))
            });
        let root = self.document.as_table();
        commented
            && lines_before(root, None, position)
            && next_position(root, position).is_none()
            && self.validate().is_ok()
    }

    /// Removes the item at `path` and returns the comments above it to keep and where they go.
    fn take(&mut self, path: &[String]) -> Option<Kept> {
        let (leaf, parents) = path.split_last()?;
        let header = header_above(self.document.as_table(), parents);
        let parent = table_at(self.document.as_table_mut(), parents)?;
        let index = parent.iter().position(|(name, _)| name == leaf)?;
        let line = match parent.get(leaf) {
            Some(Item::Table(table)) if table.is_dotted() => first_line_prefix(table),
            _ => parent
                .key(leaf)
                .and_then(|name| name.leaf_decor().prefix())
                .and_then(RawString::as_str),
        }
        .and_then(kept_lines);
        let removed = parent.remove(leaf)?;
        // A table of dotted keys is written by lines, as a value is.
        Some(
            match removed.as_table().filter(|table| !table.is_dotted()) {
                Some(table) => Kept {
                    comments: table
                        .decor()
                        .prefix()
                        .and_then(RawString::as_str)
                        .and_then(kept_lines),
                    place: table.position().map_or(Place::Inner, Place::Header),
                },
                None => Kept {
                    comments: line,
                    place: Place::Line {
                        parents: parents.to_vec(),
                        index,
                        header,
                    },
                },
            },
        )
    }

    /// Puts `comments`, kept from a removal, where `place` says: above the line that now holds
    /// the removed line's place, else above the next table header, else at the end of the file.
    fn keep_comments(&mut self, place: &Place, comments: &str) {
        let after = match place {
            Place::Line {
                parents,
                index,
                header,
            } => {
                if let Some(parent) = table_at(self.document.as_table_mut(), parents)
                    && prepend_line(parent, *index, comments)
                {
                    return;
                }
                // At the top of the file, every header follows.
                header.unwrap_or(isize::MIN)
            }
            Place::Header(position) => *position,
            Place::Inner => return,
        };
        let Some(next) = next_position(self.document.as_table(), after) else {
            let trailing = self.document.trailing().as_str().unwrap_or_default();
            let text = format!("{comments}{trailing}");
            self.document.set_trailing(text);
            return;
        };
        if let Some(table) = table_at_position(self.document.as_table_mut(), next) {
            prepend(table.decor_mut(), comments);
        }
    }
}

/// Comments kept from a removal, and where they go.
struct Kept {
    /// The comments, when the removed item had any to keep.
    comments: Option<String>,
    /// Where the removed item was.
    place: Place,
}

impl Kept {
    /// What an outer removal of the table that held `inner` keeps: the outer comments first, as
    /// the file has them, at the outer place unless the outer table was written by no line of
    /// its own.
    fn around(self, inner: Kept) -> Kept {
        let comments = match (self.comments, inner.comments) {
            (Some(outer), Some(inner)) => {
                Some(format!("{outer}{}", inner.trim_start_matches(['\r', '\n'])))
            }
            (outer, inner) => outer.or(inner),
        };
        let place = match self.place {
            Place::Inner => inner.place,
            place => place,
        };
        Kept { comments, place }
    }
}

/// Where a removed item was written.
enum Place {
    /// A line of keys (a value, an inline table, or dotted keys): the `index`th entry of the
    /// table at `parents`, inside the header at position `header`.
    Line {
        /// The table that held it.
        parents: Vec<String>,
        /// Its index there.
        index: usize,
        /// The position of the header it was under; `None` at the top of the file.
        header: Option<isize>,
    },
    /// A table header at this position.
    Header(isize),
    /// A table no line names, such as `[agents]` above `[agents."x"]`.
    Inner,
}

/// The position of the innermost header among the tables at `parents`; `None` when none is, at
/// the top of the file.
fn header_above(root: &Table, parents: &[String]) -> Option<isize> {
    let mut header = None;
    let mut table: &dyn TableLike = root;
    for name in parents {
        let Some(item) = table.get(name) else {
            break;
        };
        if let Some(position) = item.as_table().and_then(Table::position) {
            header = Some(position);
        }
        let Some(inner) = item.as_table_like() else {
            break;
        };
        table = inner;
    }
    header
}

/// What is written above the first line of `table`, a table of dotted keys: the decor of that
/// line's last key, where TOML puts it.
fn first_line_prefix(table: &Table) -> Option<&str> {
    let (name, item) = table.iter().next()?;
    match item {
        Item::Value(_) => table.key(name)?.leaf_decor().prefix()?.as_str(),
        Item::Table(inner) if inner.is_dotted() => first_line_prefix(inner),
        Item::Table(_) | Item::ArrayOfTables(_) | Item::None => None,
    }
}

/// Puts `comments` above the line written for the `index`th entry of `table`: its key, or the
/// first line of dotted keys; `false` for a header table, or past the end.
fn prepend_line(table: &mut dyn TableLike, index: usize, comments: &str) -> bool {
    let Some((mut name, item)) = table.iter_mut().nth(index) else {
        return false;
    };
    match item {
        Item::Value(_) => {
            prepend(name.leaf_decor_mut(), comments);
            true
        }
        Item::Table(inner) if inner.is_dotted() => prepend_line(inner, 0, comments),
        Item::Table(_) | Item::ArrayOfTables(_) | Item::None => false,
    }
}

/// Whether a line of keys under `table`, whose header is at `own` (`None` at the top of the
/// file), comes before the header at `position`.
fn lines_before(table: &Table, own: Option<isize>, position: isize) -> bool {
    table.iter().any(|(_, item)| match item {
        Item::Value(_) => own.is_none_or(|own| own < position),
        // Dotted keys are lines of the table that holds them.
        Item::Table(inner) if inner.is_dotted() => lines_before(inner, own, position),
        Item::Table(inner) => lines_before(inner, inner.position(), position),
        Item::ArrayOfTables(array) => array
            .iter()
            .any(|inner| lines_before(inner, inner.position(), position)),
        Item::None => false,
    })
}
