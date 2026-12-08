//! Whether an agent can start: the checks of an agent that need only local state, which `agent list`
//! reports as blockers and the run preflight as problems.

use std::collections::BTreeSet;

use pandra_config::{
    ConfigRead, Configuration, MemberPreload, MemberProfile, RunInputs, RunSettings, SetBy,
    ValueSpec, resolve_run,
};
use pandra_fs::EnvVars;
use pandra_package::{Manifest, Untrusted};
use pandra_protocol::{Backend, CommandLine, HarnessKind, Identity, Issue, IssueCode, SecretName};
use pandra_state::{NameOrigin, PackageApproval};
use serde_json::json;

use crate::approval::{
    ApprovalBlocker, approval_issue, approval_remediation, listed_approval, subject_of,
};
use crate::config::load::load_lenient;
use crate::config::load::{configuration_blocker, rules_blocker};
use crate::config::nested::invocation;
use crate::harness::{
    Implicit, RESERVED_ENV, adapter_for, harness_rules, listed_harness, missing_problem,
};
use crate::problems::{Problems, issue};
use crate::remedy::{config_command, pandra_command, pandra_words};
use crate::run::approval::package_approval_of;
use crate::run::grants::grant_problems;
use crate::run::has_added_instructions;
use crate::run::installation::{self, HarnessSources, Local, Selection};
use crate::run::instructions::check_without_instructions;
use crate::run::mcp::{McpPlan, plan_servers};
use crate::run::mode::check_mode;
use crate::run::pinned_vm_version;
use crate::run::probe_env;
use crate::run::vm::plan::{HostVersion, host_version, listed_vm_problems};
use crate::{BuiltProject, Context, Interaction, OpError, Remediation, StoredAgent};

/// Whether an agent can start, and what stops it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readiness {
    /// The harness the agent runs on, or `None` while it is not installed or while several are and
    /// nothing selects one.
    pub harness: Option<String>,
    /// The model a run on that harness would request, or `None` when the harness chooses its
    /// own or no harness is listed.
    pub model: Option<String>,
    /// What would stop the agent from starting.
    pub blockers: Vec<Issue>,
}

impl Readiness {
    /// Whether nothing stops the agent.
    pub fn is_ready(&self) -> bool {
        self.blockers.is_empty()
    }
}

/// Whether a blocker `agent list` reports is a gap in the agent's configuration, one that
/// `config show --agent` reports among its gaps or problems: an MCP server's missing or refused
/// value, method, or allowance, a variable not set, or instructions the settings leave out or
/// cannot read. The package's approval and the harness are not.
pub fn is_configuration_gap(code: IssueCode) -> bool {
    matches!(
        code,
        IssueCode::InputMissing
            | IssueCode::InputInvalid
            | IssueCode::InputNotSecret
            | IssueCode::McpMethodUnknown
            | IssueCode::McpMethodUnsupported
            | IssueCode::McpValueUnsupported
            | IssueCode::McpValueUndeliverable
            | IssueCode::McpServerNotAllowed
            | IssueCode::McpServerChanged
            | IssueCode::RunnerMissing
            | IssueCode::EnvMissing
            | IssueCode::InstructionsMissing
            | IssueCode::ConfigurationInvalid
    )
}

