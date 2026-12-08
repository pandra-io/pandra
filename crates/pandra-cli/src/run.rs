//! `pandra run` and `resume`, and their dry runs: the arguments and the requests they make; how
//! the results are shown is in `display`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr as _;

use clap::builder::TypedValueParser;
use clap::error::ErrorKind;
use clap::{Args, CommandFactory, ValueEnum};
use pandra_fs::EnvVars;
use pandra_net::Destination;
use pandra_ops::session::{PickScope, ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{
    Context, EndpointRequest, EnvFlag, LockfileMode, OpError, OutputSchemaSource, PROMPT_STDIN_MAX,
    PromptChoice, ReleaseVersion, RemoveOnExit, RunOutcome, RunRequest, TuiOutcome, VmOptions,
    WorkspaceChoice, release_version,
};
use pandra_package::{EnvVarName, Untrusted};
use pandra_protocol::{
    Backend, DryRunDocument, Effort, ErrorCode, EventDetail, HarnessKind, InteractionMode,
    MemorySize, NetworkPreset, PermissionMode, PublishSpec, SessionName,
};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::completion;
use crate::logs::Inert;
use crate::offline_arg;
use crate::render::{self, Format, Style};
use crate::signals::SignalMode;
use crate::{context, output};

mod display;
mod mode;
pub(crate) mod network;
mod shared;
pub(crate) mod sources;

pub(crate) use display::{
    FieldPlacement, environment_row, hooks_fields, kernel_text, plan_row, planned_section,
    render_answer, render_fields, render_interrupted, render_run_error, session_row, skills_fields,
    skills_lines, vm_fields, workspace_row,
};
use display::{PlanOf, render_dry_run};
pub(crate) use mode::chosen;
use mode::{ModeChoice, flag, mode_flag};
use sources::{SourceArgs, sources};

/// The heading `--help` lists the interaction modes under, with the rule that chooses one.
const INTERACTION: &str = "Interaction (default: the TUI on a terminal, headless otherwise)";

/// The heading `--help` lists the VM's resources under.
const VM_OPTIONS: &str = "VM options (only a run on the vm backend takes them)";

/// The arguments of `pandra run`.
#[derive(Debug, Clone, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is a command-line flag that clap sets"
)]
pub(crate) struct RunArgs {
    /// The agent: `.` for the current project, a name such as reviewer, a digest, a project
    /// directory, a package file, or a remote reference such as ghcr.io/acme/reviewer:1.2.0.
    #[arg(value_name = "AGENT", add = completion::refs())]
    pub(crate) reference: String,

    /// The message to send, instead of the package's prompt; "-" reads it from standard
    /// input, and "" sends only the --prompt-append parts.
    // A value that starts with `-` is the prompt, so `--prompt --json` sends "--json".
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub(crate) prompt: Option<String>,

    /// Add TEXT after the prompt, separated by a blank line; repeatable, in order.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub(crate) prompt_append: Vec<String>,

    #[command(flatten)]
    pub(crate) workspace: WorkspaceArgs,

    /// Give the session a unique name.
    #[arg(long)]
    pub(crate) name: Option<SessionName>,

    /// Request this model for this invocation.
    #[arg(long)]
    pub(crate) model: Option<String>,

    /// Request low, medium, high, xhigh, or max reasoning effort.
    #[arg(long)]
    pub(crate) effort: Option<Effort>,

    /// Use this model provider.
    #[arg(long)]
    pub(crate) provider: Option<String>,

    /// Run with this configured target instead of the one the configuration selects.
    #[arg(long, value_name = "NAME")]
    pub(crate) target: Option<String>,

    /// Run on this harness: claude-code, codex, pi, or antigravity.
    #[arg(long, value_name = "NAME", add = completion::harnesses())]
    pub(crate) harness: Option<HarnessKind>,

    /// Run on the host as you, or in a microVM of the run's own.
    #[arg(long, value_name = "host|vm", value_parser = Inert(Backend::from_str))]
    pub(crate) backend: Option<Backend>,

    #[command(flatten)]
    pub(crate) vm: VmArgs,

