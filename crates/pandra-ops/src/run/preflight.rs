//! The preflight: everything a run or a resume needs, checked before anything starts.
//!
//! The configuration comes first, as an error of its own. Then every other check runs and each
//! problem is collected as a typed issue with the steps that fix it, so the person (or the AI
//! agent) running Pandra sees all of them at once. The last step is always the command pinned to
//! the checked package or session.
//!
//! The checks that need only local state are [`agent_checks`] and the MCP servers' planning,
//! which `agent list` runs for its `blockers` as well, so that an agent the listing calls ready
//! passes them in the run.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::Arc;

use pandra_config::{ConfigRead, Configuration, Recorded, RunInputs, RunSettings, resolve_backend};
use pandra_harness::RootRule;
use pandra_harness::managed::ReleaseVersion;
use pandra_package::{Package, Untrusted};
use pandra_protocol::{
    Backend, CommandLine, ErrorCode, HarnessKind, InstructionsMode, InteractionMode, Issue,
    IssueCode, OwnedArg, PermissionMode, RunId, SessionId, without_owned,
};
use pandra_state::{SessionRecord, Store, home_dir};
use serde_json::json;

use super::added::{read_added, resumed_project, run_project};
use super::approval::settle_approval;
use super::instructions::{
    check_resume_without_instructions, check_undeliverable, check_without_instructions,
    run_as_harness_can,
};
use super::mcp::{HeldPackage, StepReference};
use super::options::{
    self, RequestOptions, check_name, check_options, check_resume_prompt, refuse_first_command,
};
use super::plan::{
    PinnedCommand, PinnedOptions, PinnedPrompt, PlannedBackend, PreflightMode, Preflighted,
    Repeated, RunPlan, instructions_of, pinned_command,
};
use super::prompt::{compose_prompt, package_prompt};
use super::vm::plan::{VmPlanInput, host_step, plan_vm, vm_start_problems};
use super::workspace::{
    check_session_workspace, check_workspace, pinned_workspace, recorded_workspace,
};
use super::workspace_scan::{self, ScanTree, Scanned};
use super::{
    OutputSchemaSource, PromptChoice, RemoveOnExit, ResumePrompt, ResumeRequest, RunOptions,
    RunRequest, VmOptions,
};
use crate::agent::{AgentFacts, CodeCompared};
use crate::approval::ConfiguredPolicy;
use crate::harness::{Ask, harness_defaults, harness_rules, implicit_run_harness};
use crate::problems::{PinnedChange, PinnedStep, Problems, issue};
use crate::remedy::pandra_words;
use crate::resolve::with_reference_steps;
use crate::run::vm::env::{flag_env, with_flag_env};
use crate::run::vm::network::refuse_conflicting_publish;
use crate::session::session_label;
use crate::vm::HarnessVersionBy;
use crate::{Context, OpError, Remediation, resolve_agent};

mod agent;
mod checked;
mod checks;
mod settings;

pub(crate) use agent::resolved_identity;
pub(crate) use agent::{Agent, Install, load_agent};
use agent::{load_stored, resumed_config_reference};
use checked::{Checked, PinnedPermission, PlanParts, Requested};
use checks::{check_prompt, may_open_sessions, shared_checks};
pub(crate) use checks::{harness_env, pinned_vm_version};
pub(crate) use settings::run_settings;
use settings::{approval_mode, read_config, sandboxed_data_dir};

/// Who runs Pandra, as far as the harness's root rule is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum User {
    /// The root user.
    Root,
    /// Any other user.
    Other,
}

/// The problem when the harness refuses to skip permissions as root: a root user asking for
/// `bypass` without the marker the harness accepts, `is_sandbox` being the marker variable's
/// value in the child environment. The one step writes `--permission-mode auto` whatever set
/// `bypass`, so a `bypass` the configuration also sets does not meet the same refusal.
pub(crate) fn root_rule(
    user: User,
    permission: PermissionMode,
    is_sandbox: Option<&OsStr>,
    rule: &RootRule,
) -> Option<(Issue, Vec<PinnedStep>)> {
    let RootRule::RefusedUnless { variable, value } = rule else {
        return None;
    };
    if user != User::Root
        || permission != PermissionMode::Bypass
        || is_sandbox == Some(OsStr::new(value))
    {
        return None;
    }
    // Running as another user and marking the machine a sandbox are other ways to the same fix,
    // each a choice only the user can make, so the message names them and the step is the one an
    // agent can take.
    let issue = issue(
        IssueCode::BypassRequiresNonRoot,
        format!(
            "the harness refuses to skip permissions as root unless its environment variable {variable} is exactly {value}; to keep skipping them, run as a user other than root, or set {variable}={value} if this machine is a sandbox (Pandra never sets it itself)"
        ),
        json!({ "variable": variable, "value": value }),
    );
    let steps = vec![PinnedStep {
        change: PinnedChange::Permission(Some(PermissionMode::Auto)),
        needs_user: false,
        description: "run it without skipping permissions".to_owned(),
    }];
    Some((issue, steps))
}

