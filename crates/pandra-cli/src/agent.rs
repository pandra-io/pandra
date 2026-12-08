//! `pandra agent`: the arguments, the requests they make, and how the results are shown.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use clap::builder::{OsStringValueParser, TypedValueParser as _};
use pandra_ops::{
    AgentRemoveRequest, ConfiguredPolicy, Force, InspectForm, InspectRequest, Invocation,
    ListScope, LoadRequest, OpError, SaveRequest, SettingsLeft, SummaryShown, TrustRequest,
    UntrustRequest, approved_text, fields_text, package_title,
};
use pandra_package::{Escaped, ShownCommand, Untrusted};
use pandra_protocol::{
    AgentListDocument, AgentReference, AgentRemoveDocument, ApprovalEntry, ApprovalKind, Backend,
    CommandLine, HeldByKind, InspectDocument, Issue, LoadDocument, LocalName, RemovedReference,
    SaveDocument, TrustDocument, UntrustDocument,
};
use tokio::runtime::Runtime;

use crate::args::{Cli, output_file};
use crate::completion;
use crate::distribution::{PullArgs, PushArgs};
use crate::execute::{execute, execute_with_partial};
use crate::output;
use crate::render::{
    Format, SHORT_DIGEST_LEN, Shown, Style, done_before, json_or_warnings, lines, stored_text,
    terminal_table, warning_line,
};

/// The subcommands of `pandra agent`.
#[derive(Debug, Subcommand)]
pub(crate) enum AgentCommand {
    /// List the agents in the store.
    #[command(visible_alias = "ls")]
    List {
        /// Also list the packages that a guild's or a project's lockfile pins.
        #[arg(short = 'a', long)]
        all: bool,
    },
    /// Show details of an agent.
    Inspect {
        /// The agent: a name such as reviewer, a digest, an OCI or Git reference such as
        /// ghcr.io/acme/reviewer:1.2.0, a project directory such as ., or a package file.
        #[arg(value_name = "AGENT", add = completion::refs())]
        reference: String,
    },
    /// Remove agents from the store.
    ///
    /// Removes installed references and local names; a pin stays while its lockfile names it,
    /// unless --force removes a record of an older form. Removing a remote agent's
    /// installed reference also removes its source's approval, unless a pin of the agent stays,
    /// and removing the last name agent load gave a package removes the approval of its digest.
    #[command(visible_alias = "rm")]
    Remove {
        /// Also remove every reference and local name of a pinned package, the last one of a
        /// package that sessions use, and a local name's entry or a remote agent's record of an
        /// older form, with its pins, keeping the package and the approval.
        #[arg(short = 'f', long)]
        force: bool,
        /// The agents to remove: names such as reviewer, or references such as
        /// ghcr.io/acme/reviewer:1.2.0.
        #[arg(required = true, value_name = "AGENT", add = completion::refs())]
        references: Vec<String>,
    },
    /// Save an agent to a package file.
    Save {
        /// A stored agent: a name such as reviewer, a digest, or a reference such as
        /// ghcr.io/acme/reviewer:1.2.0.
        #[arg(value_name = "AGENT", add = completion::refs())]
        reference: String,
        /// The package file, replaced atomically if it exists.
        #[arg(
            short = 'o',
            long,
            required = true,
            value_name = "FILE",
            allow_hyphen_values = true,
            value_parser = OsStringValueParser::new().try_map(output_file),
        )]
        output: PathBuf,
    },
    /// Fetch a remote agent into the store.
    Pull(PullArgs),
    /// Publish an agent to an OCI registry.
    ///
    /// Publishes the project in the current directory, or with --from a package in the store.
    Push(PushArgs),
    /// Approve an agent so that it runs without asking.
    ///
    /// Approves a stored remote or loaded agent, or a package file.
    Trust {
        /// The agent to approve: a name such as reviewer, a reference such as
        /// ghcr.io/acme/reviewer:1.2.0, or a package file.
        #[arg(value_name = "AGENT", add = completion::refs())]
        reference: String,
    },
    /// Remove an agent's approval.
    Untrust {
        /// The agent: a reference, a bare remote identity such as ghcr.io/acme/reviewer, a local
        /// name, a digest, or a package file.
        #[arg(value_name = "AGENT", add = completion::refs())]
        reference: String,
    },
    /// Load an agent from a package file.
    ///
    /// Reads the package file into the store under a local name.
    Load {
        /// The package file.
        file: PathBuf,
        /// Set the agent's name; the agent's old name goes, and a package that had NAME loses it.
        #[arg(long, value_name = "NAME")]
        name: Option<LocalName>,
    },
}

