//! `pandra ps` and `pandra session`: the arguments, the requests they make, and how the results are
//! shown.

use std::collections::BTreeMap;
use std::io;
use std::process::ExitCode;
use std::str::FromStr as _;
use std::time::{Duration, SystemTime};

use clap::{Args, Subcommand};
use pandra_ops::Force;
use pandra_ops::OpError;
use pandra_ops::session::{
    InspectSessionsRequest, ListRequest, ListScope, RemoveSessionsRequest, SESSION_COLUMNS,
    SESSION_CUTTABLE, SendRequest, StopSessionsRequest, WaitRequest, parse_duration, session_cells,
    skipped_reason, state_name,
};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    ChildDetail, GuildLabel, InstructionsMode, McpUse, Outcome, RemovedSession, RunDetail, RunId,
    RunVm, SessionBackendDetail, SessionDetail, SessionInspectDocument, SessionListDocument,
    SessionName, SessionPruneDocument, SessionRemoveDocument, SkippedSession,
};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::completion;
use crate::execute::{execute, execute_with_partial, execute_with_partial_exit};
use crate::logs::{Inert, LogsArgs};
use crate::output;
use crate::project::short_commit;
use crate::render::{
    Format, Shown, Style, column_width, comma_list, done_before, json_or_warnings, lines, listing,
    titled, warnings,
};
use crate::run::sources::{added_lines, preload_entries};
use crate::run::{ResumeArgs, RunArgs, resume_agent, run_agent};
use crate::signals::SignalMode;

pub(crate) mod detached;
use detached::{
    render_session_send, render_session_stop, render_session_stop_partial, render_session_wait,
};

/// The arguments of `pandra ps` and `pandra session list`.
#[derive(Debug, Args)]
pub(crate) struct ListArgs {
    /// List every session, not only those runs are working on.
    #[arg(short = 'a', long)]
    pub(crate) all: bool,
}

impl ListArgs {
    /// The sessions the arguments ask for.
    pub(crate) fn scope(&self) -> ListScope {
        if self.all {
            ListScope::All
        } else {
            ListScope::Active
        }
    }
}

/// The subcommands of `pandra session`.
#[derive(Debug, Subcommand)]
pub(crate) enum SessionCommand {
    /// Run an agent.
    ///
    /// A remote reference other than the installed one is installed first, as `pandra pull` does;
    /// the installed one runs as it is until `pandra pull` fetches it again.
    Run(RunArgs),
    /// Continue a session.
    Resume(ResumeArgs),
    /// List sessions.
    ///
    /// Lists the sessions runs are working on; -a lists every session.
    #[command(visible_alias = "ls")]
    List(ListArgs),
    /// Show details of sessions.
    ///
    /// Shows everything recorded about each session and its runs.
    Inspect {
        /// Each a session ID, a name, or a unique ID prefix; inside a Pandra run, with neither
        /// SESSION nor --run, the session the run has active now.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        sessions: Vec<String>,
        // A doc comment would need the variable's name in backticks, which the help would show.
        #[arg(
            long,
            value_name = "RUN_ID",
            conflicts_with = "sessions",
            value_parser = Inert(RunId::from_str),
            help = "Show the session of the run with this full ID, such as a value of PANDRA_RUN_ID."
        )]
        run: Option<RunId>,
    },
    /// Show what a session's agent did.
    ///
    /// Shows the prompts, the agent's messages, its tool calls, and its plan, run by run, from the
    /// harness's own record of the conversation.
    Logs(LogsArgs),
    /// Remove idle sessions.
    ///
    /// Asks for confirmation first.
    Prune,
    /// Remove sessions.
    ///
    /// Removes each session with its workspace and harness home.
    #[command(visible_alias = "rm")]
    Remove {
        /// Stop the runs that work on the sessions, remove workspaces that may hold work, and remove
        /// sessions whose records are damaged or of an older form, each named by its full ID.
        #[arg(short = 'f', long)]
        force: bool,
        /// Each a session ID, a name, or a unique ID prefix.
        #[arg(required = true, value_name = "SESSION", add = completion::sessions())]
        sessions: Vec<String>,
    },
    /// Send a message to the headless run that works on a session.
    ///
    /// The command returns once the harness has taken the message. The agent usually reads it at
    /// its next tool boundary, or in a turn of its own; a message it did not read is counted in
    /// the run's `messages_not_read` warning.
    Send {
        /// The message; - reads it from standard input.
        #[arg(long, required = true, value_name = "TEXT")]
        prompt: String,
        /// A session ID, a name, or a unique ID prefix.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        session: String,
    },
    /// Stop the runs that work on sessions.
    ///
    /// Interrupts the run that owns each session and returns once it has ended; the sessions stay
    /// and can be resumed.
    Stop {
        /// Each a session ID, a name, or a unique ID prefix.
        #[arg(required = true, value_name = "SESSION", add = completion::sessions())]
        sessions: Vec<String>,
    },
    /// Wait for the run that works on a session.
    ///
    /// Waits until the run has ended, prints its answer, and exits with its exit code; a session
    /// that no run owns is reported at once with its last run.
    Wait {
        /// End the wait after DURATION, such as 90s, 10m, or 2h, and exit 124; the run goes on.
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        timeout: Option<Duration>,
        /// A session ID, a name, or a unique ID prefix.
        #[arg(value_name = "SESSION", add = completion::sessions())]
        session: String,
    },
}