    /// Run in the background: print the session's ID once the run has its session, and exit.
    #[arg(long, conflicts_with_all = ["tui", "acp", "rm", "events"])]
    pub(crate) detach: bool,

    /// Show how the run would start, and start nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,

    /// Require an answer matching this JSON Schema file.
    #[arg(long, value_name = "FILE")]
    pub(crate) output_schema: Option<PathBuf>,

    /// Run this managed version of the harness, an exact version such as 2.1.317.
    #[arg(long, value_name = "VERSION", value_parser = harness_version)]
    pub(crate) harness_version: Option<ReleaseVersion>,

    #[command(flatten)]
    pub(crate) sources: SourceArgs,

    /// Bring pandra.lock up to date first, for a local project.
    #[arg(long)]
    pub(crate) lock_update: bool,

    /// Pass these arguments to the harness after Pandra's arguments.
    #[arg(last = true)]
    pub(crate) harness_args: Vec<OsString>,

    /// Remove the session when the run ends.
    #[arg(long)]
    pub(crate) rm: bool,

    /// Run in this permission mode: auto, bypass (skip the harness's permission checks), or
    /// read-only.
    #[arg(long, value_name = "MODE", value_parser = Inert(permission_mode))]
    pub(crate) permission_mode: Option<PermissionMode>,

    /// Run none of the agent's hooks.
    #[arg(long)]
    pub(crate) no_hooks: bool,

    /// Add activity events to the JSON stream; requires --json.
    #[arg(long, value_name = "EVENTS")]
    pub(crate) events: Option<EventsChoice>,

    /// Send the message, print the answer, and exit, also on a terminal.
    #[arg(long, conflicts_with_all = ["tui", "acp"], help_heading = INTERACTION)]
    pub(crate) headless: bool,

    /// Open the harness's own interface, also off a terminal.
    // A `--json` is the usage error of `mode_usage`, which lets a dry run's own through.
    #[arg(long, conflicts_with_all = ["output_schema", "events"], help_heading = INTERACTION)]
    pub(crate) tui: bool,

    /// Serve the agent to an editor over ACP on standard input and output.
    #[arg(
        long,
        help_heading = INTERACTION,
        conflicts_with_all = [
            "prompt", "prompt_append", "output_schema", "events", "json", "tui", "workspace",
            "worktree", "name", "rm",
        ]
    )]
    pub(crate) acp: bool,
}

/// Where a run, or every run of a quest, works: `--workspace` and `--worktree`.
#[derive(Debug, Clone, Args)]
pub(crate) struct WorkspaceArgs {
    /// Work in DIR instead of the current directory, or use "new" for a new, empty workspace.
    /// Write "./new" for an existing directory named "new".
    #[arg(
        long,
        value_name = "DIR|new",
        allow_hyphen_values = true,
        conflicts_with = "worktree"
    )]
    workspace: Option<PathBuf>,

    /// Create a Git worktree at the current HEAD.
    #[arg(long)]
    worktree: bool,
}

impl WorkspaceArgs {
    /// The workspace the options choose; the current directory without them.
    pub(crate) fn choice(&self) -> WorkspaceChoice {
        match self.workspace.as_deref() {
            _ if self.worktree => WorkspaceChoice::Worktree,
            Some(dir) if dir.as_os_str() == "new" => WorkspaceChoice::Generated,
            Some(dir) => WorkspaceChoice::Directory(dir.to_owned()),
            None => WorkspaceChoice::Directory(".".into()),
        }
    }
}

/// The VM's resources, network rules, and published ports of a run or a resume.
#[derive(Debug, Clone, Args)]
pub(crate) struct VmArgs {
    /// Give the VM N CPUs.
    #[arg(long, value_name = "N", value_parser = Inert(cpus), help_heading = VM_OPTIONS)]
    cpus: Option<u32>,

