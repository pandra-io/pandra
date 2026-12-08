//! The MCP servers, inputs, variables, sources, and grant problems the plan lists.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{ContextOptions, Interaction, dry_run};
use pandra_protocol::{IssueCode, PlannedVar, ValueOrigin, ValueOriginKind};
use pandra_test_support::workspace_bin;

use crate::scripted_prompter;

use scripted_prompter::ScriptedPrompter;

use super::{Fixture, config, request, tree};

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one package with every kind of server"
)]
async fn dry_run_lists_servers_and_inputs() {
    let f = Fixture::new("").await;
    let without = dry_run(&f.cx, request()).await.expect("a plan");
    assert_eq!(without.plan.mcp_servers, [], "no servers");
    assert!(
        !without
            .checked_at_start
            .iter()
            .any(|item| item == "MCP server connections"),
        "{:?}",
        without.checked_at_start
    );
    let definition = f.temp.path().join("reviewer/pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(
        r#"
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

[mcp-servers.search.inputs.token]
description = "Search API token"
secret = true
required = true

[mcp-servers.bridge]
package = "npm"
name = "mcp-remote"
version = "0.1.29"
args = ["https://mcp.slack.com/sse"]
env.API_TOKEN = "{token}"

[mcp-servers.bridge.inputs.token]
secret = true
required = true
"#,
    );
    fs::write(&definition, text).expect("write pandra.toml");
    let npx = f.temp.path().join("bin/npx");
    fs::write(&npx, "#!/bin/sh\n").expect("write npx");
    fs::set_permissions(&npx, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let before = tree(f.data_dir());

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    assert_eq!(tree(f.data_dir()), before, "nothing was created");
    let value = serde_json::to_value(&document.plan.mcp_servers).expect("JSON");
    assert_eq!(
        value,
        serde_json::json!([
            {
                "name": "bridge",
                "identity": {"kind": "npm", "name": "mcp-remote", "registry": null, "version": "0.1.29", "runtime": null, "digest": null},
                "method": "npm:mcp-remote",
                // A missing input keeps the command line, with every fixed argument.
                "destination": {"kind": "local", "url": null, "origin": null, "command": [npx.to_str().expect("UTF-8"), "-y", "mcp-remote@0.1.29", "https://mcp.slack.com/sse"]},
                "required": false,
                "configuration": null,
                "inputs": [{"name": "token", "secret": true, "required": true, "source": {"kind": "missing", "value": null, "secret": null, "store": null, "reference": null, "format": null, "delivery": null, "origin": null}}],
            },
            {
                "name": "search",
                "identity": {"kind": "remote", "name": null, "registry": null, "version": null, "runtime": null, "digest": null},
                "method": "remote:https://search.example.com/mcp",
                "destination": {"kind": "remote", "url": "https://search.example.com/mcp", "origin": "https://search.example.com", "command": null},
                "required": false,
                "configuration": null,
                "inputs": [{"name": "token", "secret": true, "required": true, "source": {"kind": "missing", "value": null, "secret": null, "store": null, "reference": null, "format": null, "delivery": null, "origin": null}}],
            },
            {
                "name": "time",
                "identity": {"kind": "npm", "name": "@modelcontextprotocol/server-time", "registry": null, "version": "1.0.0", "runtime": null, "digest": null},
                "method": "npm:@modelcontextprotocol/server-time",
                "destination": {"kind": "local", "url": null, "origin": null, "command": [npx.to_str().expect("UTF-8"), "-y", "@modelcontextprotocol/server-time@1.0.0", "--local-timezone=UTC"]},
                "required": false,
                "configuration": null,
                "inputs": [{"name": "timezone", "secret": false, "required": false, "source": {"kind": "default", "value": "UTC", "secret": null, "store": null, "reference": null, "format": null, "delivery": null, "origin": null}}],
            },
        ]),
        "each server's destination and inputs"
    );
    let codes: Vec<IssueCode> = document
        .problems
        .iter()
        .map(|problem| problem.issue.code)
        .collect();
    assert_eq!(
        codes,
        [IssueCode::InputMissing, IssueCode::InputMissing],
        "the tokens"
    );
    assert_eq!(document.exit_code, 1, "would not start");
    assert!(
        document
            .checked_at_start
            .iter()
            .any(|item| item == "MCP server connections"),
        "{:?}",
        document.checked_at_start
    );
}

/// A variable the package declares and the configuration does not set is listed when the shell
/// provides it, by name and never with its value: a variable the package does not mark secret can
/// still hold a credential (`GEMINI_API_KEY`, which Pi reads).
#[tokio::test]
async fn a_declared_variable_from_the_shell_is_listed() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let definition = f.temp.path().join("reviewer/pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(
        "\n[env.CORE_MODE]\nrequired = true\n\n[env.API_TOKEN]\nsecret = true\n\n[env.GEMINI_API_KEY]\n",
    );
    fs::write(&definition, text).expect("write pandra.toml");
    let cx = f.cx_with(vec![
        ("CORE_MODE".into(), "fast-3c90".into()),
        ("API_TOKEN".into(), "tok-51e7".into()),
        // A credential the package does not mark secret.
        ("GEMINI_API_KEY".into(), "gm-77d2".into()),
    ]);

    let document = dry_run(&cx, request()).await.expect("a plan");

    let shell = ValueOrigin {
        kind: ValueOriginKind::Shell,
        key: None,
        file: None,
        line: None,
    };
    let inherited: Vec<&PlannedVar> = document
        .plan
        .environment
        .iter()
        .filter(|var| matches!(var, PlannedVar::Inherited { .. }))
        .collect();
    assert_eq!(
        inherited,
        [
            &PlannedVar::Inherited {
                name: "API_TOKEN".to_owned(),
                origin: shell.clone(),
            },
            &PlannedVar::Inherited {
                name: "CORE_MODE".to_owned(),
                origin: shell.clone(),
            },
            &PlannedVar::Inherited {
                name: "GEMINI_API_KEY".to_owned(),
                origin: shell,
            },
        ]
    );
    let json = serde_json::to_string(&document).expect("serializes");
    for value in ["fast-3c90", "tok-51e7", "gm-77d2"] {
        assert!(!json.contains(value), "a shell value: {json}");
    }
}

