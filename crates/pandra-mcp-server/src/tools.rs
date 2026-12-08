//! The eight tools: their arguments, each the option of the `pandra` command it stands for, and
//! the input schemas the client reads them from.

use std::any::Any;
use std::ffi::OsString;
use std::fmt::Display;
use std::time::Duration;

use pandra_ops::session::parse_duration;
use pandra_ops::{Context, OpError};
use pandra_package::Untrusted;
use pandra_protocol::{Backend, Effort, ErrorCode, NetworkPreset, PermissionMode};
use rmcp::handler::server::common::schema_for_input;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::ServeOptions;

/// The most sessions one `wait_sessions` or `stop_sessions` call names.
const MAX_SESSIONS: usize = 8;

/// The longest argument a command receives: Linux's `MAX_ARG_STRLEN`, 131072 bytes, less the
/// ending NUL.
const MAX_ARG_BYTES: usize = 131_071;

/// The most bytes a command's arguments and environment variables take together, each with its
/// ending NUL: the most macOS passes to a program.
const MAX_EXEC_BYTES: usize = 1024 * 1024;

/// The longest `wait_sessions` answers in.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(25);

/// The arguments of `list_agents`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListAgents {
    /// The guild profile whose members are listed, as `guild list --profile`.
    profile: Option<String>,
}

/// The arguments of `list_sessions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListSessions {
    /// List every session, not only those runs are working on.
    #[serde(default)]
    all: bool,
}

/// The arguments of `run_agent`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunAgent {
    /// The agent to run: a directory, a name, or a Git or OCI reference. Give this or
    /// `member`.
    agent: Option<String>,
    /// The member of the repository's guild to run. Give this or `agent`.
    member: Option<String>,
    /// The guild profile the member runs with; only with `member`.
    profile: Option<String>,
    /// The prompt.
    prompt: Option<String>,
    /// Text added after the agent's own prompt, each in order.
    #[serde(default)]
    prompt_append: Vec<String>,
    /// The directory the agent works in, or `new` for a new empty one.
    workspace: Option<String>,
    /// Work in a new Git worktree at the current HEAD.
    #[serde(default)]
    worktree: bool,
    /// A name for the session.
    name: Option<String>,
    /// A configured target, instead of the one the configuration selects.
    target: Option<String>,
    /// The harness to run the agent with.
    harness: Option<String>,
    /// A managed version of the harness, an exact version such as 2.1.317.
    harness_version: Option<String>,
    /// The model provider.
    provider: Option<String>,
    /// The model.
    model: Option<String>,
    /// How much reasoning the model is asked for.
    effort: Option<Effort>,
    /// How much the harness may do without asking.
    permission_mode: Option<PermissionMode>,
    /// The sources of the instructions added to the run, in order; `none` alone for none.
    #[serde(default)]
    instruction_sources: Vec<InstructionSource>,
    /// The sources of the skills added to the run, in order; `none` alone for none.
    #[serde(default)]
    skill_sources: Vec<SkillSource>,
    /// A JSON Schema file, read from the server's directory, that the answer must fit.
    output_schema: Option<String>,
    /// Bring pandra.lock up to date first, for a local project.
    #[serde(default)]
    lock_update: bool,
    /// Show what the run would do, without running it.
    #[serde(default)]
    dry_run: bool,
    /// Where the harness runs.
    backend: Option<Backend>,
    /// The CPUs of the run's VM.
    cpus: Option<u32>,
    /// The memory of the run's VM, such as `4GiB`.
    memory: Option<String>,
    /// What the run's VM may reach.
    network_preset: Option<NetworkPreset>,
    /// A host the run's VM may also reach, on port 443 or `:PORT`, each in order.
    #[serde(default)]
    allow_host: Vec<String>,
    /// A port of the run's VM published on the host's 127.0.0.1, `[HOST_PORT:]GUEST_PORT`, each in
    /// order.
    #[serde(default)]
    publish: Vec<String>,
    /// A variable set in the run's VM, `NAME=VALUE`, or `NAME` for the value it has in the server's
    /// environment, each in order.
    #[serde(default)]
    env: Vec<String>,
    /// The harness's own arguments, passed after `--`.
    #[serde(default)]
    harness_args: Vec<String>,
}

