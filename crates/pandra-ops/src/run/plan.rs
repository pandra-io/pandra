//! What a preflight produces: the plan of a run or a dry run, the command pinned to the checked
//! package or session, and the problems found on the way.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_config::{Configuration, RunSettings};
use pandra_harness::managed::ReleaseVersion;
use pandra_harness::{Adapter, Capabilities, HarnessVersion, PandraSetting};
use pandra_package::{Digest, Package, shell_command_escapes};
use pandra_protocol::{
    AddedSource, ApprovalDetail, Backend, CommandLine, Effort, HarnessKind, InstructionsMode,
    InteractionMode, Issue, PermissionMode, PlannedInstallation, PublishSpec, SessionId,
    SessionName,
};
use pandra_state::{NestedLimits, PackageApproval, RunAncestry};

use super::PlannedWorkspace;
use super::added::Added;
use super::installation::ChosenBy;
use super::mcp::McpPlan;
use super::preflight::Agent;
use super::schema::{AnswerValidator, OutputSchema};
use super::vm::plan::VmPlan;
use super::{RemoveOnExit, VmOptions, WorkspaceChoice};
use crate::harness::HARNESS_PLACEHOLDER;
use crate::problems::{PinnedChange, PinnedStep};
use crate::remedy::pandra_words;
use crate::run::login_steps::LoginSteps;
use crate::{Context, Remediation};

/// Whether a preflight checks a run that starts, or plans a dry run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreflightMode {
    /// The run starts once every check passed.
    Run,
    /// Nothing starts: every problem is listed with the plan.
    DryRun,
}

impl PreflightMode {
    /// The description of a step that runs the failed command again, from `run`, what the step
    /// does in a run, as in `run it without skipping permissions`: a dry run's step only plans the
    /// run, so it says `dry-run` there.
    pub(crate) fn rerun_description(self, run: &str) -> String {
        match (self, run.strip_prefix("run")) {
            (Self::DryRun, Some(rest)) => format!("dry-run{rest}"),
            _ => run.to_owned(),
        }
    }
}

/// What a preflight made: a plan to run, or a dry run's plan with its problems.
#[derive(Debug)]
pub(crate) enum Preflighted {
    /// Every check passed.
    Run(Box<RunPlan>),
    /// A dry run.
    Dry(Box<DryPlan>),
}

impl Preflighted {
    pub(super) fn into_run(self) -> RunPlan {
        match self {
            Self::Run(plan) => *plan,
            Self::Dry(_) => unreachable!("only a dry run makes a dry plan"),
        }
    }
}

/// Where a planned run's harness runs.
#[derive(Debug)]
pub(crate) enum PlannedBackend {
    /// On the host.
    Host,
    /// In a VM of the run's own.
    Vm(Box<VmPlan>),
}

impl PlannedBackend {
    /// The backend.
    pub(crate) fn kind(&self) -> Backend {
        match self {
            Self::Host => Backend::Host,
            Self::Vm(_) => Backend::Vm,
        }
    }

    /// The VM's plan, on the VM backend.
    pub(crate) fn vm(&self) -> Option<&VmPlan> {
        match self {
            Self::Host => None,
            Self::Vm(plan) => Some(plan),
        }
    }
}

/// What a dry run planned, with every problem the checks found.
#[derive(Debug)]
pub(crate) struct DryPlan {
    /// What the configuration and the flags resolved to.
    pub(crate) settings: RunSettings,
    /// What the sources add to the run; its warnings are the plan's.
    pub(crate) added: Added,
    /// How the agent's instructions reach the harness; `None` when the package has none.
    pub(crate) instructions: Option<InstructionsMode>,
    /// The configuration the settings were resolved from.
    pub(crate) config: Option<Configuration>,
    /// The agent's configuration identity.
    pub(crate) identity: String,
    /// The package's digest.
    pub(crate) digest: Digest,
    /// How the run would talk to the harness.
    pub(crate) interaction: InteractionMode,
    /// Whether the package is approved.
    pub(crate) approval: ApprovalDetail,
    /// Where the agent would work; `None` after a problem with it.
    pub(crate) workspace: Option<PlannedWorkspace>,
    /// Every problem, with the steps that fix it.
    pub(crate) problems: Vec<(Issue, Vec<Remediation>)>,
    /// The installation the run would use, when one is installed.
    pub(crate) installation: Option<PlannedInstallation>,
    /// That the run would download the harness at its start.
    pub(crate) at_start: Option<String>,
    /// What asked for the installation, which the Harness row shows.
    pub(crate) chosen_by: Option<ChosenBy>,
    /// The agent's MCP servers, planned; their problems are among `problems`.
    pub(crate) mcp: McpPlan,
    /// The package the plan is of, which `sync` prepares.
    pub(crate) package: Box<Package>,
    /// The harness the run would use; `None` after a problem with it.
    pub(crate) harness: Option<PlannedHarness>,
    /// Where the harness would run; the host's after a problem with the VM's plan.
    pub(crate) backend: PlannedBackend,
    /// What a VM run's start would fetch.
    pub(crate) vm_at_start: Vec<String>,
}