    /// Give the VM SIZE of memory, such as 8GiB or 512MiB.
    #[arg(
        long,
        value_name = "SIZE",
        value_parser = Inert(MemorySize::from_str),
        help_heading = VM_OPTIONS
    )]
    memory: Option<MemorySize>,

    /// Start the VM's network rules from PRESET: strict, minimal, balanced, or open.
    #[arg(
        long,
        value_name = "PRESET",
        value_parser = Inert(NetworkPreset::from_str),
        help_heading = VM_OPTIONS
    )]
    network_preset: Option<NetworkPreset>,

    /// Allow the VM to reach a host on port 443 or :PORT, such as api.example.com:8443.
    #[arg(
        long = "allow-host",
        value_name = "HOST[:PORT]",
        value_parser = Inert(Destination::from_str),
        help_heading = VM_OPTIONS
    )]
    allow_hosts: Vec<Destination>,

    /// Publish a guest port on the host's 127.0.0.1, at the same port unless another comes first.
    #[arg(
        short = 'p',
        long,
        value_name = "[HOST_PORT:]GUEST_PORT",
        value_parser = Inert(PublishSpec::from_str),
        help_heading = VM_OPTIONS
    )]
    publish: Vec<PublishSpec>,

    /// Set NAME in the VM to VALUE, or without one to the value it has here; one that is not set
    /// here is not passed.
    #[arg(
        long,
        value_name = "NAME[=VALUE]",
        value_parser = EnvFlagParser,
        help_heading = VM_OPTIONS
    )]
    env: Vec<EnvFlag>,
}

/// Parses `--env`: a variable's name, then `=` and its value or nothing. A refusal names the
/// name only, since the value can be a credential, and a value that is not UTF-8 is refused
/// rather than changed.
#[derive(Clone)]
struct EnvFlagParser;

impl TypedValueParser for EnvFlagParser {
    type Value = EnvFlag;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<EnvFlag, clap::Error> {
        let arg = arg.map_or_else(String::new, |arg| format!(" for '{arg}'"));
        let refuse = |message: String| cmd.clone().error(ErrorKind::ValueValidation, message);
        let bytes = value.as_encoded_bytes();
        let (name, rest) = match bytes.iter().position(|byte| *byte == b'=') {
            Some(at) => (&bytes[..at], Some(&bytes[at + 1..])),
            None => (bytes, None),
        };
        let name = String::from_utf8_lossy(name);
        let name = EnvVarName::from_str(&name).map_err(|_| {
            refuse(format!(
                "invalid name '{}'{arg}: expected NAME or NAME=VALUE",
                Untrusted(&*name)
            ))
        })?;
        let value = match rest {
            Some(rest) => Some(
                String::from_utf8(rest.to_vec())
                    .map_err(|_| refuse(format!("the value of {name}{arg} is not UTF-8")))?,
            ),
            None => None,
        };
        Ok(EnvFlag { name, value })
    }
}

impl VmArgs {
    pub(crate) fn options(&self) -> VmOptions {
        VmOptions {
            cpus: self.cpus,
            memory: self.memory,
            network: self.network_preset,
            allow_hosts: self.allow_hosts.clone(),
            publish: self.publish.clone(),
            env: self.env.clone(),
        }
    }
}

/// Parses `--cpus`: a whole number from 1.
fn cpus(text: &str) -> Result<u32, &'static str> {
    text.parse::<u32>()
        .ok()
        .filter(|cpus| *cpus >= 1)
        .ok_or("expected a whole number from 1")
}

/// The arguments of `pandra resume` and `pandra session resume`.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is a command-line flag that clap sets"
)]
pub(crate) struct ResumeArgs {
    /// A session ID, unique prefix, or name.
    #[arg(conflicts_with_all = ["last", "all"], add = completion::sessions())]
    pub(crate) session: Option<String>,

    /// Continue the most recently active session in scope.
    #[arg(long)]
    pub(crate) last: bool,

    /// Include sessions outside the current directory.
    #[arg(short = 'a', long)]
    pub(crate) all: bool,

    /// The message to send; "-" reads standard input. A headless resume needs one.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub(crate) prompt: Option<String>,

    /// Request this model for this invocation.
    #[arg(long)]
    pub(crate) model: Option<String>,

    /// Request low, medium, high, xhigh, or max reasoning effort.
    #[arg(long)]
    pub(crate) effort: Option<Effort>,