/// What every preflight reads first: the configuration, with the problems a dry run lists for it
/// and for a sandboxed data directory.
///
/// # Errors
///
/// The errors of the configuration gate, and `interrupted`.
fn read_first(cx: &Context, mode: PreflightMode) -> Result<(ConfigRead, Problems), OpError> {
    let mut early = Problems::default();
    sandboxed_data_dir(mode, cx, &mut early);
    let config = read_config(cx, mode, &mut early)?;
    cx.cancel().check()?;
    Ok((config, early))
}

/// Checks everything the run of `request` needs and returns what it starts from. `run_id` is the
/// run's ID, which nested invocations see as their parent, and `session` the ID of the session it
/// creates, which a worktree's branch and path are named after.
///
/// A project is built here, with `request.lockfile`; the errors of building and of resolving the
/// reference are returned as they are.
///
/// # Errors
///
/// `preflight_failed` listing every problem found together, with the steps that fix them and, as
/// the last step, the run command pinned to the package; the errors of the configuration gate;
/// the errors of resolving and building the agent; and `path_invalid` or `io_error` for a
/// workspace or repository that cannot be examined.
pub(crate) async fn preflight(
    cx: &Context,
    request: &RunRequest,
    run_id: &RunId,
    session: &SessionId,
) -> Result<RunPlan, OpError> {
    // Boxed: a run's own future stays small with the preflight's questions in it.
    Box::pin(preflight_in(
        cx,
        request,
        run_id,
        session,
        PreflightMode::Run,
    ))
    .await
    .map(Preflighted::into_run)
}

/// [`preflight`] in `mode`: a dry run lists every problem, the configuration's included, in its
/// plan instead of failing, and skips what would start or read anything.
pub(crate) async fn preflight_in(
    cx: &Context,
    request: &RunRequest,
    run_id: &RunId,
    session: &SessionId,
    mode: PreflightMode,
) -> Result<Preflighted, OpError> {
    let (config, early) = read_first(cx, mode)?;
    let host = || {
        let asked = request_pinned(
            cx,
            request,
            (&request.reference, mode),
            (
                request.target.as_deref(),
                request.harness,
                asked_prompt(request),
            ),
        );
        Some(host_step().resolve(&asked))
    };
    let refuse = |identity: Option<&str>| {
        refuse_backend(
            cx,
            (config.configuration(), identity),
            &request.options,
            &Untrusted(&request.reference).to_string(),
            host,
        )
    };
    // The flag's backend, before the reference is resolved, so its refusal is not hidden behind
    // an error of the reference.
    refuse(None)?;
    let resolved = resolve_agent(cx, &request.reference)
        .await
        .map_err(|error| {
            with_reference_steps(error, |reference| asked_run(cx, request, reference, mode))
        })?;
    if request.options.backend.is_none()
        && let Some(identity) = resolved_identity(cx, &resolved)?
    {
        refuse(Some(&identity.to_string()))?;
    }
    let budget = &mut cx.read_budget();
    // The user's own run installs what it runs; a dry run and a guild member's run install
    // nothing.
    let install = if mode == PreflightMode::Run && request.options.guild.is_none() {
        Install::Yes
    } else {
        Install::No
    };
    let agent = load_agent(
        cx,
        request.lockfile,
        resolved,
        &request.reference,
        mode,
        install,
        budget,
    )
    .await?;
    preflight_loaded(cx, request, run_id, session, config, early, agent, mode).await
}