/// Runs a subcommand of `pandra agent`.
pub(crate) fn agent(cli: &Cli, runtime: &Runtime, command: &AgentCommand) -> io::Result<ExitCode> {
    match command {
        AgentCommand::List { all } => {
            let scope = if *all {
                ListScope::All
            } else {
                ListScope::Held
            };
            execute(
                cli,
                |cx| runtime.block_on(pandra_ops::agent_ls(cx, scope)),
                |style, document| render_agent_ls(style, document, scope),
            )
        }
        AgentCommand::Inspect { reference } => execute(
            cli,
            |cx| {
                let request = InspectRequest {
                    reference: reference.clone(),
                    form: match cli.format() {
                        Format::Text => InspectForm::Text,
                        Format::Json => InspectForm::Json,
                    },
                };
                runtime.block_on(pandra_ops::agent_inspect(cx, request))
            },
            render_agent_inspect,
        ),
        AgentCommand::Remove { force, references } => execute_with_partial(
            cli,
            |cx| {
                let request = AgentRemoveRequest {
                    references: references.clone(),
                    force: if *force { Force::Yes } else { Force::No },
                };
                let document = runtime.block_on(pandra_ops::agent_rm(cx, request))?;
                let left = runtime.block_on(pandra_ops::settings_left(cx, &document.removed));
                Ok((document, left))
            },
            render_agent_rm,
            render_agent_rm_partial,
        ),
        AgentCommand::Save { reference, output } => execute(
            cli,
            |cx| {
                let request = SaveRequest {
                    reference: reference.clone(),
                    output: output.clone(),
                };
                runtime.block_on(pandra_ops::agent_save(cx, request))
            },
            |style, document| render_agent_save(style, document, output),
        ),
        AgentCommand::Pull(args) => crate::distribution::pull(cli, runtime, args),
        AgentCommand::Push(args) => crate::distribution::push(cli, runtime, args),
        AgentCommand::Trust { reference } => execute(
            cli,
            |cx| {
                let request = TrustRequest {
                    reference: reference.clone(),
                };
                let document = runtime.block_on(pandra_ops::agent_trust(cx, request))?;
                let subject = &document.approved.subject;
                let backend = pandra_ops::configured_backend(cx, subject, None);
                let policy = pandra_ops::configured_policy(cx, subject);
                Ok((
                    (
                        pandra_ops::untrust_step(cx, &document.approved, reference),
                        (backend, policy),
                    ),
                    document,
                ))
            },
            |style, ((step, backend), document)| {
                render_trust(style, document, (step.as_ref(), *backend))
            },
        ),
        AgentCommand::Untrust { reference } => execute(
            cli,
            |cx| {
                let request = UntrustRequest {
                    reference: reference.clone(),
                };
                runtime.block_on(pandra_ops::agent_untrust(cx, request))
            },
            render_untrust,
        ),
        AgentCommand::Load { file, name } => execute(
            cli,
            |cx| {
                let request = LoadRequest {
                    file: file.clone(),
                    name: name.clone(),
                };
                runtime.block_on(pandra_ops::agent_load(cx, request))
            },
            render_agent_load,
        ),
    }
}

/// Shows what `agent trust` approved and the summary of the package in one block, ending with
/// where `backend` runs it, then, after a blank line, `step`, the command that removes the
/// approval, when there is one.
pub(crate) fn render_trust(
    style: Style,
    document: &TrustDocument,
    (step, runs_on): (Option<&CommandLine>, (Backend, ConfiguredPolicy)),
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&format!(
        "{}\n",
        approved_text(
            &document.approved,
            &document.summary,
            SummaryShown::InNotice,
            step,
            runs_on
        )
    ))
}