    /// Require an answer matching this JSON Schema file.
    #[arg(long, value_name = "FILE")]
    pub(crate) output_schema: Option<PathBuf>,

    /// Run this managed version of the harness, an exact version such as 2.1.317.
    #[arg(long, value_name = "VERSION", value_parser = harness_version)]
    pub(crate) harness_version: Option<ReleaseVersion>,

    #[command(flatten)]
    pub(crate) sources: SourceArgs,

    /// Run in this permission mode: auto, bypass (skip the harness's permission checks), or
    /// read-only.
    #[arg(long, value_name = "MODE", value_parser = Inert(permission_mode))]
    pub(crate) permission_mode: Option<PermissionMode>,

    /// Run none of the agent's hooks.
    #[arg(long)]
    pub(crate) no_hooks: bool,

    /// Run in the background: print the session's ID once the run has its session, and exit.
    #[arg(long, conflicts_with_all = ["tui", "events"])]
    pub(crate) detach: bool,

    /// Show how the resume would start, and start nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,

    #[command(flatten)]
    pub(crate) vm: VmArgs,

    /// Add activity events to the JSON stream; requires --json.
    #[arg(long, value_name = "EVENTS")]
    pub(crate) events: Option<EventsChoice>,

    /// Pass these arguments to the harness after Pandra's arguments.
    #[arg(last = true)]
    pub(crate) harness_args: Vec<OsString>,

    /// Send the message, print the answer, and exit, also on a terminal.
    #[arg(long, conflicts_with = "tui", help_heading = INTERACTION)]
    pub(crate) headless: bool,

    /// Open the harness's own interface, also off a terminal; the prompt is sent only when one is
    /// given.
    // A `--json` is the usage error of `mode_usage`, which lets a dry run's own through.
    #[arg(long, conflicts_with_all = ["output_schema", "events"], help_heading = INTERACTION)]
    pub(crate) tui: bool,
}

/// What `--events` adds to the event stream of a run.
// The variant has no doc comment, which clap would show in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum EventsChoice {
    Activity,
}

/// Parses `--harness-version`: an exact version.
fn harness_version(text: &str) -> Result<ReleaseVersion, String> {
    if text.contains(['-', '+']) {
        return Err(
            "--harness-version takes a release version such as 2.1.317, not a pre-release or build"
                .to_owned(),
        );
    }
    release_version(text)
        .map_err(|_| "--harness-version needs an exact version, such as 2.1.317".to_owned())
}

/// The value of `--prompt` that reads the prompt from standard input.
const PROMPT_FROM_STDIN: &str = "-";

/// Runs an agent headless, showing its events as they happen, then names the workspace the agent
/// left files in. The exit code is the run's.
pub(crate) fn run_agent(
    cli: &Cli,
    runtime: &Runtime,
    args: &RunArgs,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let harness_args = HarnessArgs::Run(args);
    let detail = match check_args(cli, &harness_args, "run") {
        Ok(detail) => detail,
        Err(exit) => return exit,
    };
    if let Some(exit) = crate::detach::launch(cli, &harness_args) {
        return exit;
    }
    run_checked(cli, runtime, args, signals, detail, None, None)
}

/// Checks the options of `pandra run`, `pandra resume`, or `pandra guild run`, the `command` whose
/// usage an error shows, that clap cannot, before anything is resolved or fetched, and returns the
/// event detail they ask for; the error is the usage error, already shown.
pub(crate) fn check_args(
    cli: &Cli,
    args: &HarnessArgs<'_>,
    command: &str,
) -> Result<EventDetail, io::Result<ExitCode>> {
    let shared = args.shared();
    let detail = event_detail(cli, shared.events, command)
        .map_err(|error| render::usage_error(Format::Text, &error))?;
    if let Some(error) = mode_usage(cli, args, command) {
        // A `--json` before the subcommand asks for the error as JSON too.
        return Err(render::usage_error(cli.format(), &error));
    }
    if let Some(error) = shared.sources.usage_error(command) {
        return Err(render::usage_error(cli.format(), &error));
    }
    // Before a detached owner starts or the prompt is read, since the flags alone decide it.
    if let Err(error) = pandra_ops::refuse_conflicting_publish(&shared.vm.publish) {
        let error = usage_error(command, ErrorKind::ArgumentConflict, &error.to_string());
        return Err(render::usage_error(cli.format(), &error));
    }
    Ok(detail)
}

