//! The dry run: how a run or a resume would start, resolved exactly as the run resolves it, with
//! every problem the checks found, and nothing started, read from a secret store, or asked; what
//! it fetches is kept as a run's fetch keeps it, and nothing else is written.

use pandra_config::{
    Configuration, ConfiguredVar, Resolved, RunSettings, SetBy, TokenSettings, ValueSpec,
};
use pandra_fs::EnvVars;
use pandra_package::{EnvVarName, Package};
use pandra_protocol::{
    Backend, BackendPlanDocument, CommandLine, CredentialDelivery, DefaultOrigin, DroppedTarget,
    DryRunDocument, ErrorCode, HarnessKind, InputSourceKind, InteractionMode, IssueCode, Planned,
    PlannedAgentDocument, PlannedCredential, PlannedHarness, PlannedLogin, PlannedProblem,
    PlannedToken, PlannedVar, PlannedWorkspaceDocument, PolicyPlanDocument, PromptSource, QuestId,
    Reference, RunId, RunPlanDocument, SCHEMA_VERSION, SecretName, SecretRef, SessionId,
    SessionState, SessionWorkspaceKind, ValueOrigin, ValueOriginKind, VmPlanDocument,
};
use pandra_secrets::{StoreKind, override_var};
use pandra_state::{WorkspaceKind, home_dir};
use serde_json::json;

use super::env;
use super::hooks::planned_hooks;
use super::installation::ChosenBy;
use super::mcp::planned_document;
use super::mode::widening_home_entry;
use super::plan::{DryPlan, PlannedBackend, PreflightMode, Preflighted};
use super::preflight::{preflight_in, preflight_resume_in};
use super::prompt::prompt_source;
use super::secrets::shown_url;
use super::{PlannedWorkspace, Repeated};
use super::{PromptChoice, ResumeRequest, RunRequest, WorkspaceChoice};
use crate::harness::{RESERVED_ENV, adapter_for};
use crate::problems::issue;
use crate::run::vm::login::login_destinations;
use crate::run::vm::network::network_section;
use crate::run::vm::network::refuse_conflicting_publish;
use crate::session::{no_conversation, select_session, unavailable_error};
use crate::{Context, LockfileMode, OpError, Remediation};

/// What only a start can check.
const CHECKED_AT_START: &[&str] = &["model and effort support", "secret values"];

/// The exit code of a run that would not start, as its preflight's error has it.
const WOULD_NOT_START: u8 = 1;

/// Plans the run `request` asks for and starts nothing.
///
/// # Errors
///
/// The errors that come before a plan: a reference that names nothing, a remote reference not
/// in the store (fixed by `pandra pull`), a project that cannot be built, and a flag that
/// conflicts with `--target`. Every other problem is in the document.
pub async fn dry_run(cx: &Context, request: RunRequest) -> Result<DryRunDocument, OpError> {
    let cx = cx.for_planning();
    // The lockfile is read as it is: a dry run writes no lockfile, `--lock-update` included.
    let request = RunRequest {
        lockfile: LockfileMode::Frozen,
        ..request
    };
    // Nothing is recorded under these; the session's names a worktree's branch in the plan.
    let (run_id, session) = placeholder_ids()?;
    let planned = Box::pin(preflight_in(
        &cx,
        &request,
        &run_id,
        &session,
        PreflightMode::DryRun,
    ))
    .await;
    let Preflighted::Dry(plan) = planned.map_err(|error| pull_first(error, &request.reference))?
    else {
        unreachable!("a dry run makes a dry plan");
    };
    let prompt = if request.interaction == InteractionMode::Acp {
        // An ACP endpoint's client sends every prompt.
        PromptSource::None
    } else {
        prompt_source(&request.prompt, &plan.package)
    };
    let requested = match &request.workspace {
        WorkspaceChoice::Generated => (SessionWorkspaceKind::Generated, None),
        WorkspaceChoice::Directory(dir) => (
            SessionWorkspaceKind::External,
            Some(cx.current_dir().join(dir).to_string_lossy().into_owned()),
        ),
        // The worktree's directory is named by the session the run would create.
        WorkspaceChoice::Worktree => (SessionWorkspaceKind::Worktree, None),
        WorkspaceChoice::Quest(id) => quest_document(&cx, id)?,
    };
    let appended = if request.interaction == InteractionMode::Acp {
        0
    } else {
        u32::try_from(request.prompt_append.len()).unwrap_or(u32::MAX)
    };
    Ok(document(
        &cx,
        &request.reference,
        *plan,
        (prompt, appended),
        requested,
    ))
}

