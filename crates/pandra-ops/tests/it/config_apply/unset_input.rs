//! An MCP configuration's input unset for an agent's server that uses it: the server is allowed
//! again exactly when `config mcp use` would accept it on the file the save leaves.

use std::fs;

use pandra_ops::{ConfigChange, McpUseRequest, PartKind, Scope, UnsetRequest};

use super::{Fixture, SERVERS};

/// The agent's server `slack` with an input of each kind a row unsets: `token`, a required secret;
/// `tenant`, required without a default; `team`, required with a default; `region`, optional.
const DECLARED: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"
headers.X-Team = "{team}"
headers.X-Region = "{region}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true

[mcp-servers.slack.inputs.team]
required = true
default = "core"

[mcp-servers.slack.inputs.region]
required = false
"#;

/// The configuration `a-slack` with every input of [`DECLARED`] but those of `without`, assigned
/// to the server without a record.
fn assigned(without: &str) -> String {
    let inputs = [
        ("token", "{ secret = \"tok\" }"),
        ("tenant", "\"T0123\""),
        ("team", "\"T-core-x\""),
        ("region", "\"R-eu\""),
    ]
    .into_iter()
    .filter(|(input, _)| *input != without)
    .map(|(input, value)| format!("inputs.{input} = {value}\n"))
    .collect::<Vec<_>>()
    .concat();
    format!(
        "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.a-slack]\n{inputs}\n[agents.\"notifier\"]\nmcp.slack = \"a-slack\"\n"
    )
}

/// `config mcp use a-slack` for the server, which writes its record.
fn use_it() -> ConfigChange {
    ConfigChange::McpUse(McpUseRequest {
        name: "a-slack".to_owned(),
        agent: "notifier".to_owned(),
        server: "slack".to_owned(),
    })
}

/// The unset of `input` of `a-slack`, then its assignment when `config mcp use` accepts it.
fn unset_then_use(input: &str) -> Vec<ConfigChange> {
    vec![
        ConfigChange::Unset(UnsetRequest {
            scope: Scope::Root,
            key: format!("mcp.a-slack.inputs.{input}"),
        }),
        ConfigChange::McpUseWhenAccepted(McpUseRequest {
            name: "a-slack".to_owned(),
            agent: "notifier".to_owned(),
            server: "slack".to_owned(),
        }),
    ]
}

/// The server's record, the lines of its table as written.
fn records(text: &str) -> Option<String> {
    let (_, record) = text.split_once("[allowed-servers.\"notifier\".slack]\n")?;
    Some(
        record
            .lines()
            .take_while(|line| !line.starts_with('['))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// A row of [`an_unset_allows_again_as_config_mcp_use_would`].
struct Row {
    name: &'static str,
    /// The file before, and whether a `config mcp use` allows its server first.
    file: String,
    allowed: bool,
    input: &'static str,
    /// The servers the preview allows, and the words of its last command after `config`.
    servers: &'static [&'static str],
    command: &'static [&'static str],
    /// Whether the save leaves the records as they were.
    records_kept: bool,
}

#[tokio::test]
async fn an_unset_allows_again_as_config_mcp_use_would() {
    const USE: &[&str] = &[
        "mcp", "use", "a-slack", "--agent", "notifier", "--server", "slack",
    ];
    const SET: &[&str] = &["set", "--agent", "notifier", "mcp.slack", "a-slack"];
    let rows = [
        Row {
            name: "optional",
            file: assigned(""),
            allowed: true,
            input: "region",
            servers: &["slack"],
            command: USE,
            records_kept: false,
        },
        Row {
            name: "required",
            file: assigned(""),
            allowed: true,
            input: "tenant",
            servers: &[],
            command: SET,
            records_kept: true,
        },
        Row {
            name: "required_with_default",
            file: assigned(""),
            allowed: true,
            input: "team",
            servers: &["slack"],
            command: USE,
            records_kept: false,
        },
        Row {
            name: "required_secret",
            file: assigned(""),
            allowed: true,
            input: "token",
            servers: &[],
            command: SET,
            records_kept: true,
        },
        Row {
            name: "other_missing",
            file: assigned("tenant"),
            allowed: false,
            input: "region",
            servers: &[],
            command: SET,
            records_kept: true,
        },
        // The missing input was given a value after a form read the file, before the check.
        Row {
            name: "filled_since",
            file: assigned(""),
            allowed: false,
            input: "region",
            servers: &["slack"],
            command: USE,
            records_kept: false,
        },
    ];
    for row in rows {
        check_row(row).await;
    }
}

