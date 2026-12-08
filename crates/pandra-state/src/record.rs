//! Versioned JSON records: pretty-printed with `"version"` first and a final newline, and replaced
//! atomically. A record a newer Pandra wrote is refused when read, so a writer, which reads the
//! record first, never rewrites it. A field the reader does not know is ignored, and dropped when
//! the record is rewritten.

use std::fs;
use std::io::Read;
use std::path::Path;

use pandra_fs::{OpenMode, Opened};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{DamagedRecord, OlderKind, OlderRecord, StoreError, StoreRecord, io_error};

/// The version of the records this Pandra writes and reads.
const RECORD_VERSION: u64 = 1;

/// The largest record read: far more than any record needs, and a bound on what a damaged or
/// planted file can make Pandra allocate.
pub(crate) const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;

/// The permissions of a record: the owner's only.
const RECORD_MODE: u32 = 0o600;

/// The key that holds the version.
const VERSION_KEY: &str = "version";

/// A record as written: the version, then the record's own fields.
#[derive(Serialize)]
struct Versioned<'record, T> {
    version: u64,
    #[serde(flatten)]
    record: &'record T,
}

/// Reads the record at `path`, or `None` when there is none, opened once with `open_regular`, so
/// that a FIFO or a link planted at `path` is never waited on or followed.
///
/// # Errors
///
/// [`StoreError::Newer`] for a record with a newer version, [`StoreError::NotRegular`] for one that
/// is not a regular file, [`StoreError::InvalidRecord`] for one that is too large, not JSON,
/// without a valid version, or not of type `T`, and [`StoreError::Io`] when reading fails.
pub(crate) fn read_regular_record<T: DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, StoreError> {
    let Some(fields) = read_regular_object(path)? else {
        return Ok(None);
    };
    T::deserialize(Value::Object(fields))
        .map(Some)
        .map_err(|error| StoreError::InvalidRecord {
            record: path.to_path_buf(),
            reason: error.to_string(),
        })
}

/// Reads the record at `path` as [`read_regular_record`] does, up to its fields: its JSON object
/// without `version`, or `None` when there is none.
///
/// # Errors
///
/// As [`read_regular_record`], except for a record that is not of a type.
pub(crate) fn read_regular_object(path: &Path) -> Result<Option<Map<String, Value>>, StoreError> {
    // Only to tell a directory from the rest: nothing is read through `path`.
    let is_dir = || fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let not_regular = |directory| StoreError::NotRegular {
        record: path.to_path_buf(),
        directory,
    };
    match pandra_fs::open_regular(path, OpenMode::Read) {
        Ok(Opened::File(file)) => parse_object(path, file).map(Some),
        Ok(Opened::Missing) => Ok(None),
        Ok(Opened::NotRegular) => Err(not_regular(is_dir())),
        // A directory the user cannot open is still a directory.
        Err(_) if is_dir() => Err(not_regular(true)),
        Err(error) => Err(error.into()),
    }
}

/// Reads the store record at `path` as [`read_regular_record`] does, telling one of an older form
/// from a damaged one when its fields are not a `T`: `older` names what the record is for, or
/// `None` when it names nothing it may be for.
///
/// # Errors
///
/// As [`read_store_object`], [`StoreError::OlderForm`] when `older` names what the record is for,
/// and [`StoreError::Damaged`] when it does not.
pub(crate) fn read_store_record<T: DeserializeOwned>(
    path: &Path,
    kind: StoreRecord,
    older: impl FnOnce(&Value) -> Option<OlderKind>,
) -> Result<Option<T>, StoreError> {
    let Some(fields) = read_store_object(path, kind)? else {
        return Ok(None);
    };
    classify(path, kind, &Value::Object(fields), older).map(Some)
}

/// Reads the fields of the store record of `kind` at `path` as [`read_regular_object`] does,
/// except that a record that is not JSON, or a link, a FIFO, or a socket in its place, is
/// [`StoreError::Damaged`].
pub(crate) fn read_store_object(
    path: &Path,
    kind: StoreRecord,
) -> Result<Option<Map<String, Value>>, StoreError> {
    read_regular_object(path).map_err(|error| match error {
        StoreError::InvalidRecord { record, reason } => damaged(&record, kind, reason),
        StoreError::NotRegular {
            record,
            directory: false,
        } => damaged(&record, kind, "it is not a regular file".to_owned()),
        other => other,
    })
}

/// The error of the damaged store record of `kind` at `path`.
pub(crate) fn damaged(path: &Path, kind: StoreRecord, reason: String) -> StoreError {
    StoreError::Damaged(DamagedRecord {
        path: path.to_path_buf(),
        reason,
        kind,
    })
}

