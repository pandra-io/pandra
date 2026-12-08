//! Configured values with the place they were written.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

/// Where a value stands in the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Location {
    /// The configuration file.
    pub file: Arc<Path>,
    /// The 1-based line of the value's key.
    pub line: u32,
}

/// Prints `<path>:<line>` with the full path, lossily; a caller that shows only the file name
/// escapes the path's last component itself.
impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file.display(), self.line)
    }
}

/// A configured value and where it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located<T> {
    /// The value.
    pub value: T,
    /// Where it was written.
    pub at: Location,
}

impl<T> Located<T> {
    /// A value written at `at`.
    pub fn new(value: T, at: Location) -> Self {
        Self { value, at }
    }

    /// The same place with the value changed by `f`.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Located<U> {
        Located {
            value: f(self.value),
            at: self.at,
        }
    }
}