/// Reports `error`, a failure before a run of `args` started, as that run reports one: with
/// `--json`, a headless run's event stream, ending with its `result`; otherwise the error.
pub(crate) fn fail_before_run(
    cli: &Cli,
    args: &RunArgs,
    signals: &SignalMode,
    detail: EventDetail,
    error: OpError,
) -> io::Result<ExitCode> {
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    // A dry run's output and a detached run's are documents, never an event stream.
    if style.format != Format::Json || args.dry_run || args.detach {
        return render::error(style, &error);
    }
    match context::build_run(cli, env_vars, detail, signals) {
        Ok(run) => drive(run, style, |cx| pandra_ops::failed_run(cx, error)),
        Err(build_error) => render::error(style, &build_error),
    }
}

/// [`run_agent`] once [`check_args`] passed with `detail`; its records name the member `guild` when a
/// guild started it, and `resolution`, the line that says what a member's name stands for, goes
/// to standard error before the run starts, or for a dry run once it has planned, so that a dry
/// run a signal stopped prints nothing.
pub(crate) fn run_checked(
    cli: &Cli,
    runtime: &Runtime,
    args: &RunArgs,
    signals: &SignalMode,
    detail: EventDetail,
    guild: Option<&pandra_ops::MemberRun>,
    resolution: Option<&str>,
) -> io::Result<ExitCode> {
    if !args.dry_run
        && let Some(line) = resolution
    {
        output::stderr_text(line)?;
    }
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    let harness_args = HarnessArgs::Run(args);
    let ModeChoice { mode, origin } = chosen(cli, &env_vars, &harness_args);
    if args.dry_run {
        let prompt = args
            .prompt
            .as_deref()
            .map_or(PromptChoice::Package, |text| planned_prompt(text).into());
        let request = run_request(args, prompt, mode, guild);
        let plan = |cx: &Context| runtime.block_on(pandra_ops::dry_run(cx, request));
        return dry_run(
            cli,
            env_vars,
            signals,
            PlanOf::Run,
            resolution,
            origin,
            plan,
        );
    }
    if mode == InteractionMode::Acp {
        let request = EndpointRequest {
            reference: args.reference.clone(),
            target: args.target.clone(),
            harness: args.harness,
            provider: args.provider.clone(),
            lockfile: lockfile(args),
            options: run_options(&harness_args, guild),
        };
        return crate::acp::serve_agent(cli, runtime, env_vars, request, signals);
    }
    if mode == InteractionMode::Tui {
        let prompt = args
            .prompt
            .clone()
            .map_or(PromptChoice::Package, PromptChoice::Text);
        return drive_tui(cli, env_vars, signals, |cx| {
            runtime.block_on(pandra_ops::run_tui(
                cx,
                run_request(args, prompt, mode, guild),
            ))
        });
    }
    let prompt = match args
        .prompt
        .as_deref()
        .map(|text| prompt_choice(text, PROMPT_STDIN_MAX))
        .transpose()
    {
        Ok(prompt) => prompt.map_or(PromptChoice::Package, Into::into),
        Err(error) => return render::error(style, &error),
    };
    let run = match crate::detach::build_run(cli, env_vars, detail, signals) {
        Ok(run) => run,
        Err(error) => return render::error(style, &error),
    };
    drive(run, style, |cx| {
        runtime.block_on(pandra_ops::run(cx, run_request(args, prompt, mode, guild)))
    })
}

/// The request of a run of `args` with `prompt`, in `mode`, recording `guild`.
fn run_request(
    args: &RunArgs,
    prompt: PromptChoice,
    mode: InteractionMode,
    guild: Option<&pandra_ops::MemberRun>,
) -> RunRequest {
    RunRequest {
        reference: args.reference.clone(),
        prompt,
        prompt_append: args.prompt_append.clone(),
        workspace: args.workspace.choice(),
        name: args.name.clone(),
        remove: if args.rm {
            RemoveOnExit::Remove
        } else {
            RemoveOnExit::Keep
        },
        provider: args.provider.clone(),
        target: args.target.clone(),
        harness: args.harness,
        output_schema: args.output_schema.clone().map(OutputSchemaSource::File),
        lockfile: lockfile(args),
        interaction: mode,
        options: run_options(&HarnessArgs::Run(args), guild),
    }
}