/// [`preflight_in`] once the configuration is read, with the problems reading it found in
/// `early`, and the agent is loaded: `sync` plans the package it built or read through this.
#[expect(
    clippy::too_many_lines,
    reason = "the preflight's steps, in the order a run takes them"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the inputs the first steps of a preflight produce, which sync produces itself"
)]
pub(crate) async fn preflight_loaded(
    cx: &Context,
    request: &RunRequest,
    run_id: &RunId,
    session: &SessionId,
    config: ConfigRead,
    mut early: Problems,
    agent: Agent,
    mode: PreflightMode,
) -> Result<Preflighted, OpError> {
    let config_identity = agent.config_identity().clone();
    let identity = config_identity.to_string();
    let config_reference = agent.config_reference()?;
    let name = agent.name(&request.reference);
    let reference = agent.pinned_reference(&request.reference);
    let mut inputs = RunInputs {
        target: request.target.as_deref(),
        harness: request.harness,
        provider: request.provider.as_deref(),
        adapters: &harness_rules(),
        defaults: &harness_defaults(cx.env_vars(), cx.dirs().home(), config.configuration()),
        ..request.options.config_inputs(&identity)
    };
    let ask = match mode {
        PreflightMode::Run => Ask::Terminal,
        PreflightMode::DryRun => Ask::Never,
    };
    let implicit = implicit_run_harness(cx, config.configuration(), &inputs, ask, || Remediation {
        command: run_choosing_harness(cx, request, agent.package(), &reference, mode),
        needs_user: false,
        description: mode.rerun_description("run it on the harness you choose"),
    })
    .await?;
    inputs.implicit_harness = implicit.map(|found| found.kind);
    let settings = run_settings(cx, config.configuration(), &inputs, &mut early, None)?;
    let mut added = read_added(
        cx,
        &settings,
        (agent.package(), request.interaction),
        None,
        mode,
        &mut early,
    )?;
    // The prompt is checked before the approval, which a refused prompt must not ask or record;
    // its problems keep their place after the other checks'.
    let mut prompt_problems = Problems::default();
    // An ACP client sends its own prompts.
    let prompt = if request.interaction == InteractionMode::Acp {
        Some(String::new())
    } else {
        check_prompt(request, &agent, mode, &mut prompt_problems)
    };
    refuse_first_command(
        settings.harness(),
        (request.interaction, prompt.as_deref()),
        mode,
        &mut prompt_problems,
    )?;
    let (approval, detail, package_approval) = settle_approval(
        cx,
        &agent,
        None,
        (
            &request.reference,
            settings.backend.value,
            ConfiguredPolicy::of(&settings.policy),
        ),
        approval_mode(&settings, mode),
    )
    .await?;
    let facts = AgentFacts {
        approval,
        manifest: Some(agent.package().manifest()),
        ..AgentFacts::new(
            cx,
            &name,
            &config_identity,
            &config_reference,
            &reference,
            CodeCompared::of(&config_identity, package_approval),
        )
    };
    let requested =
        Requested::new(&settings, request.options.harness_version.as_ref()).implicit(implicit);
    let mut checked = shared_checks(cx, &config, run_id, &facts, &requested, early, mode).await?;
    // A step that resumes another session runs in the mode the checks left the run's steps in,
    // and plans it in a dry run.
    let repeated = Repeated {
        mode,
        permission: checked.step_permission(request.options.permission),
    };
    checked.mcp.repeated = repeated;
    if let Some(name) = &request.name
        && may_open_sessions(cx, mode)
    {
        check_name(
            cx,
            name,
            &request.options,
            (repeated, config.configuration()),
            &mut checked.problems,
        )?;
    }
    let workspace = check_workspace(
        cx,
        request,
        (session, repeated.permission, config.configuration()),
        mode,
        &mut checked.problems,
    )?;
    let (backend, vm_at_start) = plan_backend(
        cx,
        &VmPlanInput {
            settings: &settings,
            options: &request.options.vm,
            harness: checked.harness.as_ref(),
            harness_version: vm_version(checked.vm_harness.as_ref()),
            workspace: workspace.as_ref(),
            mcp: &checked.mcp,
            resumed: None,
            sync: vm_sync(cx, &reference, settings.harness()),
        },
        &mut checked.problems,
    )?;
    let mut settings = with_flag_env(settings, &backend);
    let project = run_project(cx, request, workspace.as_ref())?;
    added.read_repo(project.as_ref(), mode, &mut checked.problems)?;
    workspace_scan::check_run(
        cx,
        &mut added,
        (&request.workspace, workspace.as_ref(), project.as_ref()),
        (
            &harness_args(&settings),
            &settings,
            backend.vm().map(|vm| &vm.env),
        ),
        agent.package(),
        (mode, &mut checked.problems),
    )?;
    added.warn(cx, mode);
    check_undeliverable(agent.package(), &added, &mut checked.problems);
    if instructions_of(agent.package(), &settings, &added).is_none() {
        check_without_instructions(
            cx,
            &identity,
            &config_reference,
            &settings.instructions_mode,
            &mut checked.problems,
        );
    } else {
        run_as_harness_can(cx, checked.adapter, &mut settings.instructions_mode, mode);
    }
    checked.problems.extend(prompt_problems.into_found());
    let options = RequestOptions {
        provider: request.provider.as_deref(),
        harness_args: &request.options.harness_args,
        output_schema: request.output_schema.as_ref(),
        interaction: request.interaction,
        credential: false,
    };
    let output_schema = check_options(
        cx,
        &options.effective(&settings),
        (checked.harness.as_ref(), checked.adapter),
        prompt.as_deref(),
        &mut checked.problems,
    )?;
    cx.cancel().check()?;

    // The rerun leaves out the harness arguments that repeat an owned flag, with their values.
    let kept = without_owned(options.harness_args, owned_args(&checked));
    let (pinned, pinned_description) = run_pinned(
        cx,
        (&reference, mode),
        request,
        agent.package(),
        &RequestOptions {
            harness_args: &kept,
            ..options
        },
        &checked.problems,
        options
            .output_schema
            .and_then(OutputSchemaSource::file)
            .filter(|_| output_schema.is_some()),
    );
    let (unchanged, _) = run_pinned(
        cx,
        (&reference, mode),
        request,
        agent.package(),
        &options,
        &Problems::default(),
        options.output_schema.and_then(OutputSchemaSource::file),
    );
    let parts = PlanParts {
        settings,
        added,
        config: config.configuration().cloned(),
        identity,
        agent,
        session: *session,
        workspace,
        name: request.name.clone(),
        prompt,
        output_schema,
        pinned,
        pinned_description,
        unchanged: unchanged.command(),
        asked: Some(asked_run(cx, request, &request.reference, mode)),
        subject: Untrusted(&request.reference).to_string(),
        approval: detail,
        package_approval,
        interaction: request.interaction,
        backend,
        vm_at_start,
    };
    // Boxed: the questions' futures would otherwise grow every run's.
    Box::pin(checked.finish(cx, config.configuration(), parts, mode)).await
}

