//! The digest of a quest file's top-level table, which a resume compares with the one the quest
//! recorded when it started.
//!
//! The digest is taken over a canonical encoding of the parsed table, so that only what TOML reads
//! counts: comments, whitespace, key order, inline or header tables, and the spelling of a value
//! (`1_000` and `1000`, `'a'` and `"a"`) give the same digest, while every value keeps its type
//! (`"1"` and `1` differ).

use pandra_package::Digest;
use toml_edit::{Item, TableLike, Value};

/// The SHA-256 digest of the canonical encoding of `table`.
pub(super) fn table_digest(table: &dyn TableLike) -> Digest {
    let mut out = Vec::new();
    encode_table(table, &mut out);
    Digest::sha256(&out)
}

/// Each part is tagged with its kind and each variable-length part prefixed with its length, so
/// two different tables never encode to the same bytes.
fn encode_table(table: &dyn TableLike, out: &mut Vec<u8>) {
    let mut entries: Vec<(&str, &Item)> =
        table.iter().filter(|(_, item)| !item.is_none()).collect();
    entries.sort_unstable_by_key(|(key, _)| *key);
    out.push(b't');
    length(entries.len(), out);
    for (key, item) in entries {
        bytes(key.as_bytes(), out);
        encode_item(item, out);
    }
}

fn encode_item(item: &Item, out: &mut Vec<u8>) {
    match item {
        Item::Value(value) => encode_value(value, out),
        Item::Table(table) => encode_table(table, out),
        Item::ArrayOfTables(array) => {
            out.push(b'a');
            length(array.len(), out);
            for table in array {
                encode_table(table, out);
            }
        }
        Item::None => out.push(b'n'),
    }
}

fn encode_value(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::String(text) => {
            out.push(b's');
            bytes(text.value().as_bytes(), out);
        }
        Value::Integer(integer) => {
            out.push(b'i');
            out.extend_from_slice(&integer.value().to_le_bytes());
        }
        Value::Float(float) => {
            out.push(b'f');
            out.extend_from_slice(&float.value().to_bits().to_le_bytes());
        }
        Value::Boolean(boolean) => {
            out.push(b'b');
            out.push(u8::from(*boolean.value()));
        }
        Value::Datetime(datetime) => {
            out.push(b'd');
            bytes(datetime.value().to_string().as_bytes(), out);
        }
        Value::Array(array) => {
            out.push(b'a');
            length(array.len(), out);
            for value in array {
                encode_value(value, out);
            }
        }
        Value::InlineTable(table) => encode_table(table, out),
    }
}

fn bytes(text: &[u8], out: &mut Vec<u8>) {
    length(text.len(), out);
    out.extend_from_slice(text);
}

fn length(len: usize, out: &mut Vec<u8>) {
    // A `usize` is at most 64 bits on every platform Pandra builds for.
    let len = u64::try_from(len).unwrap_or(u64::MAX);
    out.extend_from_slice(&len.to_le_bytes());
}