/// The permission mode `--permission-mode` names.
fn permission_mode(text: &str) -> Result<PermissionMode, &'static str> {
    PermissionMode::ALL
        .into_iter()
        .find(|mode| mode.as_str() == text)
        .ok_or("expected auto, bypass, or read-only")
}

/// The options of a run or a resume of `args`, which records the member's label and applies its
/// profile values when `guild run` started it.
fn run_options(
    args: &HarnessArgs<'_>,
    guild: Option<&pandra_ops::MemberRun>,
) -> pandra_ops::RunOptions {
    let shared = args.shared();
    pandra_ops::RunOptions {
        permission: shared.permission,
        no_hooks: shared.no_hooks,
        model: shared.model.clone(),
        effort: shared.effort,
        harness_args: shared.harness_args.to_vec(),
        harness_version: shared.harness_version.clone(),
        instruction_sources: sources(&shared.sources.instruction_sources),
        skill_sources: sources(&shared.sources.skill_sources),
        guild: guild.map(|member| member.label.clone()),
        profile: guild.and_then(|member| member.profile.clone()),
        member_preload: guild.and_then(|member| member.preload.clone()),
        detach: shared.detach,
        backend: shared.backend,
        vm: shared.vm.options(),
    }
}

/// How `pandra run` treats the project's lockfile.
fn lockfile(args: &RunArgs) -> LockfileMode {
    if args.lock_update {
        LockfileMode::Update
    } else {
        LockfileMode::Frozen
    }
}

/// What the command of `args` cannot go with when they name the TUI or ACP, beyond the conflicts
/// its arguments declare: `--json`, except a TUI dry run's own, which asks only for the plan as JSON
/// (clap's conflict of `--acp` does not see a `--json` before the subcommand); and, for the TUI,
/// `--prompt -`, whose standard input the harness takes over. A mode the flags do not name is
/// chosen to fit the options, so it conflicts with none.
fn mode_usage(cli: &Cli, args: &HarnessArgs<'_>, command: &str) -> Option<clap::Error> {
    let mode = mode_flag(args)?;
    if mode == InteractionMode::Headless {
        return None;
    }
    let shared = args.shared();
    if cli.json && !(mode == InteractionMode::Tui && shared.dry_run) {
        return Some(usage_error(
            command,
            ErrorKind::ArgumentConflict,
            &format!("the argument '{}' cannot be used with '--json'", flag(mode)),
        ));
    }
    if mode == InteractionMode::Acp {
        return None;
    }
    (shared.prompt == Some(PROMPT_FROM_STDIN)).then(|| {
        usage_error(
            command,
            ErrorKind::ArgumentConflict,
            "--prompt - reads standard input, which the harness takes over with --tui; pass the text, such as --prompt \"$(cat FILE)\"",
        )
    })
}

/// A usage error of `command`, its words from the root such as `guild run`, with its usage.
pub(crate) fn usage_error(command: &str, kind: ErrorKind, message: &str) -> clap::Error {
    let mut grammar = Cli::command();
    // Build the grammar so the error includes the command usage.
    grammar.build();
    let mut found = &mut grammar;
    for word in command.split_whitespace() {
        found = found
            .find_subcommand_mut(word)
            .expect("the grammar has the command");
    }
    found.error(kind, message)
}

