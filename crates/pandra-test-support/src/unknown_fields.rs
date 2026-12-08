//! Records as a newer Pandra could write them, with fields this one does not know.

use std::fs;
use std::path::Path;

use serde_json::Value;

/// Inserts a field this Pandra does not know, as a newer Pandra could write one, into the object
/// at each JSON pointer of the record at `file`.
///
/// # Panics
///
/// When the file cannot be read or written, is not JSON, or has no object at a pointer.
pub fn add_unknown_fields(file: &Path, pointers: &[&str]) {
    let mut value: Value =
        serde_json::from_slice(&fs::read(file).expect("read the record")).expect("JSON");
    for pointer in pointers {
        value
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .unwrap_or_else(|| panic!("no object at {pointer:?}"))
            .insert("added_by_a_newer_pandra".to_owned(), 1.into());
    }
    fs::write(file, serde_json::to_vec(&value).expect("JSON")).expect("write the record");
}
