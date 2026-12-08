//! `pandra config show --agent` and removed `config setup` options on the command line: the
//! human layouts, the JSON document against its schema, and missing-input remediation.

use crate::common;

use std::fs;

use common::{Sandbox, assert_valid, json, text};

use crate::runs;

/// A remote `slack` with a secret `token` and a plain `tenant`, and a required variable.
const DEFINITION: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true

[mcp-servers.notes]
url = "https://notes.example.com/mcp"

[env.REGION]
required = true

[env.ZONE]
"#;

/// The project `notifier`, stored under that name, and a configuration with its secret.
fn notifier(sandbox: &Sandbox) -> std::path::PathBuf {
    let project = sandbox.project("notifier");
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(&project, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    };
    pandra(&["init"]);
    let definition = project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("read pandra.toml");
    definition_text.push_str(DEFINITION);
    fs::write(&definition, definition_text).expect("write pandra.toml");
    pandra(&["build", "--name", "notifier"]);
    let config_dir = sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&config_dir).expect("create the configuration directory");
    fs::write(
        config_dir.join("config.toml"),
        "[secrets.slack-token]\n1password = \"op://Work/Slack/token\"\n\n[mcp.notes-here]\n\n[agents.notifier]\nmcp.notes = \"notes-here\"\n",
    )
    .expect("write the configuration");
    project
}

#[test]
fn config_setup_refuses_removed_template_and_file_options() {
    let sandbox = Sandbox::new();
    let project = notifier(&sandbox);
    let cases = [
        (
            "template",
            vec!["config", "setup", "notifier", "--template"],
        ),
        (
            "file",
            vec!["config", "setup", "notifier", "--file", "setup.toml"],
        ),
    ];
    for (label, args) in cases {
        let out = sandbox.pandra(&project, args, &[]);
        assert_eq!(out.status.code(), Some(2), "{label}: {}", text(&out.stderr));
        let stderr = text(&out.stderr);
        assert!(stderr.contains("unexpected argument"), "{label}: {stderr}");
    }
}

#[test]
fn no_config_dry_run_shows_configuration_disabled_guidance() {
    let sandbox = Sandbox::new();
    let project = notifier(&sandbox);
    let out = sandbox.pandra(
        &project,
        [
            "--no-config",
            "run",
            "notifier",
            "--dry-run",
            "--prompt",
            "hi",
        ],
        &[],
    );
    assert_ne!(out.status.code(), Some(0), "{}", text(&out.stdout));
    let dry_stdout = text(&out.stdout);
    assert!(
        dry_stdout.contains(
            "configuration is disabled; run on a terminal to enter it, or enable a configuration file"
        ),
        "{dry_stdout}"
    );
    assert!(
        !dry_stdout.contains("config mcp set"),
        "no config write steps when configuration is disabled: {dry_stdout}"
    );
}