/// The arguments of `resume_session`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResumeSession {
    /// The session to continue: an ID, a name, or an ID prefix. Give this or `last`.
    session: Option<String>,
    /// Continue the most recently active session in the current directory. Give this or `session`.
    #[serde(default)]
    last: bool,
    /// With `last`, include sessions outside the current directory.
    #[serde(default)]
    all: bool,
    /// The prompt.
    prompt: Option<String>,
    /// The model.
    model: Option<String>,
    /// How much reasoning the model is asked for.
    effort: Option<Effort>,
    /// A managed version of the harness, an exact version such as 2.1.317.
    harness_version: Option<String>,
    /// How much the harness may do without asking.
    permission_mode: Option<PermissionMode>,
    /// The sources of the instructions added to the run, in order; `none` alone for none.
    #[serde(default)]
    instruction_sources: Vec<InstructionSource>,
    /// The sources of the skills added to the run, in order; `none` alone for none.
    #[serde(default)]
    skill_sources: Vec<SkillSource>,
    /// A JSON Schema file, read from the server's directory, that the answer must fit.
    output_schema: Option<String>,
    /// Show what the run would do, without running it.
    #[serde(default)]
    dry_run: bool,
    /// The CPUs of the run's VM.
    cpus: Option<u32>,
    /// The memory of the run's VM, such as `4GiB`.
    memory: Option<String>,
    /// What the run's VM may reach.
    network_preset: Option<NetworkPreset>,
    /// A host the run's VM may also reach, on port 443 or `:PORT`, each in order.
    #[serde(default)]
    allow_host: Vec<String>,
    /// A port of the run's VM published on the host's 127.0.0.1, `[HOST_PORT:]GUEST_PORT`, each in
    /// order.
    #[serde(default)]
    publish: Vec<String>,
    /// A variable set in the run's VM, `NAME=VALUE`, or `NAME` for the value it has in the server's
    /// environment, each in order.
    #[serde(default)]
    env: Vec<String>,
    /// The harness's own arguments, passed after `--`.
    #[serde(default)]
    harness_args: Vec<String>,
}

/// The arguments of `send_message`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SendMessage {
    /// The session whose running run gets the message.
    session: String,
    /// The message.
    prompt: String,
}

/// The arguments of `wait_sessions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WaitSessions {
    /// The sessions to wait for, at most 8.
    pub(crate) sessions: Vec<String>,
    /// How long to wait at most, such as `10s`; at most 25 seconds.
    timeout: Option<String>,
}

/// The arguments of `read_logs`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadLogs {
    /// The session.
    session: String,
    /// The entries to show, each `N` or `N..M`.
    #[serde(default)]
    item: Vec<String>,
    /// Only the entries that failed.
    #[serde(default)]
    failed: bool,
    /// Each entry whole, with its input and output.
    #[serde(default)]
    full: bool,
    /// Only the last this many entries.
    tail: Option<u64>,
    /// Only the entries recorded at or after this time: an RFC 3339 time, or a duration before
    /// now, such as `10m`.
    since: Option<String>,
}

/// The arguments of `stop_sessions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StopSessions {
    /// The sessions whose runs to stop.
    sessions: Vec<String>,
}

/// A value of `--instruction-sources`.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum InstructionSource {
    /// No instructions are added.
    None,
    /// The `AGENTS.md` beside the configuration file.
    Pandra,
    /// The harness's own instructions in the user's home.
    Home,
    /// The instruction files of the repository the workspace is in.
    Repo,
    /// Pandra's text on when to load skills.
    SkillGuide,
}

/// A value of `--skill-sources`.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum SkillSource {
    /// No skills are added.
    None,
    /// The `skills/` beside the configuration file.
    Pandra,
    /// The harness's own skills in the user's home.
    Home,
}

impl InstructionSource {
    /// The value as `--instruction-sources` takes it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pandra => "pandra",
            Self::Home => "home",
            Self::Repo => "repo",
            Self::SkillGuide => "skill-guide",
        }
    }
}

impl SkillSource {
    /// The value as `--skill-sources` takes it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pandra => "pandra",
            Self::Home => "home",
        }
    }
}

