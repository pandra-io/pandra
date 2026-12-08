//! The documents of `pandra schema`.

use serde::{Deserialize, Serialize};

use crate::Issue;

/// What `pandra schema --json` and `pandra schema --dir DIR --json` print: every schema the binary
/// embeds, in listing order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SchemaListDocument::example()))]
pub struct SchemaListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The schemas, the four file schemas first; each is written as `<name>.schema.json`.
    pub schemas: Vec<SchemaEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// One schema `pandra schema` lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SchemaEntry {
    /// The name `pandra schema NAME` takes.
    pub name: String,
    /// Whether it describes a file or CLI output.
    pub kind: SchemaKind,
    /// The URL that identifies a file schema, or `null` for CLI output.
    pub url: Option<String>,
}

/// What a schema describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SchemaKind {
    /// A file people write or packages carry: `config.toml`, `pandra.toml`, `pandra-guild.toml`,
    /// `quest.toml`, or `agent.json`.
    File,
    /// A document or event the CLI prints.
    Cli,
}

#[cfg(feature = "schema")]
impl SchemaListDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            schemas: vec![
                SchemaEntry {
                    name: "config".to_owned(),
                    kind: SchemaKind::File,
                    url: Some("https://pandra.io/schemas/config/v0.schema.json".to_owned()),
                },
                SchemaEntry {
                    name: "version".to_owned(),
                    kind: SchemaKind::Cli,
                    url: None,
                },
            ],
            warnings: Vec::new(),
        }
    }
}
