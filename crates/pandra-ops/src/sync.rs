//! `pandra sync`: everything a run needs, prepared without running. The project's sources come
//! in first, then the run's own planning finds every source local, and the harness the plan
//! names is installed and the agent environment a later run computes is prepared, through the
//! functions runs use.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use pandra_config::{ConfigPath, Configuration, MemberPreload, RunInputs, resolve_backend};
use pandra_fs::Budget;
use pandra_harness::Adapter;
use pandra_harness::managed::Selected;
use pandra_package::{Digest, Escaped, Untrusted};
use pandra_project::{LOCKFILE, Project, Source, SourceInput, charge_content, pinned_components};
use pandra_protocol::{
    Backend, CommandLine, ErrorCode, Event, HarnessKind, Identity, InstallationSource,
    InteractionMode, Issue, IssueCode, LockfileAction, RunId, SCHEMA_VERSION, SyncDocument,
    SyncEnvironment, SyncHarness, SyncLockfile, SyncSources, SyncTool, SyncVm,
};
use pandra_secrets::{FNOX_VERSION, FnoxTool, SecretError, StoreState, ensure_fnox};
use pandra_state::SourceStore;
use serde_json::json;

use crate::agents::{BuildChain, LocalAgents};
use crate::approval::{
    approval_issue, approval_remediation, configured_backend, configured_policy,
};
use crate::config::load::{load, load_lenient, rules_problem};
use crate::config::nested::invocation;
use crate::config::secret::secrets_parts;
use crate::error::{over_budget, require_utf8};
use crate::harness::{
    Ask, HARNESS_PLACEHOLDER, adapter_for, configured_selection, harness_defaults, harness_rules,
    implicit_run_harness, install_newest, install_version, installable, missing_problem,
    newest_stable, none_installed,
};
use crate::problems::{Problems, issue};
use crate::project::{FetchedProject, build_fetched, fetch_sources, open_project};
use crate::remedy::pandra_words;
use crate::resolve::{installed_instead, with_reference_steps};
use crate::run::dry_run::placeholder_ids;
use crate::run::installation::{
    Chosen, Local, downloads_of, local_outcome, managed_version_check, missing_reason, unpin_steps,
};
use crate::run::secrets::{secret_error_code, store_word};
use crate::run::vm::plan::{host_step, plan_vm_harness};
use crate::run::{
    Agent, DryPlan, Install, PreflightMode, Preflighted, harness_env, load_agent, preflight_loaded,
    prepare_environment, refuse_backend, resolved_identity, run_settings, settle_approval,
};
use crate::skill::wants_pandra_skill;
use crate::sources::parse_sha256_hex;
use crate::vm::{VmAssets, prepare_vm_assets};
use crate::{
    Context, LockfileMode, OpError, PromptChoice, Remediation, RemoveOnExit, ResolvedAgent,
    RunRequest, WorkspaceChoice, resolve_agent,
};

/// How the report names the tool that reads 1Password, Bitwarden, and AWS Secrets Manager.
const SECRET_STORE_HELPER: &str = "secret-store-helper";

/// What `sync` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRequest {
    /// The agent reference as written; `None` for the project in the current directory.
    pub reference: Option<String>,
    /// The harness to prepare for (`--harness`).
    pub harness: Option<HarnessKind>,
    /// Whether `pandra.lock` may be brought up to date first (`--lock-update`).
    pub lockfile: LockfileMode,
    /// Fetch the project's sources and install the tools, without building it
    /// (`--no-install-project`).
    pub no_install_project: bool,
    /// The `preload-skills` of the guild member `guild sync` prepares, which its runs take.
    pub member_preload: Option<MemberPreload>,
    /// The backend to prepare for (`--backend`), over the configuration's.
    pub backend: Option<Backend>,
}

/// The harness `sync` prepares for, decided before anything is fetched.
#[derive(Debug, Clone, Copy)]
struct Choice {
    /// The harness, when known before the planning: `--harness`, a target's, or the one
    /// candidate (or the one picked on a terminal).
    kind: Option<HarnessKind>,
    /// What the planning is given as `--harness`: `None` when the configuration selects it, so
    /// the planning resolves it as a run does.
    harness: Option<HarnessKind>,
    /// Nothing selects a harness, none is installed, and none can be installed now: offline, or
    /// with `[harnesses] downloads = "manual"`.
    none_installed: bool,
}