/// Plans the resume `request` asks for and starts nothing; the session is not taken.
///
/// # Errors
///
/// The errors of selecting the session, and those that come before a plan: the session's
/// package or workspace gone, and its recorded target gone or on another harness.
pub async fn dry_run_resume(
    cx: &Context,
    request: ResumeRequest,
) -> Result<DryRunDocument, OpError> {
    let cx = cx.for_planning();
    refuse_conflicting_publish(&request.options.vm.publish)?;
    let (run_id, _) = placeholder_ids()?;
    // Listing the sessions creates their directory; with none there is no session to plan.
    if !cx.dirs().data_dir().join("sessions").is_dir() {
        return Err(OpError::new(
            ErrorCode::SessionNotFound,
            "there are no sessions yet",
        ));
    }
    let record = select_session(
        &cx,
        &request.session,
        Repeated {
            mode: PreflightMode::DryRun,
            permission: request.options.permission,
        },
    )?;
    // What the resume checks before its preflight, read without taking the session's lock.
    let refusal = match record.state {
        SessionState::Idle => None,
        SessionState::Creating | SessionState::Active => {
            Some((ErrorCode::SessionBusy, "is in use by another run"))
        }
        SessionState::Removing => Some((ErrorCode::SessionRemoving, "is being removed")),
        // The same error as the resume's.
        SessionState::Unavailable => {
            return Err(unavailable_error(
                &cx,
                &record,
                &format!("session {}", record.id),
            ));
        }
    };
    if let Some((code, why)) = refusal {
        return Err(OpError::new(code, format!("session {} {why}", record.id)));
    }
    if record.conversation.is_none() {
        return Err(no_conversation(&cx, &record));
    }
    let prompt: PromptChoice = request.prompt.clone().into();
    let Preflighted::Dry(mut plan) = Box::pin(preflight_resume_in(
        &cx,
        request,
        &record,
        &run_id,
        PreflightMode::DryRun,
    ))
    .await?
    else {
        unreachable!("a dry run makes a dry plan");
    };
    // The refusal the resume makes once it has prepared the session's home.
    if let Some(harness) = &plan.harness {
        let home = home_dir(cx.dirs().data_dir(), record.home_id());
        let permission = plan.settings.permission.value;
        if let Some(message) = widening_home_entry(harness.adapter, permission, &home)? {
            let details = json!({ "permission_mode": permission });
            let issue = issue(IssueCode::PermissionModeUnavailable, message, details);
            plan.problems.push((issue, Vec::new()));
        }
    }
    let prompt = prompt_source(&prompt, &plan.package);
    let reference = record.id.to_string();
    let requested = (SessionWorkspaceKind::Generated, None);
    // A resume takes no `--prompt-append`.
    let mut document = document(&cx, &reference, *plan, (prompt, 0), requested);
    // A resume works in the session's workspace, generated ones included.
    document.plan.workspace.path = Some(record.workspace.path.clone());
    Ok(document)
}

/// A remote reference that is not in the store fails before any plan, since pulling it is the
/// user's step, which shows what it holds and leads to approving it; the step pulls it first.
fn pull_first(error: OpError, reference: &str) -> OpError {
    let remote = matches!(
        Reference::parse(reference),
        Ok(Reference::Oci(_) | Reference::Git(_))
    );
    if !remote || error.code() != ErrorCode::AgentNotFound {
        return error;
    }
    error.with_remediation(Remediation {
        command: CommandLine::new(["pandra", "pull", reference]),
        needs_user: false,
        description: "fetch it into the store, then plan the run again".to_owned(),
    })
}

pub(crate) fn placeholder_ids() -> Result<(RunId, SessionId), OpError> {
    Ok((
        RunId::from_random_bytes(pandra_fs::random_bytes()?),
        SessionId::from_random_bytes(pandra_fs::random_bytes()?),
    ))
}

