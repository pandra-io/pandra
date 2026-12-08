//! `pandra config mcp unuse`: what it removes with an assignment, and what it leaves.

use pandra_ops::{McpUnuseRequest, config_mcp_unuse};

use crate::config_common::{self, EXAMPLE, Setup, example_with};

/// A row of [`unuse_removes_the_assignment_and_its_allowance`]: its name, the file, the agent and
/// the server, the configuration removed, and the file left, or `None` for one left as it was.
type UnuseRow = (
    &'static str,
    String,
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<String>,
);

/// `config mcp unuse` removes an agent server's assignment and its allowance, sparing another
/// agent's; without an assignment it changes nothing, the allowance included.
#[test]
fn unuse_removes_the_assignment_and_its_allowance() {
    let dotted = "[mcp.slack-work]\ninputs.tenant-id = \"T1\"\n\n[agents.\"ghcr.io/acme/notifier\"]\nmcp.\"slack.work\" = \"slack-work\"\n";
    let notifier = Some("ghcr.io/acme/notifier");
    let rows: Vec<UnuseRow> = vec![
        (
            "assigned",
            EXAMPLE.to_owned(),
            "ghcr.io/acme/notifier:1.0.0",
            "slack",
            Some("slack-work"),
            Some(
                // The comment above the allowance is the table's, so it goes with it.
                example_with("mcp.slack = \"slack-work\"\n", "").replacen(
                    "# Written by Pandra: which value each agent's server was allowed to receive, \
                     and where it goes.\n\
                     [allowed-servers.\"ghcr.io/acme/notifier\".slack]\n\
                     inputs = { token = { secret = \"slack-token\" }, tenant-id = { value = \"T0123\" } }\n\
                     url = \"https://mcp.slack.com/mcp\"\n\n",
                    "",
                    1,
                ),
            ),
        ),
        (
            "not assigned, allowance kept",
            example_with("mcp.slack = \"slack-work\"\n", ""),
            "ghcr.io/acme/notifier",
            "slack",
            None,
            None,
        ),
        (
            "a server name with a dot",
            dotted.to_owned(),
            "ghcr.io/acme/notifier",
            "slack.work",
            Some("slack-work"),
            Some("[mcp.slack-work]\ninputs.tenant-id = \"T1\"\n".to_owned()),
        ),
        (
            "an MCP configuration the file no longer defines",
            "[agents.\"ghcr.io/acme/notifier\"]\nmcp.slack = \"gone\"\n".to_owned(),
            "ghcr.io/acme/notifier",
            "slack",
            Some("gone"),
            Some(String::new()),
        ),
    ];
    for (row, before, agent, server, removed, after) in rows {
        let setup = Setup::new(&before);
        let paths = setup.paths();

        let document = config_common::block_on(config_mcp_unuse(
            &setup.cx(),
            McpUnuseRequest {
                agent: agent.to_owned(),
                server: server.to_owned(),
            },
        ))
        .unwrap_or_else(|error| panic!("{row}: {error}"));

        assert_eq!(
            (Some(document.agent.as_str()), document.removed.as_deref()),
            (notifier, removed),
            "{row}"
        );
        if let Some(after) = after {
            assert_eq!(setup.text(), after, "{row}");
        } else {
            assert_eq!(setup.paths(), paths, "{row}");
            assert_eq!(setup.text(), before, "{row}");
        }
    }
}
