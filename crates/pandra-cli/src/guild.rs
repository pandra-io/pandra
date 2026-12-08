//! `pandra guild`: the arguments of the commands over the nearest guild's members, the requests
//! they make, and how their results are shown.

use std::env;
use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::str::FromStr as _;
use std::time::SystemTime;

use clap::{Args, Subcommand};
use pandra_fs::EnvVars;
use pandra_ops::session::{ListRequest, ListScope, session_cells};
use pandra_ops::{
    ConfiguredPolicy, Context, GuildAddRequest, GuildEdited, GuildLockRequest, GuildOptions,
    GuildPullRequest, GuildRemoveRequest, GuildSyncRequest, GuildTrustRequest, Invocation,
    LockfileMode, MemberEdit, fields_text, reference_rows,
};
use pandra_package::{Escaped, ShownCommand, Untrusted};
use pandra_protocol::{
    Backend, CommandLine, GuildDocument, GuildListDocument, GuildMemberEntry, GuildMemberOutcome,
    GuildPsDocument, GuildSessionEntry, HarnessKind, MemberOutcome,
};
use tokio::runtime::Runtime;

use crate::agent::{blocker_codes, listed_description};
use crate::args::Cli;
use crate::distribution::pulled_block;
use crate::execute::execute;
use crate::logs::Inert;
use crate::offline_arg::offline_remedy;
use crate::render::{
    self, Coloring, Format, Shown, Style, json_or_warnings, lines, listing, terminal_table,
};
use crate::run::{HarnessArgs, RunArgs, check_args, fail_before_run, run_checked};
use crate::session::{ListArgs, no_sessions};
use crate::signals::SignalMode;
use crate::{completion, context, output};

/// The `guild` commands.
#[derive(Debug, Subcommand)]
pub(crate) enum GuildCommand {
    /// List the members and quests.
    ///
    /// Shows whether each member is ready to run.
    #[command(visible_alias = "ls")]
    List(GuildArgs),
    /// Add a member, or change its source.
    ///
    /// Reads SOURCE, the URL a browser shows, a Git or OCI reference, or a path, into the member's
    /// keys in pandra-guild.toml, creating the file when there is none, and brings
    /// pandra-guild.lock up to date.
    Add {
        /// The member's name.
        #[arg(value_name = "NAME")]
        name: String,
        /// What the member comes from.
        #[arg(value_name = "SOURCE")]
        source: String,
    },
    /// Remove a member.
    ///
    /// Removes the member's table from pandra-guild.toml and its pin from pandra-guild.lock.
    #[command(visible_alias = "rm")]
    Remove {
        /// The member's name.
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Create or update pandra-guild.lock.
    Lock(GuildLockArgs),
    /// Fetch the members' pinned packages.
    ///
    /// Fetches the pinned package of every remote member, or of the members named, that the store
    /// lacks.
    Pull {
        /// The members; every member when absent.
        #[arg(value_name = "NAME")]
        names: Vec<String>,
    },
    /// Approve the members' packages.
    ///
    /// Shows what the members' pinned packages contain, and approves those that need it after one
    /// question.
    Trust {
        /// The members; every member when absent.
        #[arg(value_name = "NAME")]
        names: Vec<String>,
    },
    /// Prepare the members to run.
    ///
    /// Prepares every member, or the members named, as `pandra sync` prepares one agent.
    Sync(GuildSyncArgs),
    /// Run a member.
    ///
    /// Takes the options of `pandra run`.
    #[command(
        mut_arg("reference", |arg| arg.value_name("NAME").help("The member to run").index(1)),
        mut_arg("harness_args", |arg| arg.index(2))
    )]
    Run(Box<GuildRunArgs>),
    /// List the sessions of the guild.
    ///
    /// Lists the sessions that guild run and quest run created from the guild file, in every
    /// worktree of the repository, with their member and quest.
    Ps(ListArgs),
}

/// The options of every guild command that applies a profile.
#[derive(Debug, Args)]
pub(crate) struct GuildArgs {
    /// Apply this profile of the guild; `PANDRA_GUILD_PROFILE` names one otherwise.
    #[arg(long, value_name = "NAME")]
    profile: Option<String>,
}