/// Checks and saves [`unset_then_use`] of `row`'s input on `row`'s file, and compares the preview
/// and the saved file with the row.
async fn check_row(row: Row) {
    let f = Fixture::new("").await;
    let definition = f.project().join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(&definition, text.replace(SERVERS, DECLARED)).expect("write pandra.toml");
    f.build_as("notifier").await;
    fs::write(f.file(), &row.file).expect("write the configuration");
    if row.allowed {
        f.save(vec![use_it()]).await.expect("allowed");
    }
    let before = records(&f.text());

    let preview = f.check(unset_then_use(row.input)).await;
    f.apply(
        unset_then_use(row.input),
        pandra_ops::ApplyMode::Save,
        Some(preview.reviewed.clone()),
    )
    .await
    .unwrap_or_else(|error| panic!("{}: {error}", row.name));

    let servers: Vec<&str> = preview
        .reviewed
        .servers
        .iter()
        .map(|view| view.server.as_str())
        .collect();
    assert_eq!(servers, row.servers, "{}", row.name);
    let last = preview.commands.last().expect("a command").args();
    let config = last
        .iter()
        .position(|word| word == "config")
        .expect("a config command");
    assert_eq!(&last[config + 1..], row.command, "{}", row.name);
    let text = f.text();
    assert_eq!(
        records(&text) == before,
        row.records_kept,
        "{}: {text}",
        row.name
    );
    assert!(
        !text.contains(&format!("inputs.{} =", row.input)),
        "{}: {text}",
        row.name
    );
}

#[tokio::test]
async fn the_commands_of_an_unset_on_a_copy_write_what_the_save_writes() {
    // Each row: the inputs the shared configuration lacks, whether notifier's server is allowed
    // first, and the input the copy for notifier unsets.
    let rows = [
        ("optional", "", true, "region"),
        ("required", "", true, "tenant"),
        // No record before, so a command that allowed the copy's values would leave one.
        ("required_never_allowed", "", false, "tenant"),
        ("other_missing", "tenant", false, "region"),
    ];
    for (row, without, allowed, input) in rows {
        let f = Fixture::new("").await;
        let definition = f.project().join("pandra.toml");
        let text = fs::read_to_string(&definition).expect("read pandra.toml");
        fs::write(&definition, text.replace(SERVERS, DECLARED)).expect("write pandra.toml");
        f.build_as("notifier").await;
        f.build_as("reporter").await;
        let file = format!(
            "{}\n[agents.\"reporter\"]\nmcp.slack = \"a-slack\"\n",
            assigned(without)
        );
        fs::write(f.file(), file).expect("write the configuration");
        if allowed {
            f.save(vec![use_it()]).await.expect("allowed");
        }
        let changes = || {
            vec![
                ConfigChange::Copy {
                    part: PartKind::Mcp {
                        agent: "notifier".to_owned(),
                        server: "slack".to_owned(),
                    },
                    from: "a-slack".to_owned(),
                    to: "a-slack-2".to_owned(),
                },
                ConfigChange::Unset(UnsetRequest {
                    scope: Scope::Root,
                    key: format!("mcp.a-slack-2.inputs.{input}"),
                }),
                ConfigChange::McpUseWhenAccepted(McpUseRequest {
                    name: "a-slack-2".to_owned(),
                    agent: "notifier".to_owned(),
                    server: "slack".to_owned(),
                }),
            ]
        };

        let (by_commands, saved) = f.commands_and_save(changes).await;

        // The commands write a secret's keys dotted where the save copies its inline table, so
        // the two files are compared as the values they hold.
        let read = |text: &str| -> serde_json::Value {
            toml_edit::de::from_str(text).expect("a TOML document")
        };
        assert_eq!(read(&by_commands), read(&saved), "{row}: {by_commands}");
    }
}