/// The sources of the project in `dir` fetched as `request` says: a base given by `path` is left
/// with `--no-install-project`, as the project's other local files are.
async fn fetch_project(
    cx: &Context,
    dir: &Path,
    request: &SyncRequest,
    budget: &mut Budget,
) -> Result<FetchedProject, OpError> {
    let local_agents = if request.no_install_project {
        LocalAgents::Leave
    } else {
        LocalAgents::Build
    };
    let chain = BuildChain::default();
    Box::pin(fetch_sources(
        cx,
        dir,
        request.lockfile,
        None,
        &chain,
        local_agents,
        budget,
    ))
    .await
}

/// `pandra sync`: brings the project's sources in, installs the selected harness, and prepares
/// the agent environment a later top-level run of the same agent and configuration computes.
///
/// # Errors
///
/// `usage_error` for a reference with `--no-install-project`; `project_not_found`, and
/// `agent_not_found` for a remote reference not in the store (fixed by `pandra pull`);
/// `harness_ambiguous` and `preflight_failed` with `harness_not_found` when no harness is
/// selected and none can be chosen here; the errors of building, planning, installing, and
/// preparing.
///
/// # Panics
///
/// Never in practice: a plan always names its harness.
pub async fn sync(cx: &Context, request: SyncRequest) -> Result<SyncDocument, OpError> {
    if request.reference.is_some() && request.no_install_project {
        return Err(OpError::new(
            ErrorCode::UsageError,
            "--no-install-project fetches a project's sources and does not apply to a reference",
        ));
    }
    let written = request.reference.clone().unwrap_or_else(|| ".".to_owned());
    let target = target(cx, &written, &request).await?;
    let budget = &mut cx.read_budget();
    let synced = Box::pin(sync_target(cx, &written, target, &request, budget)).await?;
    if !synced.missing.is_empty() {
        // The gaps the report would have listed are not lost with it: the error document keeps
        // its schema, and each gap goes to standard error.
        for warning in synced.report.warnings {
            cx.emit(Event::Warning(warning));
        }
        return Err(incomplete(synced.missing));
    }
    Ok(synced.report)
}

/// What [`sync_target`] prepared, and what it could not.
#[derive(Debug)]
pub(crate) struct Synced {
    /// The report of what is ready.
    pub(crate) report: SyncDocument,
    /// What is missing, with the steps that install each item.
    pub(crate) missing: Problems,
}