/// The tools, in the order the spec lists them.
pub(crate) fn tool_list() -> Vec<Tool> {
    vec![
        tool::<ListAgents>(
            "list_agents",
            "Lists the agents a run can use: the members of the repository's guild, then the \
             agents in the store and the current directory's project.",
            Effect::Reads,
        ),
        tool::<ListSessions>(
            "list_sessions",
            "Lists the sessions that runs are working on, or every session with all, each with its \
             agent, state, last run's outcome, and workspace.",
            Effect::Reads,
        ),
        tool::<RunAgent>(
            "run_agent",
            "Starts a run of an agent, or of a guild member, and returns its session once the run \
             has started; wait_sessions waits for it.",
            Effect::Acts,
        ),
        tool::<ResumeSession>(
            "resume_session",
            "Starts a run that continues a session, and returns the session once the run has \
             started; wait_sessions waits for it.",
            Effect::Acts,
        ),
        tool::<SendMessage>(
            "send_message",
            "Hands a running run a message.",
            Effect::Acts,
        ),
        tool::<WaitSessions>(
            "wait_sessions",
            "Waits until every session's run has ended, for 25 seconds at most, and reports each \
             session on a line of its own, its answer included; call it again while a line says \
             running.",
            Effect::Reads,
        ),
        tool::<ReadLogs>(
            "read_logs",
            "Shows what a session's agent did.",
            Effect::Reads,
        ),
        tool::<StopSessions>(
            "stop_sessions",
            "Stops the run of each session.",
            Effect::Acts,
        ),
    ]
}

/// What a tool does to the runs, which its annotations tell the client.
#[derive(Debug, Clone, Copy)]
enum Effect {
    /// It only reads, so a client may run it without asking.
    Reads,
    /// It starts, steers, or stops a run.
    Acts,
}

/// The tool `name` with `description`, whose arguments are `T`'s and whose annotations say
/// `effect`.
fn tool<T: JsonSchema + Any>(
    name: &'static str,
    description: &'static str,
    effect: Effect,
) -> Tool {
    let schema = schema_for_input::<T>()
        .unwrap_or_else(|error| panic!("the arguments of {name} are an object: {error}"));
    let annotations = match effect {
        Effect::Reads => ToolAnnotations::new().read_only(true),
        Effect::Acts => ToolAnnotations::new().read_only(false).destructive(true),
    };
    Tool::new(name, description, schema).annotate(annotations)
}

/// What one command of a call runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invocation {
    /// The arguments after the program: the server's global options, the command, `--json`,
    /// `--no-interactive`, the options as `--name=value`, the positional values, then `--` and the
    /// harness's arguments.
    pub(crate) args: Vec<OsString>,
    /// The prompt, written to the command's standard input, with `--prompt=-` among `args`; `None`
    /// gives the command no standard input.
    pub(crate) stdin: Option<String>,
}

/// A tool's call, its arguments read.
#[derive(Debug)]
pub(crate) enum Call {
    ListAgents(ListAgents),
    ListSessions(ListSessions),
    RunAgent(Box<RunAgent>),
    ResumeSession(Box<ResumeSession>),
    SendMessage(SendMessage),
    WaitSessions(WaitSessions),
    ReadLogs(ReadLogs),
    StopSessions(StopSessions),
}

impl Call {
    /// Reads the arguments of `tool`, refusing what the spec's argument rules refuse before
    /// anything runs.
    ///
    /// # Errors
    ///
    /// The `usage_error` of an unknown tool, or of arguments that do not fit the tool's.
    pub(crate) fn parse(tool: &str, arguments: Option<JsonObject>) -> Result<Self, OpError> {
        let arguments = arguments.unwrap_or_default();
        let call = match tool {
            "list_agents" => Self::ListAgents(read(tool, arguments)?),
            "list_sessions" => Self::ListSessions(read(tool, arguments)?),
            "run_agent" => Self::RunAgent(read(tool, arguments)?),
            "resume_session" => Self::ResumeSession(read(tool, arguments)?),
            "send_message" => Self::SendMessage(read(tool, arguments)?),
            "wait_sessions" => Self::WaitSessions(read(tool, arguments)?),
            "read_logs" => Self::ReadLogs(read(tool, arguments)?),
            "stop_sessions" => Self::StopSessions(read(tool, arguments)?),
            _ => return Err(usage(format!("there is no tool {}", Untrusted(tool)))),
        };
        call.check()?;
        Ok(call)
    }

