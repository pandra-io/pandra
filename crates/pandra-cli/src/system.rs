//! `pandra system`: Pandra's own data and caches.

use std::io;
use std::process::ExitCode;

use clap::Subcommand;
use pandra_ops::{OpError, PruneRequest};
use pandra_protocol::SystemPruneDocument;
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::execute::execute_with_partial;
use crate::output;
use crate::progress::size;
use crate::render::{Format, Style, detail, lines, plural, step_text, warnings};

/// The subcommands of `pandra system`.
#[derive(Debug, Subcommand)]
pub(crate) enum SystemCommand {
    /// Remove unused data.
    ///
    /// Removes what nothing uses and Pandra can recreate: agent environments, the environments of
    /// bundled MCP servers, packages, sources, cached downloads, and leftovers of interrupted
    /// writes. `--sessions` also removes sessions.
    Prune {
        /// Also remove the sessions `pandra session prune` removes.
        #[arg(long)]
        sessions: bool,
    },
}

/// Runs a subcommand of `pandra system`.
pub(crate) fn system(
    cli: &Cli,
    runtime: &Runtime,
    command: &SystemCommand,
) -> io::Result<ExitCode> {
    match command {
        SystemCommand::Prune { sessions } => execute_with_partial(
            cli,
            |cx| {
                runtime.block_on(pandra_ops::system_prune(
                    cx,
                    PruneRequest {
                        sessions: *sessions,
                    },
                ))
            },
            render_system_prune,
            render_system_prune_partial,
        ),
    }
}

/// Shows what prune removed: the sessions, one line per kind with a count, and the space
/// reclaimed; what it skipped and its warnings go to standard error.
fn render_system_prune(style: Style, document: &SystemPruneDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    if let Some(sessions) = &document.sessions {
        crate::session::render_session_prune(style, sessions)?;
    }
    warnings(style, &document.skipped)?;
    warnings(style, &document.warnings)?;
    output::stdout_text(&report_text(document))
}

/// Shows what prune removed before a removal failed, which the error carries in its details.
fn render_system_prune_partial(style: Style, error: &OpError) -> io::Result<()> {
    match detail::<SystemPruneDocument>(error, "document") {
        Some(document) => render_system_prune(style, &document),
        None => Ok(()),
    }
}

/// `Removed 3 agent environments` for each kind prune removed, then `Reclaimed 412.3 MiB`, then
/// how many sessions `--sessions` would remove, with the step that removes them.
fn report_text(document: &SystemPruneDocument) -> String {
    let removed = &document.removed;
    let kinds = [
        (removed.packages, "stored package"),
        (removed.pins, "pin"),
        (removed.environments, "agent environment"),
        (removed.generations, "environment generation"),
        (removed.sources, "materialized source"),
        (removed.tool_versions, "tool version"),
        (removed.leftovers, "leftover"),
        (removed.cached_downloads, "cached download"),
        (removed.git_caches, "Git cache"),
        (removed.mcp_environments, "MCP server environment"),
        (removed.vm_parts, "VM part"),
    ];
    let counts = kinds
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, noun)| format!("Removed {}", plural(count, noun)));
    let kept = document.sessions_kept.as_ref();
    let kept_line = kept.map(|kept| format!("Kept {}", plural(kept.sessions, "session")));
    let reclaimed = format!("Reclaimed {}", size(document.reclaimed_bytes));
    let mut text = lines(counts.chain([reclaimed]).chain(kept_line));
    let steps = kept.into_iter().flat_map(|kept| &kept.remediation);
    text.extend(steps.map(|step| step_text(step, "  ")));
    text
}
