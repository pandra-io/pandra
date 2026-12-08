//! The MCPB manifest of a bundled server: its reader, its writer, and the rules of specification
//! section 4.5.

use std::collections::BTreeMap;

use pandra_package::bundle::{BundleError, BundleSpec, EntryProblem, Runtime, parse, write};
use pandra_package::{
    FileMode, InputDecl, InputFormat, MAX_JSON_BYTES, PackagePath, PathProblem, ServerName, Tree,
    to_canonical_vec,
};
use proptest::prelude::*;
use serde_json::{Value, json};

/// The canonical bytes of a manifest with Pandra's descriptive values and `server`, with
/// `user_config` when it is not `null`.
fn manifest(server: &Value, user_config: &Value) -> Vec<u8> {
    let mut value = json!({
        "author": {"name": "unknown"},
        "description": "MCP server bundled in an agent package",
        "manifest_version": "0.4",
        "name": "notes",
        "server": server,
        "version": "0.0.0",
    });
    if !user_config.is_null() {
        value["user_config"] = user_config.clone();
    }
    to_canonical_vec(&value).expect("the manifest serializes")
}

/// A `node` server at `index.js` with `args` after its command line and `env`.
fn node(args: &[&str], env: &Value) -> Value {
    let mut all = vec!["${__dirname}/index.js"];
    all.extend_from_slice(args);
    let mut config = json!({"command": "node", "args": all});
    if !env.is_null() {
        config["env"] = env.clone();
    }
    json!({"type": "node", "entry_point": "index.js", "mcp_config": config})
}

/// A tree of `files`, each a path, its mode, and nothing else, and of `dirs`.
fn files(files: &[(&str, FileMode)], dirs: &[&str]) -> Tree {
    let mut tree = Tree::new();
    for (path, mode) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            b"x".to_vec(),
            *mode,
        )
        .expect("insert");
    }
    for dir in dirs {
        tree.insert_dir(PackagePath::try_new(dir).expect("path"))
            .expect("insert");
    }
    tree
}

/// The input `{"type": "string", ...}` with a title and description.
fn input(extra: &Value) -> Value {
    let mut value = json!({"type": "string", "title": "Token", "description": "The token"});
    for (key, field) in extra.as_object().expect("an object") {
        value[key] = field.clone();
    }
    value
}

#[test]
fn reads_the_command_line_of_each_runtime() {
    let rows: [(&str, Value, Runtime); 3] = [
        (
            "node",
            json!({"type": "node", "entry_point": "dist/index.js", "mcp_config": {
                "command": "node",
                "args": ["${__dirname}/dist/index.js", "--root", "${WORKSPACE}"],
            }}),
            Runtime::Node,
        ),
        (
            "uv",
            json!({"type": "uv", "entry_point": "dist/index.js", "mcp_config": {
                "command": "uv",
                "args": ["run", "--project", "${__dirname}", "--locked", "${__dirname}/dist/index.js", "--root", "${WORKSPACE}"],
            }}),
            Runtime::Uv,
        ),
        (
            "binary",
            json!({"type": "binary", "entry_point": "dist/index.js", "mcp_config": {
                "command": "${__dirname}/dist/index.js",
                "args": ["--root", "${WORKSPACE}"],
            }}),
            Runtime::Binary,
        ),
    ];
    for (label, server, runtime) in rows {
        let read = parse(&manifest(&server, &Value::Null))
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(read.runtime(), runtime, "{label}");
        assert_eq!(read.entry().as_str(), "dist/index.js", "{label}");
        assert_eq!(read.arguments(), ["--root", "${WORKSPACE}"], "{label}");
    }
}

#[test]
fn descriptive_fields_take_no_part() {
    let server = node(&[], &json!({"TOKEN": "${user_config.token}"}));
    let first = manifest(&server, &json!({"token": input(&json!({}))}));
    let second = to_canonical_vec(&json!({
        "author": {"name": "Acme"},
        "description": "Notes for teams",
        "manifest_version": "0.4",
        "name": "acme-notes",
        "server": server,
        "user_config": {"token": input(&json!({"title": "Notes token"}))},
        "version": "2.1.0",
    }))
    .expect("the manifest serializes");
    let first = parse(&first).expect("the first manifest");
    assert_eq!(first, parse(&second).expect("the second manifest"));
    assert_eq!(
        first.inputs()["token"].description.as_deref(),
        Some("The token")
    );
}