/// Checks what stops `agent` from starting, from local state only: the checks the preflight of
/// a run makes on local state, and the configuration. `origin` is how the agent's name entered
/// the store, which decides whether it needs approval; `None` for an agent that has no name.
/// `member` holds what the guild member the agent runs as adds to its settings, which the run
/// would apply.
pub fn readiness(
    cx: &Context,
    agent: &StoredAgent,
    origin: Option<&NameOrigin>,
    config: &ConfigRead,
    member: MemberLayers<'_>,
) -> Readiness {
    // The manifest was read when the agent was found, so a failure here only means its checks
    // are skipped; the run reads it again.
    let manifest = agent.package.manifest().ok();
    let name = agent.identity.to_string();
    // An approval record that cannot be used blocks the agent with its own issue, as it fails
    // the run's preflight.
    let (approval, unusable) = match listed_approval(cx, agent, origin, manifest.as_ref()) {
        Ok(approval) => (approval, None),
        Err(issue) => (None, Some(issue)),
    };
    let facts = AgentFacts {
        approval,
        manifest: manifest.as_ref(),
        member,
        ..AgentFacts::new(
            cx,
            &name,
            &agent.identity,
            &name,
            &agent.reference,
            CodeCompared::of(
                &agent.identity,
                package_approval_of(subject_of(agent, origin).as_ref()),
            ),
        )
    };
    let mut readiness = listed_readiness(
        cx,
        &facts,
        config.configuration(),
        run_blockers(
            cx,
            config,
            &name,
            if agent.package.has_instructions() {
                Instructions::Packaged
            } else {
                Instructions::None
            },
        ),
    );
    readiness.blockers.splice(0..0, unusable);
    readiness
}

/// The readiness check `agent list` runs on a stored agent, run on a local project's build
/// without building it again: no approval, since a project needs none, and every other blocker
/// by the same rules, `harness_ambiguous`, a harness version that cannot be installed, and an
/// environment value refused included.
///
/// # Errors
///
/// The errors of reading the configuration leniently and of the project's identity.
pub fn built_readiness(cx: &Context, project: &BuiltProject) -> Result<Readiness, OpError> {
    let config = load_lenient(cx)?;
    let identity = cx.local_identity(&project.project_dir)?;
    let name = identity.to_string();
    let facts = AgentFacts {
        manifest: Some(project.package.manifest()),
        // A project's build runs as `pandra run .` runs it.
        ..AgentFacts::new(cx, &name, &identity, &name, &name, CodeCompared::No)
    };
    Ok(listed_readiness(
        cx,
        &facts,
        config.configuration(),
        run_blockers(
            cx,
            &config,
            &name,
            if project.package.has_instructions() {
                Instructions::Packaged
            } else {
                Instructions::None
            },
        ),
    ))
}

/// Whether a package has instructions of its own, which decides whether settings that add none
/// leave a run without any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Instructions {
    Packaged,
    None,
}

/// What stops a run of the agent `name`, whose package has `instructions` or not, from one plan
/// and its checks: the problems of the run's preflight on local state, with the harness's
/// problem where the run reports it, then the servers', the configuration's after an approval.
fn run_blockers<'a>(
    cx: &'a Context,
    config: &'a ConfigRead,
    name: &'a str,
    instructions: Instructions,
) -> impl FnMut(LocalPlan, AgentChecks, Option<Issue>) -> Vec<Issue> + 'a {
    move |plan, mut checks, harness_issue| {
        let LocalPlan {
            settings,
            kind,
            mcp,
            ..
        } = plan;
        if let Some(settings) = &settings {
            let added = has_added_instructions(cx, settings, &mut checks.problems);
            if instructions == Instructions::None && !added {
                check_without_instructions(
                    cx,
                    name,
                    name,
                    &settings.instructions_mode,
                    &mut checks.problems,
                );
            }
            // As the run's preflight, without its pinned step.
            check_mode(kind, settings.permission.value, &mut checks.problems);
        }
        let servers = mcp.map_or_default(|plan| plan.problems);
        let mut configuration: Vec<Issue> = configuration_blocker(config).into_iter().collect();
        configuration.extend(
            config
                .configuration()
                .and_then(|config| rules_blocker(cx, config)),
        );
        // The approval first, as the run reports it, then the configuration, then the rest.
        let harness_at = checks.harness_at;
        let mut blockers = checks.problems.into_issues();
        if let Some(issue) = harness_issue {
            blockers.insert(harness_at.min(blockers.len()), issue);
        }
        blockers.extend(servers.into_iter().map(|(issue, _)| issue));
        let at = usize::from(blockers.first().is_some_and(|issue| {
            matches!(
                issue.code,
                IssueCode::PackageNotApproved | IssueCode::PackageChanged
            )
        }));
        blockers.splice(at..at, configuration);
        blockers
    }
}