/// Prepares `target`, which `written` names and [`target`] checked, as `request` says: its
/// sources, the harness, the environment, and the stores' tool. What cannot be had now, such as
/// offline, is in `missing` rather than an error. A project's sources and own files are charged
/// to `budget`, the command's one source-reading budget.
///
/// # Errors
///
/// `harness_ambiguous` and `preflight_failed` with `harness_not_found` when no harness is
/// selected and none can be chosen here; `package_too_large` when what the project reads exceeds
/// what `budget` has left; the errors of building, planning, installing, and preparing.
///
/// # Panics
///
/// Never in practice: a plan always names its harness.
#[expect(
    clippy::too_many_lines,
    reason = "the steps of a sync, in the order it takes them"
)]
pub(crate) async fn sync_target(
    cx: &Context,
    written: &str,
    target: Target,
    request: &SyncRequest,
    budget: &mut Budget,
) -> Result<Synced, OpError> {
    // A file that cannot be used fails, as it fails the run the image would start.
    let config = load(cx)?;
    let configuration = config.configuration().cloned();
    refuse_rules(cx, configuration.as_ref())?;
    let identity = target.config_identity(cx)?;
    let choice = choose(cx, configuration.as_ref(), &identity.to_string(), request).await?;
    cx.cancel().check()?;

    let held = SourceStore::open(cx.dirs()).digests().unwrap_or_default();
    let mut report = SyncDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        ..SyncDocument::default()
    };
    let mut missing = Problems::default();
    let agent = match target {
        Target::Project(dir) => {
            let before = fs::read(dir.join(LOCKFILE)).ok();
            // The base lives in the package store; what it held is read before the fetch.
            let held_base = held_base(cx, &dir)?;
            let fetched = fetch_project(cx, &dir, request, budget).await?;
            report.lockfile = lockfile_of(&dir, before.as_deref());
            report.sources = count_sources(&fetched.project, &held, held_base.as_ref());
            report.project = Some(require_utf8(fetched.project.dir())?.to_owned());
            if request.no_install_project {
                report.agent = Some(fetched.project.definition().name().to_string());
                report.version = fetched.project.definition().version().map(str::to_owned);
                report.warnings.extend(fetched.warnings);
                None
            } else {
                let built = build_fetched(cx, fetched, SourceInput::Discover)?;
                // The project's own files, as a local base's are; its sources were charged as
                // they were read.
                let (entries, bytes) = built.local_read;
                charge_content(entries, bytes, budget).map_err(|error| {
                    over_budget(
                        error,
                        &format!("the project at {}", Escaped(built.project_dir.display())),
                    )
                })?;
                report.warnings.extend(built.warnings.iter().cloned());
                Some(Agent::Built(Box::new(built), identity))
            }
        }
        Target::Loaded(agent) => Some(*agent),
    };
    if let Some(agent) = &agent {
        match agent {
            Agent::Built(..) => {}
            Agent::Stored(stored, _) => report.reference = Some(stored.reference.clone()),
            Agent::File { path, .. } => report.reference = Some(path.clone()),
        }
        let manifest = agent.package().manifest();
        report.agent = Some(manifest.name.to_string());
        report.version.clone_from(&manifest.version);
        report.package_digest = Some(agent.digest());
    }
    if choice.none_installed {
        // No harness can be had, so no environment is prepared for one.
        let (issue, steps) = missing_problem(cx);
        missing.add(issue, steps);
        return finish(cx, configuration.as_ref(), report, missing).await;
    }
    let Some(agent) = agent else {
        // `--no-install-project`: the harness and the tools, and nothing built or prepared.
        if let Some(kind) = choice.kind {
            harness_step(cx, kind, configuration.as_ref(), &mut report, &mut missing).await?;
        }
        return finish(cx, configuration.as_ref(), report, missing).await;
    };

    let planning = cx.for_planning();
    let (run_id, session) = placeholder_ids()?;
    let planned = Box::pin(preflight_loaded(
        &planning,
        &run_request(written, choice.harness, request),
        &run_id,
        &session,
        config,
        Problems::default(),
        agent,
        PreflightMode::DryRun,
    ))
    .await?;
    let Preflighted::Dry(plan) = planned else {
        unreachable!("a dry run makes a dry plan");
    };
    let plan = *plan;
    let kind = plan
        .settings
        .harness()
        .expect("the planning chose a harness");
    report.warnings.extend(
        plan.problems
            .iter()
            .filter(|(issue, _)| !handled_here(issue.code))
            .map(|(issue, _)| issue.clone()),
    );
    // The Pandra-level skills left out, of which a run warns.
    report.warnings.extend(plan.added.warnings.iter().cloned());
    let adapter = adapter_for(kind).expect("the planning chose a harness with an adapter");
    report.backend = plan.backend.kind();
    if plan.backend.vm().is_some() {
        sync_vm(
            cx,
            (&plan, &run_id),
            configuration.as_ref(),
            &mut report,
            &mut missing,
        )
        .await?;
    } else {
        harness_step(cx, kind, configuration.as_ref(), &mut report, &mut missing).await?;
    }
    report.environment = Some(prepare(cx, &plan, adapter)?);
    finish(cx, configuration.as_ref(), report, missing).await
}

/// The usage error of `--no-install-project` on the VM backend, whose parts are planned from the
/// built agent the form never builds.
pub(crate) fn sources_only_on_the_vm() -> OpError {
    OpError::new(
        ErrorCode::UsageError,
        "--no-install-project prepares a project's sources without building it, and a VM's parts need the built agent; run the same command without --no-install-project",
    )
}

/// A configuration whose rules refuse the run, such as a provider without the model its harness
/// needs, fails the sync before anything is fetched, as it fails the run.
fn refuse_rules(cx: &Context, config: Option<&Configuration>) -> Result<(), OpError> {
    let Some((issue, steps)) = config.and_then(|config| rules_problem(cx, config)) else {
        return Ok(());
    };
    Err(steps.into_iter().fold(
        OpError::new(ErrorCode::ConfigurationInvalid, issue.message.clone()).with_issue(issue),
        OpError::with_remediation,
    ))
}

/// The last step, the stores' tool, then the report with what is missing.
async fn finish(
    cx: &Context,
    config: Option<&Configuration>,
    mut report: SyncDocument,
    mut missing: Problems,
) -> Result<Synced, OpError> {
    report.tools = ensure_tools(cx, config, &mut missing).await?;
    Ok(Synced { report, missing })
}