/// What only a start can check for `plan`, whose workspace is of the `requested` kind.
fn checked_at_start(plan: &DryPlan, requested: SessionWorkspaceKind) -> Vec<String> {
    let mut checked_at_start: Vec<String> = CHECKED_AT_START
        .iter()
        .map(|&item| item.to_owned())
        .collect();
    checked_at_start.extend(plan.at_start.clone());
    checked_at_start.extend(plan.vm_at_start.iter().cloned());
    checked_at_start.extend(plan.mcp.allowed_at_start.iter().cloned());
    // A program the dry run does not start has not said its version, which decides what it
    // supports; a managed harness's version is known.
    if plan
        .installation
        .as_ref()
        .is_some_and(|installation| installation.version.is_none())
    {
        checked_at_start.push("harness version support".to_owned());
    }
    // A dry run starts no MCP server and connects to none.
    if !plan.mcp.servers.is_empty() {
        checked_at_start.push("MCP server connections".to_owned());
    }
    // Planning a worktree runs Git, which a dry run does not start, unless no repository
    // contains the directory, which is a problem of the plan.
    let no_repository = plan
        .problems
        .iter()
        .any(|(issue, _)| issue.code == IssueCode::WorktreeUnavailable);
    if requested == SessionWorkspaceKind::Worktree && !no_repository {
        checked_at_start.push("the worktree's repository and branch".to_owned());
    }
    checked_at_start
}

/// The document of `plan`. `prompt` is where the prompt comes from and how many `--prompt-append`
/// parts follow it; `requested` is the workspace the request asked for, shown when the checks
/// found a problem with it.
fn document(
    cx: &Context,
    reference: &str,
    plan: DryPlan,
    (prompt, prompt_append): (PromptSource, u32),
    requested: (SessionWorkspaceKind, Option<String>),
) -> DryRunDocument {
    let settings = &plan.settings;
    let config = plan.config.as_ref();
    let hooks = planned_hooks(settings, &plan.package.manifest().hooks);
    let environment = environment(cx, &plan, config);
    let kind = settings.harness().expect("the preflight chose a harness");
    let (version, path, harness_origin) = harness_row(plan.chosen_by.as_ref(), settings);
    let checked_at_start = checked_at_start(&plan, requested.0);
    // An ACP endpoint's sessions work in the directory each `session/new` names.
    let workspace = if plan.interaction == InteractionMode::Acp {
        PlannedWorkspaceDocument {
            kind: SessionWorkspaceKind::External,
            path: None,
        }
    } else {
        workspace_document(plan.workspace.as_ref(), requested)
    };
    let problems: Vec<PlannedProblem> = plan
        .problems
        .into_iter()
        .map(|(issue, steps)| PlannedProblem {
            issue,
            remediation: steps.iter().map(Remediation::step).collect(),
        })
        .collect();
    let exit_code = if problems.is_empty() {
        0
    } else {
        WOULD_NOT_START
    };
    let backend = backend_document(&plan.backend, (settings, config, &plan.identity));
    let mut document = DryRunDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        plan: RunPlanDocument {
            agent: PlannedAgentDocument {
                reference: reference.to_owned(),
                agent: plan.identity,
                package_digest: Some(plan.digest),
                approval: plan.approval.clone(),
            },
            harness: PlannedHarness {
                kind,
                version,
                path,
                origin: harness_origin,
                secret_proxy: settings.secret_proxy.value,
                installation: plan.installation.clone(),
            },
            target: settings.target.as_ref().map(planned),
            dropped_target: settings
                .dropped_target
                .as_ref()
                .map(|dropped| DroppedTarget {
                    name: dropped.name.clone(),
                    by: origin(&dropped.by),
                    origin: located(ValueOriginKind::File, None, &dropped.at),
                }),
            provider: settings
                .provider
                .as_ref()
                .map(|value| planned_default(value, config)),
            model: settings
                .model
                .as_ref()
                .map(|value| planned_default(value, config)),
            effort: settings.effort.as_ref().map(planned),
            permission_mode: planned(&settings.permission),
            hooks,
            instructions_mode: plan
                .instructions
                .map(|_| planned(&settings.instructions_mode)),
            mode: plan.interaction,
            workspace,
            prompt,
            prompt_append,
            environment,
            credentials: credentials(settings, config, kind),
            harness_args: settings
                .harness_args
                .iter()
                .map(|arg| Planned {
                    value: arg.value.to_string_lossy().into_owned(),
                    origin: origin(&arg.origin),
                })
                .collect(),
            mcp_servers: plan.mcp.servers.iter().map(planned_document).collect(),
            added: plan.added.planned(),
            backend,
            policy: policy_note(&plan.backend, settings),
            network: plan.backend.vm().map(|vm| network_section(&vm.network)),
        },
        problems,
        checked_at_start,
        exit_code,
        warnings: plan.added.warnings.clone(),
    };
    show_overrides(cx.env_vars(), &mut document.plan);
    document
}

