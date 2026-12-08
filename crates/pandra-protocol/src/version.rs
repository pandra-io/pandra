//! The document `pandra version --json` prints.

use serde::{Deserialize, Serialize};

use crate::Issue;

/// What `pandra version --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = VersionDocument::example()))]
pub struct VersionDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The Pandra version.
    pub version: String,
    /// The full commit the binary was built from, or `null` when unknown.
    pub commit: Option<String>,
    /// The Rust target triple the binary was built for.
    pub target: String,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

impl VersionDocument {
    #[cfg(feature = "schema")]
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            version: "0.1.0".to_owned(),
            commit: Some("4b1d0c9e7a2f5b6c8d3e1f0a9b8c7d6e5f4a3b2c".to_owned()),
            target: "aarch64-apple-darwin".to_owned(),
            warnings: Vec::new(),
        }
    }
}
