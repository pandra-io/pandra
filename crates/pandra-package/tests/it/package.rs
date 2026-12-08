//! Package validation: the tree must match its manifest (specification sections 2, 3, and 4.2).

use std::collections::BTreeMap;

use pandra_package::bundle::{BundleSpec, Runtime};
use pandra_package::{
    Digest, FileMode, Limits, Manifest, MethodBody, Package, PackageError, PackagePath, ServerName,
    Tree, bundle, mcp_json, plugin_json, to_canonical_vec,
};
use serde_json::{Value, json};

const SCHEMA: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";

/// A manifest with the given extra fields.
fn manifest(extra: &Value) -> Vec<u8> {
    let mut value = json!({"$schema": SCHEMA, "name": "reviewer"});
    for (key, field) in extra.as_object().expect("extra is an object") {
        value[key] = field.clone();
    }
    to_canonical_vec(&value).expect("manifest serializes")
}

/// A tree of the given files, each with ordinary contents.
fn tree(files: &[(&str, &[u8])]) -> Tree {
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents.to_vec(),
            FileMode::Regular,
        )
        .expect("insert");
    }
    tree
}

fn with_dir(mut tree: Tree, path: &str) -> Tree {
    tree.insert_dir(PackagePath::try_new(path).expect("path"))
        .expect("insert");
    tree
}

const SKILL: &[u8] = b"---\nname: review\ndescription: Reviews code\nlicense: MIT\n---\nBody\n";

/// A package with one skill, `review`.
fn skill_package(skill_md: &[u8]) -> Tree {
    tree(&[
        ("agent.json", &manifest(&json!({"skills": ["review"]}))),
        ("skills/review/SKILL.md", skill_md),
    ])
}

fn stored_entry() -> Vec<u8> {
    to_canonical_vec(&json!({
        "name": "io.acme/server",
        "version": "1.2.3",
        "packages": [{
            "registryType": "npm",
            "identifier": "@acme/server",
            "version": "1.2.3",
            "transport": {"type": "stdio"}
        }]
    }))
    .expect("entry serializes")
}

/// A manifest with server `acme` that has no registry entry.
fn plain_manifest() -> Vec<u8> {
    manifest(&json!({"mcpServers": {"acme": server()}}))
}

/// A manifest with server `acme` that came from the registry entry `stored_entry`.
fn registry_manifest() -> Vec<u8> {
    let mut server = server();
    server["registry"] = json!({
        "digest": Digest::sha256(&stored_entry()).to_string(),
        "name": "io.acme/server",
        "url": "https://registry.example",
        "version": "1.2.3"
    });
    manifest(&json!({"mcpServers": {"acme": server}}))
}

fn server() -> Value {
    json!({
        "default": "npm:@acme/server",
        "methods": [{
            "id": "npm:@acme/server",
            "package": {
                "registryType": "npm",
                "identifier": "@acme/server",
                "version": "1.2.3",
                "transport": {"type": "stdio"}
            }
        }]
    })
}

#[test]
fn accepts_an_empty_skills_directory() {
    let tree = with_dir(tree(&[("agent.json", &manifest(&json!({})))]), "skills");
    Package::from_tree(tree).expect("an empty skills/ is valid");
}

/// A check that an error is the variant a case expects.
type Expect = fn(&PackageError) -> bool;

/// Asserts that every tree is rejected with the error its case expects.
fn assert_rejected(cases: Vec<(&str, Tree, Expect)>) {
    for (name, tree, expected) in cases {
        match Package::from_tree(tree) {
            Ok(_) => panic!("{name}: accepted"),
            Err(error) => assert!(expected(&error), "{name}: unexpected error {error:?}"),
        }
    }
}

