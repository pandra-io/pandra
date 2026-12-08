//! Keys merged into a JSON file of the harness home that the harness writes too, such as Claude
//! Code's `.claude.json`: Pandra sets its keys and keeps every other one. The harness and the
//! agent can write the home, so the file is read only as a regular file of bounded size and
//! replaced by a rename, never written through a link.

use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use pandra_fs::{OpenMode, Opened, open_regular, write_atomic};
use pandra_harness::JsonKey;
use serde_json::{Map, Value};

use crate::launch::BackendError;

/// The most bytes of the file read.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The permissions of a file written: the user's only, since the harness keeps its state there.
const FILE_MODE: u32 = 0o600;

/// Sets `keys` in the JSON object file `name`, a `/`-separated path in `home`, keeping every
/// other key, and writes it back atomically if the object changes or the file needs a private
/// copy. A missing file is created as an object of only `keys`; its folder must exist, and each
/// folder from the home down to it must be a folder, not a link.
///
/// # Errors
///
/// [`BackendError::HomeJson`] when `name` has an empty, `.`, or `..` part, when a folder on its
/// way is missing or not a folder, and when the file is not a regular file, is larger than 16 MiB,
/// is not a JSON object, holds something other than an object on a key's way, or cannot be read or
/// written.
pub fn apply_json_keys(home: &Path, name: &str, keys: &[JsonKey]) -> Result<(), BackendError> {
    let path = home.join(name);
    let refused = |problem: String| BackendError::HomeJson {
        path: path.clone(),
        problem,
    };
    if name
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(refused("it is not a path of plain names".to_owned()));
    }
    let parent = path.parent().unwrap_or(home);
    match pandra_fs::check_own_dir(home, parent) {
        Ok(true) => {}
        Ok(false) => return Err(refused("its folder is missing".to_owned())),
        Err(error) => return Err(refused(error.to_string())),
    }
    let (mut object, mut rewrite) =
        match open_regular(&path, OpenMode::Read).map_err(|error| refused(error.to_string()))? {
            Opened::Missing => (Map::new(), true),
            Opened::NotRegular => return Err(refused("it is not a regular file".to_owned())),
            Opened::File(file) => {
                let metadata = file
                    .metadata()
                    .map_err(|error| refused(error.to_string()))?;
                let private = metadata.mode() & 0o7777 == FILE_MODE && metadata.nlink() == 1;
                let Some(bytes) = pandra_fs::read_capped(file, MAX_FILE_BYTES)
                    .map_err(|error| refused(error.to_string()))?
                else {
                    return Err(refused(format!("it is larger than {MAX_FILE_BYTES} bytes")));
                };
                match serde_json::from_slice(&bytes) {
                    Ok(Value::Object(object)) => (object, !private),
                    Ok(_) => return Err(refused("it is not a JSON object".to_owned())),
                    Err(error) => return Err(refused(format!("it is not JSON: {error}"))),
                }
            }
        };
    for key in keys {
        rewrite |= set(&mut object, &key.pointer, &key.value).map_err(refused)?;
    }
    if !rewrite {
        return Ok(());
    }
    let text = serde_json::to_vec_pretty(&Value::Object(object))
        .map_err(|error| refused(error.to_string()))?;
    write_atomic(&path, &text, FILE_MODE).map_err(|error| refused(error.to_string()))
}

/// Sets the key that `pointer` names under `object` to `value`, making the objects on the way
/// that are missing. Reports whether the value changed.
fn set(object: &mut Map<String, Value>, pointer: &[String], value: &Value) -> Result<bool, String> {
    let Some((last, parents)) = pointer.split_last() else {
        return Err("a key has an empty pointer".to_owned());
    };
    let mut current = object;
    for key in parents {
        let next = current
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        current = next
            .as_object_mut()
            .ok_or_else(|| format!("the value of {key:?} is not an object"))?;
    }
    if current.get(last) == Some(value) {
        return Ok(false);
    }
    current.insert(last.clone(), value.clone());
    Ok(true)
}