impl GuildArgs {
    /// The options as the guild's operations take them.
    pub(crate) fn options(&self) -> GuildOptions {
        GuildOptions {
            profile: self.profile.clone(),
        }
    }
}

/// The arguments of `pandra guild run`: those of `pandra run`, and the profile.
#[derive(Debug, Args)]
pub(crate) struct GuildRunArgs {
    #[command(flatten)]
    pub(crate) run: RunArgs,

    #[command(flatten)]
    pub(crate) guild: GuildArgs,
}

/// The arguments of `pandra guild lock`.
#[derive(Debug, Args)]
pub(crate) struct GuildLockArgs {
    /// Resolve every remote member's tag or branch again, or only NAME's.
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "", conflicts_with = "check")]
    upgrade: Option<String>,

    /// Change nothing: exit 1 when the lockfile is stale or missing although required.
    #[arg(long)]
    check: bool,
}

/// The arguments of `pandra guild sync`.
#[derive(Debug, Args)]
pub(crate) struct GuildSyncArgs {
    /// The members; every member when absent.
    #[arg(value_name = "NAME")]
    names: Vec<String>,

    /// Prepare every member for this harness: claude-code, codex, pi, or antigravity.
    #[arg(long, value_name = "NAME", add = completion::harnesses())]
    harness: Option<HarnessKind>,

    /// Bring a `path` member's pandra.lock up to date first.
    #[arg(long)]
    lock_update: bool,

    /// Fetch a `path` member's sources and install the harness and tools, without building it.
    #[arg(long)]
    no_install_project: bool,

    /// Prepare every member for runs on the host, or in a microVM.
    #[arg(long, value_name = "host|vm", value_parser = Inert(Backend::from_str))]
    backend: Option<Backend>,

    #[command(flatten)]
    pub(crate) guild: GuildArgs,
}

/// Runs a `guild` command.
pub(crate) fn guild(
    cli: &Cli,
    runtime: &Runtime,
    command: &GuildCommand,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    match command {
        GuildCommand::List(args) => execute(
            cli,
            |cx| {
                let document = runtime.block_on(pandra_ops::guild_list(cx, &args.options()))?;
                let mut dry_run = pandra_ops::pandra_words(cx);
                dry_run.extend(["guild", "run", "NAME", "--dry-run"].map(str::to_owned));
                // The member as the listing showed it, whether the flag or the variable chose.
                if let Some(profile) = &document.profile {
                    dry_run.extend(["--profile".to_owned(), profile.clone()]);
                }
                Ok((CommandLine::new(dry_run), document))
            },
            |style, (dry_run, document)| render_guild_list(style, document, dry_run),
        ),
        GuildCommand::Ps(args) => {
            let scope = args.scope();
            execute(
                cli,
                |cx| pandra_ops::guild_ps(cx, ListRequest { all: scope }),
                |style, document| render_guild_ps(style, document, scope, SystemTime::now()),
            )
        }
        GuildCommand::Add { name, source } => with_edit(cli, |cx| {
            let request = GuildAddRequest {
                name: name.clone(),
                source: source.clone(),
            };
            runtime.block_on(pandra_ops::guild_add(cx, request))
        }),
        GuildCommand::Remove { name } => with_edit(cli, |cx| {
            let request = GuildRemoveRequest { name: name.clone() };
            runtime.block_on(pandra_ops::guild_remove(cx, request))
        }),
        GuildCommand::Lock(args) => {
            let request = match (&args.upgrade, args.check) {
                (_, true) => GuildLockRequest::Check,
                (None, false) => GuildLockRequest::Lock,
                (Some(name), false) if name.is_empty() => GuildLockRequest::Upgrade(None),
                (Some(name), false) => GuildLockRequest::Upgrade(Some(name.clone())),
            };
            with_invocation(cli, |cx| {
                runtime.block_on(pandra_ops::guild_lock(cx, request))
            })
        }
        GuildCommand::Pull { names } => with_invocation(cli, |cx| {
            let request = GuildPullRequest {
                names: names.clone(),
            };
            runtime.block_on(pandra_ops::guild_pull(cx, request))
        }),
        GuildCommand::Trust { names } => with_invocation(cli, |cx| {
            let request = GuildTrustRequest {
                names: names.clone(),
            };
            runtime.block_on(pandra_ops::guild_trust(cx, request))
        }),
        GuildCommand::Sync(args) => with_invocation(cli, |cx| {
            let request = GuildSyncRequest {
                names: args.names.clone(),
                harness: args.harness,
                lockfile: if args.lock_update {
                    LockfileMode::Update
                } else {
                    LockfileMode::Frozen
                },
                no_install_project: args.no_install_project,
                guild: args.guild.options(),
                backend: args.backend,
            };
            runtime.block_on(pandra_ops::guild_sync(cx, request))
        }),
        GuildCommand::Run(args) => run_member(cli, runtime, args, signals),
    }
}