/// That the host does not enforce the policy the configuration sets for the agent, on a host
/// run with one.
fn policy_note(backend: &PlannedBackend, settings: &RunSettings) -> Option<PolicyPlanDocument> {
    (backend.kind() == Backend::Host && settings.policy.is_configured())
        .then_some(PolicyPlanDocument { enforced: false })
}

/// The plan's backend as the document shows it.
fn backend_document(
    backend: &PlannedBackend,
    (settings, config, identity): (&RunSettings, Option<&Configuration>, &str),
) -> BackendPlanDocument {
    let Some(vm) = backend.vm() else {
        return BackendPlanDocument::Host;
    };
    let resources = &vm.resources;
    BackendPlanDocument::Vm(Box::new(VmPlanDocument {
        image: vm.image.as_ref().map(planned),
        kernel: vm.assets.pinned_kernel(),
        cpus: Planned {
            value: resources.cpus,
            origin: origin(&resources.cpus_origin),
        },
        memory: Planned {
            value: resources.memory,
            origin: origin(&resources.memory_origin),
        },
        harness: vm.assets.harness_document(),
        login: vm.login.as_ref().map(|login| PlannedLogin {
            hosts: login_destinations(login)
                .iter()
                .map(ToString::to_string)
                .collect(),
        }),
        tokens: settings
            .vm
            .tokens
            .iter()
            .map(|(name, token)| planned_token(name, token, config, identity))
            .collect(),
    }))
}

/// Shows each secret of `plan` that its `PANDRA_SECRET_<NAME>` variable overrides as coming
/// from that variable, which supplies the value instead of the configured store. Only whether
/// the variable is set is read, never its value.
fn show_overrides(env: &EnvVars, plan: &mut RunPlanDocument) {
    let overriding = |name: &str| {
        SecretName::try_new(name)
            .ok()
            .and_then(|name| override_var(&name, env))
    };
    let refs = plan
        .environment
        .iter_mut()
        .filter_map(|var| match var {
            PlannedVar::Secret { secret, .. } => Some(secret),
            PlannedVar::Literal { .. } | PlannedVar::Inherited { .. } => None,
        })
        .chain(
            plan.credentials
                .iter_mut()
                .map(|credential| &mut credential.secret),
        );
    for secret in refs {
        if overriding(&secret.name).is_some() {
            StoreKind::Env.as_str().clone_into(&mut secret.store);
        }
    }
    let sources = plan
        .mcp_servers
        .iter_mut()
        .flat_map(|server| &mut server.inputs)
        .map(|input| &mut input.source)
        .filter(|source| source.kind == InputSourceKind::Secret);
    for source in sources {
        if let Some(var) = source.secret.as_deref().and_then(overriding) {
            source.store = Some(StoreKind::Env.as_str().to_owned());
            source.reference = Some(var);
        }
    }
}

/// The Harness row: what the selection says asked for the installation, else how the harness
/// was chosen.
fn harness_row(
    chosen: Option<&ChosenBy>,
    settings: &RunSettings,
) -> (Option<String>, Option<String>, ValueOrigin) {
    chosen.map_or_else(
        || {
            let set_by = settings.harness_origin();
            (
                None,
                None,
                set_by.map_or_else(|| origin(&SetBy::Default), origin),
            )
        },
        |chosen| {
            (
                chosen.version.clone(),
                chosen.path.clone(),
                origin(&chosen.set_by),
            )
        },
    )
}

/// The kind and path of the workspace of the quest `id`, which the run would work in.
fn quest_document(
    cx: &Context,
    id: &QuestId,
) -> Result<(SessionWorkspaceKind, Option<String>), OpError> {
    let Some(record) = cx.sessions()?.read_quest(id)? else {
        return Ok((SessionWorkspaceKind::Generated, None));
    };
    let kind = match record.workspace.kind {
        WorkspaceKind::Generated => SessionWorkspaceKind::Generated,
        WorkspaceKind::External => SessionWorkspaceKind::External,
        WorkspaceKind::Worktree(_) => SessionWorkspaceKind::Worktree,
    };
    Ok((kind, Some(record.workspace.path)))
}

