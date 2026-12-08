//! Adding strings to a list key and removing them, in place, so the list's other entries, their
//! comments, and its layout stay.

use toml_edit::{Array, Value};

use super::{ConfigEditor, EditError, KeyPath, string_list, table_at};

/// What [`ConfigEditor::remove_strings`] does with a list it empties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emptied {
    /// Remove the key, and the tables that leaves empty.
    RemoveKey,
    /// Keep the key as `[]`, as an agent's list that would otherwise inherit `[defaults]`'.
    KeepList,
}

impl ConfigEditor {
    /// Appends each of `items` that the list at `key` does not hold yet, in the order given, and
    /// returns how many it added. A key the file does not have is created with its tables, as
    /// [`set`](Self::set) creates them; an existing list keeps its entries and layout.
    ///
    /// # Errors
    ///
    /// The errors of [`set`](Self::set), and [`EditError::NotAList`] when the key holds anything
    /// but an array of strings.
    pub fn append_strings(&mut self, key: &KeyPath, items: &[String]) -> Result<usize, EditError> {
        self.append(key, items, Repeats::Skip)
    }

    /// Appends every one of `items`, repeats included, as [`append_strings`](Self::append_strings)
    /// appends, for a list whose values may repeat, such as a target's `args`.
    ///
    /// # Errors
    ///
    /// As [`append_strings`](Self::append_strings).
    pub fn push_strings(&mut self, key: &KeyPath, items: &[String]) -> Result<usize, EditError> {
        self.append(key, items, Repeats::Keep)
    }

    fn append(
        &mut self,
        key: &KeyPath,
        items: &[String],
        repeats: Repeats,
    ) -> Result<usize, EditError> {
        let Some(array) = self.strings_mut(key)? else {
            let mut list: Vec<String> = Vec::new();
            for item in items {
                if repeats == Repeats::Keep || !list.contains(item) {
                    list.push(item.clone());
                }
            }
            if !list.is_empty() {
                self.set(key, string_list(&list))?;
            }
            return Ok(list.len());
        };
        let mut added = 0;
        for item in items {
            if repeats == Repeats::Skip && array.iter().any(|value| value.as_str() == Some(item)) {
                continue;
            }
            push_in_layout(array, item);
            added += 1;
        }
        if added > 0 {
            self.written.push(key.clone());
        }
        Ok(added)
    }

    /// Removes every element of the list at `key` that equals one of `items`, and returns how
    /// many it removed; the comment after an element that stays stays with it. A list this
    /// empties is removed with its key and the tables that leaves empty, as
    /// [`remove`](Self::remove) removes them, or kept as `[]`, as `emptied` says; a key the file
    /// does not have, and a list that holds none of `items`, change nothing.
    ///
    /// # Errors
    ///
    /// [`EditError::NotAList`] when the key holds anything but an array of strings.
    pub fn remove_strings(
        &mut self,
        key: &KeyPath,
        items: &[String],
        emptied: Emptied,
    ) -> Result<usize, EditError> {
        let Some(array) = self.strings_mut(key)? else {
            return Ok(0);
        };
        let before = array.len();
        let mut index = 0;
        while index < array.len() {
            let found = array
                .get(index)
                .and_then(Value::as_str)
                .is_some_and(|text| items.iter().any(|item| item == text));
            if found {
                remove_in_layout(array, index);
            } else {
                index += 1;
            }
        }
        let removed = before - array.len();
        if removed == 0 {
            return Ok(0);
        }
        if array.is_empty() {
            array.set_trailing("");
            array.set_trailing_comma(false);
            if emptied == Emptied::RemoveKey {
                self.remove(key)?;
            }
        }
        self.written.push(key.clone());
        Ok(removed)
    }

    /// The array at `key`, or `None` when the file does not have the key.
    fn strings_mut(&mut self, key: &KeyPath) -> Result<Option<&mut Array>, EditError> {
        let Some((leaf, parents)) = key.0.split_last() else {
            return Ok(None);
        };
        // A parent that holds a value is the error `set` gives.
        for depth in 1..=parents.len() {
            let parent = KeyPath(parents[..depth].to_vec());
            if self.get(&parent).is_some_and(|item| !item.is_table_like()) {
                return Err(EditError::NotATable {
                    key: parent.to_string(),
                });
            }
        }
        let Some(table) = table_at(self.document.as_table_mut(), parents) else {
            return Ok(None);
        };
        let Some(item) = table.get_mut(leaf) else {
            return Ok(None);
        };
        match item.as_array_mut() {
            Some(array) if array.iter().all(|value| value.as_str().is_some()) => Ok(Some(array)),
            _ => Err(EditError::NotAList {
                key: key.to_string(),
            }),
        }
    }
}

/// Whether an append adds a value the list holds already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeats {
    Skip,
    Keep,
}

/// Removes the element at `index` of `array`. A comment written after the element before it
/// sits in this element's prefix, up to its first line end, and stays: it moves into the next
/// element's prefix, or the array's trailing text, in place of the removed element's own. The
/// first element's place goes to the element after it, so `["a", "b"]` loses `"a"` as `["b"]`.
fn remove_in_layout(array: &mut Array, index: usize) {
    let removed = array.remove(index);
    let prefix = removed
        .decor()
        .prefix()
        .and_then(|raw| raw.as_str())
        .unwrap_or("")
        .to_owned();
    if index == 0 {
        if let Some(first) = array.get_mut(0) {
            first.decor_mut().clone_from(removed.decor());
        }
        return;
    }
    let Some((kept, _)) = prefix.split_once('\n') else {
        return;
    };
    // The removed element's own comment, up to its line end, goes; text without a line end, as
    // before an element or a bracket on the same line, follows the kept comment on a new line.
    let replace = |text: &str| match text.split_once('\n') {
        Some((_, rest)) => format!("{kept}\n{rest}"),
        None => format!("{kept}\n{text}"),
    };
    if let Some(next) = array.get_mut(index) {
        let next_prefix = next
            .decor()
            .prefix()
            .and_then(|raw| raw.as_str())
            .unwrap_or("")
            .to_owned();
        next.decor_mut().set_prefix(replace(&next_prefix));
    } else {
        // The comma after the new last entry stays before its comment.
        let trailing = array.trailing().as_str().unwrap_or("").to_owned();
        array.set_trailing(replace(&trailing));
        array.set_trailing_comma(true);
    }
}

/// Pushes `item` onto `array` as its last entry is laid out: on a line of its own, with the same
/// indentation, in a list written over several lines, so a comment after the last entry stays
/// with that entry.
fn push_in_layout(array: &mut Array, item: &str) {
    let indent = array.iter().last().and_then(|last| {
        let prefix = last.decor().prefix()?.as_str()?;
        let (_, indent) = prefix.rsplit_once('\n')?;
        Some(indent.to_owned())
    });
    let Some(indent) = indent else {
        array.push(item);
        return;
    };
    let trailing = array.trailing().as_str().unwrap_or_default().to_owned();
    let (before, closing) = trailing.rsplit_once('\n').unwrap_or((&trailing, ""));
    let mut value = Value::from(item);
    value.decor_mut().set_prefix(format!("{before}\n{indent}"));
    array.push_formatted(value);
    array.set_trailing(format!("\n{closing}"));
}