/// The harness arguments the run passes, its target's and those after `--`.
fn harness_args(settings: &RunSettings) -> Vec<OsString> {
    settings
        .harness_args
        .iter()
        .map(|arg| arg.value.clone())
        .collect()
}

/// The run's command pinned to `reference` with `--harness HARNESS` and every other option the
/// request gave; only a run without `--target` is asked which harness to use.
fn run_choosing_harness(
    cx: &Context,
    request: &RunRequest,
    package: &Package,
    reference: &str,
    mode: PreflightMode,
) -> CommandLine {
    request_pinned(
        cx,
        request,
        (reference, mode),
        (None, None, pinned_prompt(request, package)),
    )
    .choosing_harness()
}

/// The run as `request` asked for it in `mode`, with `reference` in its target's place: its
/// prompt options as they were given, before any package says what it would send.
fn asked_run(
    cx: &Context,
    request: &RunRequest,
    reference: &str,
    mode: PreflightMode,
) -> CommandLine {
    request_pinned(
        cx,
        request,
        (reference, mode),
        (
            request.target.as_deref(),
            request.harness,
            asked_prompt(request),
        ),
    )
    .command()
}

/// How the run as asked repeats its prompt: as it was given.
fn asked_prompt(request: &RunRequest) -> Option<PinnedPrompt<'_>> {
    match &request.prompt {
        PromptChoice::Text(text) => Some(PinnedPrompt::Text(text)),
        PromptChoice::Stdin(_) => Some(PinnedPrompt::Stdin),
        PromptChoice::Package => None,
    }
}