    /// The rules between arguments that the input schema cannot say.
    fn check(&self) -> Result<(), OpError> {
        match self {
            Self::RunAgent(args) => {
                if args.agent.is_some() == args.member.is_some() {
                    return Err(usage("run_agent takes exactly one of agent and member"));
                }
                if args.profile.is_some() && args.member.is_none() {
                    return Err(usage("run_agent takes profile only with member"));
                }
            }
            Self::ResumeSession(args) if args.session.is_some() == args.last => {
                return Err(usage(
                    "resume_session takes exactly one of session and last set to true",
                ));
            }
            Self::WaitSessions(args) => {
                sessions("wait_sessions", &args.sessions)?;
                if let Some(timeout) = &args.timeout {
                    parse_duration(timeout).map_err(|message| {
                        usage(format!(
                            "the timeout of wait_sessions is invalid: {}",
                            Untrusted(message)
                        ))
                    })?;
                }
            }
            Self::StopSessions(args) => sessions("stop_sessions", &args.sessions)?,
            _ => {}
        }
        Ok(())
    }

    /// Whether the call runs a command that starts a run, which a client of the Tasks extension
    /// gets as a task: `run_agent` or `resume_session`. A dry run prints a plan, which names no
    /// run, so it gets its result.
    pub(crate) fn starts_run(&self) -> bool {
        matches!(self, Self::RunAgent(_) | Self::ResumeSession(_))
    }

    /// How long a `wait_sessions` call may take from its arrival: its `timeout` or
    /// [`MAX_WAIT`], whichever is shorter; `None` for every other tool.
    pub(crate) fn wait(&self) -> Option<Duration> {
        let Self::WaitSessions(args) = self else {
            return None;
        };
        let timeout = args
            .timeout
            .as_deref()
            .and_then(|text| parse_duration(text).ok());
        Some(timeout.map_or(MAX_WAIT, |timeout| timeout.min(MAX_WAIT)))
    }

    /// The commands of the call, each `wait_sessions` session's with `--timeout` of
    /// `wait_seconds`.
    ///
    /// # Errors
    ///
    /// The `usage_error` of a value that holds a NUL character, a positional value that
    /// starts with `-`, an argument longer than [`MAX_ARG_BYTES`], or a command whose arguments
    /// and environment variables pass [`MAX_EXEC_BYTES`] together.
    pub(crate) fn invocations(
        &self,
        cx: &Context,
        options: &ServeOptions,
        wait_seconds: u64,
    ) -> Result<Vec<Invocation>, OpError> {
        let start = |command: &[&str]| Line::new(options, command);
        let lines = match self {
            Self::ListAgents(args) => {
                let mut guild = start(&["guild", "list"]);
                guild.value("profile", args.profile.as_ref());
                vec![guild, start(&["agent", "list"])]
            }
            Self::ListSessions(args) => {
                let mut line = start(&["ps"]);
                if args.all {
                    line.flag("all");
                }
                vec![line]
            }
            Self::RunAgent(args) => vec![run_agent(start, args)?],
            Self::ResumeSession(args) => vec![resume_session(start, args)?],
            Self::SendMessage(args) => {
                let mut line = start(&["session", "send"]);
                line.prompt(Some(&args.prompt));
                line.positional("session", &args.session)?;
                vec![line]
            }
            Self::WaitSessions(args) => args
                .sessions
                .iter()
                .map(|session| {
                    let mut line = start(&["session", "wait"]);
                    line.value("timeout", Some(format!("{wait_seconds}s")));
                    line.positional("sessions", session)?;
                    Ok(line)
                })
                .collect::<Result<_, OpError>>()?,
            Self::ReadLogs(args) => {
                let mut line = start(&["logs"]);
                line.values("item", &args.item);
                if args.failed {
                    line.flag("failed");
                }
                if args.full {
                    line.flag("full");
                }
                line.value("tail", args.tail);
                line.value("since", args.since.as_ref());
                line.positional("session", &args.session)?;
                vec![line]
            }
            Self::StopSessions(args) => {
                let mut line = start(&["session", "stop"]);
                for session in &args.sessions {
                    line.positional("sessions", session)?;
                }
                vec![line]
            }
        };
        lines.into_iter().map(|line| line.finish(cx)).collect()
    }
}

