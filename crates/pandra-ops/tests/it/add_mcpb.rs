//! `pandra add --mcp FILE.mcpb`: an MCP Bundle file converted into a bundled server.

use crate::common;

mod refusals;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, OpError, add};
use pandra_protocol::{AddDocument, ComponentKind, ErrorCode, FilesChanged, IssueCode};
use pandra_test_support::{GitFixture, TarEntry, zip_file};
use serde_json::{Value, json};

/// An entry of a test's `.mcpb` file.
type Entry = TarEntry<'static>;

/// A regular file of a bundle.
fn file(path: &'static str, contents: &'static str) -> Entry {
    TarEntry::File {
        path,
        mode: 0o644,
        bytes: contents.as_bytes(),
    }
}

/// The bundle's `manifest.json`.
fn manifest(value: &Value) -> Entry {
    let bytes: &'static [u8] = Box::leak(value.to_string().into_bytes().into_boxed_slice());
    TarEntry::File {
        path: "manifest.json",
        mode: 0o644,
        bytes,
    }
}

/// Writes the zip archive of `entries` to `path`.
fn write_mcpb(path: &Path, entries: &[Entry]) {
    fs::write(path, zip_file(entries)).expect("write the bundle");
}

/// `pandra add --mcp FILE` in the fixture's project.
async fn convert(fixture: &Fixture, file: &str) -> Result<AddDocument, OpError> {
    let request = AddRequest {
        source: AddSource::McpBundle {
            path: PathBuf::from(file),
            name: None,
        },
        kind: ComponentKind::McpServer,
        skills: Vec::new(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    };
    add(&fixture.context(NetworkMode::Offline), request).await
}

/// The fields that the one `mcpb_field_dropped` warning lists, in order; none without it.
fn dropped(document: &AddDocument) -> Vec<String> {
    let warnings: Vec<&Value> = document
        .warnings
        .iter()
        .filter(|issue| issue.code == IssueCode::McpbFieldDropped)
        .map(|issue| &issue.details.as_ref().expect("details")["fields"])
        .collect();
    assert!(warnings.len() <= 1, "one warning, not {warnings:?}");
    warnings.first().map_or_else(Vec::new, |fields| {
        serde_json::from_value((*fields).clone()).expect("a list of fields")
    })
}

/// The fields `dropped` gives for `names`.
fn fields(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The permission bits of the file at `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// The descriptive fields MCPB requires, which every test's manifest has.
fn described(mut manifest: Value) -> Value {
    manifest["version"] = json!("1.2.0");
    manifest["description"] = json!("Notes");
    manifest["author"] = json!({"name": "Acme"});
    manifest
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn converts_a_bundle() {
    let node = |version: Value| {
        let mut manifest = described(json!({
            "name": "notes",
            "server": {
                "type": "node",
                "entry_point": "index.js",
                "mcp_config": {"command": "node", "args": ["index.js"]},
            },
        }));
        for (key, value) in version.as_object().expect("an object") {
            manifest[key] = value.clone();
        }
        manifest
    };
    let full = described(json!({
        "manifest_version": "0.3",
        "name": "notes",
        "display_name": "Notes",
        "icon": "icon.png",
        "server": {
            "type": "node",
            "entry_point": "server/index.js",
            "mcp_config": {
                "command": "node",
                "args": ["${__dirname}/server/index.js", "--root", "${__dirname}", "--dir=${user_config.zone}", "{x}"],
                "env": {"NOTES_TOKEN": "${user_config.token}"},
            },
        },
        "user_config": {
            "token": {"type": "string", "title": "Token", "description": "Notes API token", "required": true, "sensitive": true, "default": ""},
            "zone": {"type": "directory", "title": "Zone", "description": "Where zones are", "default": "${HOME}/zones"},
        },
    }));
    let full_table = r#"
[mcp-servers.notes]
runtime = "node"
path = "servers/notes"
entry = "server/index.js"
args = ["--root", "${SERVER_ROOT}", "--dir={zone}", "{{x}}"]
env = { NOTES_TOKEN = "{token}" }

[mcp-servers.notes.inputs.token]
description = "Notes API token"
required = true
secret = true

[mcp-servers.notes.inputs.zone]
description = "Where zones are"
format = "filepath"
"#;
    let short_table = "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"servers/notes\"\nentry = \"index.js\"\n";
    // (case, manifest, files beside it, the table, the dropped fields)
    let cases = [
        (
            "a 0.3 bundle",
            full,
            vec![
                file("server/index.js", "server\n"),
                TarEntry::File {
                    path: "bin/helper.sh",
                    mode: 0o755,
                    bytes: b"#!/bin/sh\n",
                },
                file("icon.png", "png"),
            ],
            full_table,
            fields(&[
                "display_name",
                "description",
                "version",
                "author",
                "icon",
                "user_config.token.title",
                "user_config.zone.title",
                "user_config.zone.default",
            ]),
        ),
        (
            "a 0.1 bundle by its dxt_version",
            node(json!({"dxt_version": "0.1"})),
            vec![file("index.js", "server\n")],
            short_table,
            fields(&["description", "version", "author"]),
        ),
        (
            "a 0.4 bundle with $schema and dxt_version",
            node(
                json!({"manifest_version": "0.4", "dxt_version": "0.4", "$schema": "https://example.com/schema.json"}),
            ),
            vec![file("index.js", "server\n")],
            short_table,
            fields(&["description", "version", "author", "$schema", "dxt_version"]),
        ),
        (
            "a scoped name",
            node(json!({"manifest_version": "0.4", "name": "acme/notes"})),
            vec![file("index.js", "server\n")],
            short_table,
            fields(&["description", "version", "author"]),
        ),
    ];
    for (case, value, files, table, warnings) in cases {
        let fixture = Fixture::new();
        fixture.define("");
        let mut entries = vec![manifest(&value)];
        entries.extend(files);
        write_mcpb(&fixture.project().join("notes.mcpb"), &entries);

        let document = convert(&fixture, "notes.mcpb").await.expect(case);

        assert_eq!(
            fs::read_to_string(fixture.project().join("pandra.toml")).expect("read"),
            format!("name = \"agent\"\n{table}"),
            "{case}"
        );
        assert_eq!(dropped(&document), warnings, "{case}");
        let server = fixture.project().join("servers/notes");
        assert!(!server.join("manifest.json").exists(), "{case}");
        assert_eq!(document.added.len(), 1, "{case}");
        if case == "a 0.3 bundle" {
            assert_eq!(mode(&server.join("bin/helper.sh")), 0o755);
            assert_eq!(mode(&server.join("server/index.js")), 0o644);
            assert_eq!(
                document.mcp.expect("mcp").files,
                Some(FilesChanged {
                    added: ["bin/helper.sh", "icon.png", "server/index.js"]
                        .map(str::to_owned)
                        .to_vec(),
                    changed: Vec::new(),
                    removed: Vec::new(),
                })
            );
        }
    }
}

#[tokio::test]
async fn converts_a_binary_bundle() {
    let fixture = Fixture::new();
    fixture.define("");
    let value = described(json!({
        "manifest_version": "0.4",
        "name": "notes",
        "server": {
            "type": "binary",
            "entry_point": "bin/notes",
            "mcp_config": {
                "command": "${__dirname}${/}bin${pathSeparator}notes",
                "args": ["--root", "${__dirname}"],
                "platform_overrides": {"win32": {"command": "${__dirname}/bin/notes.exe"}},
            },
        },
    }));
    write_mcpb(
        &fixture.project().join("notes.mcpb"),
        &[manifest(&value), file("bin/notes", "#!/bin/sh\n")],
    );

    let document = convert(&fixture, "notes.mcpb").await.expect("converted");

    assert_eq!(
        mode(&fixture.project().join("servers/notes/bin/notes")),
        0o755
    );
    assert_eq!(
        fs::read_to_string(fixture.project().join("pandra.toml")).expect("read"),
        "name = \"agent\"\n\n[mcp-servers.notes]\nruntime = \"binary\"\npath = \"servers/notes\"\nentry = \"bin/notes\"\nargs = [\"--root\", \"${SERVER_ROOT}\"]\n"
    );
    assert_eq!(
        dropped(&document),
        fields(&[
            "description",
            "version",
            "author",
            "server.mcp_config.platform_overrides.win32"
        ])
    );
}

#[tokio::test]
async fn renames_inputs_to_input_names() {
    let fixture = Fixture::new();
    fixture.define("");
    let input = || json!({"type": "string", "title": "T", "description": "d"});
    let value = described(json!({
        "manifest_version": "0.4",
        "name": "notes",
        "server": {
            "type": "node",
            "entry_point": "index.js",
            "mcp_config": {
                "command": "node",
                "args": ["${__dirname}/index.js", "--config=${user_config.configPath}"],
                "env": {
                    "HTTP": "${user_config.HTTPServer}",
                    "KEY": "${user_config.api-key.name}",
                    "TOKEN": "${user_config.GITLAB_TOKEN}",
                    "URL": "${user_config.GITLAB_API_URL}/v4",
                    "V2": "${user_config.v2Token}",
                    "XY": "${user_config.x--y}",
                    "ZONE": "${user_config.zone}",
                },
            },
        },
        "user_config": {
            "GITLAB_API_URL": input(),
            "GITLAB_TOKEN": {"type": "string", "title": "T", "description": "d", "sensitive": true, "default": ""},
            "HTTPServer": input(),
            "api-key.name": input(),
            "configPath": input(),
            "v2Token": input(),
            "x--y": input(),
            "zone": input(),
        },
    }));
    write_mcpb(
        &fixture.project().join("notes.mcpb"),
        &[manifest(&value), file("index.js", "server\n")],
    );

    let document = convert(&fixture, "notes.mcpb").await.expect("converted");

    let renamed: Vec<(String, String)> = document
        .mcp
        .expect("mcp")
        .renamed_inputs
        .expect("renamed inputs")
        .into_iter()
        .map(|input| (input.from, input.to))
        .collect();
    let want = [
        ("GITLAB_API_URL", "gitlab_api_url"),
        ("GITLAB_TOKEN", "gitlab_token"),
        ("HTTPServer", "httpserver"),
        ("api-key.name", "api_key_name"),
        ("configPath", "config_path"),
        ("v2Token", "v2_token"),
        ("x--y", "x_y"),
    ]
    .map(|(from, to)| (from.to_owned(), to.to_owned()));
    assert_eq!(renamed, want);
    let inputs = [
        ("api_key_name", ""),
        ("config_path", ""),
        ("gitlab_api_url", ""),
        ("gitlab_token", "secret = true\n"),
        ("httpserver", ""),
        ("v2_token", ""),
        ("x_y", ""),
        ("zone", ""),
    ]
    .map(|(name, more)| format!("\n[mcp-servers.notes.inputs.{name}]\ndescription = \"d\"\n{more}"))
    .concat();
    assert_eq!(
        fs::read_to_string(fixture.project().join("pandra.toml")).expect("read"),
        format!(
            "name = \"agent\"\n\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"servers/notes\"\nentry = \"index.js\"\nargs = [\"--config={{config_path}}\"]\nenv = {{ HTTP = \"{{httpserver}}\", KEY = \"{{api_key_name}}\", TOKEN = \"{{gitlab_token}}\", URL = \"{{gitlab_api_url}}/v4\", V2 = \"{{v2_token}}\", XY = \"{{x_y}}\", ZONE = \"{{zone}}\" }}\n{inputs}"
        )
    );
}

/// A `uv` bundle's manifest whose `mcp_config` runs `src/server.py` as `args` gives it.
fn uv_manifest(name: &str, args: &[&str]) -> Value {
    described(json!({
        "manifest_version": "0.4",
        "name": name,
        "server": {
            "type": "uv",
            "entry_point": "src/server.py",
            "mcp_config": {"command": "uv", "args": args},
        },
    }))
}

#[tokio::test]
async fn converts_a_uv_bundle_of_mcpb_s_shape() {
    let mcpb_shape = [
        "run",
        "--directory",
        "${__dirname}",
        "src/server.py",
        "--verbose",
    ];
    let pandra_shape = [
        "run",
        "--project",
        "${__dirname}",
        "--locked",
        "${__dirname}/src/server.py",
        "--verbose",
    ];
    // (case, the command line, whether the bundle has uv.lock, whether the project ignores dist/)
    let cases = [
        (
            "MCPB's command line without uv.lock",
            &mcpb_shape[..],
            false,
            false,
        ),
        (
            "Pandra's command line with uv.lock",
            &pandra_shape[..],
            true,
            false,
        ),
        (
            "into a project that ignores dist/",
            &mcpb_shape[..],
            true,
            true,
        ),
    ];
    for (case, args, locked, ignores_dist) in cases {
        let fixture = Fixture::new();
        fixture.define("");
        if ignores_dist {
            GitFixture::init(&fixture.project());
            fs::write(fixture.project().join(".gitignore"), "dist/\n").expect("write .gitignore");
        }
        let mut entries = vec![
            manifest(&uv_manifest("notes", args)),
            file("pyproject.toml", "[project]\nname = \"notes\"\n"),
            file("src/server.py", "print('notes')\n"),
        ];
        if locked {
            entries.push(file("uv.lock", "version = 1\n"));
        }
        write_mcpb(&fixture.project().join("notes.mcpb"), &entries);

        let document = convert(&fixture, "notes.mcpb").await.expect(case);

        assert_eq!(
            fs::read_to_string(fixture.project().join("pandra.toml")).expect("read"),
            "name = \"agent\"\n\n[mcp-servers.notes]\nruntime = \"uv\"\npath = \"servers/notes\"\nentry = \"src/server.py\"\nargs = [\"--verbose\"]\n",
            "{case}"
        );
        let missing: Vec<Value> = document
            .warnings
            .iter()
            .filter(|issue| issue.code == IssueCode::McpbUvLockMissing)
            .map(|issue| issue.details.clone().expect("details")["path"].clone())
            .collect();
        let expected = if locked {
            vec![]
        } else {
            vec![json!("servers/notes")]
        };
        assert_eq!(missing, expected, "{case}");
        assert_eq!(
            fixture.project().join("servers/notes/uv.lock").exists(),
            locked,
            "{case}"
        );
    }
}

/// A `node` bundle whose files are `files`, beside its entry point `index.js`.
fn node_bundle(path: &Path, files: &[(&'static str, &'static str)]) {
    let value = described(json!({
        "manifest_version": "0.4",
        "name": "notes",
        "server": {
            "type": "node",
            "entry_point": "index.js",
            "mcp_config": {"command": "node", "args": ["${__dirname}/index.js"]},
        },
    }));
    let mut entries = vec![manifest(&value)];
    entries.extend(files.iter().map(|(name, contents)| file(name, contents)));
    write_mcpb(path, &entries);
}

#[tokio::test]
async fn updating_lists_the_changed_files() {
    // (case, the table before, the server's directory)
    let cases = [
        ("a table the conversion wrote", "", "servers/notes"),
        (
            "a table at tools/notes",
            "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"tools/notes\"\nentry = \"index.js\"\nrequired = true\n",
            "tools/notes",
        ),
    ];
    for (case, table, dir) in cases {
        let fixture = Fixture::new();
        fixture.define(table);
        let project = fixture.project();
        let first = [("index.js", "v1\n"), ("a.js", "a\n"), ("b.js", "b\n")];
        if table.is_empty() {
            node_bundle(&project.join("first.mcpb"), &first);
            convert(&fixture, "first.mcpb").await.expect(case);
        } else {
            for (name, contents) in first {
                let path = project.join(dir).join(name);
                fs::create_dir_all(path.parent().expect("a parent")).expect("create");
                fs::write(path, contents).expect("write");
            }
        }
        let before = fs::read_to_string(project.join("pandra.toml")).expect("read");
        node_bundle(
            &project.join("second.mcpb"),
            &[("index.js", "v2\n"), ("b.js", "b\n"), ("c.js", "c\n")],
        );

        let document = convert(&fixture, "second.mcpb").await.expect(case);

        assert_eq!(
            document.mcp.expect("mcp").files,
            Some(FilesChanged {
                added: vec!["c.js".to_owned()],
                changed: vec!["index.js".to_owned()],
                removed: vec!["a.js".to_owned()],
            }),
            "{case}"
        );
        assert_eq!(document.updated.len(), 1, "{case}");
        assert!(!project.join(dir).join("a.js").exists(), "{case}");
        assert_eq!(
            fs::read_to_string(project.join(dir).join("index.js")).expect("read"),
            "v2\n",
            "{case}"
        );
        assert_eq!(
            fs::read_to_string(project.join("pandra.toml")).expect("read"),
            before,
            "{case}: the table was already as the bundle gives it"
        );
        if dir == "tools/notes" {
            assert!(!project.join("servers").exists(), "{case}");
        }
    }
}

/// A valid `node` bundle's `manifest.json` of exactly `size` bytes, padded in its
/// `long_description`.
fn manifest_of_size(size: usize) -> Entry {
    let mut value = node_with(&json!({"long_description": ""}));
    let pad = size - value.to_string().len();
    value["long_description"] = json!("x".repeat(pad));
    let entry = manifest(&value);
    let TarEntry::File { bytes, .. } = &entry else {
        unreachable!("a manifest is a file");
    };
    assert_eq!(bytes.len(), size, "the manifest's size");
    entry
}

/// A `node` bundle's manifest with `server` and `user_config` changed as `change` gives them.
fn node_with(change: &Value) -> Value {
    let mut value = described(json!({
        "manifest_version": "0.4",
        "name": "notes",
        "server": {
            "type": "node",
            "entry_point": "index.js",
            "mcp_config": {"command": "node", "args": ["${__dirname}/index.js"]},
        },
    }));
    for (key, value_of) in change.as_object().expect("an object") {
        match key.as_str() {
            "type" => value["server"]["type"] = value_of.clone(),
            "args" => value["server"]["mcp_config"]["args"] = value_of.clone(),
            "env" => value["server"]["mcp_config"]["env"] = value_of.clone(),
            "platform_overrides" => {
                value["server"]["mcp_config"]["platform_overrides"] = value_of.clone();
            }
            other => value[other] = value_of.clone(),
        }
    }
    value
}

#[tokio::test]
async fn converts_a_manifest_of_exactly_4_mib() {
    let fixture = Fixture::new();
    fixture.define("");
    write_mcpb(
        &fixture.project().join("notes.mcpb"),
        &[manifest_of_size(4 * 1024 * 1024), file("index.js", "x\n")],
    );

    let document = convert(&fixture, "notes.mcpb").await.expect("converted");

    assert_eq!(document.added.len(), 1);
}

#[tokio::test]
async fn writes_where_the_table_s_path_leads() {
    // (case, the table's path, where index.js is written)
    let cases = [
        (
            "a path through a directory and back",
            "tools/scratch/../notes",
            "tools/notes/index.js",
        ),
        ("a path ending in `..`", "tools/notes/..", "tools/index.js"),
    ];
    for (case, path, written) in cases {
        let fixture = Fixture::new();
        fixture.define(&format!(
            "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"{path}\"\nentry = \"index.js\"\n"
        ));
        node_bundle(
            &fixture.project().join("notes.mcpb"),
            &[("index.js", "x\n")],
        );

        convert(&fixture, "notes.mcpb").await.expect(case);

        assert_eq!(
            fs::read_to_string(fixture.project().join(written)).expect(case),
            "x\n",
            "{case}"
        );
        assert!(
            !fixture.project().join("tools/scratch").exists(),
            "{case}: the directory the path leaves was made"
        );
    }
}

#[tokio::test]
async fn a_nested_repository_s_rules_apply_below_it() {
    let fixture = Fixture::new();
    // The outer repository ignores `*.log`; the one at `tools`, which `pandra build` asks about
    // `tools/notes`, does not.
    GitFixture::init(&fixture.project());
    fs::write(fixture.project().join(".gitignore"), "*.log\n").expect("write .gitignore");
    GitFixture::init(&fixture.project().join("tools"));
    fixture.define(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"tools/notes\"\nentry = \"index.js\"\n",
    );
    node_bundle(
        &fixture.project().join("notes.mcpb"),
        &[("index.js", "x\n"), ("debug.log", "kept\n")],
    );

    convert(&fixture, "notes.mcpb").await.expect("converted");

    assert_eq!(
        fs::read_to_string(fixture.project().join("tools/notes/debug.log")).expect("read"),
        "kept\n"
    );
}

#[tokio::test]
async fn writes_a_tree_deeper_than_the_directories_kept_open() {
    let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    // In the tree's order: 21 directories deep, then a branch 19 deep, past the 16 levels below
    // which the writer keeps a directory open, then back up near the top.
    let files = [
        (leak(format!("a/{}x", "d/".repeat(20))), "deep\n"),
        (leak(format!("a/{}e/y", "d/".repeat(18))), "branch\n"),
        ("a/z", "near the top\n"),
        ("b/v", "beside\n"),
    ];
    let fixture = Fixture::new();
    fixture.define("");
    let mut entries = vec![manifest(&node_with(&json!({}))), file("index.js", "x\n")];
    entries.extend(files.iter().map(|(path, contents)| file(path, contents)));
    write_mcpb(&fixture.project().join("notes.mcpb"), &entries);

    convert(&fixture, "notes.mcpb").await.expect("converted");

    for (path, contents) in files {
        let written = fixture.project().join("servers/notes").join(path);
        assert_eq!(
            fs::read_to_string(&written).ok().as_deref(),
            Some(contents),
            "{path}"
        );
    }
}