/// A secret that `PANDRA_SECRET_<NAME>` overrides comes from that variable, in the agent's
/// environment, the target's credential, and an MCP input, and its value is in no field of the
/// plan.
#[tokio::test]
async fn an_overridden_secret_comes_from_its_variable() {
    let f = Fixture::new("").await;
    let definition = f.temp.path().join("reviewer/pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(
        r#"
[mcp-servers.github]
url = "https://api.githubcopilot.com/mcp/"
headers.Authorization = "{auth}"

[mcp-servers.github.inputs.auth]
secret = true
required = true
"#,
    );
    fs::write(&definition, text).expect("write pandra.toml");
    let identity = fs::canonicalize(f.temp.path().join("reviewer"))
        .expect("the project")
        .display()
        .to_string();
    let token = f.temp.path().join("token");
    fs::write(
        f.temp.path().join("config.toml"),
        format!(
            "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"gh\" }}\n\n[secrets.gh]\nfile = \"{}\"\n\n[mcp.gh-work]\ninputs.auth = {{ secret = \"gh\" }}\n\n[agents.\"{identity}\"]\nenv.TOKEN = {{ secret = \"gh\" }}\nmcp.github = \"gh-work\"\n\n[allowed-servers.\"{identity}\".github]\ninputs = {{ auth = {{ secret = \"gh\" }} }}\nurl = \"https://api.githubcopilot.com/mcp/\"\n",
            token.display()
        ),
    )
    .expect("write the configuration");
    let stores = |document: &pandra_protocol::DryRunDocument| {
        let env = document
            .plan
            .environment
            .iter()
            .find_map(|var| match var {
                PlannedVar::Secret { name, secret, .. } if name == "TOKEN" => {
                    Some(secret.store.clone())
                }
                PlannedVar::Literal { .. }
                | PlannedVar::Secret { .. }
                | PlannedVar::Inherited { .. } => None,
            })
            .expect("the TOKEN row");
        let source = &document.plan.mcp_servers[0].inputs[0].source;
        let credential = document.plan.credentials[0].secret.store.clone();
        (
            env,
            credential,
            source.store.clone(),
            source.reference.clone(),
        )
    };

    let configured = dry_run(&f.cx_with(Vec::new()), request())
        .await
        .expect("a plan");
    assert_eq!(
        stores(&configured),
        (
            "file".to_owned(),
            "file".to_owned(),
            Some("file".to_owned()),
            Some(token.display().to_string())
        ),
        "the configured store"
    );

    let overridden = vec![("PANDRA_SECRET_GH".into(), "DUMMY-OVERRIDE-VALUE".into())];
    let document = dry_run(&f.cx_with(overridden), request())
        .await
        .expect("a plan");
    assert_eq!(
        stores(&document),
        (
            "env".to_owned(),
            "env".to_owned(),
            Some("env".to_owned()),
            Some("PANDRA_SECRET_GH".to_owned())
        ),
        "the variable that overrides it"
    );
    let json = serde_json::to_string(&document).expect("JSON");
    assert!(!json.contains("DUMMY-OVERRIDE-VALUE"), "{json}");
}