/// The command line of `run_agent`: `run AGENT` or `guild run NAME`, detached.
fn run_agent(start: impl Fn(&[&str]) -> Line, args: &RunAgent) -> Result<Line, OpError> {
    let mut line = start(if args.member.is_some() {
        &["guild", "run"]
    } else {
        &["run"]
    });
    line.flag("detach");
    line.value("profile", args.profile.as_ref());
    line.values("prompt-append", &args.prompt_append);
    line.value("workspace", args.workspace.as_ref());
    if args.worktree {
        line.flag("worktree");
    }
    line.value("name", args.name.as_ref());
    line.value("target", args.target.as_ref());
    line.value("harness", args.harness.as_ref());
    line.value("provider", args.provider.as_ref());
    if args.lock_update {
        line.flag("lock-update");
    }
    line.value("backend", args.backend.map(Backend::as_str));
    push_common_args(
        &mut line,
        &CommonRunArgs {
            prompt: args.prompt.as_deref(),
            harness_version: args.harness_version.as_deref(),
            model: args.model.as_deref(),
            effort: args.effort,
            permission_mode: args.permission_mode,
            instruction_sources: &args.instruction_sources,
            skill_sources: &args.skill_sources,
            output_schema: args.output_schema.as_deref(),
            dry_run: args.dry_run,
            cpus: args.cpus,
            memory: args.memory.as_deref(),
            network_preset: args.network_preset,
            allow_host: &args.allow_host,
            publish: &args.publish,
            env: &args.env,
            harness_args: &args.harness_args,
        },
    );
    match (&args.agent, &args.member) {
        (Some(agent), _) => line.positional("agent", agent)?,
        (None, Some(member)) => line.positional("member", member)?,
        (None, None) => {}
    }
    Ok(line)
}

/// The command line of `resume_session`: `resume SESSION` or `resume --last`, detached.
fn resume_session(start: impl Fn(&[&str]) -> Line, args: &ResumeSession) -> Result<Line, OpError> {
    let mut line = start(&["resume"]);
    line.flag("detach");
    if args.last {
        line.flag("last");
    }
    if args.all {
        line.flag("all");
    }
    push_common_args(
        &mut line,
        &CommonRunArgs {
            prompt: args.prompt.as_deref(),
            harness_version: args.harness_version.as_deref(),
            model: args.model.as_deref(),
            effort: args.effort,
            permission_mode: args.permission_mode,
            instruction_sources: &args.instruction_sources,
            skill_sources: &args.skill_sources,
            output_schema: args.output_schema.as_deref(),
            dry_run: args.dry_run,
            cpus: args.cpus,
            memory: args.memory.as_deref(),
            network_preset: args.network_preset,
            allow_host: &args.allow_host,
            publish: &args.publish,
            env: &args.env,
            harness_args: &args.harness_args,
        },
    );
    if let Some(session) = &args.session {
        line.positional("session", session)?;
    }
    Ok(line)
}

/// The CLI options shared by `run_agent` and `resume_session`.
struct CommonRunArgs<'a> {
    prompt: Option<&'a str>,
    harness_version: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<Effort>,
    permission_mode: Option<PermissionMode>,
    instruction_sources: &'a [InstructionSource],
    skill_sources: &'a [SkillSource],
    output_schema: Option<&'a str>,
    dry_run: bool,
    cpus: Option<u32>,
    memory: Option<&'a str>,
    network_preset: Option<NetworkPreset>,
    allow_host: &'a [String],
    publish: &'a [String],
    env: &'a [String],
    harness_args: &'a [String],
}

/// Emits the CLI options shared by `run_agent` and `resume_session`.
fn push_common_args(line: &mut Line, args: &CommonRunArgs<'_>) {
    line.prompt(args.prompt);
    line.value("harness-version", args.harness_version);
    line.value("model", args.model);
    line.value("effort", args.effort);
    line.value(
        "permission-mode",
        args.permission_mode.map(PermissionMode::as_str),
    );
    for source in args.instruction_sources {
        line.value("instruction-sources", Some(source.as_str()));
    }
    for source in args.skill_sources {
        line.value("skill-sources", Some(source.as_str()));
    }
    line.value("output-schema", args.output_schema);
    if args.dry_run {
        line.flag("dry-run");
    }
    line.value("cpus", args.cpus);
    line.value("memory", args.memory);
    line.value(
        "network-preset",
        args.network_preset.map(NetworkPreset::as_str),
    );
    line.values("allow-host", args.allow_host);
    line.values("publish", args.publish);
    line.values("env", args.env);
    line.harness_args(args.harness_args);
}