/// Runs `pandra session COMMAND`.
///
/// # Errors
///
/// When the result or the error cannot be written.
pub(crate) fn session(
    cli: &Cli,
    runtime: &Runtime,
    command: &SessionCommand,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    match command {
        SessionCommand::Run(args) => run_agent(cli, runtime, args, signals),
        SessionCommand::Resume(args) => resume_agent(cli, runtime, args, signals),
        SessionCommand::List(args) => session_ls(cli, runtime, args, "pandra session list"),
        SessionCommand::Logs(args) => crate::logs::logs(cli, runtime, args, signals),
        SessionCommand::Prune => execute_with_partial(
            cli,
            |cx| runtime.block_on(pandra_ops::session::session_prune(cx)),
            render_session_prune,
            render_session_rm_partial,
        ),
        SessionCommand::Inspect { sessions, run } => execute(
            cli,
            |cx| {
                let request = InspectSessionsRequest {
                    sessions: sessions.clone(),
                    run: *run,
                };
                runtime.block_on(pandra_ops::session::session_inspect(cx, request))
            },
            render_session_inspect,
        ),
        SessionCommand::Remove { force, sessions } => execute_with_partial(
            cli,
            |cx| {
                let request = RemoveSessionsRequest {
                    sessions: sessions.clone(),
                    force: if *force { Force::Yes } else { Force::No },
                };
                runtime.block_on(pandra_ops::session::session_rm(cx, request))
            },
            render_session_rm,
            render_session_rm_partial,
        ),
        SessionCommand::Stop { sessions } => execute_with_partial(
            cli,
            |cx| {
                let request = StopSessionsRequest {
                    sessions: sessions.clone(),
                };
                runtime.block_on(pandra_ops::session::session_stop(cx, request))
            },
            render_session_stop,
            render_session_stop_partial,
        ),
        SessionCommand::Send { prompt, session } => execute(
            cli,
            |cx| {
                let request = SendRequest {
                    session: session.clone(),
                    // A message is refused past its own bound, so no more is read.
                    text: crate::run::prompt_choice(prompt, pandra_protocol::MESSAGE_MAX)?,
                };
                runtime.block_on(pandra_ops::session::session_send(cx, request))
            },
            render_session_send,
        ),
        SessionCommand::Wait { timeout, session } => execute_with_partial_exit(
            cli,
            |cx| {
                let request = WaitRequest {
                    session: session.clone(),
                    timeout: *timeout,
                };
                runtime.block_on(pandra_ops::session::session_wait(cx, request))
            },
            render_session_wait,
            |_, _| Ok(()),
        ),
    }
}

/// Lists the sessions, as `pandra ps` and `pandra session list` do; `command` is the one the user
/// ran, which the hint of an empty listing names.
pub(crate) fn session_ls(
    cli: &Cli,
    runtime: &Runtime,
    args: &ListArgs,
    command: &str,
) -> io::Result<ExitCode> {
    let scope = args.scope();
    execute(
        cli,
        |cx| {
            runtime.block_on(pandra_ops::session::session_ls(
                cx,
                ListRequest { all: scope },
            ))
        },
        |style, document| {
            render_session_ls(
                style,
                document,
                &no_sessions(command, scope),
                SystemTime::now(),
            )
        },
    )
}

