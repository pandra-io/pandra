//! `pandra config mcp set` on the command line: the spec's lines on standard output, the other
//! agents that must allow a shared configuration again, and the JSON document.

use crate::common;

use std::fs;

use common::{Sandbox, assert_valid, json, text};
use pandra_test_support::MissingPackages;

use crate::add_mcp::{lookup_env, printed_step};

use crate::runs;

/// A remote `slack` with a secret `token` and a plain `tenant`.
const SERVERS: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true
"#;

#[test]
fn mcp_set_prints_the_spec_lines() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("notifier");
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(&project, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        out
    };
    pandra(&["init"]);
    let definition = project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("read pandra.toml");
    definition_text.push_str(SERVERS);
    fs::write(&definition, definition_text).expect("write pandra.toml");
    pandra(&["build", "--name", "notifier"]);
    // A copy of the project, whose build keeps `notifier` and holds the same package.
    let copy = sandbox.project("reporter");
    for file in ["pandra.toml", "instructions.md"] {
        fs::copy(project.join(file), copy.join(file)).expect("copy the project");
    }
    let out = sandbox.pandra(&copy, ["build", "--name", "reporter"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // Written by hand: `config secret set --1password` checks for `op`, which a test has not.
    let config_dir = sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&config_dir).expect("create the configuration directory");
    fs::write(
        config_dir.join("config.toml"),
        "[secrets.slack-token]\n1password = \"op://Work/Slack/token\"\n",
    )
    .expect("write the configuration");

    let set = |agent: &str, tenant: &str| {
        let value = format!("tenant={tenant}");
        pandra(&[
            "config",
            "mcp",
            "set",
            "slack-work",
            "--agent",
            agent,
            "--server",
            "slack",
            "--secret",
            "token=slack-token",
            "--value",
            &value,
            "--yes",
        ])
    };
    let first = set("notifier", "T0123");
    pandra(&[
        "config",
        "mcp",
        "use",
        "slack-work",
        "--agent",
        "reporter",
        "--server",
        "slack",
        "--yes",
    ]);
    // A value with `=` keeps it: the pair splits at the first `=`.
    let shared = set("notifier", "T=9999");

    let replaced = pandra(&[
        "config",
        "mcp",
        "set",
        "corp-slack",
        "--agent",
        "notifier",
        "--server",
        "slack",
        "--url",
        "https://slack.corp.example/mcp",
        "--header",
        "Authorization={token}",
        "--secret",
        "token=slack-token",
        "--yes",
    ]);
    runs::assert_snapshot(
        "mcp-set.txt",
        &format!(
            "{}---\n{}---\n{}",
            text(&first.stdout),
            text(&shared.stdout),
            text(&replaced.stdout)
        ),
    );
    let out = pandra(&[
        "config",
        "mcp",
        "set",
        "slack-work",
        "--agent",
        "notifier",
        "--server",
        "slack",
        "--yes",
        "--json",
    ]);
    let document = json(&out);
    assert_valid("mcp-set.schema.json", &document);
}