/// What `written` names: a project, checked to have a definition, or a stored package or a
/// package file, read and verified and, when it needs approval, approved. Nothing is fetched.
///
/// # Errors
///
/// The errors of resolving the reference; `agent_not_found` with `pandra pull` as the step for a
/// remote reference not in the store; `preflight_failed` with `package_not_approved` or
/// `package_changed` for a package without its approval, with `pandra agent trust` as the step.
pub(crate) async fn target(
    cx: &Context,
    written: &str,
    request: &SyncRequest,
) -> Result<Target, OpError> {
    // A backend this machine or binary cannot run fails before anything is read, fetched, or
    // approved: the flag's before the reference is resolved, then the configuration's.
    let config = load_lenient(cx)?;
    let options = crate::RunOptions {
        backend: request.backend,
        ..crate::RunOptions::default()
    };
    // `--no-install-project` on the VM is a usage error, which comes before what the machine
    // can run, as the arguments alone decide it.
    let refuse = |identity: Option<&str>| {
        let backend = match (request.backend, identity) {
            (Some(flag), _) => Some(flag),
            (None, Some(identity)) => {
                Some(resolve_backend(config.configuration(), identity, None).value)
            }
            (None, None) => None,
        };
        if request.no_install_project && backend == Some(Backend::Vm) {
            return Err(sources_only_on_the_vm());
        }
        refuse_backend(
            cx,
            (config.configuration(), identity),
            &options,
            &Untrusted(written).to_string(),
            || Some(on_the_host(cx, request)),
        )
    };
    refuse(None)?;
    let step = |reference: &str| {
        let named = SyncRequest {
            reference: Some(reference.to_owned()),
            ..request.clone()
        };
        sync_command(cx, &named, None)
    };
    let resolved = resolve_agent(cx, written)
        .await
        .map_err(|error| with_reference_steps(error, step))?;
    if request.backend.is_none()
        && let Some(identity) = resolved_identity(cx, &resolved)?
    {
        refuse(Some(&identity.to_string()))?;
    }
    match resolved {
        ResolvedAgent::Project { dir } => {
            // A project without a definition fails before anything else.
            open_project(cx, &dir)?;
            return Ok(Target::Project(dir));
        }
        // An agent enters the store only through `pull` or `run`, which show what it contains.
        ResolvedAgent::Remote { input, .. } => return Err(not_held(cx, &input, &step)),
        ResolvedAgent::Stored(_) | ResolvedAgent::PackageFile { .. } => {}
    }
    let agent = load_agent(
        cx,
        LockfileMode::Frozen,
        resolved,
        written,
        PreflightMode::DryRun,
        Install::No,
        &mut cx.read_budget(),
    )
    .await?;
    // A dry run's approval asks nothing and approves nothing.
    let identity = agent.config_identity().to_string();
    let backend = configured_backend(cx, &identity, request.backend);
    let policy = configured_policy(cx, &identity);
    let (blocker, _, _) = settle_approval(
        cx,
        &agent,
        None,
        (written, backend, policy),
        PreflightMode::DryRun,
    )
    .await?;
    if let Some(blocker) = blocker {
        let pinned = agent.pinned_reference(written);
        let issue = approval_issue(&agent.name(written), &pinned, &blocker);
        let message = issue.message.clone();
        let steps = approval_remediation(&pinned, invocation(cx), blocker.scope);
        return Err(steps.into_iter().fold(
            OpError::new(ErrorCode::PreflightFailed, message).with_issue(issue),
            OpError::with_remediation,
        ));
    }
    Ok(Target::Loaded(Box::new(agent)))
}

/// The refusal of a remote reference `sync` cannot prepare: the identity's installed reference
/// or pins when the store holds it, else the steps that pull and approve it, since `sync` neither
/// fetches nor installs.
fn not_held(cx: &Context, input: &str, step: &dyn Fn(&str) -> CommandLine) -> OpError {
    if let Some(error) = installed_instead(cx, input) {
        return with_reference_steps(error, step);
    }
    OpError::new(
        ErrorCode::AgentNotFound,
        format!(
            "{} is not in the store, and sync fetches no agent",
            Untrusted(input)
        ),
    )
    .with_remediation(Remediation {
        command: CommandLine::new(["pandra", "pull", input]),
        needs_user: false,
        description: "fetch it into the store".to_owned(),
    })
    .with_remediation(Remediation {
        command: CommandLine::new(["pandra", "agent", "trust", input]),
        needs_user: true,
        description: "approve it once you have looked at it".to_owned(),
    })
}