/// The record `record` of `kind`, read from `path`, as a `T`, or the error [`read_store_record`]
/// gives when it is not one.
pub(crate) fn classify<T: DeserializeOwned>(
    path: &Path,
    kind: StoreRecord,
    record: &Value,
    older: impl FnOnce(&Value) -> Option<OlderKind>,
) -> Result<T, StoreError> {
    let reason = match T::deserialize(record) {
        Ok(read) => return Ok(read),
        Err(error) => error.to_string(),
    };
    Err(match older(record) {
        Some(older) => StoreError::OlderForm(OlderRecord {
            path: path.to_path_buf(),
            reason,
            kind: older,
        }),
        None => damaged(path, kind, reason),
    })
}

/// Reads a record of type `T` from `reader`, which `path` names, as [`read_regular_record`]
/// reads one from its file.
///
/// # Errors
///
/// As [`read_regular_record`], for what `reader` holds.
pub(crate) fn read_record_from<T: DeserializeOwned>(
    path: &Path,
    reader: impl Read,
) -> Result<T, StoreError> {
    let fields = parse_object(path, reader)?;
    T::deserialize(Value::Object(fields)).map_err(|error| StoreError::InvalidRecord {
        record: path.to_path_buf(),
        reason: error.to_string(),
    })
}

/// The fields of the record `reader` holds, read from `path`, at most [`MAX_RECORD_BYTES`].
fn parse_object(path: &Path, reader: impl Read) -> Result<Map<String, Value>, StoreError> {
    let read = pandra_fs::read_capped(reader, MAX_RECORD_BYTES).map_err(io_error(path))?;
    let invalid = |reason: String| StoreError::InvalidRecord {
        record: path.to_path_buf(),
        reason,
    };
    let Some(bytes) = read else {
        return Err(invalid(format!(
            "it is larger than {MAX_RECORD_BYTES} bytes"
        )));
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| invalid(error.to_string()))?;
    let Value::Object(mut fields) = value else {
        return Err(invalid("it is not a JSON object".to_owned()));
    };
    let version = fields
        .remove(VERSION_KEY)
        .and_then(|version| version.as_u64());
    match version {
        Some(RECORD_VERSION) => {}
        Some(version) if version > RECORD_VERSION => {
            return Err(StoreError::Newer {
                record: path.to_path_buf(),
                version,
            });
        }
        _ => return Err(invalid("it has no valid version".to_owned())),
    }
    Ok(fields)
}

/// The bytes [`write_record`] writes for `record`: pretty-printed with the version first and a
/// final newline.
///
/// # Panics
///
/// When `T` does not serialize to a JSON object, which is a bug in the record's type.
fn record_bytes<T: Serialize>(record: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(&Versioned {
        version: RECORD_VERSION,
        record,
    })
    .expect("a record serializes to a JSON object");
    bytes.push(b'\n');
    bytes
}

/// How many bytes [`write_record`] writes for `record`.
///
/// # Panics
///
/// When `T` does not serialize to a JSON object, which is a bug in the record's type.
pub(crate) fn written_len<T: Serialize>(record: &T) -> usize {
    record_bytes(record).len()
}

/// Replaces the record at `path` with `record` at the current version.
///
/// # Panics
///
/// When `T` does not serialize to a JSON object, which is a bug in the record's type.
///
/// # Errors
///
/// [`StoreError::Io`] when writing fails.
pub(crate) fn write_record<T: Serialize>(path: &Path, record: &T) -> Result<(), StoreError> {
    pandra_fs::write_atomic(path, &record_bytes(record), RECORD_MODE)?;
    Ok(())
}

/// Replaces the record at `path` as [`write_record`] does, ordered after the writes before it
/// rather than durable at once: on macOS it is durable once a later [`pandra_fs::flush_device`] on
/// its device returns ([`pandra_fs::write_atomic_ordered`]).
///
/// # Panics
///
/// When `T` does not serialize to a JSON object, which is a bug in the record's type.
///
/// # Errors
///
/// [`StoreError::Io`] when writing fails.
pub(crate) fn write_record_ordered<T: Serialize>(
    path: &Path,
    record: &T,
) -> Result<(), StoreError> {
    pandra_fs::write_atomic_ordered(path, &record_bytes(record), RECORD_MODE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use pandra_test_support::TempDir;
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Example {
        name: String,
        count: u32,
    }

    #[test]
    fn records_are_pretty_json_with_the_version_first() {
        let dir = TempDir::new();
        let path = dir.path().join("example.json");
        let record = Example {
            name: "x".to_owned(),
            count: 2,
        };
        write_record(&path, &record).expect("write");
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "{\n  \"version\": 1,\n  \"name\": \"x\",\n  \"count\": 2\n}\n"
        );
        let mode = fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, RECORD_MODE);
        assert_eq!(read_regular_record(&path).expect("read back"), Some(record));
    }
}
