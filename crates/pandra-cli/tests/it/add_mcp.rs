//! `pandra add --mcp` end to end, against the fake MCP Registry on loopback.

use crate::common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Sandbox, assert_valid, json, text};
use pandra_test_support::{
    FakeRegistry, MissingPackages, PlainServer, RegistryScenario, ScenarioEntry, TarEntry,
    github_server, zip_file,
};

/// A project made by `pandra init` whose `[mcp-servers.github]` names the GitHub server in the
/// fake registry and pins nothing yet.
fn project(sandbox: &Sandbox, registry: &PlainServer) -> PathBuf {
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    fs::write(
        dir.join("pandra.toml"),
        format!(
            "{definition}\n[mcp-servers.github]\nregistry = \"io.github.github/github-mcp-server\"\nregistry-url = \"{}\"\n",
            registry.url("")
        ),
    )
    .expect("write pandra.toml");
    dir
}

pub(crate) fn registry() -> PlainServer {
    let entry = ScenarioEntry {
        name: "io.github.github/github-mcp-server".to_owned(),
        version: "1.4.0".to_owned(),
        status: "active",
        is_latest: true,
        server: github_server("1.4.0"),
    };
    PlainServer::start(
        FakeRegistry::new(RegistryScenario {
            entries: vec![entry],
            page_size: 0,
        })
        .handler(),
    )
}

#[test]
fn add_mcp_prints_the_spec_lines() {
    let registry = registry();
    let sandbox = Sandbox::new();
    let dir = project(&sandbox, &registry);
    let out = sandbox.pandra(
        &dir,
        ["add", "--mcp", "io.github.github/github-mcp-server"],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), include_str!("../snapshots/add-mcp.txt"));

    let sandbox = Sandbox::new();
    let dir = project(&sandbox, &registry);
    let out = sandbox.pandra(
        &dir,
        [
            "add",
            "--mcp",
            "io.github.github/github-mcp-server",
            "--method",
            "remote",
            "--json",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("add.schema.json", &document);
    assert_eq!(document["mcp"]["name"], "github");
    // `--method` names the entry's only supported method: the source is the flag, not `only`.
    assert_eq!(document["mcp"]["method_source"], "flag");
}

// The test of a name that is not a full name reaches the fake registry only through
// `PANDRA_TEST_MCP_REGISTRY`, which only builds with failure points read: without them it would
// query the real MCP Registry.

/// The fake registry with `io.github.upstash/context7`, which offers a remote and an npm package.
#[cfg(feature = "failpoints")]
fn context7_registry() -> PlainServer {
    let name = "io.github.upstash/context7";
    let entry = ScenarioEntry {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        status: "active",
        is_latest: true,
        server: serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "description": "Up-to-date docs for AI agents",
            "packages": [{
                "registryType": "npm",
                "identifier": "@upstash/context7-mcp",
                "version": "1.0.0",
                "transport": {"type": "stdio"}
            }],
            "remotes": [{"type": "streamable-http", "url": "https://mcp.context7.com/mcp"}]
        }),
    };
    PlainServer::start(
        FakeRegistry::new(RegistryScenario {
            entries: vec![entry],
            page_size: 0,
        })
        .handler(),
    )
}

/// The arguments of the step the error's last line prints, without `pandra`.
pub(crate) fn printed_step(stderr: &str) -> Vec<String> {
    let line = stderr.lines().last().expect("a step line");
    line.split_whitespace().skip(1).map(str::to_owned).collect()
}