/// What a run starts from, once every check passed.
#[derive(Debug)]
pub(crate) struct RunPlan {
    /// The agent to run.
    pub(crate) agent: Agent,
    /// What the new session records as its package's approval, which a resume checks, as the
    /// preflight decided.
    pub(crate) package_approval: PackageApproval,
    /// The harness to run it on.
    pub(crate) harness: PlannedHarness,
    /// How the run talks to the harness.
    pub(crate) interaction: InteractionMode,
    /// How much the harness may do without asking.
    pub(crate) permission: PermissionMode,
    /// Where this run sits among nested runs.
    pub(crate) ancestry: RunAncestry,
    /// The nested limits the run records: the root's.
    pub(crate) nested: NestedLimits,
    /// The session the run works on: a new one, whose ID was allocated before the checks, or the
    /// resumed one.
    pub(crate) session: SessionId,
    /// Where the agent works.
    pub(crate) workspace: PlannedWorkspace,
    /// The name the new session gets, checked to be free; `None` for a resume.
    pub(crate) name: Option<SessionName>,
    /// The prompt to send.
    pub(crate) prompt: String,
    /// The model to request, in the harness's own naming.
    pub(crate) model: Option<String>,
    /// The effort level to request, which the harness must confirm before the prompt.
    pub(crate) effort: Option<Effort>,
    /// The model provider, one the adapter offers.
    pub(crate) provider: Option<String>,
    /// The user's own arguments for the harness, which repeat none of the adapter's.
    pub(crate) harness_args: Vec<OsString>,
    /// The schema the final answer must match, with its validator.
    pub(crate) output_schema: Option<PlannedSchema>,
    /// The configuration file nested invocations are given; `None` when none was named and the
    /// default one does not exist.
    pub(crate) config_file: Option<PathBuf>,
    /// Exact variable names removed from the harness's environment even when an allowlist keeps
    /// them: the credentials of the secret stores the run reads.
    pub(crate) env_remove: Vec<String>,
    /// This run's command pinned to the checked package or session, from which the steps that
    /// change one option are made.
    pub(crate) pinned: PinnedCommand,
    /// What the configuration and the flags resolved to.
    pub(crate) settings: RunSettings,
    /// What the sources add to the run.
    pub(crate) added: Added,
    /// The configuration the settings were resolved from, whose secrets the run reads.
    pub(crate) config: Option<Configuration>,
    /// The agent's MCP servers, planned.
    pub(crate) mcp: McpPlan,
    /// Where the harness runs.
    pub(crate) backend: PlannedBackend,
    /// What the steps that give the harness a login are made of.
    pub(crate) login_steps: LoginSteps,
}

impl RunPlan {
    /// How the run's instructions reach the harness; `None` when it gets none.
    pub(crate) fn instructions(&self) -> Option<InstructionsMode> {
        instructions_of(self.agent.package(), &self.settings, &self.added)
    }
}

/// How the instructions of a run of `package` that gets `added` reach the harness under
/// `settings`; `None` when neither the package, the Pandra-level files, nor the preloads give
/// any.
pub(crate) fn instructions_of(
    package: &Package,
    settings: &RunSettings,
    added: &Added,
) -> Option<InstructionsMode> {
    (package.has_instructions() || added.has_text()).then_some(settings.instructions_mode.value)
}

