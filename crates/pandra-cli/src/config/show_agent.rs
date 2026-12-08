//! `pandra config show --agent`: what the agent needs next to what the configuration sets.

use std::fmt::Write as _;
use std::io;

use pandra_ops::{Row, RowLabel};
use pandra_package::{Escaped, ShownCommand, Untrusted};
use pandra_protocol::{
    AgentTarget, AgentVmSettings, Backend, BackendPlanDocument, ConfigShowAgentDocument,
    GrantStateDocument, InstructionsMode, Planned, PlannedMcpServer, TargetSelection,
};

use crate::output;
use crate::render::{Shown, Style, column_width, comma_list, json_or_warnings};

/// The block that says how the agent's instructions reach the harness, after a blank line;
/// nothing for an agent without instructions.
fn instructions_text(mode: Option<&Planned<InstructionsMode>>) -> String {
    match mode {
        None => String::new(),
        Some(Planned {
            value: InstructionsMode::Append,
            ..
        }) => "\nInstructions   added to the harness's built-in instructions\n".to_owned(),
        Some(Planned {
            value: InstructionsMode::Replace,
            origin,
        }) => {
            let at = match (&origin.file, origin.line) {
                (Some(file), Some(line)) => format!("{}:{line}", Escaped(file)),
                _ => origin.word(),
            };
            format!(
                "\nInstructions   replace the harness's built-in instructions ({at})\n               Built-in tool guidance and safety instructions may be left out. Enforced permissions stay as they are.\n"
            )
        }
    }
}

/// The `Target` section of `config show --agent`: the selected target and what selects it, its
/// harness, and its credential.
fn target_text(target: Option<&AgentTarget>) -> String {
    let Some(target) = target else {
        return "\nTarget      none (Pandra picks the harness)\n".to_owned();
    };
    let by = match target.selected_by {
        TargetSelection::Agent => "this agent",
        TargetSelection::Default => "default",
    };
    let shown = &target.target.target;
    let mut text = format!(
        "\nTarget      {} ({by})\n  Harness     {}\n",
        Escaped(&target.name),
        shown.harness
    );
    if let Some(credential) = &shown.credential {
        let _ = writeln!(
            text,
            "  Credential  {} {}, secret {}",
            Escaped(&credential.provider),
            credential.login,
            Escaped(&credential.secret)
        );
    }
    text
}

/// The backend a new run uses and what the `vm` tables set, after a blank line, each with where
/// it is set, as the dry run's `Backend` rows show them.
fn backend_text(backend: &Planned<Backend>, vm: &AgentVmSettings) -> String {
    let mut text = "\n".to_owned();
    crate::run::plan_row(
        &mut text,
        "Backend",
        backend.value.as_str(),
        backend.origin.word(),
    );
    if let Some(image) = &vm.image {
        let value = format!("image {}", Untrusted(&image.value));
        crate::run::plan_row(&mut text, "", value, image.origin.word());
    }
    if let Some(cpus) = &vm.cpus {
        crate::run::plan_row(
            &mut text,
            "",
            format!("cpus {}", cpus.value),
            cpus.origin.word(),
        );
    }
    if let Some(memory) = &vm.memory {
        let value = format!("memory {}", memory.value);
        crate::run::plan_row(&mut text, "", value, memory.origin.word());
    }
    for (label, path) in [("kernel", &vm.kernel), ("guest", &vm.guest)] {
        if let Some(path) = path {
            let value = format!("{label} {}", Untrusted(&path.value));
            crate::run::plan_row(&mut text, "", value, path.origin.word());
        }
    }
    for port in &vm.ports {
        let value = format!("port {}", port.value);
        crate::run::plan_row(&mut text, "", value, port.origin.word());
    }
    for token in &vm.tokens {
        let hosts: Vec<String> = token
            .hosts
            .iter()
            .map(|host| Untrusted(host).to_string())
            .collect();
        let value = format!("token {} for {}", Untrusted(&token.name), hosts.join(", "));
        crate::run::plan_row(&mut text, "", value, token.origin.word());
    }
    text
}

/// Shows `config show --agent`: the agent's target, its backend and `vm` values, its MCP servers
/// as a dry run shows them, with the configuration each uses and whether it is allowed, the
/// variables it declares, and the commands that fill each gap.
pub(super) fn render_config_show_agent(
    style: Style,
    document: &ConfigShowAgentDocument,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&show_agent_text(document))
}

/// What `config show --agent` prints: the agent's instructions, its target, its backend and `vm`
/// values, its servers with their configuration and whether they are allowed, its variables, and
/// what completes it.
pub(super) fn show_agent_text(document: &ConfigShowAgentDocument) -> String {
    let mut text = format!("Configuration of {}\n", Escaped(&document.agent));
    text.push_str(&instructions_text(document.instructions.as_ref()));
    text.push_str(&target_text(document.target.as_ref()));
    text.push_str(&backend_text(&document.backend, &document.vm));
    let servers: Vec<&PlannedMcpServer> = document
        .servers
        .iter()
        .map(|status| &status.server)
        .collect();
    text.push_str(&crate::run::planned_section(
        &servers,
        &BackendPlanDocument::Host,
        &|index| {
            let status = &document.servers[index];
            let allowed = match status.state {
                // Without an MCP configuration, nothing is assigned and nothing is to allow.
                GrantStateDocument::NotAssigned => return Vec::new(),
                GrantStateDocument::Allowed => "yes".to_owned(),
                GrantStateDocument::NotAllowed => "not yet".to_owned(),
                GrantStateDocument::Changed => format!(
                    "changed: {}",
                    comma_list(
                        status.changes.iter().map(|change| Untrusted(&change.field)),
                        ", "
                    )
                ),
            };
            let configuration = status.server.configuration.as_deref().unwrap_or_default();
            vec![
                Row::one(
                    RowLabel::Configuration,
                    Untrusted(configuration).to_string(),
                ),
                Row::one(RowLabel::Allowed, allowed),
            ]
        },
    ));
    if !document.variables.is_empty() {
        text.push_str("\nVariables\n");
        let width = column_width(
            document
                .variables
                .iter()
                .map(|variable| variable.name.as_str()),
        );
        for variable in &document.variables {
            // A configured value is shown as the dry run shows an environment variable.
            let state = match (&variable.configured, variable.set) {
                (Some(configured), true) => {
                    let [_, value, origin] = crate::run::environment_row(configured);
                    format!("{value} ({origin})")
                }
                (None, true) => "set (shell)".to_owned(),
                (_, false) => "not set".to_owned(),
            };
            let _ = writeln!(
                text,
                "  {:<width$}  {state}",
                Untrusted(&variable.name).to_string()
            );
        }
    }
    if document.complete {
        text.push_str("\nComplete.\n");
    } else {
        if !document.problems.is_empty() {
            text.push_str("\nNot complete:\n");
            // Messages arrive inert from the operation.
            for problem in &document.problems {
                let _ = writeln!(text, "  {}", problem.message);
            }
        } else if document.gaps.is_empty() {
            text.push_str("\nNot complete.\n");
        }
        if !document.gaps.is_empty() {
            text.push_str("\nTo complete:\n");
            for gap in &document.gaps {
                let _ = match &gap.command {
                    Some(command) => writeln!(text, "  {}", ShownCommand(command)),
                    None => writeln!(text, "  {}", gap.description),
                };
            }
        }
    }
    text
}
