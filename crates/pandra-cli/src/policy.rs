//! `pandra policy`: what a session's VM may reach, and the destinations approved for it.

use std::fmt::Write as _;
use std::io;
use std::process::ExitCode;
use std::str::FromStr as _;

use clap::Subcommand;
use pandra_net::Destination;
use pandra_ops::{OpError, PolicyAllowHost, PolicyNetworkRequest, PolicyRemoveHost, SavePolicy};
use pandra_package::{ShellCommand, Untrusted};
use pandra_protocol::{NetworkPreset, PolicyDocument};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::completion;
use crate::execute::{execute, execute_with_partial};
use crate::logs::Inert;
use crate::output;
use crate::render::{Format, Style};
use crate::run::network::{RefusedSession, render_network, render_refused};

/// The subcommands of `pandra policy`.
#[derive(Debug, Subcommand)]
pub(crate) enum PolicyCommand {
    /// Show what a session's VM may reach.
    ///
    /// Shows the network rules in effect and what the session's run refused; for a session that
    /// is not running, what a resume would start with.
    #[command(visible_alias = "ls")]
    List {
        /// The session: its ID, an ID prefix, or its name.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        session: String,
    },
    /// Allow destinations for a session's VM.
    #[command(subcommand)]
    Allow(PolicyAllowCommand),
    /// Take back destinations approved for a session's VM.
    #[command(subcommand, visible_alias = "rm")]
    Remove(PolicyRemoveCommand),
    /// Set the network preset of a session's VM.
    ///
    /// Sets it for every later run on the session's VM disk; a running session can only widen
    /// it, at once.
    NetworkPreset {
        /// The session: its ID, an ID prefix, or its name.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        session: String,
        /// strict, minimal, balanced, or open.
        #[arg(value_name = "PRESET", value_parser = Inert(NetworkPreset::from_str))]
        preset: NetworkPreset,
    },
}

/// The subcommands of `pandra policy allow`.
#[derive(Debug, Subcommand)]
pub(crate) enum PolicyAllowCommand {
    /// Allow hosts for a session's VM.
    ///
    /// Allows each destination at once in the run that uses the session's VM disk, and for every
    /// later run on the disk.
    Host {
        /// The session: its ID, an ID prefix, or its name.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        session: String,
        /// A host name, a wildcard such as *.example.com, or an IPv4 address, each with an
        /// optional port (443 without one).
        #[arg(value_name = "HOST[:PORT]", required = true)]
        destinations: Vec<String>,
        /// Also add them to allow-hosts of the agent's policy table in the configuration file.
        #[arg(long)]
        save: bool,
    },
}

/// The subcommands of `pandra policy remove`.
#[derive(Debug, Subcommand)]
pub(crate) enum PolicyRemoveCommand {
    /// Take back hosts approved for a session's VM.
    ///
    /// Takes each destination back from what `policy allow host` or a client approved for the
    /// session's VM disk: at once for new lookups and connections of the run that uses the disk,
    /// and for every later run on it. Connections already open stay open.
    Host {
        /// The session: its ID, an ID prefix, or its name.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        session: String,
        /// A destination as `policy allow host` took it.
        #[arg(value_name = "HOST[:PORT]", required = true)]
        destinations: Vec<String>,
    },
}

/// Runs `pandra policy`.
pub(crate) fn policy(
    cli: &Cli,
    runtime: &Runtime,
    command: &PolicyCommand,
) -> io::Result<ExitCode> {
    match command {
        PolicyCommand::List { session } => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::policy_ls(cx, session)),
            list,
        ),
        PolicyCommand::NetworkPreset { session, preset } => {
            let request = PolicyNetworkRequest {
                session: session.clone(),
                preset: *preset,
            };
            execute(
                cli,
                |cx| runtime.block_on(pandra_ops::policy_network(cx, request)),
                |style, document| network(style, document, *preset),
            )
        }
        PolicyCommand::Remove(PolicyRemoveCommand::Host {
            session,
            destinations,
        }) => {
            let request = PolicyRemoveHost {
                session: session.clone(),
                destinations: destinations.clone(),
            };
            execute(
                cli,
                |cx| runtime.block_on(pandra_ops::policy_remove_host(cx, request)),
                |style, document| removed(style, document, destinations),
            )
        }
        PolicyCommand::Allow(PolicyAllowCommand::Host {
            session,
            destinations,
            save,
        }) => {
            let request = PolicyAllowHost {
                session: session.clone(),
                destinations: destinations.clone(),
                save: if *save {
                    SavePolicy::Configuration
                } else {
                    SavePolicy::SessionOnly
                },
            };
            execute_with_partial(
                cli,
                |cx| runtime.block_on(pandra_ops::policy_allow_host(cx, request)),
                |style, document| allowed(style, document, destinations),
                not_saved,
            )
        }
    }
}