/// What a listing reports of the agent `facts` names: the harness a run would use, and what
/// would stop it, which `blockers` lists from a plan, its checks, and the harness's own problem
/// ([`listed_run_harness`]). With several harnesses installed and nothing that selects one, the
/// run refuses to choose, so the list holds what would stop it whichever is chosen: what
/// `blockers` lists on every one of them, `harness_ambiguous` among it, in the first's order.
pub(crate) fn listed_readiness(
    cx: &Context,
    facts: &AgentFacts<'_>,
    config: Option<&Configuration>,
    mut blockers: impl FnMut(LocalPlan, AgentChecks, Option<Issue>) -> Vec<Issue>,
) -> Readiness {
    let listed = listed_harness(cx, config);
    let first = plan_on(cx, facts, config, listed.implicit, listed.ambiguous.clone());
    let others = match first.harness_ambiguous {
        Some(_) => listed.others,
        None => Vec::new(),
    };
    let plans = std::iter::once(first).chain(
        others
            .into_iter()
            .map(|implicit| plan_on(cx, facts, config, implicit, listed.ambiguous.clone())),
    );
    let mut found = plans.map(|plan| {
        let mut checks = plan_checks(cx, &plan, facts, config);
        let selection = checks.harness.take();
        // A run on the VM is listed by its own checks, and runs the Linux build of a known
        // version, the pinned one or the host's managed one, in place of the host's harness.
        let vm = plan
            .settings
            .as_ref()
            .filter(|settings| settings.backend.value == Backend::Vm)
            .map(|settings| {
                let version = pinned_vm_version(plan.kind, settings).or_else(|| {
                    let adapter = adapter_for(plan.kind)?;
                    match host_version(cx, adapter, selection.clone()) {
                        HostVersion::Known(version) => Some(version),
                        HostVersion::Program(_) | HostVersion::None => None,
                    }
                });
                let known = version.is_some();
                let downloads = installation::downloads_of(config);
                let servers = plan.mcp.as_ref().map_or(&[][..], |mcp| &mcp.servers[..]);
                (
                    listed_vm_problems(cx, (settings, downloads), version, servers),
                    known,
                )
            });
        let (mut harness, issue) = listed_run_harness(cx, config, &plan, selection);
        let kind = plan.kind;
        let model = plan
            .settings
            .as_ref()
            .and_then(|settings| settings.model.as_ref())
            .map(|model| model.value.clone());
        // A run that refuses to choose among several harnesses runs none of them.
        let chosen = plan.harness_ambiguous.is_none();
        let mut listed = blockers(plan, checks, issue);
        if let Some((problems, known)) = vm {
            if known && chosen {
                harness = Some(kind.as_str().to_owned());
                listed.retain(|issue| {
                    !matches!(
                        issue.code,
                        IssueCode::HarnessNotFound | IssueCode::HarnessVersionNotInstalled
                    )
                });
            }
            listed.extend(problems);
        }
        // The model goes with the harness it is requested from.
        let model = harness.as_ref().and(model);
        (harness, model, listed)
    });
    let (harness, model, mut common) = found.next().expect("one plan at least");
    for (_, _, listed) in found {
        common.retain(|issue| listed.contains(issue));
    }
    Readiness {
        harness,
        model,
        blockers: common,
    }
}

/// [`agent_checks`] of the agent `facts` names, run with `plan`.
fn plan_checks(
    cx: &Context,
    plan: &LocalPlan,
    facts: &AgentFacts<'_>,
    config: Option<&Configuration>,
) -> AgentChecks {
    let sources = HarnessSources {
        flag: None,
        pin: plan
            .settings
            .as_ref()
            .and_then(|settings| settings.harness_pin.as_ref()),
        config,
    };
    agent_checks(
        cx,
        plan.kind,
        facts,
        &plan.env,
        plan.settings.as_ref(),
        &sources,
    )
}