/// What a reference names, before the project is built.
pub(crate) enum Target {
    /// A project directory, built once the harness is chosen.
    Project(std::path::PathBuf),
    /// A stored package or a package file, read and verified.
    Loaded(Box<Agent>),
}

impl Target {
    /// The configuration identity of the agent: a project directory's
    /// [local identity](Context::local_identity), else as the loaded agent has it.
    fn config_identity(&self, cx: &Context) -> Result<Identity, OpError> {
        match self {
            Target::Project(dir) => cx.local_identity(dir),
            Target::Loaded(agent) => Ok(agent.config_identity().clone()),
        }
    }
}

/// The run `sync` plans: `run REF` with the package's prompt, and the request's backend and guild
/// member's preloads.
fn run_request(reference: &str, harness: Option<HarnessKind>, request: &SyncRequest) -> RunRequest {
    RunRequest {
        reference: reference.to_owned(),
        prompt: PromptChoice::Package,
        prompt_append: Vec::new(),
        workspace: WorkspaceChoice::Generated,
        name: None,
        remove: RemoveOnExit::Keep,
        target: None,
        harness,
        provider: None,
        output_schema: None,
        lockfile: LockfileMode::Frozen,
        interaction: InteractionMode::Headless,
        options: crate::RunOptions {
            member_preload: request.member_preload.clone(),
            backend: request.backend,
            ..crate::RunOptions::default()
        },
    }
}

/// The codes of the plan's problems `sync` answers itself rather than warns about: the harness
/// and the VM's parts that are missing, which it installs or lists, and the missing prompt, which
/// a container's run passes with `--prompt`.
fn handled_here(code: IssueCode) -> bool {
    matches!(
        code,
        IssueCode::HarnessNotFound
            | IssueCode::HarnessVersionNotInstalled
            | IssueCode::PromptMissing
            | IssueCode::VmAssetMissing
    )
}

/// The step that prepares for a run on the host instead: the same `sync` with `--backend host`.
fn on_the_host(cx: &Context, request: &SyncRequest) -> Remediation {
    let on_host = SyncRequest {
        backend: Some(Backend::Host),
        ..request.clone()
    };
    Remediation {
        command: sync_command(cx, &on_host, None),
        needs_user: host_step().needs_user,
        description: "prepare for runs on the host".to_owned(),
    }
}

/// Prepares what a run of `plan` needs on the VM backend: the host's
/// harness when only its version names the Linux build, then the VM's parts, into `report`, with
/// what cannot be had in `missing`.
///
/// # Errors
///
/// `interrupted` while the host's harness prints
/// its version; the errors of installing and of downloading and verifying a part.
async fn sync_vm(
    cx: &Context,
    (plan, run_id): (&DryPlan, &RunId),
    config: Option<&Configuration>,
    report: &mut SyncDocument,
    missing: &mut Problems,
) -> Result<(), OpError> {
    let vm = plan.backend.vm().expect("a plan on the VM backend");
    let kind = vm.assets.harness;
    let adapter = adapter_for(kind).expect("every harness kind has an adapter");
    let mut assets = vm.assets.clone();
    if assets.harness_version.is_none() {
        // The version of the host's harness names the Linux build.
        harness_step(cx, kind, config, report, missing).await?;
        if report.harness.is_some() {
            let config_file = config.and(cx.config_path()).map(ConfigPath::path);
            let env = harness_env(cx, adapter, &plan.settings, run_id, config_file);
            let selection = configured_selection(cx, adapter, config).ok();
            let (planned, version) =
                plan_vm_harness(cx, adapter, selection, None, PreflightMode::Run, &env).await?;
            if let Some((issue, steps)) = planned.problem {
                missing.add(issue, steps);
            }
            assets.harness_version = version.map(|(version, _)| version);
        }
    }
    let image = vm.image.as_ref().map(|image| image.value.clone());
    report.vm = prepare_vm(cx, &assets, image, missing).await?;
    Ok(())
}