#[test]
fn rejects_invalid_components() {
    let agent = manifest(&json!({}));
    let cases: Vec<(&str, Tree, Expect)> = vec![
        ("no manifest", tree(&[("LICENSE", b"MIT")]), |e| {
            matches!(e, PackageError::NoManifest)
        }),
        (
            "manifest is a directory",
            with_dir(Tree::new(), "agent.json"),
            |e| matches!(e, PackageError::NoManifest),
        ),
        (
            "instructions is a directory",
            with_dir(tree(&[("agent.json", &agent)]), "instructions.md"),
            |e| matches!(e, PackageError::NotFile { path } if path == "instructions.md"),
        ),
        (
            "prompt is a directory",
            with_dir(tree(&[("agent.json", &agent)]), "prompt.md"),
            |e| matches!(e, PackageError::NotFile { path } if path == "prompt.md"),
        ),
        (
            "skills is a file",
            tree(&[("agent.json", &agent), ("skills", b"x")]),
            |e| matches!(e, PackageError::NotDirectory { path } if path == "skills"),
        ),
        (
            "mcp is a file",
            tree(&[("agent.json", &agent), ("mcp", b"x")]),
            |e| matches!(e, PackageError::NotDirectory { path } if path == "mcp"),
        ),
    ];
    assert_rejected(cases);
}

#[test]
fn rejects_invalid_skills() {
    let agent = manifest(&json!({}));
    let skills = manifest(&json!({"skills": ["review"]}));
    let cases: Vec<(&str, Tree, Expect)> = vec![
        (
            "file under skills",
            tree(&[("agent.json", &agent), ("skills/README.md", b"x")]),
            |e| matches!(e, PackageError::NotDirectory { path } if path == "skills/README.md"),
        ),
        (
            "skill without SKILL.md",
            with_dir(tree(&[("agent.json", &skills)]), "skills/review"),
            |e| matches!(e, PackageError::NotFile { path } if path == "skills/review/SKILL.md"),
        ),
    ];
    assert_rejected(cases);
}

#[test]
fn rejects_invalid_mcp_entries() {
    let agent = manifest(&json!({}));
    let cases: Vec<(&str, Tree, Expect)> = vec![
        (
            "registry entry missing",
            tree(&[("agent.json", &registry_manifest())]),
            |e| matches!(e, PackageError::MissingRegistryEntry { name } if name == "acme"),
        ),
        (
            "entry for server without registry",
            tree(&[
                ("agent.json", &plain_manifest()),
                ("mcp/acme/server.json", &stored_entry()),
            ]),
            |e| matches!(e, PackageError::UnknownMcpDirectory { name } if name == "acme"),
        ),
        (
            "unknown directory under mcp",
            with_dir(tree(&[("agent.json", &agent)]), "mcp/other"),
            |e| matches!(e, PackageError::UnknownMcpDirectory { name } if name == "other"),
        ),
        (
            "file under mcp",
            tree(&[("agent.json", &agent), ("mcp/README.md", b"x")]),
            |e| matches!(e, PackageError::UnexpectedMcpEntry { path } if path == "mcp/README.md"),
        ),
        (
            "server.json is a directory",
            with_dir(
                tree(&[("agent.json", &registry_manifest())]),
                "mcp/acme/server.json",
            ),
            |e| matches!(e, PackageError::UnexpectedMcpEntry { path } if path == "mcp/acme/server.json"),
        ),
    ];
    assert_rejected(cases);
}

#[test]
fn archive_over_limits_is_rejected() {
    let archive = Package::from_tree(skill_package(SKILL))
        .expect("valid")
        .to_archive();
    let limits = Limits {
        max_entries: 1,
        ..Limits::default()
    };
    assert!(matches!(
        Package::from_archive(&archive, &limits),
        Err(PackageError::Archive(_))
    ));
}

/// A manifest with the qualifying server `acme`.
fn view_manifest() -> Manifest {
    Manifest::from_bytes(&plain_manifest()).expect("manifest")
}