/// The harness a run with `plan` would start, as listings report it: its name, or `None` with
/// the problem that stops it when that is not among the checks' problems already. `selection`
/// is the installation [`agent_checks`] selected. The run's selection, without a download or a
/// program started: a pinned version a run would download counts as ready. With several
/// harnesses and nothing that chooses, the run stops at its own error before it looks at an
/// installation.
fn listed_run_harness(
    cx: &Context,
    config: Option<&Configuration>,
    plan: &LocalPlan,
    selection: Option<Selection>,
) -> (Option<String>, Option<Issue>) {
    if let Some(issue) = &plan.harness_ambiguous {
        return (None, Some(issue.clone()));
    }
    let selected = match (adapter_for(plan.kind), selection) {
        (Some(adapter), Some(selection)) => {
            let downloads = installation::downloads_of(config);
            match installation::local_outcome(cx, adapter, selection, downloads) {
                Local::Ready(_) | Local::DownloadsAtStart(_) => true,
                Local::Problem(issue, _) => {
                    // The run's own problem when nothing is installed.
                    let issue = if plan.harness_missing {
                        missing_problem(cx).0
                    } else {
                        issue
                    };
                    return (None, Some(issue));
                }
            }
        }
        // Without an adapter the problem is reported; a pin that is not valid was too.
        (adapter, None) => adapter.is_none(),
        (None, Some(_)) => true,
    };
    (selected.then(|| plan.kind.as_str().to_owned()), None)
}

/// What a run of an agent would take from the configuration alone, without flags: its settings,
/// harness, and environment, and its MCP servers planned with their grants, as `agent list` reports
/// them and `config show --agent` shows them.
pub(crate) struct LocalPlan {
    /// The settings; `None` when they do not resolve.
    pub(crate) settings: Option<RunSettings>,
    /// The harness the settings select, or the one listings use.
    pub(crate) kind: HarnessKind,
    /// No harness is installed, and `kind` only stands in for the checks, as in a run.
    pub(crate) harness_missing: bool,
    /// Several harnesses are installed and nothing selects one, which a run that cannot ask
    /// refuses: `harness_ambiguous`, while `kind` is one of them, each of which a listing checks
    /// ([`listed_readiness`]).
    pub(crate) harness_ambiguous: Option<Issue>,
    /// The environment a run would see, as far as local state tells.
    pub(crate) env: EnvVars,
    /// The MCP servers, with a problem for each one not allowed or changed; `None` without
    /// settings, a manifest, or an adapter for the harness.
    pub(crate) mcp: Option<McpPlan>,
}

/// The settings a run of `identity` would have, resolved as a listing resolves them: no flags,
/// `implicit` when nothing selects a harness, and what a guild `member` adds. Without flags, only a dangling reference could
/// fail, which validation already refuses.
fn listed_settings(
    identity: &str,
    config: Option<&Configuration>,
    implicit: HarnessKind,
    member: MemberLayers<'_>,
) -> Option<RunSettings> {
    let rules = harness_rules();
    let inputs = RunInputs {
        identity,
        implicit_harness: Some(implicit),
        adapters: &rules,
        profile: member.profile,
        member_preload: member.preload,
        ..RunInputs::default()
    };
    resolve_run(config, &inputs).ok()
}

/// The names of the logical secrets a run of `identity` reads, as this listing resolves the run:
/// its target's credential and environment as the run merges them, and those of the MCP
/// configurations its settings name.
pub(crate) fn listed_secret_names(
    cx: &Context,
    identity: &str,
    config: &Configuration,
) -> Vec<SecretName> {
    let implicit = listed_harness(cx, Some(config)).implicit.kind;
    let mut names: BTreeSet<SecretName> =
        listed_settings(identity, Some(config), implicit, MemberLayers::default())
            .map_or_default(|settings| settings.secrets_needed.into_iter().collect());
    names.extend(config.mcp_secret_names(identity));
    names.into_iter().collect()
}