/// Shows which approval `agent untrust` removed: `Source:` with its identity for the approval of
/// a source, `Digest:` for the approval of a digest, since it works without the store and may not
/// know the package.
pub(crate) fn render_untrust(style: Style, document: &UntrustDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let Some(entry) = &document.removed else {
        return output::stdout_text("Removed the approval\n");
    };
    output::stdout_text(&format!("{}\n", removed_approval_text(entry)))
}

/// The block of a removed approval, without a final newline: `Source:` with its identity for the
/// approval of a source, `Digest:` for the approval of a digest that Pandra could read.
fn removed_approval_text(entry: &ApprovalEntry) -> String {
    let row = match (entry.kind, entry.approved_digest) {
        (ApprovalKind::Source, _) => Some(("Source:", Untrusted(&entry.subject).to_string())),
        (ApprovalKind::Digest, digest) => digest.map(|digest| ("Digest:", digest.to_string())),
    };
    let mut text = "Removed the approval".to_owned();
    if let Some(row) = row {
        text.push('\n');
        text.push_str(&fields_text(&[row]));
    }
    text
}

/// Shows the result of `pandra agent load`.
pub(crate) fn render_agent_load(style: Style, document: &LoadDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&stored_text("Loaded", &document.package))
}

/// Shows the agents in the store: a table with one row per holder, and a `HELD BY` column for
/// `ListScope::All`, or with `--quiet` one reference per entry.
pub(crate) fn render_agent_ls(
    style: Style,
    document: &AgentListDocument,
    scope: ListScope,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if style.quiet {
        let references = document
            .agents
            .iter()
            .map(|entry| Escaped(&entry.reference).to_string());
        return output::stdout_text(&lines(references));
    }
    if document.agents.is_empty() {
        return output::stderr_text("No agents in the store.\n");
    }
    let mut rows = vec![
        [
            "NAME",
            "AGENT",
            "REF",
            "HELD BY",
            "DIGEST",
            "DESCRIPTION",
            "READY",
            "BLOCKERS",
        ]
        .map(str::to_owned),
    ];
    // One row per installed reference, local name, or pin, as `docker images` has one per tag.
    for entry in &document.agents {
        let name = Escaped(&entry.name).to_string();
        let agent = Escaped(&entry.agent).to_string();
        let digest = entry.package_digest.hex()[..SHORT_DIGEST_LEN].to_owned();
        let description = listed_description(entry.description.as_deref());
        let ready = if entry.ready { "yes" } else { "no" }.to_owned();
        let blockers = blocker_codes(&entry.blockers)?;
        for held in &entry.references {
            rows.push([
                name.clone(),
                agent.clone(),
                Escaped(&held.label).to_string(),
                held_by(held),
                digest.clone(),
                description.clone(),
                ready.clone(),
                blockers.clone(),
            ]);
        }
    }
    // NAME, AGENT, and DESCRIPTION are free text; the other columns stay whole.
    let table = match scope {
        ListScope::All => terminal_table(style, rows, &[0, 1, 5]),
        ListScope::Held => {
            let rows = rows
                .into_iter()
                .map(
                    |[name, agent, label, _, digest, description, ready, blockers]| {
                        [name, agent, label, digest, description, ready, blockers]
                    },
                )
                .collect();
            terminal_table(style, rows, &[0, 1, 4])
        }
    };
    output::stdout_text(&table)
}

/// What the `HELD BY` column shows of `held`: `installed`, `local name`, or `pin` and the
/// lockfile's path.
fn held_by(held: &AgentReference) -> String {
    match held.held_by {
        HeldByKind::Installed => "installed".to_owned(),
        HeldByKind::LocalName => "local name".to_owned(),
        HeldByKind::Pin => format!(
            "pin {}",
            Escaped(held.lockfile.as_deref().unwrap_or_default())
        ),
    }
}

/// The blockers' codes joined by `,`, or `-` for none.
pub(crate) fn blocker_codes(blockers: &[Issue]) -> io::Result<String> {
    if blockers.is_empty() {
        return Ok("-".to_owned());
    }
    let mut codes = blockers
        .iter()
        // A code serializes as its snake_case name, the word the JSON output uses.
        .map(|issue| {
            serde_json::to_string(&issue.code).map(|code| code.trim_matches('"').to_owned())
        })
        .collect::<Result<Vec<String>, _>>()
        .map_err(io::Error::other)?;
    // Each kind once, in order; `--json` keeps every issue.
    let mut seen = HashSet::new();
    codes.retain(|code| seen.insert(code.clone()));
    Ok(codes.join(","))
}