/// What a listing of the sessions in `scope` prints when it has none, for the listing the user ran
/// as `command`, such as `pandra ps`, so that the hint works as typed.
pub(crate) fn no_sessions(command: &str, scope: ListScope) -> String {
    match scope {
        ListScope::Active => format!("No active sessions; `{command} -a` lists every session.\n"),
        ListScope::All => "No sessions.\n".to_owned(),
    }
}

/// Shows the listed sessions: a table with times relative to `now`, `empty` when there is none, or
/// with `--quiet` one short ID per line.
fn render_session_ls(
    style: Style,
    document: &SessionListDocument,
    empty: &str,
    now: SystemTime,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let sessions = &document.sessions;
    listing(
        style,
        sessions.iter().map(|session| session.session_id.short()),
        empty,
        SESSION_COLUMNS,
        // The agent's identity comes from a project; escaping the other cells changes nothing.
        sessions
            .iter()
            .map(|session| session_cells(session, now).map(|cell| Escaped(cell).to_string())),
        &SESSION_CUTTABLE,
    )
}

/// Shows each session's recorded facts, a blank line between sessions.
fn render_session_inspect(style: Style, document: &SessionInspectDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let shown: Vec<String> = document.sessions.iter().map(session_text).collect();
    output::stdout_text(&shown.join("\n"))
}

/// The facts of one session, a label and a value per line.
fn session_text(session: &SessionDetail) -> String {
    let target = session
        .target
        .as_ref()
        .map_or_else(|| "none".to_owned(), |target| Untrusted(target).to_string());
    let worktree = session.worktree.as_ref().map(|worktree| {
        (
            "Worktree",
            format!(
                "branch {} from {}",
                Untrusted(&worktree.branch),
                Untrusted(short_commit(&worktree.start_commit))
            ),
        )
    });
    let environment = session.environment.as_ref().map(|environment| {
        (
            "Environment",
            Untrusted(short_commit(environment)).to_string(),
        )
    });
    let head = [
        ("Session", session.session_id.to_string()),
        ("Name", name_text(session.name.as_ref())),
        ("Agent", Escaped(&session.agent).to_string()),
        ("Digest", session.package_digest.to_string()),
    ];
    let fields = [("Target", target), ("Harness", session.harness.to_string())]
        .into_iter()
        .chain(backend_rows(&session.backend))
        .chain([
            ("State", state_name(session.state).to_owned()),
            (
                "Last run",
                session
                    .last_run_outcome
                    .map_or("-", Outcome::as_str)
                    .to_owned(),
            ),
            ("Workspace", Escaped(&session.workspace).to_string()),
        ])
        .chain(worktree)
        .chain([("Harness home", Escaped(&session.harness_home).to_string())])
        .chain(environment)
        .chain([
            ("Created", session.created_at.to_string()),
            ("Updated", session.updated_at.to_string()),
            ("Runs", session.runs.len().to_string()),
        ]);
    // A session whose instructions replace the harness's says so, as its dry run does.
    let instructions = session
        .instructions_mode
        .filter(|mode| *mode == InstructionsMode::Replace)
        .map(|_| ("Instructions", "replace".to_owned()));
    // The skills the session preloads, as its resume's dry run shows them.
    let preload = session
        .preload
        .as_ref()
        .map(|preload| ("Preload", preload_entries(&preload.skills)));
    // The session a nested invocation started this one from.
    let parent = session.ancestry.map(|ancestry| {
        let value = match ancestry.parent_session {
            Some(parent) => format!("{} (run {})", parent.short(), ancestry.parent_run.short()),
            None => format!("run {}", ancestry.parent_run.short()),
        };
        ("Parent", value)
    });
    let mut text = lines(
        head.into_iter()
            .chain(crate::provenance::provenance_fields(
                session.provenance.as_ref(),
            ))
            .chain(guild_rows(session.guild.as_ref(), None))
            .chain(fields)
            .chain(instructions)
            .chain(preload)
            .chain(parent)
            .map(|(label, value)| labelled(label, &value))
            .chain(children_lines(&session.children)),
    );
    for run in &session.runs {
        text.push('\n');
        text.push_str(&run_text(run));
    }
    text
}