/// Plans what a run of the agent `facts` names would take from `config`, from local state only.
pub(crate) fn local_plan(
    cx: &Context,
    facts: &AgentFacts<'_>,
    config: Option<&Configuration>,
) -> LocalPlan {
    // A listing never asks, so it chooses as a run that cannot ask.
    let listed = listed_harness(cx, config);
    plan_on(cx, facts, config, listed.implicit, listed.ambiguous)
}

/// [`local_plan`] with `implicit` taken when nothing selects a harness, and `ambiguous` the
/// problem of the several installed.
fn plan_on(
    cx: &Context,
    facts: &AgentFacts<'_>,
    config: Option<&Configuration>,
    implicit: Implicit,
    ambiguous: Option<Issue>,
) -> LocalPlan {
    let settings = listed_settings(facts.name, config, implicit.kind, facts.member);
    let kind = settings
        .as_ref()
        .and_then(RunSettings::harness)
        .unwrap_or(implicit.kind);
    // Nothing installed, or several, matter only when no target selects the harness.
    let implicit_used = settings
        .as_ref()
        .and_then(RunSettings::harness_origin)
        .is_none_or(|origin| *origin == SetBy::Default);
    let harness_missing = implicit.missing && implicit_used;
    let harness_ambiguous = ambiguous.filter(|_| implicit_used);
    let env = settings.as_ref().map_or_else(
        || cx.env_vars().clone(),
        |settings| probe_env(cx.env_vars(), settings),
    );
    // The servers as the preflight plans them, from local state: missing inputs, runners, and
    // grants.
    let mcp = settings
        .as_ref()
        .zip(facts.manifest)
        .zip(adapter_for(kind))
        .map(|((settings, manifest), adapter)| {
            let mut plan =
                plan_servers(manifest, settings, config, &env, cx.dirs(), adapter, facts);
            grant_problems(cx, &mut plan, facts.identity);
            plan
        });
    LocalPlan {
        settings,
        kind,
        harness_missing,
        harness_ambiguous,
        env,
        mcp,
    }
}

/// What the checks of an agent look at: what `agent list` has from the store, and the preflight
/// from the request and the agent it loaded.
#[derive(Debug)]
pub(crate) struct AgentFacts<'a> {
    /// How the agent is named in the issues.
    pub(crate) name: &'a str,
    /// The agent's configuration identity, which its MCP configurations and allowed servers are
    /// keyed by.
    pub(crate) identity: &'a Identity,
    /// What a step that changes the agent's settings names it by with `--agent`: its identity,
    /// or a local project's own directory, which still names it in a linked worktree.
    pub(crate) config_reference: &'a str,
    /// The reference the steps use, which inspects exactly this agent.
    pub(crate) reference: &'a str,
    /// Why its package needs approval before it runs, when it does.
    pub(crate) approval: Option<ApprovalBlocker>,
    /// Its manifest; `None` when it could not be read.
    pub(crate) manifest: Option<&'a Manifest>,
    /// Whether the user can be asked on a terminal, which decides the steps that need one.
    pub(crate) interaction: Interaction,
    /// Whether the command reads no configuration file (`--no-config` or `PANDRA_NO_CONFIG=1`).
    pub(crate) config_disabled: bool,
    /// The first words of a step that runs a command reading the configuration
    /// ([`crate::remedy::pandra_words`]).
    pub(crate) pandra: Vec<String>,
    /// What the guild member the agent runs as adds to its settings, which its listing applies.
    pub(crate) member: MemberLayers<'a>,
    /// Whether a bundled server's allowance compares its code.
    pub(crate) code: CodeCompared,
}

/// Whether a bundled server's allowance compares the digest of its code: for every agent but a
/// local project directory, whose code its user edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CodeCompared {
    #[default]
    Yes,
    No,
}

