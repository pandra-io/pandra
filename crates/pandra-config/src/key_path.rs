//! A dotted key into the configuration file, such as `agents."a/b".env.X`.

use std::fmt;

use toml_edit::Key;

use crate::model::segment;

/// A dotted key into the file: the segments as written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyPath(pub(crate) Vec<String>);

/// Text that is not a TOML key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct KeyPathError {
    /// What the TOML parser says is wrong.
    pub message: String,
}

impl KeyPath {
    /// Reads TOML dotted-key syntax, such as `agents."a/b".env.X`.
    ///
    /// # Errors
    ///
    /// [`KeyPathError`] when the text is not a dotted key.
    pub fn parse(text: &str) -> Result<Self, KeyPathError> {
        let keys = Key::parse(text).map_err(|error| KeyPathError {
            message: error.message().to_owned(),
        })?;
        Ok(Self(keys.iter().map(|key| key.get().to_owned()).collect()))
    }

    /// A key of the given segments.
    pub fn new(segments: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(segments.into_iter().map(Into::into).collect())
    }

    /// The segments.
    pub fn segments(&self) -> &[String] {
        &self.0
    }

    /// This key followed by `more`.
    #[must_use]
    pub fn join(&self, more: &Self) -> Self {
        Self(self.0.iter().chain(&more.0).cloned().collect())
    }
}

/// Prints the key as TOML writes it, quoting the segments that are not bare keys.
impl fmt::Display for KeyPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let segments: Vec<String> = self
            .0
            .iter()
            .map(|segment_text| segment(segment_text))
            .collect();
        f.write_str(&segments.join("."))
    }
}
