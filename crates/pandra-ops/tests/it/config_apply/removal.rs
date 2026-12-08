//! A removal in a list, as the console's `x` builds it with `--force`: its command carries
//! `--force` only for a part in use, and writes what the save writes; a removed secret's keychain
//! item goes after the file.

use pandra_ops::{ChangeGroup, ConfigChange, Force, McpSetRequest, TargetRemoveRequest};
use pandra_protocol::{CommandLine, IssueCode};

use super::rows::{group, removed};
use super::{Fixture, name, secret_env, slack};

/// One row: the file, the changes saved before, the removal, the command after
/// `pandra --config-file FILE`, and the preview's groups: the removed part and each part or agent
/// whose key named it.
struct Row {
    name: &'static str,
    file: &'static str,
    setup: fn() -> Vec<ConfigChange>,
    removal: fn() -> ConfigChange,
    command: &'static str,
    groups: fn() -> Vec<ChangeGroup>,
}

fn remove_target() -> ConfigChange {
    ConfigChange::TargetRemove(TargetRemoveRequest {
        name: "work".to_owned(),
        force: Force::Yes,
    })
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn removing_a_part_in_use_writes_what_its_command_writes() {
    let rows = [
        Row {
            name: "a target",
            file: "[targets.work]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"work\"\n\n[agents.\"notifier\"]\ntarget = \"work\"\n",
            setup: Vec::new,
            removal: remove_target,
            command: "config target remove work --force",
            groups: || {
                vec![
                    group(
                        "Target",
                        "work",
                        Some("(removed)"),
                        vec![removed("harness", "claude-code")],
                    ),
                    group("Agent", "notifier", None, vec![removed("target", "work")]),
                    group("Defaults", "", None, vec![removed("target", "work")]),
                ]
            },
        },
        Row {
            name: "a secret",
            file: "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack]\ninputs.token = { secret = \"tok\" }\n\n[agents.\"notifier\"]\nmcp.slack = \"slack\"\n",
            setup: Vec::new,
            removal: || ConfigChange::SecretRemove(name("tok"), Force::Yes),
            command: "config secret remove tok --force",
            groups: || {
                vec![
                    group(
                        "Secret",
                        "tok",
                        Some("(removed)"),
                        vec![removed("store", "env TOK")],
                    ),
                    group(
                        "MCP configuration",
                        "slack",
                        None,
                        vec![removed("token", "secret tok")],
                    ),
                ]
            },
        },
        Row {
            name: "an MCP configuration",
            file: "",
            setup: || {
                vec![
                    secret_env("tok", "TOK"),
                    ConfigChange::McpSet(McpSetRequest {
                        secrets: vec![("token".to_owned(), name("tok"))],
                        ..slack("slack", &[("tenant", "T0123")])
                    }),
                ]
            },
            removal: || ConfigChange::McpRemove("slack".to_owned(), Force::Yes),
            command: "config mcp remove slack --force",
            groups: || {
                vec![
                    group(
                        "MCP configuration",
                        "slack",
                        Some("(removed)"),
                        vec![
                            removed("tenant", "\"T0123\""),
                            removed("token", "secret tok"),
                        ],
                    ),
                    group(
                        "Agent",
                        "notifier",
                        None,
                        vec![removed("MCP server slack", "uses slack, allowed")],
                    ),
                ]
            },
        },
        Row {
            name: "a target nothing names",
            file: "[targets.work]\nharness = \"claude-code\"\n",
            setup: Vec::new,
            removal: remove_target,
            command: "config target remove work",
            groups: || {
                vec![group(
                    "Target",
                    "work",
                    Some("(removed)"),
                    vec![removed("harness", "claude-code")],
                )]
            },
        },
    ];
    for row in rows {
        let f = Fixture::new(row.file).await;
        f.save((row.setup)()).await.expect(row.name);

        let preview = f.check(vec![(row.removal)()]).await;

        let file = f.file().display().to_string();
        let commands: Vec<String> = preview.commands.iter().map(CommandLine::render).collect();
        assert_eq!(
            commands,
            [format!("pandra --config-file {file} {}", row.command)],
            "{}",
            row.name
        );
        assert_eq!(preview.changes, (row.groups)(), "{}", row.name);
        let (by_commands, saved) = f.commands_and_save(|| vec![(row.removal)()]).await;
        assert_eq!(by_commands, saved, "{}", row.name);
    }
}

/// A removed secret's keychain item: the file, the preview's mark, the accounts `security`
/// deletes, and the warnings' codes after the save.
struct KeychainRow {
    name: &'static str,
    file: &'static str,
    mark: &'static str,
    deleted: &'static [&'static str],
    warnings: &'static [IssueCode],
}

#[tokio::test]
async fn a_save_deletes_a_removed_secrets_keychain_item_after_the_file() {
    let rows = [
        KeychainRow {
            name: "the item",
            file: "[secrets.tok]\nkeychain = { service = \"pandra\", account = \"tok\" }\n",
            mark: "(removed) and its value in the OS keychain",
            deleted: &["tok"],
            warnings: &[],
        },
        KeychainRow {
            name: "an item another secret names",
            file: "[secrets.tok]\nkeychain = { service = \"pandra\", account = \"tok\" }\n\n[secrets.also]\nkeychain = { service = \"pandra\", account = \"tok\" }\n",
            mark: "(removed)",
            deleted: &[],
            warnings: &[],
        },
        KeychainRow {
            name: "an item whose deletion fails",
            file: "[secrets.tok]\nkeychain = { service = \"pandra\", account = \"locked\" }\n",
            mark: "(removed) and its value in the OS keychain",
            deleted: &["locked"],
            warnings: &[IssueCode::SecretUnreadable],
        },
    ];
    for row in rows {
        let f = Fixture::new(row.file).await;
        let removal = || vec![ConfigChange::SecretRemove(name("tok"), Force::Yes)];

        let preview = f.check(removal()).await;
        let saved = f.save(removal()).await.expect(row.name);

        let headings: Vec<(&str, &str, Option<&str>)> = preview
            .changes
            .iter()
            .map(|group| (group.kind, group.name.as_str(), group.mark.as_deref()))
            .collect();
        assert_eq!(
            headings[0],
            ("Secret", "tok", Some(row.mark)),
            "{}",
            row.name
        );
        // Each deletion, with the file as it was when the deletion ran: already saved.
        let deletes: Vec<(String, Option<String>)> = f
            .base
            .keychain()
            .calls()
            .into_iter()
            .filter(|call| call.argv[1] == "delete-generic-password")
            .map(|call| (call.argv[1..].join(" "), call.observed))
            .collect();
        let expected: Vec<(String, Option<String>)> = row
            .deleted
            .iter()
            .map(|account| {
                (
                    format!("delete-generic-password -s pandra -a {account}"),
                    Some(f.text()),
                )
            })
            .collect();
        assert_eq!(deletes, expected, "{}", row.name);
        let codes: Vec<IssueCode> = saved.warnings.iter().map(|issue| issue.code).collect();
        assert_eq!(codes, row.warnings, "{}", row.name);
        assert!(
            !f.text().contains("[secrets.tok]"),
            "{}: {}",
            row.name,
            f.text()
        );
    }
}