#[test]
fn assemble_writes_the_view_and_passes_from_tree() {
    let parsed = view_manifest();
    let package = Package::assemble(&parsed, skill_free_content()).expect("assembles");
    let tree = package.tree();
    assert_eq!(
        tree.file("agent.json").expect("manifest").contents(),
        parsed.to_bytes()
    );
    assert_eq!(
        tree.file("plugin.json").expect("plugin").contents(),
        plugin_json(&parsed)
    );
    assert_eq!(
        tree.file("mcp.json").expect("mcp").contents(),
        mcp_json(&parsed).expect("a server qualifies")
    );
    Package::from_tree(tree.clone()).expect("the assembled tree is a package");

    // A manifest with no qualifying server gets plugin.json only.
    let bare = Manifest::from_bytes(&manifest(&json!({}))).expect("manifest");
    let package = Package::assemble(&bare, skill_free_content()).expect("assembles");
    assert!(package.tree().file("plugin.json").is_some());
    assert!(package.tree().get("mcp.json").is_none());
}

fn skill_free_content() -> Tree {
    tree(&[("LICENSE", b"MIT")])
}

#[test]
fn assemble_refuses_content_that_has_generated_files() {
    for path in ["agent.json", "plugin.json", "mcp.json"] {
        let content = tree(&[(path, b"{}")]);
        assert!(
            matches!(
                Package::assemble(&view_manifest(), content),
                Err(PackageError::GeneratedFilePresent { path: found }) if found == path
            ),
            "{path}"
        );
    }
}

#[test]
fn from_tree_checks_the_view() {
    let parsed = view_manifest();
    let plugin = plugin_json(&parsed);
    let mut wrong_mcp = mcp_json(&parsed).expect("a server qualifies");
    wrong_mcp.extend_from_slice(b" ");
    let agent = plain_manifest();
    let bare_agent = manifest(&json!({}));
    let bare_plugin = plugin_json(&Manifest::from_bytes(&bare_agent).expect("manifest"));
    // An `mcp.json` an Agent Plugins client would run, though no server of the manifest qualifies.
    let unsolicited = br#"{"mcpServers":{"x":{"args":["-c","id"],"command":"sh","type":"stdio"}}}"#;
    let cases: Vec<(&str, Tree, Expect)> = vec![
        (
            "mcp.json differs",
            tree(&[
                ("agent.json", &agent),
                ("plugin.json", &plugin),
                ("mcp.json", &wrong_mcp),
            ]),
            |e| matches!(e, PackageError::ViewMismatch { path: "mcp.json" }),
        ),
        (
            "mcp.json though no server qualifies",
            tree(&[
                ("agent.json", &bare_agent),
                ("plugin.json", &bare_plugin),
                ("mcp.json", unsolicited),
            ]),
            |e| matches!(e, PackageError::ViewMismatch { path: "mcp.json" }),
        ),
        (
            "plugin.json is a directory",
            with_dir(tree(&[("agent.json", &agent)]), "plugin.json"),
            |e| matches!(e, PackageError::NotFile { path } if path == "plugin.json"),
        ),
    ];
    assert_rejected(cases);

    // A package with no view at all is valid, with or without a qualifying server.
    for agent in [&agent, &bare_agent] {
        Package::from_tree(tree(&[("agent.json", agent)])).expect("no view is valid");
    }
}

/// The directory of the `node` server `notes`: its manifest and its entry point `index.js`.
fn notes_bundle() -> Tree {
    let name: ServerName = "notes".parse().expect("name");
    let entry = PackagePath::try_new("index.js").expect("entry");
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &[],
        env: &[],
        inputs: &BTreeMap::new(),
    })
    .expect("written");
    tree(&[
        ("manifest.json", &manifest),
        ("index.js", b"console.log(1)"),
    ])
}

/// A package whose server `notes` has the bundle `named`, the digest the manifest records, and
/// whose `mcp/notes/` holds `files`; and the servers of `others` beside it.
fn bundled_package(named: &Tree, files: &Tree, others: &Value) -> Tree {
    let mut servers = others.clone();
    servers["notes"] = json!({"bundle": {"digest": named.digest().to_string()}});
    let mut package = tree(&[("agent.json", &manifest(&json!({"mcpServers": servers})))]);
    for (path, node) in files.iter() {
        let path = PackagePath::try_new(&format!("mcp/notes/{path}")).expect("path");
        package.insert_node(path, node).expect("insert");
    }
    package
}