/// `request` as a run of `reference` in `mode`, with `target`, `harness`, and `prompt` as given
/// and every other option as the request has it.
fn request_pinned(
    cx: &Context,
    request: &RunRequest,
    (reference, mode): (&str, PreflightMode),
    (target, harness, prompt): (Option<&str>, Option<HarnessKind>, Option<PinnedPrompt<'_>>),
) -> PinnedCommand {
    pinned_command(
        cx,
        "run",
        reference,
        PinnedOptions {
            workspace: Some(&request.workspace),
            output_schema: request
                .output_schema
                .as_ref()
                .and_then(OutputSchemaSource::file),
            provider: request.provider.as_deref(),
            target,
            harness,
            interaction: request.interaction,
            prompt,
            prompt_append: &request.prompt_append,
            mode,
            name: request.name.as_ref(),
            remove: request.remove,
            harness_args: &request.options.harness_args,
            options: &request.options,
        },
    )
}

/// How a run's pinned command repeats its prompt: the text of `--prompt` as it was given,
/// standard input as `-`, and the package's prompt as no option; a headless run of
/// `package` that would send nothing, as the run composes its prompt, is given `--prompt ...`.
fn pinned_prompt<'a>(request: &'a RunRequest, package: &Package) -> Option<PinnedPrompt<'a>> {
    match &request.prompt {
        PromptChoice::Text(text) => Some(PinnedPrompt::Text(text)),
        PromptChoice::Stdin(_) => Some(PinnedPrompt::Stdin),
        PromptChoice::Package if request.interaction == InteractionMode::Headless => {
            let packaged = package_prompt(package).map(String::from_utf8_lossy);
            compose_prompt(packaged.as_deref(), &request.prompt_append)
                .is_none()
                .then_some(PinnedPrompt::Placeholder)
        }
        PromptChoice::Package => None,
    }
}

