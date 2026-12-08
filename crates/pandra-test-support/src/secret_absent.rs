//! A check that a secret value was written nowhere under a directory.

use std::fs;
use std::path::{Path, PathBuf};

use memchr::memmem::Finder;

/// Panics when any regular file under `dir`, walked without following links, holds `value` in its
/// bytes or any entry holds it in its file name, naming each such path.
///
/// # Panics
///
/// When `value` is empty, when the value is found, or when the tree cannot be read.
pub fn assert_secret_absent(dir: &Path, value: &str) {
    let found = files_holding(dir, value);
    assert!(found.is_empty(), "the secret appears in {found:?}");
}

/// Every entry under `dir`, walked without following links, whose file name holds `value`, and
/// every regular file whose bytes hold it.
///
/// The search is `memchr`'s, since the tree can hold staged programs of tens of megabytes, which
/// an unoptimized comparison of every window takes seconds to read.
///
/// # Panics
///
/// When `value` is empty or when the tree cannot be read.
#[must_use]
pub fn files_holding(dir: &Path, value: &str) -> Vec<PathBuf> {
    assert!(!value.is_empty(), "a canary must not be empty");
    let finder = Finder::new(value.as_bytes());
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let entries = fs::read_dir(&current)
            .unwrap_or_else(|error| panic!("read {}: {error}", current.display()));
        for entry in entries {
            let entry = entry.unwrap_or_else(|error| panic!("read {}: {error}", current.display()));
            let path = entry.path();
            let kind = entry
                .file_type()
                .unwrap_or_else(|error| panic!("stat {}: {error}", path.display()));
            let named = entry.file_name().to_string_lossy().contains(value);
            if kind.is_dir() {
                pending.push(path.clone());
            }
            let held = kind.is_file() && {
                let bytes = fs::read(&path)
                    .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
                finder.find(&bytes).is_some()
            };
            if named || held {
                found.push(path);
            }
        }
    }
    found
}