/// The `Backend` row of a session, and under it its VM's disk and image on the VM backend, with
/// the destinations approved for the disk and the preset recorded for it.
fn backend_rows(backend: &SessionBackendDetail) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Backend", backend.kind.to_string())];
    if let Some(disk) = &backend.disk {
        rows.push(("", format!("disk {}", Untrusted(disk))));
    }
    if let Some(image) = &backend.image {
        rows.push(("", format!("image {}", Untrusted(image))));
    }
    if let Some(network) = backend.recorded_network {
        rows.push(("", format!("network {network} (recorded)")));
    }
    for host in &backend.approved_hosts {
        rows.push(("", format!("approved {}", Untrusted(host))));
    }
    rows
}

/// The rows of the VM a run started, with the dry run's names and no origins; none for a run on
/// the host.
fn run_vm_rows(vm: Option<&RunVm>) -> Vec<(&'static str, String)> {
    let Some(vm) = vm else {
        return Vec::new();
    };
    let kernel = crate::run::kernel_text(vm.kernel.as_deref());
    vec![
        ("Backend", "vm".to_owned()),
        ("", format!("image {}", Untrusted(&vm.image))),
        ("", format!("kernel {kernel}")),
        ("", format!("cpus {}", vm.cpus)),
        ("", format!("memory {}", vm.memory)),
        ("", format!("network {}", vm.network)),
    ]
    .into_iter()
    .chain(
        vm.allow_hosts
            .iter()
            .map(|host| ("", format!("allow-host {}", Untrusted(host)))),
    )
    .chain(
        vm.publish
            .iter()
            .map(|port| ("", format!("publish {}", Untrusted(port)))),
    )
    .collect()
}

/// What a run's record holds, in the rows of the run plan, then how it ended; a value the record
/// lacks leaves its row out.
fn run_text(run: &RunDetail) -> String {
    let effective = &run.effective;
    let harness = effective.harness.map(|harness| {
        let mut text = harness.to_string();
        if let Some(version) = &effective.harness_version {
            text = format!("{text} {}", Untrusted(version));
        }
        if let Some(path) = &effective.harness_path {
            text = format!("{text} at {}", Untrusted(path));
        }
        ("Harness", text)
    });
    let text_row = |label, value: &Option<String>| {
        value
            .as_ref()
            .map(|value| (label, Untrusted(value).to_string()))
    };
    let permission = effective
        .permission_mode
        .map(|mode| ("Permission", mode.as_str().to_owned()));
    let arguments = (effective.harness_args > 0)
        .then(|| ("Arguments", format!("{} after --", effective.harness_args)));
    let mcp = (!run.mcp_servers.is_empty()).then(|| ("MCP servers", mcp_line(&run.mcp_servers)));
    let outcome = match (run.outcome, run.exit_code) {
        (Some(outcome), Some(code)) => format!("{}, exit code {code}", outcome.as_str()),
        (Some(outcome), None) => outcome.as_str().to_owned(),
        (None, _) => "running".to_owned(),
    };
    let skills = run.skills.as_ref().map_or_default(crate::run::skills_lines);
    let guild = run.guild.as_ref().map(GuildLabel::from);
    let turn = run
        .guild
        .as_ref()
        .and_then(|label| label.quest.as_ref())
        .map(|quest| quest.turn);
    let rows = guild_rows(guild.as_ref(), turn)
        .into_iter()
        .chain(harness)
        .chain(text_row("Provider", &effective.provider))
        .chain(text_row("Model", &effective.model))
        .chain(text_row("Effort", &effective.effort))
        .chain(permission)
        .chain([("Mode", run.mode.as_str().to_owned())])
        .chain(run_vm_rows(run.vm.as_ref()))
        .chain(arguments)
        .chain(mcp)
        .chain([("Outcome", outcome)]);
    lines(
        std::iter::once(format!("Run {}", run.run_id.short()))
            .chain(rows.map(|(label, value)| format!("  {}", labelled(label, &value))))
            .chain(skills)
            .chain(added_lines(&run.added, effective.harness)),
    )
}

/// The `Guild` and `Quest` rows of what a session or run recorded: the guild file and the member,
/// then the quest's name, short ID, attempt, and step or check, ending with a run's `turn`; none
/// for a session or run no guild started.
fn guild_rows(label: Option<&GuildLabel>, turn: Option<u32>) -> Vec<(&'static str, String)> {
    let Some(label) = label else {
        return Vec::new();
    };
    let profile = label
        .guild
        .profile
        .as_ref()
        .map_or_else(String::new, |profile| format!(", profile {profile}"));
    let mut rows = vec![(
        "Guild",
        format!(
            "{}, member {}{profile}",
            Escaped(&label.guild.file),
            label.guild.member
        ),
    )];
    if let Some(quest) = &label.quest {
        let place = match &quest.check_of {
            Some(step) => format!("check {} of {step}", quest.step),
            None => format!("step {}", quest.step),
        };
        let turn = turn.map_or_else(String::new, |turn| format!(", turn {turn}"));
        rows.push((
            "Quest",
            format!(
                "{} {}, attempt {}, {place}{turn}",
                quest.name,
                quest.id.short(),
                quest.attempt
            ),
        ));
    }
    rows
}