#[test]
fn missing_input_remediation_runs_and_configures_the_server() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("dasher");
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(&project, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    };
    pandra(&["init"]);
    let definition = project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("read pandra.toml");
    definition_text.push_str(
        r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true
"#,
    );
    fs::write(&definition, definition_text).expect("write pandra.toml");
    pandra(&["build", "--name", "dasher"]);

    let out = sandbox.pandra(
        &project,
        [
            "run",
            "dasher",
            "--headless",
            "--prompt",
            "hi",
            "--json",
            "--yes",
        ],
        &[],
    );
    assert_ne!(out.status.code(), Some(0), "{}", text(&out.stdout));
    let error = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("valid JSON line"))
        .find(|event| event["type"] == "error")
        .expect("error event");
    let steps = error["remediation"].as_array().expect("remediation steps");
    let commands: Vec<&str> = steps
        .iter()
        .filter_map(|step| step["command"].as_str())
        .collect();
    let secret_cmd = commands
        .iter()
        .find(|cmd| cmd.contains("config secret set"))
        .expect("expected config secret set remediation step");
    let mcp_cmd = commands
        .iter()
        .find(|cmd| cmd.contains("config mcp set"))
        .expect("expected config mcp set remediation step");

    // Run both printed commands in order after filling in only the value placeholders.
    let filled_secret = secret_cmd
        .replace("NAME", "slack-token")
        .replace("VAR", "SLACK_TOKEN");
    let secret_args = filled_secret
        .strip_prefix("pandra ")
        .expect("a pandra command")
        .split(' ');
    let out = sandbox.pandra(&project, secret_args, &[("SLACK_TOKEN", "xoxb-test")]);
    assert!(
        out.status.success(),
        "{filled_secret}: {}",
        text(&out.stderr)
    );

    let filled_mcp = mcp_cmd
        .replace("tenant=VALUE", "tenant=T0123")
        .replace("token=NAME", "token=slack-token");
    let mcp_args = filled_mcp
        .strip_prefix("pandra ")
        .expect("a pandra command")
        .split(' ');
    let out = sandbox.pandra(&project, mcp_args, &[]);
    assert!(out.status.success(), "{filled_mcp}: {}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("Allowed MCP server \"slack\" of dasher to receive its inputs"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn show_agent_layout() {
    let sandbox = Sandbox::new();
    let project = notifier(&sandbox);
    let out = sandbox.pandra(
        &project,
        [
            "config",
            "mcp",
            "set",
            "slack-work",
            "--agent",
            "notifier",
            "--server",
            "slack",
            "--secret",
            "token=slack-token",
            "--value",
            "tenant=T0123",
            "--yes",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));

    // ZONE comes only from the shell, REGION from nowhere.
    let out = sandbox.pandra(
        &project,
        ["config", "show", "--agent", "notifier"],
        &[("ZONE", "eu-1")],
    );

    assert!(out.status.success(), "{}", text(&out.stderr));
    runs::assert_snapshot("config-show-agent.txt", &text(&out.stdout));
    let out = sandbox.pandra(
        &project,
        ["config", "show", "--agent", "notifier", "--json"],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("config-show-agent.schema.json", &document);
}

#[test]
fn show_agent_shows_a_replaced_mode() {
    let sandbox = Sandbox::new();
    let project = notifier(&sandbox);
    let file = sandbox.root.path().join("config/pandra/config.toml");
    let mut written = fs::read_to_string(&file).expect("read the configuration");
    written.push_str("instructions-mode = \"replace\"\n");
    fs::write(&file, written).expect("write the configuration");

    let out = sandbox.pandra(&project, ["config", "show", "--agent", "notifier"], &[]);

    assert!(out.status.success(), "{}", text(&out.stderr));
    let expected = format!(
        "Instructions   replace the harness's built-in instructions ({}:8)\n               Built-in tool guidance and safety instructions may be left out. Enforced permissions stay as they are.\n",
        file.display()
    );
    assert!(
        text(&out.stdout).contains(&expected),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn show_agent_prints_the_target_section() {
    let sandbox = Sandbox::new();
    let project = notifier(&sandbox);
    let file = sandbox.root.path().join("config/pandra/config.toml");
    let base = fs::read_to_string(&file).expect("the configuration");
    let targets = "\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"anthropic-work\" }\n\n\
                   [targets.claude]\nharness = \"claude-code\"\n\n[secrets.anthropic-work]\nenv = \"W\"\n";
    // Each row: what the configuration adds, then the section the layout shows.
    let rows = [
        (
            "own",
            format!("{base}target = \"work\"\n{targets}"),
            "\nTarget      work (this agent)\n  Harness     claude-code\n  Credential  anthropic api-key, secret anthropic-work\n",
        ),
        (
            "default",
            format!("[defaults]\ntarget = \"claude\"\n\n{base}{targets}"),
            "\nTarget      claude (default)\n  Harness     claude-code\n\n",
        ),
        (
            "none",
            format!("{base}{targets}"),
            "\nTarget      none (Pandra picks the harness)\n\n",
        ),
    ];
    for (row, config, section) in rows {
        fs::write(&file, config).expect("write the configuration");
        let out = sandbox.pandra(&project, ["config", "show", "--agent", "notifier"], &[]);
        assert!(out.status.success(), "{row}: {}", text(&out.stderr));
        let stdout = text(&out.stdout);
        assert!(stdout.contains(section), "{row}: {stdout}");
    }
}

#[test]
fn show_agent_aligns_variables_to_full_name_width() {
    use std::fmt::Write as _;

    let sandbox = Sandbox::new();
    let project = sandbox.project("longvar");
    let out = sandbox.pandra(&project, ["init"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let definition = project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("read pandra.toml");
    let long_name = "A".repeat(300);
    let _ = write!(definition_text, "\n[env.{long_name}]\n\n[env.B]\n");
    fs::write(&definition, definition_text).expect("write pandra.toml");

    let out = sandbox.pandra(&project, ["config", "show", "--agent", "."], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let expected_short = format!("  {:<300}  not set", "B");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines.contains(&expected_short.as_str()),
        "expected state column aligned to full 300-char variable width:\n{stdout}"
    );
}
