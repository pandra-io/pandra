//! What the fake programs share: where their files are, their command line and environment, the
//! scenario they read, and the record they append to.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// The executable's own path rather than `argv[0]`, which is a bare name when found on `PATH`.
pub(crate) fn executable() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("find the executable: {e}"))
}

/// The file beside the executable `exe` whose name is the executable's followed by `suffix`.
pub(crate) fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut path = exe.as_os_str().to_owned();
    path.push(OsStr::new(suffix));
    PathBuf::from(path)
}

/// The command line, `argv[0]` included, each argument read lossily as UTF-8.
pub(crate) fn arguments() -> Vec<String> {
    std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// The environment, each name and value read lossily as UTF-8.
pub(crate) fn environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// The scenario at `path`.
pub(crate) fn read_scenario<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// Appends `record` as one JSON line to `path`, in a single write so lines never interleave;
/// `verb` names the write in the error, as each program words it.
pub(crate) fn append_record(
    path: &Path,
    record: &impl Serialize,
    verb: &str,
) -> Result<(), String> {
    let mut line = serde_json::to_string(record).map_err(|e| e.to_string())?;
    line.push('\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .map_err(|e| format!("{verb} {}: {e}", path.display()))
}