/// The harness of a run, as the preflight found it.
#[derive(Debug)]
pub(crate) struct PlannedHarness {
    /// The adapter.
    pub(crate) adapter: &'static dyn Adapter,
    /// The program, as `PATH` names it.
    pub(crate) path: PathBuf,
    /// The version it printed.
    pub(crate) version: HarnessVersion,
    /// What it can do at that version.
    pub(crate) capabilities: Capabilities,
    /// Variables its build needs on top of the adapter's.
    pub(crate) extra_env: Vec<(String, String)>,
}

impl PlannedHarness {
    /// The harness of `adapter` at `path`, which printed `version`, with what it can do at that
    /// version and `extra_env` on top of the adapter's variables.
    pub(crate) fn new(
        adapter: &'static dyn Adapter,
        path: PathBuf,
        version: HarnessVersion,
        extra_env: Vec<(String, String)>,
    ) -> Self {
        Self {
            adapter,
            path,
            capabilities: adapter.capabilities(&version),
            version,
            extra_env,
        }
    }
}

/// An output schema the harness enforces and the run validates the answer against.
#[derive(Debug)]
pub(crate) struct PlannedSchema {
    /// The schema as the file holds it, with the file's SHA-256 for the record.
    pub(crate) schema: OutputSchema,
    /// The schema compiled for the final answer, which the turn loop shares to keep the latest
    /// answer it accepts.
    pub(crate) validator: Arc<AnswerValidator>,
}

/// The command that repeats a run or a resume on exactly the checked package or session, with
/// the prompt as it was given. The steps that fix a harness that is not ready as asked change
/// one option of it.
#[derive(Debug, Clone)]
pub(crate) struct PinnedCommand {
    /// The first words, from [`crate::remedy::pandra_words`].
    pandra: Vec<String>,
    /// `run` or `resume`.
    verb: &'static str,
    /// The pinned reference, or the session ID.
    target: String,
    /// The guild member a run of `guild run` ran, and the profile it applied, which the command
    /// names in the reference's place, as `guild run MEMBER --profile NAME`.
    member: Option<(String, Option<String>)>,
    /// A dry run's command repeats `--dry-run`.
    mode: PreflightMode,
    /// The options that chose a run's workspace, as written.
    workspace: Vec<String>,
    model: Option<String>,
    effort: Option<Effort>,
    output_schema: Option<PathBuf>,
    provider: Option<String>,
    /// `--target`, as given.
    run_target: Option<String>,
    /// `--harness`, as given, or the placeholder of a step that has the user choose one.
    harness: Option<String>,
    /// `--harness-version`, as given.
    harness_version: Option<ReleaseVersion>,
    /// A run's `--backend`, as given.
    backend: Option<Backend>,
    /// `--cpus`, `--memory`, `--network-preset`, `--allow-host`, and `--publish`, as given.
    vm: VmOptions,
    /// How the run talks to the harness, which the command repeats as its flag.
    interaction: InteractionMode,
    /// `--detach`, which the command repeats in place of `--headless`.
    detach: bool,
    /// The value `--prompt` repeats; `None` for no `--prompt`.
    prompt: Option<String>,
    /// The values of the `--prompt-append` options that follow it.
    prompt_append: Vec<String>,
    /// `--name`, unless the checks refused it.
    name: Option<SessionName>,
    /// `--rm`.
    remove: RemoveOnExit,
    /// `--instruction-sources` and `--skill-sources`, as given.
    sources: Vec<String>,
    /// `--permission-mode`, as given.
    permission: Option<PermissionMode>,
    /// `--no-hooks`.
    no_hooks: bool,
    /// The arguments after `--`, unless the checks refused them.
    harness_args: Vec<OsString>,
}

/// How the pinned command repeats `--prompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinnedPrompt<'a> {
    /// `--prompt TEXT`: the text given, as [`prompt_word`] repeats it.
    Text(&'a str),
    /// `--prompt ...`: a headless run that would send nothing, for the user to write a prompt.
    Placeholder,
    /// `--prompt -`: standard input, read again.
    Stdin,
}

/// What a step writes in place of a prompt it does not show, for the user to write one.
pub(crate) const PROMPT_PLACEHOLDER: &str = "...";

/// What a step writes in place of a target's name, for the user to name one.
const TARGET_PLACEHOLDER: &str = "NAME";

