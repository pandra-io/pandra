//! `pandra schema`: the list of embedded schemas, printing one, and writing them all.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{Context, schema_json, schema_list, schema_write};
use pandra_protocol::{ErrorCode, SchemaKind};
use pandra_test_support::{TempDir, hermetic_env};
use serde_json::json;

fn context(temp: &TempDir, current_dir: &Path) -> Context {
    let root = temp.path();
    ContextBuilder::new(current_dir)
        .vars(hermetic_env(root))
        .var("XDG_CONFIG_HOME", root.join("config"))
        .var("XDG_DATA_HOME", root.join("data"))
        .var("XDG_CACHE_HOME", root.join("cache"))
        .build()
        .expect("HOME is set")
}

/// The committed file that the schema named `name` embeds, read from the repository.
fn committed(name: &str) -> String {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let path: PathBuf = match name {
        "config" => crates.join("pandra-config/schemas/config-toml/v0.json"),
        "agent-definition" => crates.join("pandra-project/schemas/pandra-toml/v0.json"),
        "guild" => crates.join("pandra-project/schemas/pandra-guild-toml/v0.json"),
        "quest" => crates.join("pandra-project/schemas/quest-toml/v0.json"),
        "agent-package" => crates.join("pandra-package/schema/0.1.0/agent.schema.json"),
        document => crates.join(format!(
            "pandra-protocol/schemas/1.0/{document}.schema.json"
        )),
    };
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[test]
fn list_names_the_five_files_first() {
    let document = schema_list();
    let names: Vec<&str> = document
        .schemas
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        names[..7],
        [
            "config",
            "agent-definition",
            "guild",
            "quest",
            "agent-package",
            "version",
            "error"
        ]
    );
    let files: Vec<(&str, SchemaKind, Option<&str>)> = document.schemas[..5]
        .iter()
        .map(|entry| (entry.name.as_str(), entry.kind, entry.url.as_deref()))
        .collect();
    assert_eq!(
        files,
        [
            (
                "config",
                SchemaKind::File,
                Some("https://pandra.io/schemas/config/v0.schema.json")
            ),
            (
                "agent-definition",
                SchemaKind::File,
                Some("https://pandra.io/schemas/agent-definition/v0.schema.json")
            ),
            (
                "guild",
                SchemaKind::File,
                Some("https://pandra.io/schemas/guild/v0.schema.json")
            ),
            (
                "quest",
                SchemaKind::File,
                Some("https://pandra.io/schemas/quest/v0.schema.json")
            ),
            (
                "agent-package",
                SchemaKind::File,
                Some("https://pandra.io/schemas/agent-package/0.1.0.schema.json")
            ),
        ]
    );
    for entry in &document.schemas[5..] {
        assert_eq!(
            (entry.kind, entry.url.as_deref()),
            (SchemaKind::Cli, None),
            "{}",
            entry.name
        );
    }
}

#[test]
fn unknown_name_is_schema_not_found() {
    let error = schema_json("nope").expect_err("no schema is named nope");
    assert_eq!(error.code(), ErrorCode::SchemaNotFound);
    assert_eq!(
        error.to_error_object().details,
        Some(json!({"name": "nope"}))
    );
}

#[test]
fn write_creates_every_file_under_current_dir() {
    let temp = TempDir::new();
    let cx = context(&temp, temp.path());
    schema_write(&cx, Path::new("out")).expect("write the schemas");
    let written = temp.path().join("out");
    let mut files: Vec<String> = fs::read_dir(&written)
        .expect("read the directory")
        .map(|entry| {
            entry
                .expect("read an entry")
                .file_name()
                .into_string()
                .expect("UTF-8 names")
        })
        .collect();
    files.sort();
    let names: Vec<String> = schema_list()
        .schemas
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    let mut expected: Vec<String> = names
        .iter()
        .map(|name| format!("{name}.schema.json"))
        .collect();
    expected.sort();
    assert_eq!(files, expected);
    for name in &names {
        let bytes = fs::read_to_string(written.join(format!("{name}.schema.json")))
            .expect("read a written schema");
        assert_eq!(bytes, committed(name), "{name}");
    }
}