/// Where the agent would work: the planned workspace, or the requested one after a problem.
fn workspace_document(
    planned: Option<&PlannedWorkspace>,
    requested: (SessionWorkspaceKind, Option<String>),
) -> PlannedWorkspaceDocument {
    let (kind, path) = match planned {
        Some(PlannedWorkspace::Generated) => (SessionWorkspaceKind::Generated, None),
        Some(PlannedWorkspace::External(dir)) => (
            SessionWorkspaceKind::External,
            Some(dir.to_string_lossy().into_owned()),
        ),
        Some(PlannedWorkspace::Worktree { path, .. }) => (
            SessionWorkspaceKind::Worktree,
            Some(path.to_string_lossy().into_owned()),
        ),
        // The quest's workspace, as `requested` read it.
        Some(PlannedWorkspace::Quest(_)) | None => requested,
    };
    PlannedWorkspaceDocument { kind, path }
}

/// A resolved value as the document shows it.
pub(crate) fn planned<T: Clone>(resolved: &Resolved<T>) -> Planned<T> {
    Planned {
        value: resolved.value.clone(),
        origin: origin(&resolved.origin),
    }
}

/// As [`planned`], with the file and line of a harness's default that the configuration sets,
/// which the resolution names by its key alone.
fn planned_default(resolved: &Resolved<String>, config: Option<&Configuration>) -> Planned<String> {
    let mut planned = planned(resolved);
    if let SetBy::HarnessDefault {
        kind,
        key,
        origin: DefaultOrigin::Configuration,
    } = &resolved.origin
        && let Some(at) = config
            .and_then(|config| config.harness_settings(*kind))
            .and_then(|table| table.settings.get(*key))
            .map(|value| &value.at)
    {
        planned.origin.file = Some(at.file.to_string_lossy().into_owned());
        planned.origin.line = Some(at.line);
    }
    planned
}

/// Where a value was set, as the document names it.
pub(crate) fn origin(set_by: &SetBy) -> ValueOrigin {
    match set_by {
        SetBy::Flag(flag) => ValueOrigin {
            kind: ValueOriginKind::Flag,
            key: Some((*flag).to_owned()),
            file: None,
            line: None,
        },
        SetBy::Target { name, at } => located(ValueOriginKind::Target, Some(name.clone()), at),
        SetBy::Agent { identity, at } => {
            located(ValueOriginKind::Agent, Some(identity.clone()), at)
        }
        SetBy::Harness { kind, at } => {
            located(ValueOriginKind::Harness, Some(kind.as_str().to_owned()), at)
        }
        SetBy::Profile { key, at } => located(ValueOriginKind::Profile, Some(key.clone()), at),
        SetBy::Member { key, at } => located(ValueOriginKind::Member, Some(key.clone()), at),
        SetBy::Defaults(at) => located(ValueOriginKind::Defaults, None, at),
        SetBy::File(at) => located(ValueOriginKind::File, None, at),
        SetBy::HarnessDefault { kind, key, origin } => {
            let (key, file) = match origin {
                DefaultOrigin::Configuration => (format!("harnesses.{kind}.settings.{key}"), None),
                DefaultOrigin::HostSettings(path) => {
                    ((*key).to_owned(), Some(path.to_string_lossy().into_owned()))
                }
            };
            ValueOrigin {
                kind: ValueOriginKind::HarnessDefault,
                key: Some(key),
                file,
                line: None,
            }
        }
        SetBy::Session => ValueOrigin {
            kind: ValueOriginKind::Session,
            key: None,
            file: None,
            line: None,
        },
        SetBy::Default => ValueOrigin {
            kind: ValueOriginKind::Default,
            key: None,
            file: None,
            line: None,
        },
    }
}

fn located(
    kind: ValueOriginKind,
    key: Option<String>,
    at: &pandra_config::Location,
) -> ValueOrigin {
    ValueOrigin {
        kind,
        key,
        file: Some(at.file.to_string_lossy().into_owned()),
        line: Some(at.line),
    }
}

/// The token `name` as the dry run shows it, with where it is set: the agent's table of
/// `identity` when that table holds it, else `[vm]`.
pub(crate) fn planned_token(
    name: &str,
    token: &TokenSettings,
    config: Option<&Configuration>,
    identity: &str,
) -> PlannedToken {
    let at = token.secret.at.clone();
    let agent = config
        .and_then(|config| config.agent(identity))
        .is_some_and(|agent| agent.value.vm.tokens.contains_key(name));
    let set_by = if agent {
        SetBy::Agent {
            identity: identity.to_owned(),
            at,
        }
    } else {
        SetBy::File(at)
    };
    PlannedToken {
        name: name.to_owned(),
        secret: secret_ref(&token.secret.value, config),
        hosts: token.hosts.iter().map(|host| host.value.clone()).collect(),
        env: token.env.as_ref().map(|env| env.value.clone()),
        origin: origin(&set_by),
    }
}