/// `pandra guild run`: `run`'s options are checked first, then the member is resolved (its pinned
/// package fetched when the store lacks it, for a dry run too), what its name stands for is said
/// on standard error, and the run is `pandra run` of the resolved reference.
fn run_member(
    cli: &Cli,
    runtime: &Runtime,
    member_args: &GuildRunArgs,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let args = &member_args.run;
    let harness_args = HarnessArgs::Run(args);
    let detail = match check_args(cli, &harness_args, "guild run") {
        Ok(detail) => detail,
        Err(exit) => return exit,
    };
    // The owner fetches the member's package, as a run does before its session event.
    if let Some(exit) = crate::detach::launch(cli, &harness_args) {
        return exit;
    }
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    let name = args.reference.as_str();
    let interaction = crate::run::chosen(cli, &env_vars, &harness_args).mode;
    let request = pandra_ops::MemberRunRequest {
        name: name.to_owned(),
        guild: member_args.guild.options(),
        target: args.target.clone(),
        harness: args.harness,
        provider: args.provider.clone(),
        backend: args.backend,
        vm: args.vm.options(),
        interaction,
    };
    let resolved = context::build(cli, env_vars).and_then(|command| {
        command.run(|cx| {
            // A signal stops the fetch of the member's package as it stops the run.
            let cx = &crate::signals::with_signals(cx.clone(), signals);
            runtime.block_on(pandra_ops::member_run(cx, &request))
        })
    });
    if let Some(exit) = crate::signals::stopped() {
        return Ok(exit);
    }
    let resolved = match resolved {
        Ok(resolved) => resolved,
        Err(error) => {
            return fail_before_run(cli, args, signals, detail, offline_remedy(error));
        }
    };
    let resolution = (style.format == Format::Text && !style.quiet).then(|| {
        format!(
            "{name}: {} ({}{})\n",
            Untrusted(render::user_path(Path::new(&resolved.reference)).display()),
            Escaped(render::user_path(Path::new(&resolved.label.guild.file)).display()),
            resolved.shown.suffix()
        )
    });
    let member = RunArgs {
        reference: resolved.reference.clone(),
        ..args.clone()
    };
    run_checked(
        cli,
        runtime,
        &member,
        signals,
        detail,
        Some(&resolved),
        resolution.as_deref(),
    )
}

/// Runs `operation` and shows its document with [`render_guild`], whose pull summaries name the
/// steps that fit the context the command ran in.
fn with_invocation(
    cli: &Cli,
    operation: impl FnOnce(&Context) -> Result<GuildDocument, pandra_ops::OpError>,
) -> io::Result<ExitCode> {
    execute(
        cli,
        |cx| {
            let document = operation(cx)?;
            let backends = member_backends(cx, &document);
            Ok(((pandra_ops::invocation(cx), backends), document))
        },
        |style, ((invocation, backends), document)| {
            render_guild(style, document, (*invocation, backends))
        },
    )
}

/// Where the configuration runs each member of `document`, which its summary says.
fn member_backends(cx: &Context, document: &GuildDocument) -> Vec<(Backend, ConfiguredPolicy)> {
    document
        .members
        .iter()
        .map(|member| {
            (
                pandra_ops::configured_backend(cx, &member.agent, None),
                pandra_ops::configured_policy(cx, &member.agent),
            )
        })
        .collect()
}

