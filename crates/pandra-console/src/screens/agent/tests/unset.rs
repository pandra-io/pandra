//! `U` on an agent's parts: the key of the agent's own table, or of a part it names, taken back
//! through the save pop-up, and a row whose value another table sets named instead.

use ratatui::crossterm::event::KeyCode;

use super::{SLACK, choose, opened, to_row};
use crate::app::App;
use crate::testing::{file, idle, key, notifier, settle, wait_until};

/// The bottom line of the console drawn on 160 by 60.
fn bottom(app: &mut App) -> String {
    crate::testing::lines(&crate::testing::drawn(app, 160, 60))
        .pop()
        .expect("a bottom line")
}

/// The server's record in `[allowed-servers]` of the configuration `own` with `tenant` and
/// `token`.
const ALLOWED: &str = "[allowed-servers.notifier.slack]\ninputs = { tenant = { value = \"T2\" }, token = { secret = \"tok\" } }\nurl = \"https://mcp.slack.com/mcp\"\n";

#[test]
fn u_unsets_the_rows_own_key() {
    let server = format!(
        "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = {{ secret = \"tok\" }}\ninputs.tenant = \"T2\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n\n{ALLOWED}"
    );
    // Each row: its name, the file, the tree's row, the command, and the file after the save.
    let rows = [
        (
            "own_target",
            "[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n"
                .to_owned(),
            "Target",
            "pandra config unset --agent notifier target",
            "[targets.work]\nharness = \"claude-code\"\n",
        ),
        (
            "configuration",
            server,
            "Configuration",
            "pandra config unset --agent notifier mcp.slack",
            "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n",
        ),
        (
            "variable",
            "[agents.notifier]\nenv.SLACK_CHANNEL = \"#a\"\n".to_owned(),
            "SLACK_CHANNEL",
            "pandra config unset --agent notifier env.SLACK_CHANNEL",
            "",
        ),
        (
            "credential",
            "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[agents.notifier]\ntarget = \"work\"\n".to_owned(),
            "Credential",
            "pandra config unset targets.work.env.ANTHROPIC_API_KEY",
            "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n",
        ),
    ];
    for (name, config, label, command, saved) in rows {
        let sandbox = notifier(SLACK);
        sandbox.config(&config);
        let mut app = opened(&sandbox);
        to_row(&mut app, label);
        app.key(key(KeyCode::Char('U')));
        wait_until(&mut app, |shown| shown.contains(command));
        assert_eq!(file(&sandbox), config, "{name}: nothing before the save");
        app.key(key(KeyCode::Esc));
        idle(&mut app);
        assert_eq!(file(&sandbox), config, "{name}: nothing after Escape");
        app.key(key(KeyCode::Char('U')));
        wait_until(&mut app, |shown| shown.contains(command));
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(file(&sandbox), saved, "{name}");
    }
}

/// [`SLACK`] whose server also takes an optional `region`.
const REGION: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"
headers.X-Region = "{region}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true

[mcp-servers.slack.inputs.region]
required = false
"#;

#[test]
fn u_on_an_input_allows_the_server_again() {
    let config = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\ninputs.region = \"eu\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n\n[allowed-servers.notifier.slack]\ninputs = { region = { value = \"eu\" }, tenant = { value = \"T2\" }, token = { secret = \"tok\" } }\nurl = \"https://mcp.slack.com/mcp\"\n";
    // Each row: its name, the input, whether the save allows the server, and the file after.
    let rows = [
        (
            "optional_allowed",
            "region",
            Some(true),
            "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n\n[allowed-servers.notifier.slack]\ninputs = { tenant = { value = \"T2\" }, token = { secret = \"tok\" } }\nurl = \"https://mcp.slack.com/mcp\"\n".to_owned(),
        ),
        ("optional_declined", "region", Some(false), config.to_owned()),
        (
            "required",
            "tenant",
            None,
            config.replace("inputs.tenant = \"T2\"\n", ""),
        ),
        // A secret's input, whose row links to the secret: the secret stays defined.
        (
            "required_secret",
            "token",
            None,
            config.replace("inputs.token = { secret = \"tok\" }\n", ""),
        ),
    ];
    for (name, input, allow, saved) in rows {
        let sandbox = notifier(REGION);
        sandbox.config(config);
        let mut app = opened(&sandbox);
        to_row(&mut app, input);
        app.key(key(KeyCode::Char('U')));
        let command = format!("pandra config unset mcp.own.inputs.{input}");
        wait_until(&mut app, |shown| shown.contains(&command));
        let asked = crate::testing::popup_lines(&mut app, 160, 60).join("\n");
        match allow {
            Some(true) => {
                assert!(asked.contains("● Don't allow"), "{name}: {asked}");
                crate::testing::confirm(&mut app);
            }
            Some(false) => {
                assert!(asked.contains("● Don't allow"), "{name}: {asked}");
                app.key(key(KeyCode::Enter));
            }
            None => {
                assert!(!asked.contains("Allow it?"), "{name}: {asked}");
                app.key(key(KeyCode::Enter));
            }
        }
        idle(&mut app);
        assert_eq!(file(&sandbox), saved, "{name}");
    }
}