/// A `sessions` list: at least one, at most [`MAX_SESSIONS`].
fn sessions(tool: &str, sessions: &[String]) -> Result<(), OpError> {
    if sessions.is_empty() {
        return Err(usage(format!("{tool} needs at least one session")));
    }
    if sessions.len() > MAX_SESSIONS {
        return Err(usage(format!(
            "{tool} takes at most {MAX_SESSIONS} sessions; call it again for the others"
        )));
    }
    Ok(())
}

/// A command line as it is built.
#[derive(Debug)]
struct Line {
    args: Vec<OsString>,
    positional: Vec<OsString>,
    harness_args: Vec<OsString>,
    stdin: Option<String>,
}

impl Line {
    /// The server's global options, `command`, `--json`, and `--no-interactive`.
    fn new(options: &ServeOptions, command: &[&str]) -> Self {
        let mut args = options.global_args.clone();
        args.extend(command.iter().map(OsString::from));
        args.extend(["--json", "--no-interactive"].map(OsString::from));
        Self {
            args,
            positional: Vec::new(),
            harness_args: Vec::new(),
            stdin: None,
        }
    }

    fn flag(&mut self, name: &str) {
        self.args.push(format!("--{name}").into());
    }

    /// `--name=value`, so that a value that starts with `-` stays the option's.
    fn value(&mut self, name: &str, value: Option<impl Display>) {
        if let Some(value) = value {
            self.args.push(format!("--{name}={value}").into());
        }
    }

    fn values(&mut self, name: &str, values: &[String]) {
        for value in values {
            self.value(name, Some(value));
        }
    }

    /// `--prompt=-`, with the prompt on standard input.
    fn prompt(&mut self, prompt: Option<&str>) {
        if let Some(prompt) = prompt {
            self.value("prompt", Some("-"));
            self.stdin = Some(prompt.to_owned());
        }
    }

    /// A positional value, which the command would read as an option when it starts with `-`.
    fn positional(&mut self, argument: &str, value: &str) -> Result<(), OpError> {
        if value.starts_with('-') {
            return Err(usage(format!(
                "a value of {argument} starts with -, which the command would read as an option"
            )));
        }
        self.positional.push(value.into());
        Ok(())
    }

    fn harness_args(&mut self, args: &[String]) {
        if !args.is_empty() {
            self.harness_args.push("--".into());
            self.harness_args.extend(args.iter().map(OsString::from));
        }
    }

    /// The invocation, once every argument and the command line as a whole fit.
    fn finish(self, cx: &Context) -> Result<Invocation, OpError> {
        let mut args = self.args;
        args.extend(self.positional);
        args.extend(self.harness_args);
        if self
            .stdin
            .as_deref()
            .is_some_and(|prompt| prompt.contains('\0'))
            || args.iter().any(|arg| arg.as_encoded_bytes().contains(&0))
        {
            return Err(usage("a value holds a NUL character"));
        }
        if args.iter().any(|arg| arg.len() > MAX_ARG_BYTES) {
            return Err(usage(format!(
                "an argument is longer than the {MAX_ARG_BYTES} bytes a command receives in one"
            )));
        }
        let program = cx.pandra_bin().as_os_str().len() + 1;
        let arguments: usize = args.iter().map(|arg| arg.len() + 1).sum();
        let env: usize = cx
            .env_vars()
            .iter()
            .map(|(name, value)| name.len() + value.len() + 2)
            .sum();
        if program + arguments + env > MAX_EXEC_BYTES {
            return Err(usage(
                "the command's arguments and environment variables pass the 1 MiB a program \
                 receives",
            ));
        }
        Ok(Invocation {
            args,
            stdin: self.stdin,
        })
    }
}

/// The arguments of `tool` as `T`.
fn read<T: DeserializeOwned>(tool: &str, arguments: JsonObject) -> Result<T, OpError> {
    serde_json::from_value(serde_json::Value::Object(arguments)).map_err(|error| {
        usage(format!(
            "the arguments of {tool} do not fit its input schema: {}",
            Untrusted(error)
        ))
    })
}

/// The `usage_error` saying `message`.
fn usage(message: impl Into<String>) -> OpError {
    OpError::new(ErrorCode::UsageError, message)
}