#[tokio::test]
async fn dry_run_shows_configured_sources_and_grant_problems() {
    let f = Fixture::new("").await;
    let definition = f.temp.path().join("reviewer/pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(
        r#"
[mcp-servers.github]
url = "https://api.githubcopilot.com/mcp/"
headers.Authorization = "{auth}"

[mcp-servers.github.inputs.auth]
secret = true
required = true

[mcp-servers.notes]
url = "https://notes.example/mcp"
headers.X-Region = "{region}"

[mcp-servers.notes.inputs.region]
required = true

[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"

[mcp-servers.slack.inputs.token]
secret = true
required = true
"#,
    );
    fs::write(&definition, text).expect("write pandra.toml");
    let identity = fs::canonicalize(f.temp.path().join("reviewer"))
        .expect("the project")
        .display()
        .to_string();
    // github allowed with a configured secret, notes assigned without a record, slack nothing.
    fs::write(
        f.temp.path().join("config.toml"),
        format!(
            "[secrets.gh]\ncommand = \"gh auth token\"\n\n[mcp.gh-work]\ninputs.auth = {{ secret = \"gh\", format = \"Bearer {{}}\" }}\n\n[mcp.notes-eu]\ninputs.region = \"eu\"\n\n[agents.\"{identity}\"]\nmcp.github = \"gh-work\"\nmcp.notes = \"notes-eu\"\n\n[allowed-servers.\"{identity}\".github]\ninputs = {{ auth = {{ secret = \"gh\", format = \"Bearer {{}}\" }} }}\nurl = \"https://api.githubcopilot.com/mcp/\"\n"
        ),
    )
    .expect("write the configuration");
    // On a terminal, so that only the dry run's own rule keeps it from asking.
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let cx = ContextBuilder::new(f.temp.path().join("reviewer"))
        .env(f.cx.env_vars())
        .pandra_bin(workspace_bin("pandra"))
        .options(ContextOptions {
            config_file: Some(f.temp.path().join("config.toml")),
            interaction: Interaction::Terminal,
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set")
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let document = dry_run(&cx, request()).await.expect("a plan");

    assert_eq!(prompter.asked(), [], "a dry run asks nothing");
    let github = &document.plan.mcp_servers[0];
    assert_eq!(github.configuration.as_deref(), Some("gh-work"));
    let source = serde_json::to_value(&github.inputs[0].source).expect("JSON");
    assert_eq!(source["kind"], "secret");
    assert_eq!(source["secret"], "gh");
    assert_eq!(source["store"], "command");
    assert_eq!(source["reference"], "gh auth token");
    assert_eq!(source["format"], "Bearer {}");
    assert_eq!(source["delivery"], "proxy");
    assert_eq!(source["origin"]["kind"], "file");
    assert_eq!(source["value"], serde_json::Value::Null);
    let codes: Vec<IssueCode> = document
        .problems
        .iter()
        .map(|problem| problem.issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::InputMissing], "slack's token");

    // Only missing inputs left, which a run would ask for: the dry run still asks nothing.
    fs::write(
        f.temp.path().join("config.toml"),
        "[mcp.notes-eu]\ninputs.region = \"eu\"\n",
    )
    .expect("write the configuration");
    let document = dry_run(&cx, request()).await.expect("a plan");
    assert_eq!(prompter.asked(), [], "a dry run asks nothing");
    assert!(
        document
            .problems
            .iter()
            .all(|problem| problem.issue.code == IssueCode::InputMissing),
        "{:?}",
        document.problems
    );
}
