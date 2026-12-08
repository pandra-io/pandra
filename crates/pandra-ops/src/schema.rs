//! `pandra schema`: the JSON Schemas embedded in the binary, listed, printed, and written.

use std::fs;
use std::path::Path;

use pandra_fs::{FsError, write_atomic};
use pandra_package::Untrusted;
use pandra_protocol::{
    CommandLine, EMBEDDED_SCHEMAS, EmbeddedSchema, ErrorCode, SCHEMA_VERSION, SchemaEntry,
    SchemaKind, SchemaListDocument,
};
use serde_json::json;

use crate::{Context, OpError, Remediation, absolute_path};

/// The mode of a written schema: a plain file anyone may read.
const SCHEMA_FILE_MODE: u32 = 0o644;

/// Every schema the binary embeds, in listing order: `config`, `agent-definition`, `guild`,
/// `quest`, and `agent-package` from the crates that own them, then `EMBEDDED_SCHEMAS`.
fn all_schemas() -> impl Iterator<Item = EmbeddedSchema> {
    let file = |name, url, json| EmbeddedSchema {
        name,
        kind: SchemaKind::File,
        url: Some(url),
        json,
    };
    [
        file(
            "config",
            pandra_config::CONFIG_TOML_SCHEMA_URL,
            pandra_config::CONFIG_TOML_SCHEMA,
        ),
        file(
            "agent-definition",
            pandra_project::PANDRA_TOML_SCHEMA_URL,
            pandra_project::PANDRA_TOML_SCHEMA,
        ),
        file(
            "guild",
            pandra_project::PANDRA_GUILD_TOML_SCHEMA_URL,
            pandra_project::PANDRA_GUILD_TOML_SCHEMA,
        ),
        file(
            "quest",
            pandra_project::QUEST_TOML_SCHEMA_URL,
            pandra_project::QUEST_TOML_SCHEMA,
        ),
        file(
            "agent-package",
            pandra_package::SCHEMA_0_1_0,
            pandra_package::SCHEMA_0_1_0_JSON,
        ),
    ]
    .into_iter()
    .chain(EMBEDDED_SCHEMAS.iter().copied())
}

/// `pandra schema`: every name with its kind and URL.
pub fn schema_list() -> SchemaListDocument {
    SchemaListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        schemas: all_schemas()
            .map(|schema| SchemaEntry {
                name: schema.name.to_owned(),
                kind: schema.kind,
                url: schema.url.map(str::to_owned),
            })
            .collect(),
        warnings: Vec::new(),
    }
}

/// `pandra schema NAME`: the schema's bytes, exactly as committed.
///
/// # Errors
///
/// `schema_not_found` when no embedded schema has that name.
pub fn schema_json(name: &str) -> Result<&'static str, OpError> {
    all_schemas()
        .find(|schema| schema.name == name)
        .map(|schema| schema.json)
        .ok_or_else(|| {
            OpError::new(
                ErrorCode::SchemaNotFound,
                format!("no schema named `{}`", Untrusted(name)),
            )
            .with_details(json!({ "name": name }))
            .with_remediation(Remediation {
                command: CommandLine::new(["pandra", "schema"]),
                needs_user: false,
                description: "list the schema names".to_owned(),
            })
        })
}

/// `pandra schema --dir DIR`: writes every schema into DIR, made absolute against the context's
/// current directory and created with its missing parents.
///
/// # Errors
///
/// `io_error` when the directory cannot be created or a file cannot be written.
pub fn schema_write(cx: &Context, dir: &Path) -> Result<(), OpError> {
    let dir = absolute_path(cx, dir);
    fs::create_dir_all(&dir).map_err(|source| FsError::Io {
        operation: "create the directory",
        path: dir.clone(),
        source,
    })?;
    for schema in all_schemas() {
        let path = dir.join(format!("{}.schema.json", schema.name));
        write_atomic(&path, schema.json.as_bytes(), SCHEMA_FILE_MODE)?;
    }
    Ok(())
}