/// Prepares the VM's parts of `assets`, whose image is written `image`, and adds what is missing to
/// `missing`; what a run starts from when every part is ready.
///
/// # Errors
///
/// The errors of downloading and verifying a part.
async fn prepare_vm(
    cx: &Context,
    assets: &VmAssets,
    image: Option<String>,
    missing: &mut Problems,
) -> Result<Option<SyncVm>, OpError> {
    let (ready, blocking) = prepare_vm_assets(cx, assets).await?;
    for (issue, steps) in blocking {
        missing.add(issue, steps);
    }
    Ok(ready.then(|| SyncVm {
        image,
        kernel: assets.pinned_kernel(),
        harness: Some(assets.harness_document()),
    }))
}

/// The harness to prepare for, as `run` selects it: `--harness`, else a target, else the
/// candidates, asking on a terminal.
async fn choose(
    cx: &Context,
    config: Option<&Configuration>,
    identity: &str,
    request: &SyncRequest,
) -> Result<Choice, OpError> {
    if let Some(kind) = request.harness {
        return Ok(Choice {
            kind: Some(kind),
            harness: Some(kind),
            none_installed: false,
        });
    }
    let defaults = harness_defaults(cx.env_vars(), cx.dirs().home(), config);
    let rules = harness_rules();
    let inputs = RunInputs {
        identity,
        target: None,
        harness: None,
        provider: None,
        model: None,
        effort: None,
        permission: None,
        no_hooks: false,
        harness_args: &[],
        resume: None,
        implicit_harness: None,
        adapters: &rules,
        defaults: &defaults,
        instruction_sources: None,
        skill_sources: None,
        profile: None,
        member_preload: None,
        backend: request.backend,
        recorded_backend: None,
    };
    // The run's own choice, asking on a terminal as `run` does.
    let implicit = implicit_run_harness(cx, config, &inputs, Ask::Choose, || Remediation {
        command: sync_command(cx, request, Some(HARNESS_PLACEHOLDER)),
        needs_user: false,
        description: "prepare for the harness you choose".to_owned(),
    })
    .await?;
    match implicit {
        // The configuration selects it, and the planning resolves it again as a run does.
        None => Ok(Choice {
            kind: run_settings(cx, config, &inputs, &mut Problems::default(), None)?.harness(),
            harness: None,
            none_installed: false,
        }),
        Some(found) if !found.missing => Ok(Choice {
            kind: Some(found.kind),
            harness: Some(found.kind),
            none_installed: false,
        }),
        Some(_) if missing_reason(cx, downloads_of(config)).is_some() => Ok(Choice {
            kind: None,
            harness: None,
            none_installed: true,
        }),
        Some(_) => Err(
            none_installed(&installable()).with_remediation(Remediation {
                command: sync_command(cx, request, Some(HARNESS_PLACEHOLDER)),
                needs_user: false,
                description: "install the harness you choose and prepare for it".to_owned(),
            }),
        ),
    }
}

/// `error` of downloading the version a pin names, with the steps that leave the pin, since
/// installing it again would fail the same way; cancellation as it is.
fn pinned_download_failed(cx: &Context, kind: HarnessKind, error: OpError) -> OpError {
    if error.code() != ErrorCode::HarnessDownloadFailed {
        return error;
    }
    unpin_steps(cx, kind)
        .into_iter()
        .fold(error, OpError::with_remediation)
}

/// The `sync` of `request`, on `harness` when it is given.
fn sync_command(cx: &Context, request: &SyncRequest, harness: Option<&str>) -> CommandLine {
    let mut args = pandra_words(cx);
    args.push("sync".to_owned());
    args.extend(request.reference.clone());
    let asked = request.harness.map(HarnessKind::as_str);
    if let Some(harness) = harness.or(asked) {
        args.extend(["--harness".to_owned(), harness.to_owned()]);
    }
    if request.lockfile == LockfileMode::Update {
        args.push("--lock-update".to_owned());
    }
    if request.no_install_project {
        args.push("--no-install-project".to_owned());
    }
    if let Some(backend) = request.backend {
        args.extend(["--backend".to_owned(), backend.to_string()]);
    }
    CommandLine::new(args)
}

/// [`ensure_harness`] for `kind` into `report`: a harness a run could not use, missing or not,
/// goes to `missing`, so a sync never passes without one, and leaves the warnings that repeat it.
async fn harness_step(
    cx: &Context,
    kind: HarnessKind,
    config: Option<&Configuration>,
    report: &mut SyncDocument,
    missing: &mut Problems,
) -> Result<(), OpError> {
    let adapter = adapter_for(kind).expect("every harness kind has an adapter");
    match ensure_harness(cx, adapter, config).await? {
        Ok(harness) => report.harness = Some(harness),
        Err((issue, steps)) => {
            report.warnings.retain(|warning| *warning != issue);
            missing.add(issue, steps);
        }
    }
    Ok(())
}