#[test]
fn writes_the_spec_example() {
    let name: ServerName = "notes".parse().expect("name");
    let entry = PackagePath::try_new("dist/index.js").expect("entry");
    let inputs = BTreeMap::from([(
        "token".to_owned(),
        InputDecl {
            description: Some("Notes API token".to_owned()),
            is_required: true,
            is_secret: true,
            ..InputDecl::default()
        },
    )]);
    let spec = BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &["--root".to_owned(), "${WORKSPACE}".to_owned()],
        env: &[("NOTES_TOKEN".to_owned(), "{token}".to_owned())],
        inputs: &inputs,
    };
    let written = String::from_utf8(write(&spec).expect("written")).expect("UTF-8");
    assert_eq!(
        written,
        r#"{"author":{"name":"unknown"},"description":"MCP server bundled in an agent package","manifest_version":"0.4","name":"notes","server":{"entry_point":"dist/index.js","mcp_config":{"args":["${__dirname}/dist/index.js","--root","${WORKSPACE}"],"command":"node","env":{"NOTES_TOKEN":"${user_config.token}"}},"type":"node"},"user_config":{"token":{"description":"Notes API token","required":true,"sensitive":true,"title":"token","type":"string"}},"version":"0.0.0"}"#
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn refuses_each_broken_rule() {
    // Rules whose full error payload and input position are guarded by
    // `tests/vectors/invalid/bundle-*` are not repeated here.
    let index = || files(&[("index.js", FileMode::Regular)], &[]);
    let token = || json!({"token": input(&json!({}))});
    // 4 MiB, the bound itself: the size passes, and the padding fails the canonical form.
    let mut at_the_bound = manifest(&node(&[], &Value::Null), &Value::Null);
    at_the_bound.resize(4_194_304, b' ');
    let with = |field: &str, value: Value| {
        let mut base: Value =
            serde_json::from_slice(&manifest(&node(&[], &Value::Null), &Value::Null))
                .expect("JSON");
        base[field] = value;
        to_canonical_vec(&base).expect("serializes")
    };
    let uv_missing_entry = json!({"type": "uv", "entry_point": "gone.py", "mcp_config": {
        "command": "uv",
        "args": ["run", "--project", "${__dirname}", "--locked", "${__dirname}/gone.py"],
    }});
    let rows: Vec<(&str, Vec<u8>, Tree, BundleError)> = vec![
        (
            "too large",
            vec![b' '; MAX_JSON_BYTES + 1],
            index(),
            BundleError::TooLarge {
                len: MAX_JSON_BYTES + 1,
                max: MAX_JSON_BYTES,
            },
        ),
        (
            "exactly 4 MiB",
            at_the_bound,
            index(),
            BundleError::NotCanonical,
        ),
        (
            "another version",
            with("manifest_version", json!("0.3")),
            index(),
            BundleError::Version {
                value: Some("0.3".to_owned()),
            },
        ),
        (
            "an entry outside the directory",
            manifest(
                &json!({"type": "node", "entry_point": "../index.js", "mcp_config": {
                    "command": "node", "args": ["${__dirname}/../index.js"],
                }}),
                &Value::Null,
            ),
            index(),
            BundleError::Entry {
                path: "../index.js".to_owned(),
                problem: EntryProblem::Path(PathProblem::DotSegment),
            },
        ),
        (
            "the manifest as the entry",
            manifest(
                &json!({"type": "node", "entry_point": "manifest.json", "mcp_config": {
                    "command": "node", "args": ["${__dirname}/manifest.json"],
                }}),
                &Value::Null,
            ),
            index(),
            BundleError::Entry {
                path: "manifest.json".to_owned(),
                problem: EntryProblem::Manifest,
            },
        ),
        (
            "a variable in the entry",
            manifest(
                &json!({"type": "node", "entry_point": "bin/${HOME}.js", "mcp_config": {
                    "command": "node", "args": ["${__dirname}/bin/${HOME}.js"],
                }}),
                &Value::Null,
            ),
            index(),
            BundleError::Entry {
                path: "bin/${HOME}.js".to_owned(),
                problem: EntryProblem::Variable,
            },
        ),
        (
            "a missing entry",
            manifest(&node(&[], &Value::Null), &Value::Null),
            files(&[("main.js", FileMode::Regular)], &[]),
            BundleError::Entry {
                path: "index.js".to_owned(),
                problem: EntryProblem::Missing,
            },
        ),
        (
            "a directory as the entry",
            manifest(&node(&[], &Value::Null), &Value::Null),
            files(&[], &["index.js"]),
            BundleError::Entry {
                path: "index.js".to_owned(),
                problem: EntryProblem::NotRegularFile,
            },
        ),
        (
            "a binary that is not executable",
            manifest(
                &json!({"type": "binary", "entry_point": "index.js", "mcp_config": {
                    "command": "${__dirname}/index.js",
                }}),
                &Value::Null,
            ),
            index(),
            BundleError::Entry {
                path: "index.js".to_owned(),
                problem: EntryProblem::NotExecutable,
            },
        ),
        (
            "a uv server without uv.lock nor its entry",
            manifest(&uv_missing_entry, &Value::Null),
            files(&[("pyproject.toml", FileMode::Regular)], &[]),
            BundleError::Entry {
                path: "gone.py".to_owned(),
                problem: EntryProblem::Missing,
            },
        ),
        (
            "another variable",
            manifest(&node(&["${HOME}/x"], &Value::Null), &Value::Null),
            index(),
            BundleError::Variable {
                value: "${HOME}/x".to_owned(),
            },
        ),
        (
            "an unclosed variable",
            manifest(&node(&["${__dirname"], &Value::Null), &Value::Null),
            index(),
            BundleError::Variable {
                value: "${__dirname".to_owned(),
            },
        ),
        (
            "a dollar before an input",
            manifest(&node(&["$${user_config.token}"], &Value::Null), &token()),
            index(),
            BundleError::DollarBeforeInput {
                value: "$${user_config.token}".to_owned(),
            },
        ),
        (
            "a sensitive argument",
            manifest(
                &node(&["--token=${user_config.token}"], &Value::Null),
                &json!({"token": input(&json!({"sensitive": true}))}),
            ),
            index(),
            BundleError::SecretInArgument {
                key: "token".to_owned(),
            },
        ),
    ];
    for (label, bytes, tree, want) in rows {
        let got = parse(&bytes).and_then(|read| read.check_files(&tree));
        assert_eq!(got, Err(want), "{label}");
    }
}

#[test]
fn refuses_what_is_not_a_manifest() {
    // Invalid JSON is guarded by `bundle-manifest-not-json`.
    assert!(matches!(
        parse(br#"{"manifest_version":"0.4"}"#),
        Err(BundleError::NotJson { .. })
    ));
}

#[test]
fn refuses_the_runtime_s_env_names() {
    let rows = [
        (Runtime::Node, "NODE_OPTIONS", true),
        (Runtime::Node, "NODE_ENV", false),
        (Runtime::Node, "NPM_CONFIG_REGISTRY", true),
        (Runtime::Uv, "NPM_CONFIG_REGISTRY", false),
        (Runtime::Uv, "CC", true),
        (Runtime::Uv, "UV_INDEX_URL", true),
        (Runtime::Binary, "PATH", true),
        (Runtime::Binary, "NODE_OPTIONS", false),
    ];
    for (runtime, name, refused) in rows {
        let name: &str = name;
        let entry = PackagePath::try_new("main").expect("entry");
        let server = ServerName::try_from("notes".to_owned()).expect("name");
        let spec = BundleSpec {
            name: &server,
            runtime,
            entry: &entry,
            arguments: &[],
            env: &[(name.to_owned(), "x".to_owned())],
            inputs: &BTreeMap::new(),
        };
        let got = parse(&write(&spec).expect("written"));
        let want_error = BundleError::EnvName {
            name: name.to_owned(),
        };
        assert_eq!(got.err(), refused.then_some(want_error), "{runtime} {name}");
    }
}

/// Pieces of a template in its written form: literal text, doubled braces, a lone `$`, and the
/// two variables. A `$` never comes right before a `{`, which would begin a variable.
fn template(placeholders: Vec<String>) -> impl Strategy<Value = String> {
    let mut pool: Vec<String> = [
        "a",
        " ",
        "\u{e9}",
        "{{",
        "}}",
        "{{x}}",
        "$",
        "${SERVER_ROOT}",
        "${WORKSPACE}",
        "--root=",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    pool.extend(placeholders.into_iter().map(|key| format!("{{{key}}}")));
    prop::collection::vec(prop::sample::select(pool), 0..6)
        .prop_filter("a `$` before a `{`", |pieces| {
            !pieces
                .windows(2)
                .any(|pair| pair[0] == "$" && pair[1].starts_with('{'))
        })
        .prop_map(|pieces| pieces.concat())
}

/// An input with a non-empty description, since the writer gives one that has none its name. A
/// secret one has no default.
fn input_decl() -> impl Strategy<Value = InputDecl> {
    (
        "[^\u{0}]{1,6}",
        any::<bool>(),
        any::<bool>(),
        prop::option::of(".{0,4}"),
        prop::sample::select(
            &[
                InputFormat::String,
                InputFormat::Number,
                InputFormat::Boolean,
                InputFormat::Filepath,
            ][..],
        ),
    )
        .prop_map(
            |(description, is_required, is_secret, default, format)| InputDecl {
                description: Some(description),
                is_required,
                is_secret,
                default: default.filter(|_| !is_secret),
                format,
                ..InputDecl::default()
            },
        )
}

/// A spec's runtime, arguments, environment, and inputs.
type SpecParts = (
    Runtime,
    Vec<String>,
    Vec<(String, String)>,
    BTreeMap<String, InputDecl>,
);

/// A spec's runtime, arguments, environment, and inputs, where the arguments use only the inputs
/// that are not secret and the environment uses every input.
fn spec_parts() -> impl Strategy<Value = SpecParts> {
    prop::collection::btree_map(
        prop::sample::select(&["token", "a", "b_2"][..]).prop_map(str::to_owned),
        input_decl(),
        0..3,
    )
    .prop_flat_map(|inputs| {
        let open: Vec<String> = inputs
            .iter()
            .filter(|(_, decl)| !decl.is_secret)
            .map(|(key, _)| key.clone())
            .collect();
        let keys: Vec<String> = inputs.keys().cloned().collect();
        let env_values = keys
            .iter()
            .map(|key| {
                let key = key.clone();
                // `=` keeps a `$` at the end of the text from beginning a variable.
                template(vec![key.clone()]).prop_map(move |text| format!("{text}={{{key}}}"))
            })
            .collect::<Vec<_>>();
        (
            prop::sample::select(&[Runtime::Node, Runtime::Uv, Runtime::Binary][..]),
            prop::collection::vec(template(open), 0..4),
            env_values,
            Just(inputs),
        )
    })
    .prop_map(|(runtime, arguments, env_values, inputs)| {
        let env = inputs
            .keys()
            .zip(env_values)
            .map(|(key, value)| (format!("IN_{}", key.to_ascii_uppercase()), value))
            .collect();
        (runtime, arguments, env, inputs)
    })
}

proptest! {
    #[test]
    fn a_written_manifest_reads_back((runtime, arguments, env, inputs) in spec_parts()) {
        let name = ServerName::try_from("notes".to_owned()).expect("name");
        let entry = PackagePath::try_new("bin/main").expect("entry");
        let spec = BundleSpec { name: &name, runtime, entry: &entry, arguments: &arguments, env: &env, inputs: &inputs };
        let read = parse(&write(&spec).expect("written")).expect("read");
        prop_assert_eq!(read.runtime(), runtime);
        prop_assert_eq!(read.entry(), &entry);
        prop_assert_eq!(read.arguments(), &arguments[..]);
        prop_assert_eq!(read.env(), &env[..]);
        prop_assert_eq!(read.inputs(), &inputs);
    }
}

#[test]
fn charges_at_least_what_it_keeps() {
    // Each lower bound is the bytes that `parse` left allocated for the row's manifest, measured
    // once with a counting global allocator outside the workspace, which forbids `unsafe`.
    let names: Vec<String> = (0..5_000).map(|n| format!("i{n:05}")).collect();
    let inputs: BTreeMap<String, InputDecl> = names
        .iter()
        .map(|name| {
            let decl = InputDecl {
                description: Some("d".into()),
                ..InputDecl::default()
            };
            (name.clone(), decl)
        })
        .collect();
    let used: Vec<String> = names.iter().map(|name| format!("{{{name}}}")).collect();
    let env: Vec<(String, String)> = (0..2_000)
        .map(|n| (format!("V{n:04}"), "x".to_owned()))
        .collect();
    let flags = vec!["-v".to_owned(); 2_000];
    let long_entry = format!("{}index.js", "d/".repeat(1_000));
    let server = ServerName::try_from("notes".to_owned()).expect("name");
    let no_inputs = BTreeMap::new();
    let written = |entry: &str, arguments, env, inputs| {
        let entry = PackagePath::try_new(entry).expect("entry");
        let spec = BundleSpec {
            name: &server,
            runtime: Runtime::Node,
            entry: &entry,
            arguments,
            env,
            inputs,
        };
        write(&spec).expect("written")
    };
    let rows = [
        (
            "arguments",
            written("index.js", &flags, &[], &no_inputs),
            53_160,
        ),
        (
            "inputs",
            written("index.js", &used, &[], &inputs),
            1_534_232,
        ),
        ("env", written("index.js", &[], &env, &no_inputs), 110_312),
        ("entry", written(&long_entry, &[], &[], &no_inputs), 2_008),
    ];
    for (what, bytes, kept) in rows {
        let read = parse(&bytes).expect("valid");
        assert!(
            read.kept_bytes() >= kept,
            "{what}: {} < {kept}",
            read.kept_bytes()
        );
    }
}