#[cfg(feature = "failpoints")]
#[test]
fn not_named_prints_the_spec_lines() {
    let registry = context7_registry();
    let base = registry.url("");
    let env = [("PANDRA_TEST_MCP_REGISTRY", base.as_str())];
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let before = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");

    let out = sandbox.pandra(&dir, ["add", "--mcp", "context7", "--no-interactive"], &env);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    crate::runs::assert_snapshot("add-mcp-not-named.txt", &text(&out.stderr));
    assert_eq!(
        fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml"),
        before
    );

    // The step adds the full name, which then asks for the method off a terminal.
    let out = sandbox.pandra(&dir, printed_step(&text(&out.stderr)), &env);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("offers several methods; choose one with --method"),
        "{}",
        text(&out.stderr)
    );

    let out = sandbox.pandra(
        &dir,
        [
            "add", "--mcp", "context7", "--method", "npm", "--name", "docs",
        ],
        &env,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let step = printed_step(&text(&out.stderr));
    assert_eq!(
        step,
        [
            "add",
            "--mcp",
            "io.github.upstash/context7",
            "--method",
            "npm",
            "--name",
            "docs"
        ]
    );
    let out = sandbox.pandra(&dir, step, &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(definition.contains("[mcp-servers.docs]"), "{definition}");
}

/// `HTTPS_PROXY` and `SSL_CERT_FILE` of `registries` for the binary.
pub(crate) fn lookup_env(registries: &MissingPackages) -> Vec<(&'static str, String)> {
    registries
        .vars()
        .into_iter()
        .map(|(name, value)| (name, value.into_string().expect("UTF-8")))
        .collect()
}

/// The step of a package the public registry lacks, run as printed with a version, adds it
/// without a lookup.
#[test]
fn the_version_step_runs_as_printed() {
    let registries = MissingPackages::start();
    let env = lookup_env(&registries);
    let env: Vec<(&str, &str)> = env.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let json_out = sandbox.pandra(
        &dir,
        [
            "add",
            "--mcp",
            "npm:@acme/notes-mcp",
            "--name",
            "notes",
            "--json",
        ],
        &env,
    );
    assert_eq!(
        json_out.status.code(),
        Some(1),
        "{}",
        text(&json_out.stderr)
    );
    let document = json(&json_out);
    assert_valid("error.schema.json", &document);
    assert_eq!(
        (
            &document["error"]["code"],
            &document["error"]["remediation"]
        ),
        (
            &serde_json::json!("source_invalid"),
            &serde_json::json!([{
                "command": "pandra add --mcp npm:@acme/notes-mcp@VERSION --name notes",
                "needs_user": false,
                "description": "give the exact version of a package from another registry"
            }])
        )
    );

    let out = sandbox.pandra(
        &dir,
        ["add", "--mcp", "npm:@acme/notes-mcp", "--name", "notes"],
        &env,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    crate::runs::assert_snapshot("add-mcp-not-found.txt", &text(&out.stderr));
    let tunnels = registries.tunnels();

    let step: Vec<String> = printed_step(&text(&out.stderr))
        .into_iter()
        .map(|arg| arg.replace("VERSION", "1.0.0"))
        .collect();
    let out = sandbox.pandra(&dir, step, &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(
        definition.contains(
            "[mcp-servers.notes]\npackage = \"npm\"\nname = \"@acme/notes-mcp\"\nversion = \"1.0.0\"\n"
        ),
        "{definition}"
    );
    assert_eq!(registries.tunnels(), tunnels, "no lookup");
}

/// A project made by `pandra init` with `tables` appended to its definition.
fn bundle_project(sandbox: &Sandbox, tables: &str) -> PathBuf {
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    fs::write(dir.join("pandra.toml"), format!("{definition}{tables}")).expect("write pandra.toml");
    dir
}

/// Writes an MCP Bundle file of a server `notes` of `kind` at `path`, holding `files` beside its
/// manifest, whose command line runs `entry`.
fn write_bundle(path: &Path, kind: &str, entry: &str, args: &[&str], files: &[(&str, &str)]) {
    let manifest = serde_json::json!({
        "manifest_version": "0.4",
        "name": "notes",
        "version": "1.0.0",
        "description": "Notes",
        "author": {"name": "Acme"},
        "server": {"type": kind, "entry_point": entry, "mcp_config": {"command": args[0], "args": &args[1..]}},
    });
    write_manifest_bundle(path, &manifest, files);
}

/// Writes an MCP Bundle file at `path` whose `manifest.json` is `manifest`, holding `files`.
fn write_manifest_bundle(path: &Path, manifest: &serde_json::Value, files: &[(&str, &str)]) {
    let manifest = manifest.to_string();
    let mut entries = vec![TarEntry::File {
        path: "manifest.json",
        mode: 0o644,
        bytes: manifest.as_bytes(),
    }];
    entries.extend(files.iter().map(|(path, contents)| TarEntry::File {
        path,
        mode: 0o644,
        bytes: contents.as_bytes(),
    }));
    fs::write(path, zip_file(&entries)).expect("write the bundle");
}

#[test]
fn a_value_ending_in_mcpb_is_a_file() {
    let sandbox = Sandbox::new();
    let dir = bundle_project(&sandbox, "");
    // (case, the arguments, what standard error says)
    let cases = [
        (
            "lower case",
            &["add", "--mcp", "x.mcpb"][..],
            "x.mcpb does not exist",
        ),
        (
            "upper case",
            &["add", "--mcp", "X.MCPB"][..],
            "X.MCPB does not exist",
        ),
        (
            "with --method",
            &["add", "--mcp", "x.mcpb", "--method", "npm"][..],
            "--method selects a method of an MCP Registry entry",
        ),
    ];
    for (case, args, said) in cases {
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(out.status.code(), Some(2), "{case}: {}", text(&out.stderr));
        assert!(
            text(&out.stderr).contains(said),
            "{case}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
fn an_update_prints_the_warnings_and_the_files() {
    let sandbox = Sandbox::new();
    let dir = bundle_project(&sandbox, "");
    let node = ["node", "${__dirname}/index.js"];
    write_bundle(
        &dir.join("v1.mcpb"),
        "node",
        "index.js",
        &node,
        &[("index.js", "v1\n"), ("a.js", "a\n")],
    );
    let out = sandbox.pandra(&dir, ["add", "--mcp", "v1.mcpb"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    write_bundle(
        &dir.join("v2.mcpb"),
        "node",
        "index.js",
        &node,
        &[("index.js", "v2\n"), ("c.js", "c\n")],
    );

    let out = sandbox.pandra(&dir, ["add", "--mcp", "v2.mcpb"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "Updated `[mcp-servers.notes]`.\n  added    c.js\n  changed  index.js\n  removed  a.js\npandra.lock is not needed: nothing in pandra.toml is pinned\n"
    );
    assert_eq!(
        text(&out.stderr),
        "warning: dropped from the bundle's manifest what nothing in a run reads: `description`, `version`, `author`\n"
    );
}

#[test]
fn a_bundle_over_a_package_s_bound_prints_another_source() {
    let sandbox = Sandbox::new();
    let dir = bundle_project(&sandbox, "");
    let names: Vec<String> = (0..10_000).map(|n| format!("f{n}")).collect();
    let mut entries = vec![TarEntry::File {
        path: "manifest.json",
        mode: 0o644,
        bytes: b"{}",
    }];
    entries.extend(names.iter().map(|name| TarEntry::File {
        path: name,
        mode: 0o644,
        bytes: b"",
    }));
    fs::write(dir.join("big.mcpb"), zip_file(&entries)).expect("write the bundle");

    let out = sandbox.pandra(
        &dir,
        [
            "--no-config",
            "add",
            "--mcp",
            "big.mcpb",
            "--name",
            "notes",
            "--offline",
        ],
        &[],
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    crate::runs::assert_snapshot("add-mcpb-too-large.txt", &text(&out.stderr));
    let step: Vec<String> = printed_step(&text(&out.stderr))
        .into_iter()
        .map(|arg| arg.replace("SERVER", "npm:@acme/notes-mcp@1.0.0"))
        .collect();
    let out = sandbox.pandra(&dir, step, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(
        definition.contains(
            "[mcp-servers.notes]\npackage = \"npm\"\nname = \"@acme/notes-mcp\"\nversion = \"1.0.0\"\n"
        ),
        "{definition}"
    );
}

#[test]
fn an_entry_whose_only_package_is_a_bundle_prints_the_steps_that_convert_it() {
    let name = "io.github.acme/weather";
    let entry = ScenarioEntry {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        status: "active",
        is_latest: true,
        server: serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "packages": [{
                "registryType": "mcpb",
                "identifier": "https://github.com/acme/weather/releases/download/v1.0.0/weather.mcpb",
                "fileSha256": "a".repeat(64),
                "transport": {"type": "stdio"}
            }],
        }),
    };
    let registry = PlainServer::start(
        FakeRegistry::new(RegistryScenario {
            entries: vec![entry],
            page_size: 0,
        })
        .handler(),
    );
    let base = registry.url("");
    let env = [("PANDRA_TEST_MCP_REGISTRY", base.as_str())];
    let sandbox = Sandbox::new();
    let dir = bundle_project(&sandbox, "");
    let entry_args = ["node", "${__dirname}/index.js"];
    // A bundled server `notes`, the name the registry's bundle gives in its manifest.
    write_bundle(
        &dir.join("notes.mcpb"),
        "node",
        "index.js",
        &entry_args,
        &[("index.js", "mine\n")],
    );
    let out = sandbox.pandra(&dir, ["add", "--mcp", "notes.mcpb"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(&dir, ["--no-config", "add", "--mcp", name], &env);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    crate::runs::assert_snapshot("add-mcp-bundle-only.txt", &text(&out.stderr));
    // The file the first step downloads, there.
    write_bundle(
        &dir.join("weather.mcpb"),
        "node",
        "index.js",
        &entry_args,
        &[("index.js", "theirs\n")],
    );
    let out = sandbox.pandra(&dir, printed_step(&text(&out.stderr)), &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(
        definition
            .contains("[mcp-servers.weather]\nruntime = \"node\"\npath = \"servers/weather\"\n"),
        "{definition}"
    );
    let kept = fs::read_to_string(dir.join("servers/notes/index.js")).expect("read the server");
    assert_eq!(kept, "mine\n");
}

#[test]
fn a_conversion_names_the_inputs_it_renamed() {
    let sandbox = Sandbox::new();
    let dir = bundle_project(&sandbox, "");
    let input = serde_json::json!({"type": "string", "description": "d"});
    let manifest = serde_json::json!({
        "manifest_version": "0.4",
        "name": "notes",
        "server": {
            "type": "node",
            "entry_point": "index.js",
            "mcp_config": {
                "command": "node",
                "args": ["index.js", "--config=${user_config.configPath}"],
                "env": {"TOKEN": "${user_config.GITLAB_TOKEN}", "ZONE": "${user_config.zone}"},
            },
        },
        "user_config": {"GITLAB_TOKEN": input, "configPath": input, "zone": input},
    });
    write_manifest_bundle(&dir.join("notes.mcpb"), &manifest, &[("index.js", "x\n")]);

    let out = sandbox.pandra(&dir, ["add", "--mcp", "notes.mcpb"], &[]);
    let json_out = sandbox.pandra(&dir, ["add", "--mcp", "notes.mcpb", "--json"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout).lines().next(),
        Some("Renamed inputs: GITLAB_TOKEN to gitlab_token, configPath to config_path")
    );
    let document = json(&json_out);
    assert_valid("add.schema.json", &document);
    assert_eq!(
        document["mcp"]["renamed_inputs"],
        serde_json::json!([
            {"from": "GITLAB_TOKEN", "to": "gitlab_token"},
            {"from": "configPath", "to": "config_path"},
        ])
    );
}

#[test]
fn a_uv_bundle_without_its_lockfile_prints_the_step() {
    let uv = ["uv", "run", "--directory", "${__dirname}", "main.py"];
    let table = |path: &str| {
        format!("\n[mcp-servers.notes]\nruntime = \"uv\"\npath = \"{path}\"\nentry = \"main.py\"\n")
    };
    // (case, the definition's tables, the step's line, the warning's path)
    let cases = [
        (
            "a first conversion",
            String::new(),
            "    uv lock --project servers/notes",
            "servers/notes",
        ),
        (
            "a path with a space",
            table("tools/team notes"),
            "    uv lock --project 'tools/team notes'",
            "tools/team notes",
        ),
        (
            "a path that starts with a dash",
            table("--notes"),
            "    uv lock --project ./--notes",
            "--notes",
        ),
        (
            "a path through a directory that does not exist",
            table("x/../tools/notes"),
            "    uv lock --project tools/notes",
            "tools/notes",
        ),
    ];
    for (case, tables, line, path) in cases {
        let sandbox = Sandbox::new();
        let dir = bundle_project(&sandbox, &tables);
        write_bundle(
            &dir.join("notes.mcpb"),
            "uv",
            "main.py",
            &uv,
            &[("main.py", "print()\n"), ("pyproject.toml", "[project]\n")],
        );

        let out = sandbox.pandra(&dir, ["add", "--mcp", "notes.mcpb"], &[]);
        let json_out = sandbox.pandra(&dir, ["add", "--mcp", "notes.mcpb", "--json"], &[]);

        assert_eq!(out.status.code(), Some(0), "{case}: {}", text(&out.stderr));
        let stderr = text(&out.stderr);
        assert!(
            stderr.contains("  To create it before pandra build:\n"),
            "{case}: {stderr}"
        );
        assert!(
            stderr.lines().any(|printed| printed == line),
            "{case}: {stderr}"
        );
        let document = json(&json_out);
        assert_valid("add.schema.json", &document);
        let warning = document["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .find(|issue| issue["code"] == "mcpb_uv_lock_missing")
            .expect("the warning");
        assert_eq!(warning["details"]["path"], path, "{case}");
        // The second conversion of the same bundle changes no file.
        assert_eq!(
            document["mcp"]["files"],
            serde_json::json!({"added": [], "changed": [], "removed": []}),
            "{case}"
        );
    }
}