/// The flags the checked harness owns.
fn owned_args(checked: &Checked<'_>) -> &'static [OwnedArg] {
    options::owned_args(checked.harness.as_ref(), checked.adapter)
}

/// A run's command pinned to `reference` in `mode`, with the options that passed, and its step's
/// description: the workspace is the one [`pinned_workspace`] gives, `output_schema` is the
/// schema to repeat, an unsupported provider is left out, and the harness arguments are those
/// `options` gives.
fn run_pinned(
    cx: &Context,
    (reference, mode): (&str, PreflightMode),
    request: &RunRequest,
    package: &Package,
    options: &RequestOptions<'_>,
    problems: &Problems,
    output_schema: Option<&Path>,
) -> (PinnedCommand, Option<&'static str>) {
    let (workspace, description) = pinned_workspace(cx, problems, &request.workspace);
    let command = pinned_command(
        cx,
        "run",
        reference,
        PinnedOptions {
            workspace: Some(&workspace),
            output_schema,
            provider: options
                .provider
                .filter(|_| !problems.has(IssueCode::ProviderUnsupported)),
            target: request.target.as_deref(),
            harness: request.harness,
            interaction: request.interaction,
            prompt: pinned_prompt(request, package),
            prompt_append: &request.prompt_append,
            mode,
            name: request
                .name
                .as_ref()
                .filter(|_| !problems.has(IssueCode::SessionNameTaken)),
            remove: request.remove,
            harness_args: options.harness_args,
            options: &request.options,
        },
    );
    (command, description)
}

/// Checks everything the resume of the session `record` with `request` needs and returns what
/// it starts from: the session's package from the store, its harness, and the options of this
/// invocation, checked as for a run. `run_id` is the run's ID, which nested invocations see as
/// their parent.
///
/// # Errors
///
/// `package_missing` when the session's package left the store, `workspace_missing` when its
/// workspace is gone, `preflight_failed` listing every other problem with the steps that fix
/// them and, as the last step, the resume pinned to the session; and the errors of the
/// configuration gate.
pub(crate) async fn preflight_resume(
    cx: &Context,
    request: ResumeRequest,
    record: &SessionRecord,
    run_id: &RunId,
) -> Result<RunPlan, OpError> {
    Box::pin(preflight_resume_in(
        cx,
        request,
        record,
        run_id,
        PreflightMode::Run,
    ))
    .await
    .map(Preflighted::into_run)
}

/// [`preflight_resume`] in `mode`, as [`preflight_in`] is to [`preflight`].
#[expect(
    clippy::too_many_lines,
    reason = "the preflight's steps, in the order a run takes them"
)]
pub(crate) async fn preflight_resume_in(
    cx: &Context,
    request: ResumeRequest,
    record: &SessionRecord,
    run_id: &RunId,
    mode: PreflightMode,
) -> Result<Preflighted, OpError> {
    // The session's backend needs nothing else read.
    refuse_conflicting_publish(&request.options.vm.publish)?;
    check_vm_options(
        &request.options.vm,
        record.backend(),
        &format!("session {} runs on the host", session_label(record)),
    )?;
    if record.backend() == Backend::Vm {
        let problems = vm_start_problems(cx, Some(record), || None);
        if !problems.is_empty() {
            return Err(
                problems.into_error(&format!("session {}", session_label(record)), Vec::new())
            );
        }
    }
    let (config, mut early) = read_first(cx, mode)?;
    let agent = load_stored(
        cx,
        &record.agent,
        (record.backend(), &request.options.vm),
        Repeated {
            mode,
            permission: request.options.permission,
        },
    )?;
    check_session_workspace(record)?;
    let written = record.agent.package_digest.to_string();
    let identity = record.agent.identity.to_string();
    let rules = harness_rules();
    let defaults = harness_defaults(cx.env_vars(), cx.dirs().home(), config.configuration());
    let inputs = RunInputs {
        resume: Some(Recorded {
            target: record.target.as_deref(),
            harness: record.harness,
            instructions_mode: record.instructions_mode.unwrap_or(InstructionsMode::Append),
        }),
        // A change of the configuration never moves a session to another backend.
        recorded_backend: Some(record.backend()),
        adapters: &rules,
        defaults: &defaults,
        ..request.options.config_inputs(&identity)
    };
    let session = format!("session {}", session_label(record));
    let settings = run_settings(
        cx,
        config.configuration(),
        &inputs,
        &mut early,
        Some((&session, mode, &request.options.vm)),
    )?;
    let mut added = read_added(
        cx,
        &settings,
        (agent.package(), request.interaction),
        Some(record),
        mode,
        &mut early,
    )?;
    let project = resumed_project(cx, &record.workspace);
    added.read_repo(project.as_ref(), mode, &mut early)?;
    // The scan comes before the backend is planned, so it reads the guest's `--env` values as
    // the plan will; the plan reports their problems.
    let guest = (record.backend() == Backend::Vm).then(|| {
        let flags = &request.options.vm.env;
        flag_env(
            flags,
            cx.env_vars(),
            added.adapter,
            &mut Problems::default(),
        )
    });
    workspace_scan::check(
        cx,
        &mut added,
        &Scanned {
            project: project.as_ref(),
            harness_args: &harness_args(&settings),
            tree: ScanTree::Files,
            skipped: None,
            settings: &settings,
            guest: guest.as_ref(),
        },
        agent.package(),
        &mut early,
    );
    added.warn(cx, mode);
    check_undeliverable(agent.package(), &added, &mut early);
    if instructions_of(agent.package(), &settings, &added).is_none() {
        check_resume_without_instructions(
            &session_label(record),
            &settings.instructions_mode,
            &mut early,
        );
    }
    // The prompt is checked before the approval, as a run's is.
    let mut prompt_problems = Problems::default();
    // The text given, kept for the pinned command once the checks take the prompt.
    let given = match &request.prompt {
        ResumePrompt::Text(text) => Some(text.clone()),
        ResumePrompt::Stdin(_) => None,
    };
    let prompt = if request.interaction == InteractionMode::Acp {
        Some(String::new())
    } else if mode == PreflightMode::DryRun && matches!(request.prompt, ResumePrompt::Stdin(_)) {
        None
    } else {
        check_resume_prompt(request.prompt, request.interaction, &mut prompt_problems)
    };
    refuse_first_command(
        settings.harness(),
        (request.interaction, prompt.as_deref()),
        mode,
        &mut prompt_problems,
    )?;
    let (approval, detail, package_approval) = settle_approval(
        cx,
        &agent,
        Some(record.agent.approval),
        (
            &identity,
            settings.backend.value,
            ConfiguredPolicy::of(&settings.policy),
        ),
        approval_mode(&settings, mode),
    )
    .await?;
    let name = agent.name(&written);
    let reference = agent.pinned_reference(&written);
    let config_identity = agent.config_identity().clone();
    let config_reference = resumed_config_reference(cx, record);
    let facts = AgentFacts {
        approval,
        manifest: Some(agent.package().manifest()),
        ..AgentFacts::new(
            cx,
            &name,
            &config_identity,
            &config_reference,
            &reference,
            CodeCompared::of(&config_identity, package_approval),
        )
    };
    let requested = Requested::new(&settings, request.options.harness_version.as_ref());
    let mut checked = shared_checks(cx, &config, run_id, &facts, &requested, early, mode).await?;
    checked.offer_what_home_allows(&home_dir(cx.dirs().data_dir(), record.home_id()));
    // A step that runs the agent in place of the resume starts a new session, which a bare
    // digest cannot: the step looks, once it is built, for an identity that holds the session's
    // package now, and names the agent as a new session names it when none does. A pinned
    // reference already names the package through such an identity.
    if matches!(&checked.mcp.reference, StepReference::Pinned(pinned) if *pinned == written) {
        checked.mcp.reference = StepReference::Held(Arc::new(HeldPackage {
            store: Store::read_only(cx.dirs()),
            digest: record.agent.package_digest,
            identity: record.agent.identity.clone(),
            fallback: agent.run_reference(),
        }));
    }
    checked.mcp.repeated = Repeated {
        mode,
        permission: checked.step_permission(request.options.permission),
    };
    let workspace = recorded_workspace(record);
    let (backend, vm_at_start) = plan_backend(
        cx,
        &VmPlanInput {
            settings: &settings,
            options: &request.options.vm,
            harness: checked.harness.as_ref(),
            harness_version: vm_version(checked.vm_harness.as_ref()),
            workspace: Some(&workspace),
            mcp: &checked.mcp,
            resumed: Some(record),
            sync: vm_sync(cx, &reference, settings.harness()),
        },
        &mut checked.problems,
    )?;
    let settings = with_flag_env(settings, &backend);
    checked.problems.extend(prompt_problems.into_found());
    let options = RequestOptions {
        provider: None,
        harness_args: &request.options.harness_args,
        output_schema: request.output_schema.as_ref(),
        interaction: request.interaction,
        credential: false,
    };
    let output_schema = check_options(
        cx,
        &options.effective(&settings),
        (checked.harness.as_ref(), checked.adapter),
        prompt.as_deref(),
        &mut checked.problems,
    )?;
    cx.cancel().check()?;

    let (pinned, unchanged) = resume_pinned(
        cx,
        record,
        (given.as_deref(), &options),
        &request.options,
        (&checked, output_schema.is_some()),
        mode,
    );
    let parts = PlanParts {
        settings,
        added,
        config: config.configuration().cloned(),
        identity,
        agent,
        session: record.id,
        workspace: Some(workspace),
        name: None,
        prompt,
        output_schema,
        pinned,
        pinned_description: None,
        unchanged,
        // The session records the package it runs, so resuming it again cannot run other content.
        asked: None,
        subject: format!("session {}", record.id),
        approval: detail,
        package_approval,
        interaction: request.interaction,
        backend,
        vm_at_start,
    };
    // Boxed: the questions' futures would otherwise grow every run's.
    Box::pin(checked.finish(cx, config.configuration(), parts, mode)).await
}