/// A description's first line made inert, or `-` for none or an empty first line; a terminal's
/// table shortens it.
pub(crate) fn listed_description(description: Option<&str>) -> String {
    description
        .and_then(|description| description.lines().next())
        .filter(|line| !line.is_empty())
        .map_or_else(|| "-".to_owned(), |line| Escaped(line).to_string())
}

/// Shows an agent: what the author says it is, where it comes from, and what it contains, each
/// component under its kind with its source beside it.
pub(crate) fn render_agent_inspect(style: Style, document: &InspectDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&crate::inspect_text::inspect_text(document, style.stdout))
}

/// Shows the references and local names `pandra agent remove` removed, one per line, then the
/// settings the configuration still holds for each agent nothing is left of, or a warning when
/// they could not be read. The JSON document holds only what was removed.
pub(crate) fn render_agent_rm(
    style: Style,
    (document, left): &(AgentRemoveDocument, Result<Vec<SettingsLeft>, OpError>),
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let mut text = removed_text(&document.removed);
    match left {
        Ok(left) => {
            for settings in left {
                text.push_str(&settings_text(settings));
            }
        }
        Err(error) => {
            output::stdout_text(&text)?;
            return output::stderr_text(&warning_line(
                &error.to_error_object().message,
                style.stderr,
            ));
        }
    }
    output::stdout_text(&text)
}

/// The lines that say where an agent's settings stay, after a blank line, and the commands that
/// remove them, each on an indented line of its own, for the user to run when an agent ran the
/// removal.
fn settings_text(settings: &SettingsLeft) -> String {
    let label = match settings.invocation {
        Invocation::TopLevel => "To remove them:",
        Invocation::Nested => "Ask the user to remove them:",
    };
    let mut text = format!(
        "\nIts settings stay in {}.\n{label}\n",
        Escaped(&settings.file)
    );
    for command in &settings.commands {
        let _ = writeln!(text, "  {}", ShownCommand(command.render()));
    }
    text
}

/// Shows the references and local names removed before `pandra agent remove` failed, which the
/// error carries in its details. The error follows on standard error.
pub(crate) fn render_agent_rm_partial(_style: Style, error: &OpError) -> io::Result<()> {
    output::stdout_text(&removed_text(&done_before(error, "removed")))
}

/// One block per removed reference or local name, a blank line between them, each followed by the
/// block of the approval its removal removed.
fn removed_text(removed: &[RemovedReference]) -> String {
    let blocks: Vec<String> = removed
        .iter()
        .map(|removed| {
            let deleted = if removed.package_deleted {
                " (package deleted)"
            } else {
                ""
            };
            let mut rows = vec![("Reference:", Untrusted(&removed.reference).to_string())];
            // A record of an older form is removed without reading its digest.
            if let Some(digest) = &removed.package_digest {
                rows.push(("Digest:", format!("{digest}{deleted}")));
            }
            let mut block = format!(
                "Removed {}\n{}",
                package_title(&removed.name, removed.version.as_deref()),
                fields_text(&rows)
            );
            if let Some(entry) = &removed.approval_removed {
                block.push_str("\n\n");
                block.push_str(&removed_approval_text(entry));
            }
            block
        })
        .collect();
    let mut text = blocks.join("\n\n");
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

/// Shows the package file `pandra agent save` wrote, naming it as `typed` on the command line.
pub(crate) fn render_agent_save(
    style: Style,
    document: &SaveDocument,
    typed: &Path,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let file = &document.file;
    let mut rows = vec![
        ("File:", Escaped(typed.display()).to_string()),
        ("Digest:", file.package_digest.to_string()),
    ];
    if let Some(tag) = &file.tag {
        rows.push(("Tag:", Untrusted(tag).to_string()));
    }
    output::stdout_text(&format!(
        "Saved {}\n{}\n",
        package_title(&file.name, file.version.as_deref()),
        fields_text(&rows)
    ))
}