/// A server `slack` and a server `alerts`, each with its own URL and only an optional `region`.
const TWO_REGIONS: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.X-Region = "{region}"

[mcp-servers.slack.inputs.region]
required = false

[mcp-servers.alerts]
url = "https://alerts.example.test/mcp"
headers.X-Region = "{region}"

[mcp-servers.alerts.inputs.region]
required = false
"#;

#[test]
fn u_on_a_shared_part_from_the_tree_asks_whether_to_copy() {
    let record = |agent: &str, server: &str, url: &str| {
        format!(
            "[allowed-servers.{agent}.{server}]\ninputs = {{ region = {{ value = \"eu\" }} }}\nurl = \"{url}\"\n"
        )
    };
    let inputs = format!(
        "[mcp.own]\ninputs.region = \"eu\"\n\n[agents.notifier]\nmcp.slack = \"own\"\nmcp.alerts = \"own\"\n\n[agents.other]\nmcp.slack = \"own\"\n\n{}\n{}\n{}",
        record("notifier", "slack", "https://mcp.slack.com/mcp"),
        record("notifier", "alerts", "https://alerts.example.test/mcp"),
        record("other", "slack", "https://mcp.slack.com/mcp"),
    );
    // Each row: its name, the package, the file, the tree's row and the server above it, the
    // question's part, the copy's row, whether the save allows the copy, and the tables the file
    // holds after the copy.
    let rows = [
        (
            "credential",
            SLACK,
            "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[agents.notifier]\ntarget = \"work\"\n\n[agents.other]\ntarget = \"work\"\n".to_owned(),
            ("Credential", None),
            "work",
            "Copy it as a new target for notifier",
            false,
            vec![
                "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n",
                "[targets.work-2]\nharness = \"claude-code\"\n",
                "[agents.notifier]\ntarget = \"work-2\"\n",
                "[agents.other]\ntarget = \"work\"\n",
            ],
        ),
        (
            "input",
            TWO_REGIONS,
            inputs,
            ("region", Some("MCP server alerts")),
            "own",
            "Copy it as a new MCP configuration for notifier",
            true,
            vec![
                "[mcp.own]\ninputs.region = \"eu\"\n",
                "[mcp.own-2]\n",
                "[agents.notifier]\nmcp.slack = \"own\"\nmcp.alerts = \"own-2\"\n",
                "[agents.other]\nmcp.slack = \"own\"\n",
                // Allowed again with what the copy gives it.
                "[allowed-servers.notifier.alerts]\nurl = \"https://alerts.example.test/mcp\"\n",
            ],
        ),
    ];
    for (name, package, config, (label, under), part, copy, allows, held) in rows {
        let sandbox = notifier(package);
        sandbox.project("other", package);
        sandbox.config(&config);
        let mut app = opened(&sandbox);
        crate::testing::select_row(&mut app, "notifier");
        match under {
            // The input's row under the server's, the second server's rows after the first's.
            Some(server) => {
                to_row(&mut app, server);
                for _ in 0..2 {
                    app.key(key(KeyCode::Down));
                }
            }
            None => to_row(&mut app, label),
        }
        app.key(key(KeyCode::Char('U')));
        let question =
            format!("2 agents use {part}. Change it for all of them, or copy it for notifier?");
        wait_until(&mut app, |shown| shown.contains(&question));
        app.key(key(KeyCode::Esc));
        idle(&mut app);
        assert_eq!(file(&sandbox), config, "{name}: written after Escape");
        app.key(key(KeyCode::Char('U')));
        wait_until(&mut app, |shown| shown.contains(&question));
        choose(&mut app, copy);
        wait_until(&mut app, |shown| {
            shown.contains("The same change from a shell")
        });
        let asked = crate::testing::popup_lines(&mut app, 160, 60).join("\n");
        assert_eq!(asked.contains("● Don't allow"), allows, "{name}: {asked}");
        if allows {
            crate::testing::confirm(&mut app);
        } else {
            app.key(key(KeyCode::Enter));
        }
        settle(&mut app);
        let written = file(&sandbox);
        for table in held {
            let header = table.lines().next().expect("a header");
            assert_eq!(
                crate::testing::table(&written, header).as_deref(),
                Some(table),
                "{name}\n{written}"
            );
        }
    }
}