/// A secret by name and the store its value comes from.
fn secret_ref(name: &SecretName, config: Option<&Configuration>) -> SecretRef {
    let store = config
        .and_then(|config| config.secret(name))
        .map_or("", |secret| secret.value.source.kind().as_str());
    SecretRef {
        name: name.as_str().to_owned(),
        store: store.to_owned(),
    }
}

/// The variables the harness gets: the configured ones, those the package declares that the shell
/// provides, and those `--env` passes to a VM, by name only, each in place of a configured one of
/// its name.
fn environment(cx: &Context, plan: &DryPlan, config: Option<&Configuration>) -> Vec<PlannedVar> {
    let settings = &plan.settings;
    let flag_names = plan.backend.vm().map_or_default(|vm| vm.env.names());
    let passed = |name: &str| flag_names.contains(&name);
    settings
        .environment
        .iter()
        .filter(|var| !passed(&var.name))
        .map(|var| planned_var(var, config))
        .chain(
            inherited_vars(cx, &plan.package, settings)
                .into_iter()
                .filter(|var| !matches!(var, PlannedVar::Inherited { name, .. } if passed(name))),
        )
        .chain(flag_names.iter().map(|name| PlannedVar::Inherited {
            name: (*name).to_owned(),
            origin: ValueOrigin {
                kind: ValueOriginKind::Flag,
                key: Some("--env".to_owned()),
                file: None,
                line: None,
            },
        }))
        .collect()
}

pub(crate) fn planned_var(var: &ConfiguredVar, config: Option<&Configuration>) -> PlannedVar {
    let origin = origin(&var.value.origin);
    match &var.value.value {
        ValueSpec::Literal(value) => PlannedVar::Literal {
            name: var.name.clone(),
            value: value.clone(),
            origin,
        },
        ValueSpec::Secret { name, .. } => PlannedVar::Secret {
            name: var.name.clone(),
            secret: secret_ref(name, config),
            origin,
        },
    }
}

/// The variables the package declares that the configuration does not set and the shell
/// provides, by name only: the shell's value can be any credential. A reserved name, which the
/// run removes or replaces and the checks report, has no row.
fn inherited_vars(cx: &Context, package: &Package, settings: &RunSettings) -> Vec<PlannedVar> {
    let probe = env::probe_env(cx.env_vars(), settings);
    package
        .manifest()
        .env
        .keys()
        .map(EnvVarName::as_str)
        .filter(|name| {
            RESERVED_ENV.reservation(name).is_none()
                && !settings.environment.iter().any(|var| var.name == *name)
                && probe.get(name).is_some()
        })
        .map(|name| PlannedVar::Inherited {
            name: name.to_owned(),
            origin: ValueOrigin {
                kind: ValueOriginKind::Shell,
                key: None,
                file: None,
                line: None,
            },
        })
        .collect()
}

/// The target's credential: the variable it goes in and how, from the adapter's binding with the
/// environment the harness would see.
fn credentials(
    settings: &RunSettings,
    config: Option<&Configuration>,
    kind: HarnessKind,
) -> Vec<PlannedCredential> {
    let Some(credential) = &settings.credential else {
        return Vec::new();
    };
    let Some(adapter) = adapter_for(kind) else {
        return Vec::new();
    };
    let origin_env = env::credential_origin_env(settings, |_| Some(env::PROBE_VALUE));
    let Some(method) = super::credential::method_of(adapter, &credential.variable) else {
        return Vec::new();
    };
    let origin_url = super::credential::origin_url(method, &origin_env);
    let proxy = settings.secret_proxy.value;
    vec![PlannedCredential {
        variable: method.variable.to_owned(),
        login: method.method,
        provider: method.provider.to_owned(),
        secret: secret_ref(&credential.secret, config),
        delivery: if proxy {
            CredentialDelivery::Proxy
        } else {
            CredentialDelivery::Environment
        },
        // As the launch shows it: the user information of a base URL is a credential.
        origin_url: proxy.then(|| shown_url(&origin_url)).flatten(),
        origin: located(
            ValueOriginKind::Target,
            settings.target.as_ref().map(|t| t.value.clone()),
            &credential.at,
        ),
    }]
}