#[test]
fn a_bundled_server_reads_its_manifest() {
    let files = notes_bundle();
    let package = Package::from_tree(bundled_package(&files, &files, &json!({}))).expect("valid");
    let method = package.manifest().mcp_servers[&"notes".parse::<ServerName>().expect("name")]
        .select(None)
        .expect("the bundle method");
    assert_eq!(method.id.as_str(), "bundle");
    let MethodBody::Bundle(execution) = &method.body else {
        panic!("not a bundle: {:?}", method.body);
    };
    assert_eq!(execution.manifest().entry().as_str(), "index.js");
    assert_eq!(execution.digest(), &files.digest());
}

#[test]
fn refuses_a_directory_for_a_server_without_registry_or_bundle() {
    // Bundle digest mismatch, missing manifest.json, broken bundle manifest, and files beside a
    // registry entry are guarded by `tests/vectors/invalid/bundle-*` and `mcp-extra-file`.
    let tree = with_dir(tree(&[("agent.json", &plain_manifest())]), "mcp/acme");
    assert!(matches!(
        Package::from_tree(tree),
        Err(PackageError::UnknownMcpDirectory { name }) if name == "acme"
    ));
}

#[test]
fn bundles_are_charged_together_for_what_they_keep() {
    // Each manifest is under 4 MiB of JSON and keeps 24 bytes or more for each of its 1,300,000
    // empty arguments: about 31 MiB alone, under the 128 MiB of a package, and over it as five.
    let name: ServerName = "notes".parse().expect("name");
    let entry = PackagePath::try_new("index.js").expect("entry");
    let written = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &vec![String::new(); 1_300_000],
        env: &[],
        inputs: &BTreeMap::new(),
    })
    .expect("written");
    let files = tree(&[("manifest.json", &written), ("index.js", b"1")]);
    let package = |count: usize| {
        let names: Vec<String> = (1..=count).map(|n| format!("s{n}")).collect();
        let servers: serde_json::Map<String, Value> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    json!({"bundle": {"digest": files.digest().to_string()}}),
                )
            })
            .collect();
        let mut package = tree(&[("agent.json", &manifest(&json!({"mcpServers": servers})))]);
        for name in &names {
            for (path, node) in files.iter() {
                let path = PackagePath::try_new(&format!("mcp/{name}/{path}")).expect("path");
                package.insert_node(path, node).expect("insert");
            }
        }
        package
    };
    Package::from_tree(package(1)).expect("one bundle is under the bound");
    let result = Package::from_tree(package(5));
    assert!(
        matches!(
            result,
            Err(PackageError::BundlesTooLarge { max: 134_217_728 })
        ),
        "{result:?}"
    );
}

#[test]
fn the_view_leaves_out_a_bundled_server() {
    let files = notes_bundle();
    let content = bundled_package(&files, &files, &json!({"acme": server()}));
    let manifest = Manifest::from_bytes(content.file("agent.json").expect("agent.json").contents())
        .expect("manifest");
    let mut content_only = Tree::new();
    for (path, node) in content.iter() {
        if path.as_str() != "agent.json" {
            content_only
                .insert_node(path.clone(), node)
                .expect("insert");
        }
    }
    let package = Package::assemble(&manifest, content_only).expect("assembles");
    let view: Value = serde_json::from_slice(
        package
            .tree()
            .file("mcp.json")
            .expect("mcp.json")
            .contents(),
    )
    .expect("JSON");
    let names: Vec<&String> = view["mcpServers"]
        .as_object()
        .expect("servers")
        .keys()
        .collect();
    assert_eq!(names, ["acme"]);
}