impl CodeCompared {
    /// `No` exactly for a project directory's identity with the approval it records, which no
    /// package file or stored package has.
    pub(crate) fn of(identity: &Identity, approval: PackageApproval) -> CodeCompared {
        match (identity, approval) {
            (Identity::LocalPath(_), PackageApproval::NotNeeded) => CodeCompared::No,
            _ => CodeCompared::Yes,
        }
    }
}

/// What a guild member adds to the settings of the agent it runs as.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemberLayers<'a> {
    /// The applied guild profile's values for the member.
    pub profile: Option<&'a MemberProfile>,
    /// The member's `preload-skills`.
    pub preload: Option<&'a MemberPreload>,
}

impl<'a> AgentFacts<'a> {
    /// The facts of the agent `name`, keyed by `identity`, named by `config_reference` in a step
    /// that changes its settings and by `reference` in the other steps, whose bundled servers'
    /// code `code` says whether to compare, with the interaction and the first words of a step
    /// `cx` gives; without an approval, a manifest, or a guild member.
    pub(crate) fn new(
        cx: &Context,
        name: &'a str,
        identity: &'a Identity,
        config_reference: &'a str,
        reference: &'a str,
        code: CodeCompared,
    ) -> Self {
        Self {
            name,
            identity,
            config_reference,
            reference,
            approval: None,
            manifest: None,
            interaction: cx.interaction(),
            config_disabled: cx.config_path().is_none(),
            pandra: pandra_words(cx),
            member: MemberLayers::default(),
            code,
        }
    }
}

/// What [`agent_checks`] found.
#[derive(Debug)]
pub(crate) struct AgentChecks {
    /// The problems, in the order found.
    pub(crate) problems: Problems,
    /// The selected installation, or why there is none; `None` without an adapter or after a
    /// pin that is not valid was reported.
    pub(crate) harness: Option<Selection>,
    /// Where among `problems` the harness's own problem belongs.
    pub(crate) harness_at: usize,
}

/// The checks of an agent that need only local state, in one list: approval, the harness on
/// `PATH`, and the declared environment variables against the environment snapshot; the MCP
/// servers are planned beside them (`plan_servers`), which needs the settings and the
/// configuration. `agent list` reports both as `blockers` and the preflight as problems, so
/// `ready: true` means the preflight finds nothing here; the preflight adds what needs the
/// request (the prompt, the workspace, the permission mode, the nesting, the options) or runs a
/// program (the harness's version). The configuration is checked apart (`configuration_issue`): a listing reports it
/// per agent, and a run fails on it before anything else.
pub(crate) fn agent_checks(
    cx: &Context,
    kind: HarnessKind,
    facts: &AgentFacts<'_>,
    env: &EnvVars,
    settings: Option<&RunSettings>,
    sources: &HarnessSources<'_>,
) -> AgentChecks {
    let mut problems = Problems::default();
    if let Some(blocker) = &facts.approval {
        problems.add(
            approval_issue(facts.name, facts.reference, blocker),
            approval_remediation(facts.reference, invocation(cx), blocker.scope),
        );
    }
    let adapter = adapter_for(kind).expect("every harness has an adapter");
    let harness = installation::select(cx, adapter, sources)
        .map_err(|issue| problems.add(issue, []))
        .ok();
    let harness_at = problems.found().len();
    if let Some(manifest) = facts.manifest {
        check_env(cx, manifest, env, facts.reference, &mut problems);
        if let Some(settings) = settings {
            check_secret_literals(cx, facts.reference, manifest, settings, &mut problems);
        }
    }
    AgentChecks {
        problems,
        harness,
        harness_at,
    }
}

