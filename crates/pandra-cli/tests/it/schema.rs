//! Black-box tests of `pandra schema`: what it prints on which stream, and its exit codes.

use std::fs;

use crate::common;

use common::{Sandbox, assert_valid, json, text};

/// What a row's stdout must be.
enum Stdout {
    /// Exactly this file's bytes.
    Bytes(&'static str),
    /// One JSON document that this published schema accepts.
    Validates(&'static str),
}

#[test]
fn schema_command_line() {
    let config = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../pandra-config/schemas/config-toml/v0.json"
    );
    let rows: [(&str, &[&str], Stdout); 4] = [
        ("print", &["schema", "config"], Stdout::Bytes(config)),
        (
            "print-json",
            &["schema", "config", "--json"],
            Stdout::Bytes(config),
        ),
        (
            "list-json",
            &["schema", "--json"],
            Stdout::Validates("schema-list.schema.json"),
        ),
        (
            "write-json",
            &["schema", "--dir", "out", "--json"],
            Stdout::Validates("schema-list.schema.json"),
        ),
    ];
    for (row, args, stdout) in rows {
        let sandbox = Sandbox::new();
        let dir = sandbox.project("project");
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(out.status.code(), Some(0), "{row}: {}", text(&out.stderr));
        assert_eq!(text(&out.stderr), "", "{row}");
        match stdout {
            Stdout::Bytes(path) => {
                let expected = fs::read(path).expect("read the committed schema");
                assert_eq!(text(&out.stdout), text(&expected), "{row}");
            }
            Stdout::Validates(name) => {
                let document = json(&out);
                assert_valid(name, &document);
            }
        }
    }

    let sandbox = Sandbox::new();
    let dir = sandbox.project("project");
    let listed = json(&sandbox.pandra(&dir, ["schema", "--json"], &[]))["schemas"]
        .as_array()
        .expect("schemas")
        .len();
    let out = sandbox.pandra(&dir, ["schema", "--dir", "out"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Wrote {listed} schemas\n  Directory:  out\n")
    );
}