/// `policy list`: the session's state, the network in effect, and what its run refused.
fn list(style: Style, document: &PolicyDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    output::stdout_text(&list_text(document))
}

/// The text of `policy list`.
fn list_text(document: &PolicyDocument) -> String {
    let state = if document.run_id.is_some() {
        "running"
    } else {
        "not running; what a resume would start with"
    };
    let mut text = format!(
        "Policy of session {} ({state})\n",
        document.session_id.short()
    );
    if let Some(network) = &document.network {
        text.push_str(&render_network(network));
    }
    if document.destinations_beyond_limit > 0 {
        let _ = writeln!(
            text,
            "  and {} more destinations",
            document.destinations_beyond_limit
        );
    }
    let refused = render_refused(
        &document.refused.destinations,
        document.refused.refused_beyond_limit,
        RefusedSession::Kept,
    );
    if !refused.is_empty() {
        text.push('\n');
        text.push_str(&refused);
    }
    text
}

/// `policy network-preset`: the preset set.
fn network(style: Style, document: &PolicyDocument, preset: NetworkPreset) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    output::stdout_text(&format!("network-preset {preset}\n"))
}

/// `policy allow host`: each destination given as it was allowed, then where `--save` kept them.
fn allowed(style: Style, document: &PolicyDocument, given: &[String]) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    output::stdout_text(&allowed_text(document, given))
}

/// The `allowed` lines of `policy allow host`, then the `saved to` line of `--save`.
fn allowed_text(document: &PolicyDocument, given: &[String]) -> String {
    let mut text = verb_lines("allowed", as_kept(given));
    if let Some(saved) = &document.saved {
        let _ = writeln!(
            text,
            "saved to {} [{}]",
            Untrusted(&saved.file),
            ShellCommand(&saved.table)
        );
    }
    text
}

/// One `VERB HOST:PORT` line for each of `destinations`.
fn verb_lines(verb: &str, destinations: impl Iterator<Item = String>) -> String {
    destinations.fold(String::new(), |mut text, destination| {
        let _ = writeln!(text, "{verb} {}", Untrusted(&destination));
        text
    })
}

/// `policy remove host`: each destination given, as it was taken back.
fn removed(style: Style, document: &PolicyDocument, given: &[String]) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    output::stdout_text(&removed_text(given))
}

/// The `removed` lines of `policy remove host`.
fn removed_text(given: &[String]) -> String {
    verb_lines("removed", as_kept(given))
}

/// Each destination of `given` as the session keeps it, with its port; the operation parsed every
/// one of them before it changed anything.
fn as_kept(given: &[String]) -> impl Iterator<Item = String> + '_ {
    given
        .iter()
        .filter_map(|text| Destination::from_str(text).ok())
        .map(|destination| destination.to_string())
}

/// What a save that failed after the change had allowed: the `allowed` lines from the error's
/// details, ahead of the error.
fn not_saved(_style: Style, error: &OpError) -> io::Result<()> {
    output::stdout_text(&not_saved_lines(error))
}

/// The `allowed` lines of the error of a save that failed after the change; none for another
/// error.
fn not_saved_lines(error: &OpError) -> String {
    let object = error.to_error_object();
    let allowed = object
        .details
        .as_ref()
        .and_then(|details| details.get("allowed"))
        .and_then(serde_json::Value::as_array);
    verb_lines(
        "allowed",
        allowed
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned),
    )
}

#[cfg(test)]
mod tests;