/// Runs `operation`, an edit of the guild file, and shows what it did with
/// [`render_guild_edited`].
fn with_edit(
    cli: &Cli,
    operation: impl FnOnce(&Context) -> Result<GuildEdited, pandra_ops::OpError>,
) -> io::Result<ExitCode> {
    execute(
        cli,
        |cx| {
            let edited = operation(cx)?;
            let backends = member_backends(cx, &edited.document);
            Ok(((pandra_ops::invocation(cx), backends), edited))
        },
        |style, ((invocation, backends), edited)| {
            render_guild_edited(style, edited, (*invocation, backends))
        },
    )
}

/// Shows the members as `agent list` shows agents, with `MEMBER` first and `?` for a readiness that
/// is not known, then the quests with their steps and the profiles with their members when there
/// are any, `*` marking the one that applies, or the document with `--json`; `-q` prints the
/// members' names alone.
///
/// `dry_run` is the command that checks a member, which the note under the members' table names.
pub(crate) fn render_guild_list(
    style: Style,
    document: &GuildListDocument,
    dry_run: &CommandLine,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if style.quiet {
        return output::stdout_text(&lines(
            document.members.iter().map(|member| member.name.clone()),
        ));
    }
    let mut text = String::new();
    if document.members.is_empty() {
        // A guild whose quests only run commands has no members, and still its quests.
        output::stderr_text("The guild has no members.\n")?;
    } else {
        text = members_table(style, document, dry_run)?;
    }
    if !document.quests.is_empty() {
        let mut rows = vec![["QUEST", "STEPS", "DESCRIPTION"].map(str::to_owned)];
        rows.extend(document.quests.iter().map(|quest| {
            let steps: Vec<&str> = quest.steps.iter().map(|step| step.name.as_str()).collect();
            [
                quest.name.clone(),
                steps.join(", "),
                listed_description(quest.description.as_deref()),
            ]
        }));
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&terminal_table(style, rows, &[1, 2]));
    }
    if !document.profiles.is_empty() {
        let mut rows = vec![["PROFILE", "MEMBERS"].map(str::to_owned)];
        rows.extend(document.profiles.iter().map(|profile| {
            let applied = document.profile.as_ref() == Some(&profile.name);
            let members: Vec<&str> = profile
                .members
                .iter()
                .map(|member| member.name.as_str())
                .collect();
            [
                if applied {
                    format!("{} *", profile.name)
                } else {
                    profile.name.clone()
                },
                members.join(", "),
            ]
        }));
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&terminal_table(style, rows, &[1]));
    }
    output::stdout_text(&text)
}

/// The cells of `member`'s row: its harness, or `-` when none is listed, and the model a run
/// requests, `(harness)` when the harness chooses, as `config target list` shows a target's.
fn member_cells(member: &GuildMemberEntry) -> io::Result<[String; 7]> {
    let (harness, model) = match &member.harness {
        Some(harness) => (
            Escaped(harness).to_string(),
            member.model.as_ref().map_or_else(
                || "(harness)".to_owned(),
                |model| Escaped(model).to_string(),
            ),
        ),
        None => ("-".to_owned(), "-".to_owned()),
    };
    Ok([
        member.name.clone(),
        Escaped(&member.agent).to_string(),
        harness,
        model,
        listed_description(member.description.as_deref()),
        match member.ready {
            Some(true) => "yes",
            Some(false) => "no",
            None => "?",
        }
        .to_owned(),
        blocker_codes(&member.blockers)?,
    ])
}

/// The table of the guild's members.
fn members_table(
    style: Style,
    document: &GuildListDocument,
    dry_run: &CommandLine,
) -> io::Result<String> {
    let mut rows = vec![
        [
            "MEMBER",
            "AGENT",
            "HARNESS",
            "MODEL",
            "DESCRIPTION",
            "READY",
            "BLOCKERS",
        ]
        .map(str::to_owned),
    ];
    for member in &document.members {
        rows.push(member_cells(member)?);
    }
    // MEMBER, AGENT, and DESCRIPTION are cut as `agent list` cuts its names; the model, which a
    // profile chooses, is cut only when the table still does not fit once they are.
    if let Some(width) = style.stdout_width {
        render::fit_columns(&mut rows, width, &[0, 1, 4]);
        render::fit_columns(&mut rows, width, &[3]);
    }
    let mut text = render::table(&rows);
    // A note under the table, as `search` has one.
    if document.members.iter().any(|member| member.ready.is_none()) {
        text.push_str("?: a local project is built only when it runs; to check it now:\n  ");
        text.push_str(&ShownCommand(dry_run.render()).to_string());
        text.push('\n');
    }
    Ok(text)
}