/// One line of a session's facts: the label in its column, then the value.
pub(crate) fn labelled(label: &str, value: &str) -> String {
    format!("{label:<13}{value}")
}

/// The sessions nested invocations started from this one, under one label: short ID, agent, and
/// state, the agents padded so the states line up.
fn children_lines(children: &[ChildDetail]) -> impl Iterator<Item = String> {
    let agents: Vec<String> = children
        .iter()
        .map(|child| Escaped(&child.agent).to_string())
        .collect();
    let width = column_width(agents.iter().map(String::as_str));
    children
        .iter()
        .zip(agents)
        .enumerate()
        .map(move |(index, (child, agent))| {
            let label = if index == 0 { "Children" } else { "" };
            let value = format!(
                "{}  {agent:<width$}  {}",
                child.session_id.short(),
                state_name(child.state)
            );
            labelled(label, &value)
        })
}

/// A run's MCP servers with the configuration each used, `as packaged` when none.
fn mcp_line(servers: &BTreeMap<String, McpUse>) -> String {
    let servers = servers.iter().map(|(server, used)| {
        let configuration = used.configuration.as_ref().map_or_else(
            || "as packaged".to_owned(),
            |name| Untrusted(name).to_string(),
        );
        format!("{} {configuration}", Untrusted(server))
    });
    comma_list(servers, ", ")
}

/// Shows the sessions `pandra session remove` removed, one per line.
fn render_session_rm(style: Style, document: &SessionRemoveDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&removed_sessions_text(&document.removed))
}

/// Shows the sessions removed by prune, with warnings on standard error.
pub(crate) fn render_session_prune(
    style: Style,
    document: &SessionPruneDocument,
) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    for skipped in &document.skipped {
        output::stderr_text(&skipped_line(skipped))?;
    }
    warnings(style, &document.warnings)?;
    output::stdout_text(&removed_sessions_text(&document.removed))
}

/// Shows the sessions removed before `pandra session remove` failed, which the error carries in its
/// details. The error follows on standard error.
fn render_session_rm_partial(_style: Style, error: &OpError) -> io::Result<()> {
    if let Some(skipped) = error
        .to_error_object()
        .details
        .and_then(|details| details.get("skipped").cloned())
    {
        let skipped: Vec<SkippedSession> =
            serde_json::from_value(skipped).map_err(io::Error::other)?;
        for skipped in skipped {
            output::stderr_text(&skipped_line(&skipped))?;
        }
    }
    output::stdout_text(&removed_sessions_text(&done_before(error, "removed")))
}

/// The line for a session a removal skipped, saying why in words; a reason with no words of its
/// own shows its code.
fn skipped_line(skipped: &SkippedSession) -> String {
    format!(
        "skipped {}: {}\n",
        skipped.session_id.short(),
        skipped_reason(skipped.reason)
    )
}

/// One line per removed session, with its full ID.
fn removed_sessions_text(removed: &[RemovedSession]) -> String {
    lines(removed.iter().map(|session| {
        format!(
            "Removed session {}",
            titled(session.session_id, session.name.as_ref())
        )
    }))
}

