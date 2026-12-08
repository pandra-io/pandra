//! How `pandra config setup` shows its results.

use std::fmt::Write as _;
use std::io;

use pandra_package::{Escaped, ShownCommand, Untrusted};
use pandra_protocol::{SetupDocument, ValueOriginKind};

use crate::output;
use crate::render::{Shown, Style, comma_list, json_or_warnings};

/// Shows `config setup`: one fact per line (what the agent needed, the servers allowed and
/// skipped, and the target), then the commands for what it did not ask.
pub(crate) fn render_setup(style: Style, document: &SetupDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&setup_text(document))
}

/// The lines `config setup` prints for `document`.
fn setup_text(document: &SetupDocument) -> String {
    let mut text = String::new();
    if !document.needs_values {
        let _ = writeln!(
            text,
            "{} needs no MCP server values or variables.",
            Escaped(&document.agent)
        );
    }
    for (label, servers) in [
        ("Allowed", &document.servers_allowed),
        ("Skipped", &document.servers_skipped),
    ] {
        if !servers.is_empty() {
            let names = comma_list(servers.iter().map(Untrusted), ", ");
            let _ = writeln!(text, "{label} MCP servers: {names}");
        }
    }
    let _ = match &document.target {
        Some(target) => writeln!(
            text,
            "Target: {} ({})",
            Escaped(&target.name),
            if target.origin == ValueOriginKind::Agent {
                "this agent"
            } else {
                "default"
            }
        ),
        None => writeln!(text, "Target: none (Pandra picks the harness)"),
    };
    for step in &document.next_steps {
        if let Some(command) = &step.command {
            // Each step's description says what it does, as `To <description>:`.
            let _ = write!(
                text,
                "\nTo {}:\n  {}\n",
                Untrusted(&step.description),
                ShownCommand(command)
            );
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{RemediationStep, SetupTarget};

    use super::*;

    /// An agent with servers, none allowed or skipped, on `target`, with no further steps.
    fn document(target: Option<(&str, ValueOriginKind)>) -> SetupDocument {
        SetupDocument {
            schema_version: "1.0".to_owned(),
            agent: "pandra-developer".to_owned(),
            needs_values: true,
            servers_allowed: Vec::new(),
            servers_skipped: Vec::new(),
            secrets_written: Vec::new(),
            configurations_written: Vec::new(),
            target: target.map(|(name, origin)| SetupTarget {
                name: name.to_owned(),
                origin,
            }),
            next_steps: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    fn step(command: &str, description: &str) -> RemediationStep {
        RemediationStep {
            command: Some(command.to_owned()),
            needs_user: true,
            description: description.to_owned(),
        }
    }

    #[test]
    fn setup_prints_one_fact_per_line_in_each_form() {
        let rows = [
            (
                "an agent that needs nothing, on the default target",
                SetupDocument {
                    needs_values: false,
                    ..document(Some(("claude-code", ValueOriginKind::Defaults)))
                },
                "pandra-developer needs no MCP server values or variables.\nTarget: claude-code (default)\n",
            ),
            (
                "a new target, with no default and not installed",
                SetupDocument {
                    next_steps: vec![
                        step(
                            "pandra config target use codex",
                            "use codex for every agent",
                        ),
                        step("pandra harness install codex", "install it"),
                    ],
                    ..document(Some(("codex", ValueOriginKind::Agent)))
                },
                "Target: codex (this agent)\n\nTo use codex for every agent:\n  pandra config target use codex\n\nTo install it:\n  pandra harness install codex\n",
            ),
            (
                "servers allowed and skipped, on the agent's own target",
                SetupDocument {
                    servers_allowed: names(&["github", "slack"]),
                    servers_skipped: names(&["linear"]),
                    ..document(Some(("codex", ValueOriginKind::Agent)))
                },
                "Allowed MCP servers: github, slack\nSkipped MCP servers: linear\nTarget: codex (this agent)\n",
            ),
            (
                "no target in the agent's table or the defaults",
                SetupDocument {
                    servers_allowed: names(&["slack"]),
                    ..document(None)
                },
                "Allowed MCP servers: slack\nTarget: none (Pandra picks the harness)\n",
            ),
        ];
        for (name, document, expected) in rows {
            assert_eq!(setup_text(&document), expected, "{name}");
        }
    }
}