/// The installation of `adapter`'s harness a run selects, installed when it is missing: a pinned
/// version, or the newest stable release; else what stops it, with the steps that fix it.
async fn ensure_harness(
    cx: &Context,
    adapter: &'static dyn Adapter,
    config: Option<&Configuration>,
) -> Result<Result<SyncHarness, (Issue, Vec<Remediation>)>, OpError> {
    let kind = adapter.kind();
    let selection = match configured_selection(cx, adapter, config) {
        Ok(selection) => selection,
        Err(issue) => return Ok(Err((issue, Vec::new()))),
    };
    let downloads = downloads_of(config);
    let (version, installed) = match local_outcome(cx, adapter, selection, downloads) {
        Local::Ready(selected) => return Ok(Ok(found(kind, &selected))),
        Local::DownloadsAtStart(version) => {
            let installed = install_version(cx, kind, &version, None)
                .await
                .map_err(|error| pinned_download_failed(cx, kind, error))?;
            (version, installed)
        }
        Local::Problem(issue, _)
            if issue.code == IssueCode::HarnessNotFound
                && missing_reason(cx, downloads).is_none() =>
        {
            let newest = newest_stable(cx, kind, None).await?;
            if let Err(problem) =
                managed_version_check(cx, adapter, newest.0.as_ref(), Chosen::AsNewest)
            {
                return Ok(Err(problem));
            }
            let installed = install_newest(cx, kind, &newest, None).await?;
            (newest.0, installed)
        }
        Local::Problem(issue, steps) => return Ok(Err((issue, steps))),
    };
    Ok(Ok(SyncHarness {
        harness: kind,
        version: Some(version.as_str().to_owned()),
        source: InstallationSource::Managed,
        path: installed.installation.entry.to_string_lossy().into_owned(),
        installed: !installed.existed,
    }))
}

/// The tool that reads the configuration's first secret store that needs it, ready for a later
/// run: nothing is read, and no store is called. A tool that cannot be had offline is `missing`.
async fn ensure_tools(
    cx: &Context,
    config: Option<&Configuration>,
    missing: &mut Problems,
) -> Result<Vec<SyncTool>, OpError> {
    let Some(config) = config else {
        return Ok(Vec::new());
    };
    let parts = secrets_parts(cx, Some(config));
    for kind in config.store_kinds() {
        match ensure_fnox(&parts, kind).await {
            Ok(None) => {}
            Ok(Some(tool)) => {
                let (version, installed) = match tool {
                    FnoxTool::Configured(_) => (None, false),
                    FnoxTool::Present(_) => (Some(FNOX_VERSION.to_owned()), false),
                    FnoxTool::Downloaded(_) => (Some(FNOX_VERSION.to_owned()), true),
                };
                return Ok(vec![SyncTool {
                    name: SECRET_STORE_HELPER.to_owned(),
                    version,
                    installed,
                }]);
            }
            Err(SecretError::Offline { what, .. }) => {
                missing.add(
                    issue(
                        IssueCode::OfflineUnavailable,
                        format!(
                            "{} is not downloaded, and network access is off",
                            Untrusted(&what)
                        ),
                        json!({ "what": what }),
                    ),
                    // The sync run again with network access downloads it.
                    [],
                );
                return Ok(Vec::new());
            }
            Err(error) => {
                let message = match &error {
                    SecretError::StoreUnavailable {
                        kind,
                        state: StoreState::Unavailable { reason },
                    } => format!(
                        "{} cannot be used: {}",
                        store_word(*kind),
                        Untrusted(reason)
                    ),
                    error => error.to_string(),
                };
                return Err(OpError::new(secret_error_code(&error), message));
            }
        }
    }
    Ok(Vec::new())
}

/// `sync_incomplete`, listing each item in `missing` with the steps that fix it.
pub(crate) fn incomplete(missing: Problems) -> OpError {
    let count = missing.found().len();
    let noun = if count == 1 { "item is" } else { "items are" };
    let (issues, steps): (Vec<Issue>, Vec<Vec<Remediation>>) =
        missing.into_found().into_iter().unzip();
    // Parts of a VM fetched by one `sync` share its step, which is listed once.
    let mut listed: Vec<Remediation> = Vec::new();
    for step in steps.into_iter().flatten() {
        if !listed.contains(&step) {
            listed.push(step);
        }
    }
    listed.into_iter().fold(
        OpError::new(
            ErrorCode::SyncIncomplete,
            format!("{count} {noun} missing; sync prepared what it could"),
        )
        .with_issues(issues),
        OpError::with_remediation,
    )
}