#[test]
fn mcp_unuse_prints_what_it_removed() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = dir.join("config/pandra/config.toml");
    let write = |text: &str| {
        fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
        fs::write(&file, text).expect("write the configuration");
    };
    let unuse = |agent: &str, server: &str, json: &[&str]| {
        let args = [
            "config", "mcp", "unuse", "--agent", agent, "--server", server,
        ];
        let out = sandbox.pandra(dir, args.iter().chain(json), &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        out
    };
    write(
        "[mcp.slack-work]\ninputs.tenant-id = \"T1\"\n\n\
         [agents.\"ghcr.io/acme/notifier\"]\nmcp.slack = \"slack-work\"\n\n\
         [agents.\"ghcr.io/acme/b\"]\nmcp.slack = \"slack-work\"\n",
    );
    for stderr in [
        "removed agents.\"ghcr.io/acme/notifier\".mcp.slack = \"slack-work\"\n",
        "agents.\"ghcr.io/acme/notifier\".mcp.slack is not set\n",
    ] {
        let out = unuse("ghcr.io/acme/notifier", "slack", &[]);
        assert_eq!(
            (text(&out.stdout).as_str(), text(&out.stderr).as_str()),
            ("", stderr)
        );
    }
    for document in [
        serde_json::json!({"schema_version": "1.0", "agent": "ghcr.io/acme/b", "removed": "slack-work", "warnings": []}),
        serde_json::json!({"schema_version": "1.0", "agent": "ghcr.io/acme/b", "removed": null, "warnings": []}),
    ] {
        let out = unuse("ghcr.io/acme/b", "slack", &["--json"]);
        assert_eq!(text(&out.stderr), "");
        let shown = json(&out);
        assert_valid("mcp-unuse.schema.json", &shown);
        assert_eq!(shown, document);
    }

    // A server name that is not a bare key is written as TOML quotes it, once.
    for (key, server, stderr) in [
        (
            r#"mcp."slack.work""#,
            "slack.work",
            r#"removed agents."ghcr.io/acme/notifier".mcp."slack.work" = "slack-work""#,
        ),
        (
            r#"mcp."s\\\"l""#,
            r#"s\"l"#,
            r#"removed agents."ghcr.io/acme/notifier".mcp."s\\\"l" = "slack-work""#,
        ),
    ] {
        write(&format!(
            "[mcp.slack-work]\ninputs.tenant-id = \"T1\"\n\n\
             [agents.\"ghcr.io/acme/notifier\"]\n{key} = \"slack-work\"\n"
        ));
        let out = unuse("ghcr.io/acme/notifier", server, &[]);
        assert_eq!(
            (text(&out.stdout).as_str(), text(&out.stderr).as_str()),
            ("", format!("{stderr}\n").as_str()),
            "{server}"
        );
    }
}

/// The step of a package the public registry lacks, run as printed with a version, writes the
/// replacement without a lookup.
#[test]
fn the_version_step_runs_as_printed() {
    let registries = MissingPackages::start();
    let env = lookup_env(&registries);
    let env: Vec<(&str, &str)> = env.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let sandbox = Sandbox::new();
    let project = sandbox.project("notifier");
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(&project, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    };
    pandra(&["init"]);
    let definition = project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("read pandra.toml");
    definition_text.push_str("\n[mcp-servers.notes]\nurl = \"https://mcp.example.com/notes\"\n");
    fs::write(&definition, definition_text).expect("write pandra.toml");
    pandra(&["build", "--name", "notifier"]);

    let failed = [
        "config",
        "mcp",
        "set",
        "notes-private",
        "--agent",
        "notifier",
        "--server",
        "notes",
        "--package",
        "npm:@acme/notes-mcp",
        "--server-env",
        "NOTES_MODE=test",
        "--json",
        "--",
        "--verbose",
    ];
    let json_out = sandbox.pandra(&project, failed, &env);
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
                "command": "pandra config mcp set notes-private --agent notifier --server notes --package npm:@acme/notes-mcp@VERSION --server-env NOTES_MODE=test -- --verbose",
                "needs_user": true,
                "description": "give the exact version of a package from another registry"
            }])
        )
    );

    let human: Vec<&str> = failed.into_iter().filter(|arg| *arg != "--json").collect();
    let out = sandbox.pandra(&project, human, &env);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    runs::assert_snapshot("config-mcp-set-not-found.txt", &text(&out.stderr));
    let file = sandbox.root.path().join("config/pandra/config.toml");
    assert!(!file.exists(), "nothing written");
    let tunnels = registries.tunnels();

    let step: Vec<String> = printed_step(&text(&out.stderr))
        .into_iter()
        .map(|arg| arg.replace("VERSION", "1.0.0"))
        .collect();
    let out = sandbox.pandra(&project, step, &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let configuration = fs::read_to_string(&file).expect("read the configuration");
    assert!(
        configuration.contains(
            "[mcp.notes-private]\npackage = \"npm\"\nname = \"@acme/notes-mcp\"\nversion = \"1.0.0\"\nargs = [\"--verbose\"]\nenv.NOTES_MODE = \"test\"\n"
        ),
        "{configuration}"
    );
    assert_eq!(registries.tunnels(), tunnels, "no lookup");
}