#[test]
fn u_on_a_row_without_a_key_says_why() {
    let target = "[targets.work]\nharness = \"claude-code\"\n";
    // Each row: its name, the package, the file, the tree's row, and what the bottom line says.
    let rows = [
        ("status", SLACK, String::new(), "Status", "Nothing to unset"),
        (
            "harness",
            SLACK,
            format!("{target}\n[agents.notifier]\ntarget = \"work\"\n"),
            "Harness",
            "Nothing to unset",
        ),
        (
            "default_target",
            SLACK,
            format!("{target}\n[defaults]\ntarget = \"work\"\n"),
            "Target",
            "work comes from defaults.target (0 settings)",
        ),
        (
            "default_input",
            DEFAULTED,
            "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\n\n[agents.notifier]\nmcp.slack = \"own\"\n".to_owned(),
            "tenant",
            "Nothing to unset",
        ),
        (
            "defaults_backend",
            SLACK,
            "[defaults]\nbackend = \"vm\"\n".to_owned(),
            "Backend",
            "vm comes from defaults.backend (0 settings)",
        ),
        (
            "defaults_env",
            SLACK,
            "[defaults.env]\nSLACK_CHANNEL = \"#a\"\n".to_owned(),
            "SLACK_CHANNEL",
            "SLACK_CHANNEL comes from defaults.env.SLACK_CHANNEL (0 settings)",
        ),
        (
            "harness_env",
            SLACK,
            "[targets.work]\nharness = \"claude-code\"\n\n[harnesses.claude-code]\nenv.SLACK_CHANNEL = \"#a\"\n\n[agents.notifier]\ntarget = \"work\"\n".to_owned(),
            "SLACK_CHANNEL",
            "SLACK_CHANNEL comes from harnesses.claude-code.env.SLACK_CHANNEL",
        ),
        (
            "target_env",
            SLACK,
            "[targets.work]\nharness = \"claude-code\"\nenv.SLACK_CHANNEL = \"#a\"\n\n[agents.notifier]\ntarget = \"work\"\n".to_owned(),
            "SLACK_CHANNEL",
            "SLACK_CHANNEL comes from targets.work.env.SLACK_CHANNEL",
        ),
    ];
    for (name, package, config, label, said) in rows {
        let sandbox = notifier(package);
        sandbox.config(&config);
        let mut app = opened(&sandbox);
        to_row(&mut app, label);
        let line = bottom(&mut app);
        assert!(line.contains("enter "), "{name}: {line}");
        assert!(!line.contains("U unset"), "{name}: {line}");
        app.key(key(KeyCode::Char('U')));
        idle(&mut app);
        // The message whole, then the keys after their gap.
        assert!(
            bottom(&mut app).starts_with(&format!("{said}  ")),
            "{name}: {}",
            bottom(&mut app)
        );
        assert!(app.stack.is_empty(), "{name}: a pop-up opened");
        assert_eq!(file(&sandbox), config, "{name}");
    }
    let sandbox = notifier(SLACK);
    sandbox.config(&format!("{target}\n[agents.notifier]\ntarget = \"work\"\n"));
    let mut app = opened(&sandbox);
    to_row(&mut app, "Target");
    let line = bottom(&mut app);
    assert!(line.contains("U unset"), "{line}");
}

/// [`SLACK`] whose `tenant` has a default.
const DEFAULTED: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true
default = "T0"
"#;