/// A session's name, or `-` for none.
fn name_text(name: Option<&SessionName>) -> String {
    name.map_or_else(|| "-".to_owned(), |name| Untrusted(name).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pandra_protocol::testing::{quest_label, run_guild_label};
    use pandra_protocol::{
        AddedSource, AncestryDetail, GuildLabel, QuestLabel, RecordedInstructions, RunGuildLabel,
        RunId, RunQuestLabel, RunSkills, SessionId, SessionState, WorktreeDetail,
    };

    /// The session of `session inspect`'s published example, with no children.
    fn inspected() -> SessionDetail {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../pandra-protocol/schemas/1.0/session-inspect.schema.json"
        ))
        .expect("the committed schema is JSON");
        serde_json::from_value(schema["examples"][0]["sessions"][0].clone())
            .expect("the example is a session")
    }

    #[test]
    fn a_sessions_provenance_is_shown() {
        let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let session = SessionDetail {
            provenance: Some(pandra_package::Provenance {
                source: Some(pandra_package::SourceProvenance {
                    uri: "git+https://github.com/acme/agents".to_owned(),
                    revision: "8d2e5f0c1b4a7d9e3f6a2c5b8e1d4f7a0c3b6e9d".to_owned(),
                    path: Some("reviewer".to_owned()),
                }),
                base: Some(pandra_package::BaseProvenance {
                    uri: "oci://ghcr.io/acme/base".to_owned(),
                    digest: digest.parse().expect("a digest"),
                    revision: None,
                    path: None,
                }),
                dependencies: Vec::new(),
            }),
            ..inspected()
        };

        let text = session_text(&session);

        let shown: Vec<&str> = text
            .lines()
            .skip_while(|line| !line.starts_with("Digest"))
            .skip(1)
            .take(2)
            .collect();
        assert_eq!(
            shown,
            [
                "Source       git+https://github.com/acme/agents at 8d2e5f0c1b4a7d9e3f6a2c5b8e1d4f7a0c3b6e9d, path reviewer",
                "Base         oci://ghcr.io/acme/base (sha256:0000000000000000000000000000000000000000000000000000000000000000)",
            ]
        );
    }

    #[test]
    fn a_sessions_children_are_shown() {
        let child = |byte: u8, agent: &str, state| ChildDetail {
            session_id: SessionId::from_random_bytes([byte; 16]),
            name: None,
            agent: agent.to_owned(),
            state,
            parent_run: RunId::from_random_bytes([0; 16]),
            created_at: "2026-11-10T12:00:00Z".parse().expect("a timestamp"),
        };
        let session = SessionDetail {
            children: vec![
                child(1, "reviewer", SessionState::Idle),
                child(2, "ghcr.io/acme/tester", SessionState::Active),
            ],
            ..inspected()
        };

        let text = session_text(&session);

        let shown: Vec<&str> = text
            .lines()
            .skip_while(|line| !line.starts_with("Children"))
            .take_while(|line| !line.is_empty())
            .collect();
        assert_eq!(
            shown,
            [
                "Children     010101010101  reviewer             idle",
                "             020202020202  ghcr.io/acme/tester  active",
            ]
        );
        assert!(!session_text(&inspected()).contains("Children"));
    }

    /// A session on the VM backend shows its disk and image under `Backend`, and a run's VM its
    /// image, kernel, CPUs, memory, network preset, added destinations, and published ports,
    /// without origins.
    #[test]
    fn a_vm_session_shows_its_backend() {
        let mut session = inspected();
        session.backend = SessionBackendDetail {
            kind: pandra_protocol::Backend::Vm,
            disk: Some("0123456789abcdef0123456789abcdef".to_owned()),
            image: Some("ghcr.io/acme/base:1".to_owned()),
            image_digest: Some(
                format!("sha256:{}", "ab".repeat(32))
                    .parse()
                    .expect("a digest"),
            ),
            approved_hosts: vec!["a.test:443".to_owned(), "b.\u{1b}test:443".to_owned()],
            recorded_network: Some(pandra_protocol::NetworkPreset::Open),
        };
        session.runs[0].vm = Some(RunVm {
            image: "ghcr.io/acme/base:1".to_owned(),
            image_digest: format!("sha256:{}", "ab".repeat(32))
                .parse()
                .expect("a digest"),
            kernel: None,
            cpus: 2,
            memory: "2GiB".parse().expect("a size"),
            network: pandra_protocol::NetworkPreset::Balanced,
            allow_hosts: vec!["a.test:443".to_owned(), "b.test:8443".to_owned()],
            publish: vec!["3000:3000".to_owned()],
        });

        let text = session_text(&session);

        let (rows, runs) = text.split_once("\n\n").expect("a run block");
        let block = |text: &str, start: &str, count: usize| -> Vec<String> {
            text.lines()
                .skip_while(|line| *line != start)
                .take(count)
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(
            block(rows, "Backend      vm", 6),
            [
                "Backend      vm",
                "             disk 0123456789abcdef0123456789abcdef",
                "             image ghcr.io/acme/base:1",
                "             network open (recorded)",
                "             approved a.test:443",
                r"             approved b.\u{1b}test:443",
            ],
            "{text}"
        );
        assert_eq!(
            block(runs, "  Backend      vm", 9),
            [
                "  Backend      vm",
                "               image ghcr.io/acme/base:1",
                "               kernel local",
                "               cpus 2",
                "               memory 2GiB",
                "               network balanced",
                "               allow-host a.test:443",
                "               allow-host b.test:8443",
                "               publish 3000:3000",
            ],
            "{text}"
        );
    }

    /// `session inspect` shows the session's target, worktree, environment, and parent, and each
    /// run's record in the rows of the run plan, every value a record holds escaped.
    #[test]
    fn a_runs_record_is_shown_in_the_plans_rows() {
        let mut session = inspected();
        session.target = Some("work".to_owned());
        session.worktree = Some(WorktreeDetail {
            repository: "/home/me/project/.git".to_owned(),
            branch: "pandra/9f2c4e1a7b3d".to_owned(),
            start_commit: "ab".repeat(20),
        });
        session.environment = Some("cd".repeat(32));
        session.ancestry = Some(AncestryDetail {
            parent_run: RunId::from_random_bytes([7; 16]),
            parent_session: Some(SessionId::from_random_bytes([8; 16])),
            root_run: RunId::from_random_bytes([7; 16]),
        });
        let run = &mut session.runs[0];
        let skills = run.skills.as_mut().expect("the example's skills");
        skills.preloaded = vec!["lint".to_owned()];
        run.effective.model = Some("m\u{1b}[2J".to_owned());
        run.effective.effort = Some("high".to_owned());
        run.effective.harness_args = 2;
        run.added.first_launch_instructions = vec![RecordedInstructions {
            source: AddedSource::Pandra,
            paths: Vec::new(),
            sha256: "ab".repeat(32),
        }];
        run.mcp_servers.insert(
            "notes".to_owned(),
            McpUse {
                configuration: None,
                method: "remote:https://notes.example/mcp".to_owned(),
                replaced: false,
            },
        );

        let text = session_text(&session);

        let (rows, runs) = text.split_once("\n\n").expect("a run block");
        let labels: Vec<&str> = rows.lines().map(|line| line[..13].trim_end()).collect();
        assert_eq!(
            labels,
            [
                "Session",
                "Name",
                "Agent",
                "Digest",
                "Source",
                "Target",
                "Harness",
                "Backend",
                "State",
                "Last run",
                "Workspace",
                "Worktree",
                "Harness home",
                "Environment",
                "Created",
                "Updated",
                "Runs",
                "Parent",
            ]
        );
        for row in [
            "Target       work",
            "Worktree     branch pandra/9f2c4e1a7b3d from abababababab",
            "Environment  cdcdcdcdcdcd",
            "Parent       080808080808 (run 070707070707)",
        ] {
            assert!(rows.lines().any(|line| line == row), "{row:?} in\n{rows}");
        }
        assert_eq!(
            runs,
            "Run 4b1d0e9a2c7f\n\
             \x20 Harness      claude-code 2.1.285 at /usr/local/bin/claude\n\
             \x20 Model        m\\u{1b}[2J\n\
             \x20 Effort       high\n\
             \x20 Permission   auto\n\
             \x20 Mode         headless\n\
             \x20 Arguments    2 after --\n\
             \x20 MCP servers  notes as packaged, slack slack-work\n\
             \x20 Outcome      completed, exit code 0\n\
             \x20 Skills\n\
             \x20   preloaded     lint\n\
             \x20   loaded\n\
             \x20     this run    review\n\
             \x20   not loaded    simplify\n\
             \x20 Added\n\
             \x20   instructions  pandra  yes  /home/me/.config/pandra/AGENTS.md  3b4c5d6e7f80\n\
             \x20   first launch  pandra  yes  abababababab\n\
             \x20   skills        pandra  yes  notes\n"
        );
    }

    /// A session without a target, a worktree, an environment, or a parent session shows
    /// `none` for the target and the parent run alone, and no rows for the others.
    #[test]
    fn a_plain_sessions_rows_leave_out_what_it_lacks() {
        let mut plain = inspected();
        plain.ancestry = Some(AncestryDetail {
            parent_run: RunId::from_random_bytes([7; 16]),
            parent_session: None,
            root_run: RunId::from_random_bytes([7; 16]),
        });
        let text = session_text(&plain);
        assert!(
            text.lines().any(|line| line == "Target       none"),
            "{text}"
        );
        assert!(
            text.lines()
                .any(|line| line == "Parent       run 070707070707"),
            "{text}"
        );
        assert!(
            !text.contains("Environment") && !text.contains("Worktree"),
            "{text}"
        );
    }

    /// A run whose lists are unknown, or all empty, has no `Skills` heading.
    #[test]
    fn a_run_without_skills_has_no_skills_row() {
        for (name, skills) in [
            ("unknown", None),
            ("every list empty", Some(RunSkills::default())),
        ] {
            let mut session = inspected();
            session.runs[0].skills = skills;

            let text = session_text(&session);

            assert!(!text.contains("Skills"), "{name}: {text}");
        }
    }

    /// A run whose conversation loaded no skill has no `loaded` line under `Skills`.
    #[test]
    fn a_run_that_loaded_nothing_has_no_loaded_line() {
        let mut session = inspected();
        session.runs[0].skills = Some(RunSkills {
            not_loaded: vec!["greet".to_owned(), "pandra".to_owned()],
            ..RunSkills::default()
        });

        let text = session_text(&session);

        assert!(
            text.contains("\n  Skills\n    not loaded    greet, pandra\n"),
            "{text}"
        );
    }

    /// A label with the quest `change`'s step or check `step`, checking `check_of`, in `turn`.
    fn label(file: &str, step: &str, check_of: Option<&str>, turn: u32) -> RunGuildLabel {
        let id = "7d3e01a2b3c4d5e6f708192a3b4c5d6e"
            .parse()
            .expect("a quest ID");
        RunGuildLabel {
            quest: Some(RunQuestLabel {
                quest: QuestLabel {
                    check_of: check_of.map(|step| step.parse().expect("a step name")),
                    ..quest_label("change", id, step)
                },
                turn,
            }),
            ..run_guild_label(file, "checker")
        }
    }

    /// The session's lines before `Target`, from the first that starts with `Guild`, and the
    /// first run's two lines after its title.
    fn guild_lines(session: &SessionDetail) -> (Vec<String>, Vec<String>) {
        let text = session_text(session);
        let own = text
            .lines()
            .take_while(|line| !line.starts_with("Target"))
            .skip_while(|line| !line.starts_with("Guild"))
            .map(str::to_owned)
            .collect();
        let run = text
            .lines()
            .skip_while(|line| !line.starts_with("Run "))
            .skip(1)
            .take(2)
            .map(str::to_owned)
            .collect();
        (own, run)
    }

    /// `session inspect` shows the guild and quest a session recorded before its target, and
    /// each run's as its first lines, with the turn.
    #[test]
    fn the_guild_and_quest_are_shown() {
        let file = "/home/me/app/pandra-guild.toml";
        for (step, check_of, turn, quest) in [
            (
                "style",
                Some("implement"),
                2,
                "change 7d3e01a2b3c4, attempt 1, check style of implement",
            ),
            (
                "implement",
                None,
                1,
                "change 7d3e01a2b3c4, attempt 1, step implement",
            ),
        ] {
            let run = label(file, step, check_of, turn);
            let mut session = inspected();
            session.guild = Some(GuildLabel::from(&run));
            session.runs[0].guild = Some(run);

            let (own, runs) = guild_lines(&session);

            assert_eq!(
                own,
                [
                    format!("Guild        {file}, member checker"),
                    format!("Quest        {quest}"),
                ]
            );
            assert_eq!(
                runs,
                [
                    format!("  Guild        {file}, member checker"),
                    format!("  Quest        {quest}, turn {turn}"),
                ]
            );
        }

        // A session of `guild run` has no quest; another session, no guild.
        let mut member = inspected();
        let run = run_guild_label("/home/me/a\u{1b}[2Jpp/pandra-guild.toml", "checker");
        member.guild = Some(GuildLabel::from(&run));
        member.runs[0].guild = Some(run);
        let (own, runs) = guild_lines(&member);
        let line = "Guild        /home/me/a\\u{1b}[2Jpp/pandra-guild.toml, member checker";
        assert_eq!(own, [line]);
        assert_eq!(runs[0], format!("  {line}"));
        assert!(!runs[1].contains("Quest"), "{runs:?}");
        let text = session_text(&inspected());
        assert!(!text.contains("Guild") && !text.contains("Quest"), "{text}");
    }
}