/// The columns of `guild ps`: those of `pandra ps` with the member, the quest, and the step in
/// place of the agent and the harness.
const GUILD_PS_COLUMNS: [&str; 8] = [
    "SESSION", "NAME", "MEMBER", "QUEST", "STEP", "STATUS", "LAST RUN", "UPDATED",
];

/// The columns of [`GUILD_PS_COLUMNS`] a terminal too narrow for the rows shortens: the name.
const GUILD_PS_CUTTABLE: [usize; 1] = [1];

/// Shows the guild's sessions `scope` lists as `pandra ps` shows sessions, or with `--quiet` one
/// short ID per line.
fn render_guild_ps(
    style: Style,
    document: &GuildPsDocument,
    scope: ListScope,
    now: SystemTime,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let sessions = &document.sessions;
    listing(
        style,
        sessions
            .iter()
            .map(|entry| entry.session.session_id.short()),
        &no_sessions("pandra guild ps", scope),
        GUILD_PS_COLUMNS,
        sessions
            .iter()
            .map(|entry| guild_ps_cells(entry, now).map(|cell| Escaped(cell).to_string())),
        &GUILD_PS_CUTTABLE,
    )
}

/// The cells of `entry`'s row under [`GUILD_PS_COLUMNS`], unescaped: `pandra ps`'s cells with the
/// member, the quest's name and short ID, and the step, or `{step} / {check}` for a check, in place
/// of the agent and the harness; `-` for the quest and the step of a session of `guild run`.
fn guild_ps_cells(entry: &GuildSessionEntry, now: SystemTime) -> [String; 8] {
    let [id, name, _agent, _harness, state, outcome, updated] = session_cells(&entry.session, now);
    let (quest, step) = entry.quest.as_ref().map_or_else(
        || ("-".to_owned(), "-".to_owned()),
        |quest| {
            let step = match &quest.check_of {
                Some(step) => format!("{step} / {}", quest.step),
                None => quest.step.to_string(),
            };
            (format!("{} {}", quest.name, quest.id.short()), step)
        },
    );
    [
        id,
        name,
        entry.member.to_string(),
        quest,
        step,
        state,
        outcome,
        updated,
    ]
}

/// Shows what a guild command did, one block per member with a blank line between them: the
/// sentence of its outcome, then for a package it fetched or pinned again the block `pandra pull`
/// prints, and otherwise its reference; the document with `--json`.
pub(crate) fn render_guild(
    style: Style,
    document: &GuildDocument,
    (invocation, backends): (Invocation, &[(Backend, ConfiguredPolicy)]),
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&member_blocks(
        document,
        (invocation, backends),
        style.stdout,
    ))
}

/// Shows what `guild add` or `guild remove` did to the guild file on one line, after `Created`
/// when it created the file, then a blank line and the blocks of [`render_guild`]; or, with
/// `--json`, the document of `guild lock --json`.
fn render_guild_edited(
    style: Style,
    edited: &GuildEdited,
    (invocation, backends): (Invocation, &[(Backend, ConfiguredPolicy)]),
) -> io::Result<()> {
    let document = &edited.document;
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let file = Escaped(render::user_path(Path::new(&document.guild)).display());
    let member = Untrusted(&edited.member);
    let created = if edited.created {
        format!("Created {file}\n")
    } else {
        String::new()
    };
    let line = match edited.edit {
        MemberEdit::Added => format!("Added {member} to {file}"),
        MemberEdit::Updated => format!("Updated {member} in {file}"),
        MemberEdit::Unchanged => format!("{member} is already in {file}"),
        MemberEdit::Removed => format!("Removed {member} from {file}"),
    };
    let blocks = member_blocks(document, (invocation, backends), style.stdout);
    output::stdout_text(&format!("{created}{line}\n\n{blocks}"))
}