/// What a step writes in place of a workspace directory, for the user to choose one.
const WORKSPACE_PLACEHOLDER: &str = "DIR";

/// The most characters of prompt text a step repeats; a longer text would fill every step.
const PROMPT_SHOWN_MAX: usize = 200;

/// The word a step repeats the prompt `text` as: the text itself, or `...` when it is longer
/// than [`PROMPT_SHOWN_MAX`] or holds a character that a shown step escapes, such as a newline,
/// which a shell would not read back.
pub(crate) fn prompt_word(text: &str) -> String {
    if text.chars().count() > PROMPT_SHOWN_MAX || text.chars().any(shell_command_escapes) {
        PROMPT_PLACEHOLDER.to_owned()
    } else {
        text.to_owned()
    }
}

/// The options of a request that the pinned command repeats.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PinnedOptions<'a> {
    /// Where a run's agent works, as the request asked; `None` for a resume.
    pub(crate) workspace: Option<&'a WorkspaceChoice>,
    pub(crate) output_schema: Option<&'a Path>,
    pub(crate) provider: Option<&'a str>,
    /// A run's `--target`.
    pub(crate) target: Option<&'a str>,
    /// A run's `--harness`.
    pub(crate) harness: Option<HarnessKind>,
    pub(crate) interaction: InteractionMode,
    /// What `--prompt` repeats as; `None` for no `--prompt`, as when the package's initial
    /// prompt is sent.
    pub(crate) prompt: Option<PinnedPrompt<'a>>,
    /// The texts of the `--prompt-append` options.
    pub(crate) prompt_append: &'a [String],
    /// Whether the command is a dry run, which its steps repeat.
    pub(crate) mode: PreflightMode,
    /// A run's `--name`.
    pub(crate) name: Option<&'a SessionName>,
    /// A run's `--rm`.
    pub(crate) remove: RemoveOnExit,
    /// The arguments after `--`.
    pub(crate) harness_args: &'a [OsString],
    /// The common invocation settings, before remediation filters harness arguments.
    pub(crate) options: &'a super::RunOptions,
}

/// The command `pandra <verb> <target> ... --prompt TEXT` with `options`; a run of a guild's
/// member outside a quest is `pandra guild run MEMBER ...`.
pub(crate) fn pinned_command(
    cx: &Context,
    verb: &'static str,
    target: &str,
    options: PinnedOptions<'_>,
) -> PinnedCommand {
    PinnedCommand {
        pandra: pandra_words(cx),
        verb,
        target: target.to_owned(),
        // A quest's runs take no command line of their own: their steps are left out.
        member: options
            .options
            .guild
            .as_ref()
            .filter(|label| verb == "run" && label.quest.is_none())
            .map(|label| {
                (
                    label.guild.member.to_string(),
                    label.guild.profile.as_ref().map(ToString::to_string),
                )
            }),
        mode: options.mode,
        workspace: match options.workspace {
            Some(WorkspaceChoice::Directory(dir)) if dir == Path::new(".") => Vec::new(),
            Some(WorkspaceChoice::Directory(dir)) => {
                vec!["--workspace".to_owned(), dir.to_string_lossy().into_owned()]
            }
            Some(WorkspaceChoice::Worktree) => vec!["--worktree".to_owned()],
            Some(WorkspaceChoice::Generated) => vec!["--workspace".to_owned(), "new".to_owned()],
            // No option names a quest's workspace: only a quest's runs take it, and they show no
            // rerun.
            Some(WorkspaceChoice::Quest(_)) | None => Vec::new(),
        },
        model: options.options.model.clone(),
        effort: options.options.effort,
        output_schema: options.output_schema.map(Path::to_owned),
        provider: options.provider.map(str::to_owned),
        run_target: options.target.map(str::to_owned),
        harness: options.harness.map(|kind| kind.to_string()),
        harness_version: options.options.harness_version.clone(),
        backend: options.options.backend,
        vm: options.options.vm.clone(),
        interaction: options.interaction,
        detach: options.options.detach,
        prompt: options.prompt.map(|prompt| match prompt {
            PinnedPrompt::Text(text) => prompt_word(text),
            PinnedPrompt::Placeholder => PROMPT_PLACEHOLDER.to_owned(),
            PinnedPrompt::Stdin => "-".to_owned(),
        }),
        prompt_append: options
            .prompt_append
            .iter()
            .map(|text| prompt_word(text))
            .collect(),
        name: options.name.cloned(),
        remove: options.remove,
        sources: source_words(
            "--instruction-sources",
            options.options.instruction_sources.as_deref(),
        )
        .chain(source_words(
            "--skill-sources",
            options.options.skill_sources.as_deref(),
        ))
        .collect(),
        permission: options.options.permission,
        no_hooks: options.options.no_hooks,
        harness_args: options.harness_args.to_vec(),
    }
}

