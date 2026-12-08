//! The removal of a named part of the configuration file, a target, a secret, or an MCP
//! configuration, which other keys of the file may name.

use pandra_config::{ConfigEditor, KeyPath};

use super::set::unset_keys;
use crate::{Context, Force, OpError};

/// Removes the part's table `table`: with [`Force::No`] after `refuse`, which refuses a part still
/// in use; with [`Force::Yes`] after each key of `users`, the keys that name the part, is removed
/// as `config unset` removes it. Returns the keys removed, or `None` when the file does not define
/// the part.
///
/// # Errors
///
/// The errors of `refuse` and of editing.
pub(super) fn remove_part(
    cx: &Context,
    editor: &mut ConfigEditor,
    table: &KeyPath,
    force: Force,
    users: Vec<KeyPath>,
    refuse: impl FnOnce(&mut ConfigEditor) -> Result<(), OpError>,
) -> Result<Option<Vec<String>>, OpError> {
    let keys = match force {
        Force::No => {
            refuse(editor)?;
            Vec::new()
        }
        Force::Yes => users,
    };
    let unset = unset_keys(cx, editor, &keys)?;
    Ok(editor.remove(table)?.then_some(unset))
}