/// The block of each member of `document`, with a blank line between them; a pulled member's
/// summary says where its entry of `backends` runs it.
fn member_blocks(
    document: &GuildDocument,
    (invocation, backends): (Invocation, &[(Backend, ConfiguredPolicy)]),
    coloring: Coloring,
) -> String {
    let blocks: Vec<String> = document
        .members
        .iter()
        .zip(backends)
        .map(|(member, backend)| member_block(member, (invocation, *backend), coloring))
        .collect();
    blocks.join("\n")
}

/// One member's block, ending with a newline; a pulled member's summary says where `backend`
/// runs it.
fn member_block(
    member: &GuildMemberOutcome,
    (invocation, backend): (Invocation, (Backend, ConfiguredPolicy)),
    coloring: Coloring,
) -> String {
    let title = outcome_sentence(&member.name, member.outcome);
    if let Some(pulled) = &member.summary {
        // The member's reference, which keeps the tag or branch its pin was resolved from.
        let reference = member.reference.as_deref().unwrap_or(&pulled.reference);
        return pulled_block(
            &title,
            reference,
            (pulled, None),
            (invocation, backend),
            coloring,
        );
    }
    let Some(reference) = &member.reference else {
        return format!("{title}\n");
    };
    let rows: Vec<(&str, String)> = match &member.package_digest {
        // A `path` member has no package digest, and its reference is its directory.
        None => vec![("Path:", Untrusted(reference).to_string())],
        Some(digest) => reference_rows(reference, digest),
    };
    format!("{title}\n{}\n", fields_text(&rows))
}