/// `flag` repeated for each of `sources`, `flag none` for an empty list, and nothing when the
/// flag was not given.
fn source_words(flag: &str, sources: Option<&[AddedSource]>) -> impl Iterator<Item = String> {
    let values: Vec<&str> = match sources {
        None => Vec::new(),
        Some([]) => vec!["none"],
        Some(sources) => sources.iter().map(|source| source.as_str()).collect(),
    };
    values
        .into_iter()
        .flat_map(move |value| [flag.to_owned(), value.to_owned()])
}

/// `--permission-mode` and `permission`'s name, or nothing: what a command repeats of the
/// invocation, so it runs in the mode the invocation asked for rather than the configured one.
fn permission_option<'a>(permission: Option<PermissionMode>) -> impl Iterator<Item = &'a str> {
    permission
        .map(|mode| ["--permission-mode", mode.as_str()])
        .into_iter()
        .flatten()
}

/// What a step that starts or resumes another session in place of the invocation repeats of it:
/// `--dry-run` for a dry run, so following the step plans rather than starts, then its
/// `--permission-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Repeated {
    pub(crate) mode: PreflightMode,
    pub(crate) permission: Option<PermissionMode>,
}

impl Default for Repeated {
    fn default() -> Self {
        Self::NONE
    }
}

impl Repeated {
    /// What a command that resumes nothing in place of itself, such as `session send`, repeats:
    /// nothing.
    pub(crate) const NONE: Self = Self {
        mode: PreflightMode::Run,
        permission: None,
    };

    /// The words the step writes after what it runs.
    pub(crate) fn args<'a>(self) -> impl Iterator<Item = &'a str> {
        (self.mode == PreflightMode::DryRun)
            .then_some("--dry-run")
            .into_iter()
            .chain(permission_option(self.permission))
    }

    /// The description of a step that repeats what `self` gives: `run`, what it does in a run, or
    /// `dry_run` in a dry run, whose step only plans.
    pub(crate) fn describe(self, run: &str, dry_run: &str) -> String {
        match self.mode {
            PreflightMode::Run => run,
            PreflightMode::DryRun => dry_run,
        }
        .to_owned()
    }
}

impl PinnedCommand {
    /// The command with `--harness` naming `harness`, when it is given and the command is a
    /// `run`: `resume` has no `--harness`, since the session fixes its harness.
    #[must_use]
    pub(crate) fn on_harness(mut self, harness: Option<HarnessKind>) -> Self {
        if let Some(harness) = harness
            && self.verb == "run"
        {
            self.harness = Some(harness.to_string());
        }
        self
    }

    /// The command with `--permission-mode` naming `permission`, or with none, in place of the
    /// option given.
    #[must_use]
    pub(crate) fn on_permission(mut self, permission: Option<PermissionMode>) -> Self {
        self.permission = permission;
        self
    }

    /// The command as it stands.
    pub(crate) fn command(&self) -> CommandLine {
        self.words(&[])
    }

    /// The command with `--harness HARNESS`, for the user to choose the harness.
    pub(crate) fn choosing_harness(&self) -> CommandLine {
        let mut changed = self.clone();
        changed.harness = Some(HARNESS_PLACEHOLDER.to_owned());
        changed.command()
    }

    /// The command with `--permission-mode` naming `permission`, or with none.
    pub(crate) fn with_permission(&self, permission: Option<PermissionMode>) -> CommandLine {
        self.clone().on_permission(permission).command()
    }