/// Runs a TUI command with `operation`, which shows nothing while the harness has the terminal,
/// then names the workspace the agent left files in and how to resume the session, and exits with
/// its exit code.
fn drive_tui(
    cli: &Cli,
    env_vars: EnvVars,
    signals: &SignalMode,
    operation: impl FnOnce(&Context) -> TuiOutcome,
) -> io::Result<ExitCode> {
    let style = context::style(cli, &env_vars);
    let run = match context::build_run(cli, env_vars, EventDetail::Default, signals) {
        Ok(run) => run,
        Err(error) => return render::error(style, &error),
    };
    run.begin();
    let outcome = operation(run.context());
    // The workspace field ends the block of the skills fields, which `-q` leaves out.
    run.finish_tui(outcome.workspace_notice.as_deref())?;
    if style.format == Format::Text && !style.quiet {
        let session = if outcome.session_removed {
            network::RefusedSession::Removed
        } else {
            network::RefusedSession::Kept
        };
        // Best effort, as the closing fields: the command exits with the harness's status.
        let _ = output::stderr_text(&network::render_refused(
            &outcome.refused,
            outcome.refused_beyond_limit,
            session,
        ));
    }
    // Best effort, as the closing fields: the command exits with the harness's status.
    if let Some(lines) = &outcome.resume {
        let _ = output::stderr_text(&render::notice(lines));
    }
    Ok(ExitCode::from(outcome.exit_code))
}

/// Plans a run or a resume with `operation` and shows the plan after `resolution`, a line for
/// standard error, with `mode_origin` as what chose the interaction mode; the exit code is the
/// plan's. A dry run prints one document, never an
/// event stream.
fn dry_run(
    cli: &Cli,
    env_vars: EnvVars,
    signals: &SignalMode,
    plan_of: PlanOf,
    resolution: Option<&str>,
    mode_origin: &str,
    operation: impl FnOnce(&Context) -> Result<DryRunDocument, OpError>,
) -> io::Result<ExitCode> {
    let style = context::style(cli, &env_vars);
    let planned = context::build(cli, env_vars).and_then(|command| {
        command.run(|cx| {
            // A signal stops a fetch through the token, which reaps its `git` children.
            let cx = &crate::signals::with_signals(cx.clone(), signals);
            Ok((operation(cx)?, context::download_steps(cx)))
        })
    });
    if let Some(exit) = crate::signals::stopped() {
        return Ok(exit);
    }
    if let Some(line) = resolution {
        output::stderr_text(line)?;
    }
    match planned {
        Ok((mut document, downloads)) => {
            // A step that installs a harness leaves the offline mode the variable turned on, as
            // the run's own error does.
            for problem in &mut document.problems {
                context::install_steps_online(&mut problem.remediation, &downloads);
            }
            render_dry_run(style, &document, plan_of, mode_origin)?;
            Ok(ExitCode::from(document.exit_code))
        }
        Err(error) => render::error(style, &offline_arg::offline_remedy(error)),
    }
}

/// Runs another prompt with the session's stored package and workspace.
pub(crate) fn resume_agent(
    cli: &Cli,
    runtime: &Runtime,
    args: &ResumeArgs,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let harness_args = HarnessArgs::Resume(args);
    let detail = match check_args(cli, &harness_args, "resume") {
        Ok(detail) => detail,
        Err(exit) => return exit,
    };
    if let Some(exit) = crate::detach::launch(cli, &harness_args) {
        return exit;
    }
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    let ModeChoice { mode, origin } = chosen(cli, &env_vars, &harness_args);
    let text = args.prompt.as_deref().unwrap_or_default();
    if args.dry_run {
        let request = resume_request(args, planned_prompt(text), mode);
        return dry_run(cli, env_vars, signals, PlanOf::Resume, None, origin, |cx| {
            runtime.block_on(pandra_ops::dry_run_resume(cx, request))
        });
    }
    if mode == InteractionMode::Tui {
        let request = resume_request(args, ResumePrompt::Text(text.to_owned()), mode);
        return drive_tui(cli, env_vars, signals, |cx| {
            runtime.block_on(pandra_ops::resume_tui(cx, request))
        });
    }
    let prompt = match prompt_choice(text, PROMPT_STDIN_MAX) {
        Ok(prompt) => prompt,
        Err(error) => return render::error(style, &error),
    };
    let run = match crate::detach::build_run(cli, env_vars, detail, signals) {
        Ok(run) => run,
        Err(error) => return render::error(style, &error),
    };
    drive(run, style, |cx| {
        runtime.block_on(pandra_ops::session::resume(
            cx,
            resume_request(args, prompt, mode),
        ))
    })
}