/// The sentence that says what happened to the member `name`.
fn outcome_sentence(name: &str, outcome: MemberOutcome) -> String {
    match outcome {
        MemberOutcome::Pinned => format!("Pinned {name}"),
        MemberOutcome::Unchanged => format!("Pinned {name} (unchanged)"),
        MemberOutcome::Removed => format!("Removed the pin of {name}"),
        MemberOutcome::Local => format!("{name} is a local project"),
        MemberOutcome::Fetched => format!("Pulled {name}"),
        MemberOutcome::Present => format!("{name} is already in the store"),
        MemberOutcome::Approved => format!("Approved {name}"),
        MemberOutcome::ApprovedAlready => format!("{name} is approved already"),
        MemberOutcome::Prepared => format!("Prepared {name}"),
        MemberOutcome::Incomplete => format!("{name} is incomplete"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use pandra_protocol::testing::quest_label;
    use pandra_protocol::{
        CommandLine, GuildListDocument, GuildMemberEntry, GuildSessionEntry, HarnessKind, Issue,
        IssueCode, Outcome, QuestLabel, SessionState, SessionSummary,
    };

    use super::{guild_ps_cells, member_cells, members_table};
    use crate::render::{Coloring, Format, Style};

    fn entry(quest: Option<QuestLabel>) -> GuildSessionEntry {
        GuildSessionEntry {
            session: SessionSummary {
                session_id: "f499819fdd5f4c6e8f90a1b2c3d4e5f6".parse().expect("an ID"),
                name: None,
                agent: "ghcr.io/acme/coder".to_owned(),
                package_digest:
                    "sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67"
                        .parse()
                        .expect("a digest"),
                harness: HarnessKind::ClaudeCode,
                state: SessionState::Idle,
                last_run_outcome: Some(Outcome::Completed),
                workspace: "/home/me/app".to_owned(),
                created_at: "2026-11-17T06:12:03Z".parse().expect("a time"),
                updated_at: "2026-11-17T06:14:41Z".parse().expect("a time"),
            },
            member: "coder".parse().expect("a name"),
            quest,
        }
    }

    fn quest(step: &str, check_of: Option<&str>) -> QuestLabel {
        let id = "7d3e01a2b3c4d5e6f708192a3b4c5d6e".parse().expect("an ID");
        QuestLabel {
            check_of: check_of.map(|step| step.parse().expect("a name")),
            ..quest_label("change", id, step)
        }
    }

    #[test]
    fn a_row_shows_the_member_quest_and_step() {
        let now = SystemTime::UNIX_EPOCH;
        let quest_and_step = |quest| {
            let [id, _, member, quest, step, state, ..] = guild_ps_cells(&entry(quest), now);
            assert_eq!(
                (id, member, state),
                (
                    "f499819fdd5f".to_owned(),
                    "coder".to_owned(),
                    "idle".to_owned()
                )
            );
            (quest, step)
        };
        let pair = |quest: &str, step: &str| (quest.to_owned(), step.to_owned());
        assert_eq!(
            quest_and_step(None),
            pair("-", "-"),
            "a session of guild run"
        );
        assert_eq!(
            quest_and_step(Some(quest("implement", None))),
            pair("change 7d3e01a2b3c4", "implement"),
            "a step"
        );
        assert_eq!(
            quest_and_step(Some(quest("style", Some("implement")))),
            pair("change 7d3e01a2b3c4", "implement / style"),
            "a check"
        );
    }

    #[test]
    fn a_member_row_shows_the_harness_and_the_model_a_run_would_use() {
        let rows = [
            (
                "a model the configuration or the profile sets",
                Some("codex"),
                Some("gpt-5.5"),
                ["codex", "gpt-5.5"],
            ),
            (
                "the harness's own model",
                Some("claude-code"),
                None,
                ["claude-code", "(harness)"],
            ),
            ("no harness to run on", None, None, ["-", "-"]),
        ];
        for (row, harness, model, expected) in rows {
            let member = GuildMemberEntry {
                name: "reviewer".to_owned(),
                agent: "ghcr.io/acme/reviewer".to_owned(),
                reference: None,
                package_digest: None,
                description: None,
                harness: harness.map(str::to_owned),
                model: model.map(str::to_owned),
                ready: Some(true),
                blockers: Vec::new(),
            };
            let [_, _, harness, model, ..] = member_cells(&member).expect("the cells");
            assert_eq!([harness.as_str(), model.as_str()], expected, "{row}");
        }
    }

    #[test]
    fn the_members_table_fits_80_columns_cutting_the_model_last() {
        let member = |name: &str, agent: &str, description: &str, harness: Option<&str>, model| {
            GuildMemberEntry {
                name: name.to_owned(),
                agent: agent.to_owned(),
                reference: None,
                package_digest: None,
                description: Some(description.to_owned()),
                harness: harness.map(str::to_owned),
                model: harness.and(Some(model)).map(str::to_owned),
                ready: Some(harness.is_some()),
                blockers: harness.map_or_else(
                    || {
                        vec![Issue {
                            code: IssueCode::AgentNotFound,
                            message: "not in the store".to_owned(),
                            details: None,
                        }]
                    },
                    |_| Vec::new(),
                ),
            }
        };
        let style = Style {
            format: Format::Text,
            quiet: false,
            stderr: Coloring::Off,
            stdout: Coloring::Off,
            stdout_width: Some(80),
        };
        // The guild of the guide's listing, with the widest blocker it shows.
        let rows = [
            (
                "a model that fits stays whole",
                "claude-opus-5-5",
                "MEMBER  AGENT  HARNESS      MODEL            DESCRIPTION  READY  BLOCKERS\n\
                 sec...  /h...  claude-code  claude-opus-5-5  Reviews ...  yes    -\n\
                 rel...  gi...  -            -                Drafts r...  no     agent_not_found\n",
            ),
            (
                "a model too long once the other columns are cut is cut last",
                "claude-sonnet-4-20250514",
                "MEMBER  AGENT  HARNESS      MODEL            DESCRIPTION  READY  BLOCKERS\n\
                 sec...  /h...  claude-code  claude-sonne...  Reviews ...  yes    -\n\
                 rel...  gi...  -            -                Drafts r...  no     agent_not_found\n",
            ),
        ];
        for (row, model, expected) in rows {
            let document = GuildListDocument {
                schema_version: "1.0".to_owned(),
                guild: "/home/me/app/pandra-guild.toml".to_owned(),
                members: vec![
                    member(
                        "security-reviewer",
                        "/home/me/app/agents/security-reviewer",
                        "Reviews a change for security",
                        Some("claude-code"),
                        model,
                    ),
                    member(
                        "release-notes",
                        "github.com/acme/agents//release-notes",
                        "Drafts release notes",
                        None,
                        model,
                    ),
                ],
                quests: Vec::new(),
                profile: None,
                profiles: Vec::new(),
                warnings: Vec::new(),
            };

            let table =
                members_table(style, &document, &CommandLine::new(["pandra"])).expect("the table");

            assert_eq!(table, expected, "{row}");
        }
    }
}