/// A variable the agent declares secret may not be written as text in the configuration
/// (configuration.md, Value sources): its value would sit in the file. The user's own environment
/// may still supply it. The steps give the agent `reference` a logical secret instead.
fn check_secret_literals(
    cx: &Context,
    reference: &str,
    manifest: &Manifest,
    settings: &RunSettings,
    problems: &mut Problems,
) {
    for var in &settings.environment {
        let (name, value) = (var.name.as_str(), &var.value);
        let declared_secret = manifest
            .env
            .iter()
            .any(|(declared, declaration)| declared.as_str() == name && declaration.is_secret);
        if !declared_secret || !matches!(value.value, ValueSpec::Literal(_)) {
            continue;
        }
        let place = value
            .origin
            .location()
            .map_or_default(|at| format!(" ({at})"));
        problems.add(
            issue(
                IssueCode::ValueInvalid,
                format!(
                    "the agent declares {} secret, so the configuration cannot give it as text{place}",
                    Untrusted(name)
                ),
                json!({ "name": name }),
            ),
            secret_steps(cx, reference, name),
        );
    }
}

/// The steps that store a value under a logical secret and give it to the agent `reference` as
/// its variable `name`, so its value never passes through the shell. The secret is named after the
/// variable in the grammar secret names take, so both steps run as printed.
fn secret_steps(cx: &Context, reference: &str, name: &str) -> [Remediation; 2] {
    let secret = name
        .split('_')
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("-");
    // A variable name the secret grammar cannot take leaves a name to choose.
    let secret = SecretName::try_new(&secret).map_or_else(|_| "NAME".to_owned(), |_| secret);
    [
        Remediation {
            command: config_command(cx, ["secret", "set", &secret, "--keychain"]),
            needs_user: true,
            description: "store the value under a logical secret".to_owned(),
        },
        Remediation {
            command: config_command(
                cx,
                [
                    "set",
                    "--agent",
                    reference,
                    &format!("env.{name}"),
                    "--secret",
                    &secret,
                ],
            ),
            needs_user: true,
            description: "give it to the agent".to_owned(),
        },
    ]
}

/// No declared variable is a reserved name (`pandra build` refuses them, but a package may have
/// been built elsewhere), and every required one is set in the snapshot `env` (an empty value
/// counts). The snapshot is what the harness will see: a name that is not reserved is one the
/// child environment keeps unchanged.
fn check_env(
    cx: &Context,
    manifest: &Manifest,
    env: &EnvVars,
    reference: &str,
    problems: &mut Problems,
) {
    for (name, declaration) in &manifest.env {
        let name = name.as_str();
        let purpose = declaration
            .description
            .as_deref()
            .map_or_default(|text| format!(" ({})", Untrusted(text)));
        if let Some(why) = RESERVED_ENV.reservation(name) {
            problems.add(
                issue(
                    IssueCode::EnvReserved,
                    format!(
                        "the agent declares {}{purpose}, a reserved name: {why}",
                        Untrusted(name)
                    ),
                    json!({ "name": name }),
                ),
                // Only a package built elsewhere gets here: `pandra build` refuses the name.
                [Remediation {
                    command: pandra_command(cx, ["build"]),
                    needs_user: true,
                    description: format!(
                        "rename {} in the agent's pandra.toml and build the package again",
                        Untrusted(name)
                    ),
                }],
            );
        } else if declaration.is_required && env.get(name).is_none() {
            let export = CommandLine::new(["export".to_owned(), format!("{name}=...")]);
            // A secret is stored once under a logical name and given to the agent from there, so
            // its value never passes through the shell.
            let (what, steps) = if declaration.is_secret {
                let mut steps = secret_steps(cx, reference, name).to_vec();
                steps.push(Remediation {
                    command: export,
                    needs_user: true,
                    description: format!(
                        "set the environment variable {name} for the run instead, from your secret manager"
                    ),
                });
                ("a secret, ", steps)
            } else {
                let step = Remediation {
                    command: export,
                    needs_user: true,
                    description: format!("set the environment variable {name} for the run"),
                };
                ("", vec![step])
            };
            problems.add(
                issue(
                    IssueCode::EnvMissing,
                    format!(
                        "the agent requires {}{purpose}, {what}which is not set",
                        Untrusted(name)
                    ),
                    json!({ "name": name, "secret": declaration.is_secret }),
                ),
                steps,
            );
        }
    }
}