/// The request of `pandra resume` with `prompt`, in `mode`.
fn resume_request(args: &ResumeArgs, prompt: ResumePrompt, mode: InteractionMode) -> ResumeRequest {
    let scope = if args.all {
        PickScope::All
    } else {
        PickScope::CurrentDirectory
    };
    let session = match &args.session {
        Some(session) => SessionChoice::Named(session.clone()),
        None if args.last => SessionChoice::Last { scope },
        None => SessionChoice::Pick { scope },
    };
    ResumeRequest {
        session,
        prompt,
        output_schema: args.output_schema.clone().map(OutputSchemaSource::File),
        interaction: mode,
        options: run_options(&HarnessArgs::Resume(args), None),
    }
}

/// Runs `operation` with the run's output, then names the workspace the agent left files in. The
/// exit code is the run's.
fn drive(
    run: context::RunContext,
    style: Style,
    operation: impl FnOnce(&Context) -> RunOutcome,
) -> io::Result<ExitCode> {
    run.begin();
    let outcome = operation(run.context());
    // With `--json` or `-q`, a detached run's stderr file names no workspace either.
    let workspace = outcome
        .workspace_notice
        .as_deref()
        .filter(|_| style.format == Format::Text && !style.quiet);
    run.finish(workspace)?;
    if style.format == Format::Text && !style.quiet {
        let session = if outcome.session_removed {
            network::RefusedSession::Removed
        } else {
            network::RefusedSession::Kept
        };
        output::stderr_text(&network::render_refused(
            &outcome.refused,
            outcome.result.refused_beyond_limit,
            session,
        ))?;
    }
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Checks the option that adds activity to the JSON event stream.
pub(crate) fn event_detail(
    cli: &Cli,
    events: Option<EventsChoice>,
    command: &str,
) -> Result<EventDetail, clap::Error> {
    match (events, cli.json) {
        (None, _) => Ok(EventDetail::Default),
        (Some(EventsChoice::Activity), true) => Ok(EventDetail::Activity),
        (Some(_), false) => Err(usage_error(
            command,
            ErrorKind::MissingRequiredArgument,
            "--events adds to the JSON event stream, so it requires --json",
        )),
    }
}

/// The arguments shared by commands that launch a harness.
pub(crate) enum HarnessArgs<'a> {
    Run(&'a RunArgs),
    Resume(&'a ResumeArgs),
}

/// The prompt of a dry run, which reads nothing: its plan only says that the prompt comes from
/// standard input.
fn planned_prompt(text: &str) -> ResumePrompt {
    if text == PROMPT_FROM_STDIN {
        ResumePrompt::Stdin(Vec::new())
    } else {
        ResumePrompt::Text(text.to_owned())
    }
}

/// Reads standard input when `--prompt -` selects it, otherwise keeps the supplied text. At most
/// `max` bytes and one more are read, so that a caller can tell an input that is too large.
pub(crate) fn prompt_choice(text: &str, max: usize) -> Result<ResumePrompt, OpError> {
    if text == PROMPT_FROM_STDIN {
        read_prompt_stdin(max).map(ResumePrompt::Stdin)
    } else {
        Ok(ResumePrompt::Text(text.to_owned()))
    }
}

/// Reads the prompt from standard input to its end, as `--prompt -` asks, or until `max` bytes
/// and one more, so that the caller can tell an input that is too large and say so with the
/// other problems of the run. A person at a terminal is told that the command is waiting for
/// them.
fn read_prompt_stdin(max: usize) -> Result<Vec<u8>, OpError> {
    crate::signals::start_reading_input();
    let stdin = io::stdin();
    if stdin.is_terminal() {
        let _ = output::stderr_text("reading the prompt from standard input; end it with Ctrl-D\n");
    }
    let limit = u64::try_from(max.saturating_add(1)).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    let result = stdin
        .lock()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            OpError::new(
                ErrorCode::IoError,
                format!("cannot read the prompt from standard input: {error}"),
            )
        });
    crate::signals::end_reading_input();
    result?;
    Ok(bytes)
}