    /// The command with each `--publish` of `busy` written `PORT:<GUEST_PORT>`, `PORT` a
    /// placeholder for a free host port; the harness's arguments after `--` stay.
    pub(crate) fn with_published_port(&self, busy: PublishSpec) -> CommandLine {
        let busy_text = busy.to_string();
        let mut args = self.command().args().to_vec();
        let options = args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len());
        for index in 1..options {
            if args[index - 1] == "--publish" && args[index] == busy_text {
                args[index] = format!("PORT:{}", busy.guest_port());
            }
        }
        CommandLine::new(args)
    }

    /// The command with Pandra's option for `setting` and a placeholder for its value, in place
    /// of any value the command gave it, and before the harness arguments, so Pandra reads it.
    pub(crate) fn with_setting(&self, setting: PandraSetting) -> CommandLine {
        let mut changed = self.clone();
        let added = match setting {
            PandraSetting::Model => {
                changed.model = None;
                ["--model", "MODEL"]
            }
            PandraSetting::Effort => {
                changed.effort = None;
                ["--effort", "LEVEL"]
            }
            PandraSetting::Provider => {
                changed.provider = None;
                ["--provider", "PROVIDER"]
            }
            PandraSetting::SkipPermissions => {
                return self.with_permission(Some(PermissionMode::Bypass));
            }
        };
        changed.words(&added.map(str::to_owned))
    }

    /// The command, with `added` after Pandra's own options.
    fn words(&self, added: &[String]) -> CommandLine {
        let mut args = self.subject();
        if self.mode == PreflightMode::DryRun {
            args.push("--dry-run".to_owned());
        }
        args.extend(self.workspace.iter().cloned());
        if let Some(name) = &self.name {
            args.extend(["--name".to_owned(), name.to_string()]);
        }
        if self.remove == RemoveOnExit::Remove {
            args.push("--rm".to_owned());
        }
        if let Some(target) = &self.run_target {
            args.extend(["--target".to_owned(), target.clone()]);
        }
        if let Some(harness) = &self.harness {
            args.extend(["--harness".to_owned(), harness.clone()]);
        }
        if let Some(version) = &self.harness_version {
            args.extend(["--harness-version".to_owned(), version.as_str().to_owned()]);
        }
        if let Some(backend) = self.backend {
            args.extend(["--backend".to_owned(), backend.to_string()]);
        }
        args.extend(self.vm.args());
        if let Some(model) = &self.model {
            args.push("--model".to_owned());
            args.push(model.clone());
        }
        if let Some(effort) = self.effort {
            args.push("--effort".to_owned());
            args.push(effort.to_string());
        }
        if let Some(schema) = &self.output_schema {
            args.extend(["--output-schema".to_owned(), lossy(schema)]);
        }
        if let Some(provider) = &self.provider {
            args.extend(["--provider".to_owned(), provider.clone()]);
        }
        args.extend(self.sources.iter().cloned());
        args.extend(permission_option(self.permission).map(str::to_owned));
        if self.no_hooks {
            args.push("--no-hooks".to_owned());
        }
        let mode = match self.interaction {
            InteractionMode::Headless if self.detach => "--detach",
            InteractionMode::Headless => "--headless",
            InteractionMode::Tui => "--tui",
            InteractionMode::Acp => "--acp",
        };
        args.push(mode.to_owned());
        if let Some(prompt) = &self.prompt {
            args.extend(["--prompt".to_owned(), prompt.clone()]);
        }
        for text in &self.prompt_append {
            args.extend(["--prompt-append".to_owned(), text.clone()]);
        }
        args.extend(added.iter().cloned());
        if !self.harness_args.is_empty() {
            args.push("--".to_owned());
            args.extend(
                self.harness_args
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned()),
            );
        }
        CommandLine::new(args)
    }

    /// `pandra`, the verb, and what it runs: `guild run MEMBER`, with the profile it applied, for a
    /// member of a guild.
    fn subject(&self) -> Vec<String> {
        let mut args = self.pandra.clone();
        match &self.member {
            Some((member, profile)) => {
                args.extend(["guild".to_owned(), "run".to_owned(), member.clone()]);
                // The same profile, whether the flag or the variable chose it.
                if let Some(profile) = profile {
                    args.extend(["--profile".to_owned(), profile.clone()]);
                }
            }
            None => args.extend([self.verb.to_owned(), self.target.clone()]),
        }
        args
    }

    /// The command that starts a new session of the agent `reference` names, with a prompt to
    /// write. A session that cannot go on is in practice a resumed one, which never reads the
    /// guild file, so this is a `run` of the reference also for a member of a guild; the step
    /// works as well after a fresh `guild run`, since it runs the same identity.
    /// On the VM backend, `backend`, it keeps `--backend vm` and the VM options, so the new session
    /// runs in a VM too.
    pub(crate) fn new_session(&self, reference: &str, backend: Backend) -> CommandLine {
        let mut args = self.pandra.clone();
        args.extend(["run", reference].map(str::to_owned));
        if backend == Backend::Vm {
            args.extend(["--backend".to_owned(), "vm".to_owned()]);
            args.extend(self.vm.args());
        }
        args.extend(permission_option(self.permission).map(str::to_owned));
        if self.no_hooks {
            args.push("--no-hooks".to_owned());
        }
        if self.detach {
            args.push("--detach".to_owned());
        }
        args.extend(["--prompt", PROMPT_PLACEHOLDER].map(str::to_owned));
        CommandLine::new(args)
    }

    /// The command with the harness's permission checks skipped. Every step built with it comes
    /// after the run created its session, which holds `--name` now, so the name is left out.
    pub(crate) fn bypass(&self) -> CommandLine {
        self.after_start()
            .with_permission(Some(PermissionMode::Bypass))
    }

    /// The description of a step that runs this command, from `run`, what it does in a run.
    pub(crate) fn describe(&self, run: &str) -> String {
        self.mode.rerun_description(run)
    }

    /// Whether the command's verb takes the option `change` sets: `resume` keeps the session's
    /// provider, backend, and workspace, and has no option for them. An ACP client starts the
    /// endpoint itself and retries its own request, so no command turns its hooks off.
    pub(crate) fn takes(&self, change: PinnedChange) -> bool {
        if change == PinnedChange::NoHooks {
            return self.interaction != InteractionMode::Acp;
        }
        !(self.verb == "resume"
            && matches!(
                change,
                PinnedChange::Set(PandraSetting::Provider)
                    | PinnedChange::Host
                    | PinnedChange::Workspace
                    | PinnedChange::Target
            ))
    }

    /// The command with `--no-hooks`.
    fn without_hooks(&self) -> Self {
        Self {
            no_hooks: true,
            ..self.clone()
        }
    }

    /// The command on the host: `--backend host`, without the VM options.
    fn on_host(&self) -> Self {
        Self {
            backend: Some(Backend::Host),
            vm: VmOptions::default(),
            ..self.clone()
        }
    }

    /// The command with `--target NAME`, a target for the user to name, which gives the
    /// provider: a `--provider` given would conflict with it.
    fn on_target(&self) -> Self {
        Self {
            run_target: Some(TARGET_PLACEHOLDER.to_owned()),
            provider: None,
            ..self.clone()
        }
    }

    /// The command with `--workspace DIR`, a directory for the user to choose.
    fn in_workspace(&self) -> Self {
        Self {
            workspace: vec!["--workspace".to_owned(), WORKSPACE_PLACEHOLDER.to_owned()],
            ..self.clone()
        }
    }

    /// The command for a step that comes after the run created its session, which holds
    /// `--name` now: the name is left out.
    pub(crate) fn after_start(&self) -> Self {
        Self {
            name: None,
            ..self.clone()
        }
    }
}

impl PinnedStep {
    /// The step as a command, built from `pinned`.
    pub(crate) fn resolve(&self, pinned: &PinnedCommand) -> Remediation {
        let command = match self.change {
            PinnedChange::Set(setting) => pinned.with_setting(setting),
            PinnedChange::Permission(permission) => pinned.with_permission(permission),
            PinnedChange::Host => pinned.on_host().command(),
            PinnedChange::Workspace => pinned.in_workspace().command(),
            PinnedChange::Target => pinned.on_target().command(),
            PinnedChange::NoHooks => pinned.without_hooks().command(),
        };
        Remediation {
            description: pinned.describe(&self.description),
            command,
            needs_user: self.needs_user,
        }
    }
}

/// A path as text, with invalid UTF-8 replaced.
pub(super) fn lossy(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