/// The harness row of an installation that is there.
fn found(kind: HarnessKind, selected: &Selected) -> SyncHarness {
    let (source, path, version) = match selected {
        Selected::Managed { installation, .. } => (
            InstallationSource::Managed,
            &installation.entry,
            Some(installation.version.as_str().to_owned()),
        ),
        Selected::PinnedPath { path } => (InstallationSource::PinnedPath, path, None),
        Selected::SearchPath { path } => (InstallationSource::SearchPath, path, None),
    };
    SyncHarness {
        harness: kind,
        version,
        source,
        path: path.to_string_lossy().into_owned(),
        installed: false,
    }
}

/// Prepares the agent environment of `plan` as a top-level run of it computes it, Pandra's skill
/// included unless the package has its own, and with what the sources add.
fn prepare(
    cx: &Context,
    plan: &DryPlan,
    adapter: &dyn Adapter,
) -> Result<SyncEnvironment, OpError> {
    let skill = wants_pandra_skill(&plan.package.manifest().skills);
    let prepared = prepare_environment(
        cx,
        &plan.package,
        plan.digest,
        adapter,
        &plan.settings,
        skill,
        &plan.added,
    )?;
    Ok(SyncEnvironment {
        environment_id: prepared.generation.environment.to_string(),
    })
}

/// The project's lockfile and what the build did to it, given its bytes `before`; `None` when
/// the project has none.
fn lockfile_of(dir: &Path, before: Option<&[u8]>) -> Option<SyncLockfile> {
    let path = dir.join(LOCKFILE);
    let after = fs::read(&path).ok()?;
    let action = match before {
        None => LockfileAction::Created,
        Some(before) if before == after.as_slice() => LockfileAction::Used,
        Some(_) => LockfileAction::Updated,
    };
    Some(SyncLockfile {
        path: path.to_string_lossy().into_owned(),
        action,
    })
}

/// The digest of the base the lockfile at `dir` pins, when the package store holds it.
///
/// # Errors
///
/// The errors of reading the store.
fn held_base(cx: &Context, dir: &Path) -> Result<Option<Digest>, OpError> {
    let Some(digest) = open_project(cx, dir)
        .ok()
        .and_then(|project| project.lockfile()?.base.as_ref().map(|base| base.digest))
    else {
        return Ok(None);
    };
    Ok(cx.store()?.package(&digest)?.map(|_| digest))
}

/// How many of `project`'s locked sources were kept before the sync, and how many were fetched:
/// a skill, instructions, or prompt in the source store (`held`), by a declared
/// download's SHA-256 or else its pinned digest; a plugin by its declared download's SHA-256 too,
/// or else when the store held every skill its entry locks; and a base in the package store
/// (`held_base`).
fn count_sources(project: &Project, held: &[Digest], held_base: Option<&Digest>) -> SyncSources {
    let held: BTreeSet<&Digest> = held.iter().collect();
    let mut counts = SyncSources::default();
    let mut count = |kept: bool| {
        if kept {
            counts.cached += 1;
        } else {
            counts.fetched += 1;
        }
    };
    if let Some(lockfile) = project.lockfile() {
        for plugin in &lockfile.plugins {
            count(match &plugin.source {
                Source::Https {
                    sha256: Some(hex), ..
                } => parse_sha256_hex(hex)
                    .is_ok_and(|sha256| held.contains(&Digest::from_bytes(sha256))),
                _ => plugin
                    .skills
                    .iter()
                    .all(|skill| held.contains(&skill.digest)),
            });
        }
        if let Some(base) = &lockfile.base {
            count(held_base == Some(&base.digest));
        }
    }
    for (_, source, pin) in pinned_components(project.definition(), project.lockfile()) {
        let Some(pin) = pin else { continue };
        let kept = match source {
            Source::Https {
                sha256: Some(hex), ..
            } => parse_sha256_hex(hex).ok().map(Digest::from_bytes),
            _ => Some(pin.digest),
        };
        count(kept.is_some_and(|digest| held.contains(&digest)));
    }
    counts
}
