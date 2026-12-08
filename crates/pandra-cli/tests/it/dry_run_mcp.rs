//! Black-box tests of the MCP servers in `pandra run --dry-run` and `agent inspect`: the plan's
//! section, an overridden secret's input row, and a bundled server's identity in JSON.

use std::fs;

use pandra_test_support::Scenario;

use crate::common;
use crate::runs;

use common::{assert_valid, json, text};
use runs::{RunFixture, assert_snapshot};

/// mcp.md's `time` package and `search` remote examples, appended to the project, with a fake
/// `npx` on `PATH`; `search` also takes an optional `region`. A bundled `binary` server `notes`
/// takes its directory and the workspace as arguments.
fn with_mcp_servers(fixture: &RunFixture) {
    let notes = fixture.project.join("servers/notes/bin/notes");
    fs::create_dir_all(notes.parent().expect("a parent")).expect("create the server's directory");
    fs::write(&notes, "#!/bin/sh\n").expect("write the server");
    fs::set_permissions(&notes, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make the server executable");
    let definition = fixture.project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(
        r#"
[mcp-servers.notes]
runtime = "binary"
path = "servers/notes"
entry = "bin/notes"
args = ["--root", "${SERVER_ROOT}", "--ws", "${WORKSPACE}"]

[mcp-servers.time]
package = "npm"
name = "@modelcontextprotocol/server-time"
version = "1.0.0"
args = ["--local-timezone={timezone}"]

[mcp-servers.time.inputs.timezone]
description = "IANA time zone name"
default = "UTC"

[mcp-servers.search]
url = "https://search.example.com/mcp"

[mcp-servers.search.headers]
Authorization = "Bearer {token}"
X-Region = "{region}"

[mcp-servers.search.inputs.token]
description = "Search API token"
secret = true
required = true

[mcp-servers.search.inputs.region]
description = "Search region"
"#,
    );
    fs::write(&definition, text).expect("write pandra.toml");
    let npx = fixture.sandbox.root.path().join("bin/npx");
    fs::write(&npx, "#!/bin/sh\n").expect("write npx");
    fs::set_permissions(&npx, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make npx executable");
}

#[test]
fn dry_run_shows_the_mcp_section() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    with_mcp_servers(&fixture);
    // One server with an MCP configuration, which its block names, and one without.
    let set = fixture.pandra([
        "config",
        "mcp",
        "set",
        "time-work",
        "--agent",
        ".",
        "--server",
        "time",
        "--value",
        "timezone=Europe/Paris",
    ]);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set.stderr));

    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--dry-run"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_snapshot("dry-run-mcp.txt", &fixture.normalize(&text(&out.stdout)));
    assert!(fixture.harness.invocations().is_empty(), "nothing started");
}

/// A secret that `PANDRA_SECRET_<NAME>` overrides shows the store `env` and that variable on its
/// input's row, never the value.
#[test]
fn dry_run_names_an_overridden_secret_on_its_input_row() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    with_mcp_servers(&fixture);
    for args in [
        &["config", "secret", "set", "gh", "--env", "GH_TOKEN"][..],
        &[
            "config",
            "mcp",
            "set",
            "search-work",
            "--agent",
            ".",
            "--server",
            "search",
            "--secret",
            "token=gh",
        ],
    ] {
        let out = fixture.pandra(args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    let canary = "canary-5f1e0c";

    let out = fixture.pandra_with(
        ["run", ".", "--prompt", "hi", "--dry-run"],
        &[("PANDRA_SECRET_GH", canary)],
    );

    let stdout = text(&out.stdout);
    let row = stdout
        .lines()
        .find(|line| line.contains("token "))
        .unwrap_or_else(|| panic!("the token's row in:\n{stdout}"));
    assert_eq!(
        row.trim_start(),
        "token     secret gh (env PANDRA_SECRET_GH), through Pandra's proxy"
    );
    assert!(!stdout.contains(canary), "{stdout}");
}

#[test]
fn agent_inspect_shows_the_mcp_servers() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    with_mcp_servers(&fixture);

    let out = fixture.pandra(["agent", "inspect", "."]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_snapshot("inspect-mcp.txt", &fixture.normalize(&text(&out.stdout)));
}

/// The JSON identity of a bundled server, in the dry run and in `agent inspect`, each valid
/// under its schema, names its runtime and its code's whole digest; the dry run's command line
/// keeps its directory as `${SERVER_ROOT}`, and a package server's identity names neither a
/// runtime nor a digest.
#[test]
fn json_names_a_bundled_server_s_runtime_and_code() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    with_mcp_servers(&fixture);
    let notes = serde_json::json!({
        "kind": "bundle",
        "name": null,
        "registry": null,
        "version": null,
        "runtime": "binary",
        "digest": "sha256:b71e057846dd65544587be7fc8f8b43287c159974fbf2e2489e5dd76b8c04e5c",
    });
    let server = |servers: &serde_json::Value, name: &str| {
        servers
            .as_array()
            .expect("the servers")
            .iter()
            .find(|server| server["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("the server {name} in {servers}"))
    };

    let plan = json(&fixture.pandra(["run", ".", "--prompt", "hi", "--dry-run", "--json"]));
    let inspected = json(&fixture.pandra(["agent", "inspect", ".", "--json"]));

    assert_valid("dry-run.schema.json", &plan);
    assert_valid("inspect.schema.json", &inspected);
    let planned = server(&plan["plan"]["mcp_servers"], "notes");
    assert_eq!(
        (&planned["identity"], &planned["destination"]["command"]),
        (
            &notes,
            &serde_json::json!([
                "${SERVER_ROOT}/bin/notes",
                "--root",
                "${SERVER_ROOT}",
                "--ws",
                "${WORKSPACE}"
            ])
        )
    );
    assert_eq!(
        server(&inspected["mcp_servers"], "notes")["identity"],
        notes
    );
    for servers in [&plan["plan"]["mcp_servers"], &inspected["mcp_servers"]] {
        let time = server(servers, "time");
        assert_eq!(
            (&time["identity"]["runtime"], &time["identity"]["digest"]),
            (&serde_json::Value::Null, &serde_json::Value::Null)
        );
    }
}