/// The resume of the session `record` pinned with this invocation's `options` and `given`, the
/// prompt text it was given (`None` for standard input), in `mode`: the command whose steps fix
/// what `checked` found, without the harness arguments that repeat a flag the harness owns when
/// they overlap and with the output schema only when `schema_valid`, and the command as asked
/// with its permission mode.
fn resume_pinned(
    cx: &Context,
    record: &SessionRecord,
    (given, options): (Option<&str>, &RequestOptions<'_>),
    run_options: &RunOptions,
    (checked, schema_valid): (&Checked<'_>, bool),
    mode: PreflightMode,
) -> (PinnedCommand, CommandLine) {
    // A TUI resume repeats `--prompt` only when one was given.
    let prompt = match (given, options.interaction) {
        (None, _) => Some(PinnedPrompt::Stdin),
        (Some(""), InteractionMode::Tui) => None,
        (Some(text), _) => Some(PinnedPrompt::Text(text)),
    };
    let target = record.id.to_string();
    let owned = owned_args(checked);
    let pinned = |overlap: bool, schema_valid: bool| {
        pinned_command(
            cx,
            "resume",
            &target,
            PinnedOptions {
                workspace: None,
                output_schema: options
                    .output_schema
                    .and_then(OutputSchemaSource::file)
                    .filter(|_| schema_valid),
                provider: options.provider,
                target: None,
                harness: None,
                interaction: options.interaction,
                prompt,
                prompt_append: &[],
                mode,
                name: None,
                remove: RemoveOnExit::Keep,
                harness_args: &if overlap {
                    without_owned(&run_options.harness_args, owned)
                } else {
                    run_options.harness_args.clone()
                },
                options: run_options,
            },
        )
    };
    (
        pinned(
            checked.problems.has(IssueCode::HarnessArgsOverlap),
            schema_valid,
        ),
        pinned(false, options.output_schema.is_some()).command(),
    )
}

#[cfg(test)]
mod tests;

/// Refuses, before the agent of a new run is fetched, built, or approved, what the run's backend
/// rules out: a VM option on the host, as a usage error naming the flag, and on the VM backend
/// what [`vm_start_problems`] finds, as `preflight_failed`, a machine that cannot run a VM with
/// the step `host` gives, if any. The backend is `--backend`, else what `config` selects for the
/// agent's configuration `identity`; without either, nothing is refused yet, so an entry point
/// calls this before it resolves the reference, for the flag, and again with the identity.
/// `subject` is the agent as the error names it.
///
/// # Errors
///
/// `usage_error` and `preflight_failed`, as above.
pub(crate) fn refuse_backend(
    cx: &Context,
    (config, identity): (Option<&Configuration>, Option<&str>),
    options: &RunOptions,
    subject: &str,
    host: impl FnOnce() -> Option<Remediation>,
) -> Result<(), OpError> {
    refuse_conflicting_publish(&options.vm.publish)?;
    let backend = match (options.backend, identity) {
        (Some(flag), _) => flag,
        (None, Some(identity)) => resolve_backend(config, identity, None).value,
        (None, None) => return Ok(()),
    };
    check_vm_options(&options.vm, backend, "add --backend vm")?;
    if backend == Backend::Vm {
        let problems = vm_start_problems(cx, None, host);
        if !problems.is_empty() {
            return Err(problems.into_error(subject, Vec::new()));
        }
    }
    Ok(())
}

/// The plan of the backend `input.settings` resolved, with what a VM's start would fetch; a VM
/// that this machine cannot run is planned as the host after its problem.
///
/// # Errors
///
/// The usage error of a VM's resources outside the host's range.
fn plan_backend(
    cx: &Context,
    input: &VmPlanInput<'_>,
    problems: &mut Problems,
) -> Result<(PlannedBackend, Vec<String>), OpError> {
    if input.settings.backend.value != Backend::Vm {
        return Ok((PlannedBackend::Host, Vec::new()));
    }
    let mut at_start = Vec::new();
    let planned = plan_vm(cx, input, problems, &mut at_start)?;
    Ok((
        planned.map_or(PlannedBackend::Host, |plan| {
            PlannedBackend::Vm(Box::new(plan))
        }),
        at_start,
    ))
}

/// The harness version a VM run's guest runs, as the checks found it.
fn vm_version(
    found: Option<&(ReleaseVersion, HarnessVersionBy)>,
) -> Option<(&ReleaseVersion, HarnessVersionBy)> {
    found.map(|(version, by)| (version, *by))
}

/// The `pandra sync REFERENCE --backend vm` that fetches what a VM run of `reference` needs, with
/// the harness the run resolved, by its flag, a target, or the session's record, as `--harness`.
fn vm_sync(cx: &Context, reference: &str, harness: Option<HarnessKind>) -> CommandLine {
    let mut args = pandra_words(cx);
    args.extend(["sync".to_owned(), reference.to_owned()]);
    if let Some(harness) = harness {
        args.extend(["--harness".to_owned(), harness.as_str().to_owned()]);
    }
    args.extend(["--backend".to_owned(), "vm".to_owned()]);
    CommandLine::new(args)
}

/// Refuses a VM option (`--cpus`, `--memory`) on a run whose backend is the host, naming the
/// flag; `remedy` ends the message.
fn check_vm_options(options: &VmOptions, backend: Backend, remedy: &str) -> Result<(), OpError> {
    match options.first_flag() {
        Some(flag) if backend == Backend::Host => Err(OpError::new(
            ErrorCode::UsageError,
            format!("{flag} needs the vm backend; {remedy}"),
        )),
        _ => Ok(()),
    }
}
