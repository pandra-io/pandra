//! `pandra config show --agent REF`: whether an agent's configuration is complete, from the plan a
//! run would make from local state, with the commands that fill each gap (configuration.md,
//! Showing and editing the file). No value is resolved and no program is started.

use std::path::PathBuf;

use pandra_config::{
    Configuration, Located, RunSettings, SetBy, agent_instructions_mode, resolve_backend,
};
use pandra_fs::EnvVars;
use pandra_package::Manifest;
use pandra_protocol::{
    AgentServerStatus, AgentTarget, AgentVariable, AgentVmSettings, ChangeDocument,
    ConfigShowAgentDocument, GrantStateDocument, Identity, Issue, IssueCode, Planned,
    RemediationStep, SCHEMA_VERSION, TargetSelection, ValueOriginKind,
};

use super::load::{load, rules_blocker};
use super::mcp::{AgentPackage, agent_package, project_package};
use super::names::Proposed;
use super::target::listed;
use super::users::References;
use crate::agent::{AgentFacts, LocalPlan, local_plan};
use crate::problems::Problems;
use crate::project::BuiltProject;
use crate::remedy::{config_command, config_read_command, pandra_words};
use crate::resolve::with_reference_steps;
use crate::run::dry_run::{origin, planned as planned_value, planned_token, planned_var};
use crate::run::grants::field_name;
use crate::run::has_added_instructions;
use crate::run::instructions::check_without_instructions;
use crate::run::mcp::{
    GrantState, InputValueSource, McpPlan, PlannedServer, missing_inputs_mcp_set_step,
    planned_document,
};
use crate::{Context, OpError, Remediation};

/// The package `reference` names, as [`agent_package`] finds it, with a `config show --agent`
/// step per reference of an ambiguous digest.
async fn shown_package(cx: &Context, reference: &str) -> Result<AgentPackage, OpError> {
    agent_package(cx, reference).await.map_err(|error| {
        with_reference_steps(error, |reference| {
            config_read_command(cx, ["show", "--agent", reference])
        })
    })
}

/// The target a run of the agent the configuration keys by `identity` uses when no flag names one:
/// its own `target`, else `defaults.target`, as `config target list` lists it.
pub fn selected_target(config: &Configuration, identity: &str) -> Option<AgentTarget> {
    let (name, origin) = config.implicit_target(identity)?;
    let target = listed(config, &References::of(config), &name.value)?;
    Some(AgentTarget {
        name: name.value.clone(),
        selected_by: selection(origin),
        target,
    })
}

/// The name of the target each agent `identities` names selects, and what selects it, in order,
/// from one read of the configuration; `None` for an agent no target selects, and for every agent
/// without a file. [`selected_target`] gives one agent's target whole.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that breaks a rule.
pub fn agent_targets(
    cx: &Context,
    identities: &[String],
) -> Result<Vec<Option<(String, TargetSelection)>>, OpError> {
    let read = load(cx)?;
    let Some(config) = read.configuration() else {
        return Ok(vec![None; identities.len()]);
    };
    Ok(identities
        .iter()
        .map(|identity| {
            let (name, origin) = config.implicit_target(identity)?;
            Some((name.value.clone(), selection(origin)))
        })
        .collect())
}

/// What a target's origin says selected it.
fn selection(origin: ValueOriginKind) -> TargetSelection {
    match origin {
        ValueOriginKind::Agent => TargetSelection::Agent,
        // `implicit_target` gives `Defaults` for every other.
        _ => TargetSelection::Default,
    }
}

/// Shows what the agent `reference` names needs next to what the configuration sets and allows,
/// its backend and `vm` values included.
///
/// # Errors
///
/// The errors of finding the agent (`agent_not_found` when `--agent` selects no package,
/// `agent_ambiguous` when it selects several) and of reading the configuration.
pub async fn config_show_agent(
    cx: &Context,
    reference: String,
) -> Result<ConfigShowAgentDocument, OpError> {
    let package = shown_package(cx, &reference).await?;
    show_package(cx, &reference, package)
}

/// [`config_show_agent`] of the local project that `built` is a build of, as `config show
/// --agent .` shows it from that project's directory, without building it again: what a frontend
/// reads again when only the configuration changed.
///
/// # Errors
///
/// The errors of reading the configuration.
pub fn config_show_built(
    cx: &Context,
    built: &BuiltProject,
) -> Result<ConfigShowAgentDocument, OpError> {
    let package = project_package(cx, &built.project_dir, built)?;
    show_package(cx, ".", package)
}

/// What `config show --agent` shows of `package`, which `reference` names.
fn show_package(
    cx: &Context,
    reference: &str,
    package: AgentPackage,
) -> Result<ConfigShowAgentDocument, OpError> {
    let reference = reference.to_owned();
    let AgentPackage {
        identity,
        project,
        digest,
        manifest,
        has_instructions,
        code,
    } = package;
    let read = load(cx)?;
    let config = read.configuration();
    let name = identity.to_string();
    let config_reference = project.as_deref().unwrap_or(&name);
    let facts = AgentFacts {
        manifest: Some(&manifest),
        ..AgentFacts::new(cx, &name, &identity, config_reference, &reference, code)
    };
    let LocalPlan {
        settings, env, mcp, ..
    } = local_plan(cx, &facts, config);
    // A configuration that breaks a rule, or settings that do not resolve, leave the servers
    // unplanned: the document says so instead of claiming nothing is missing.
    let warnings: Vec<Issue> = config
        .and_then(|config| rules_blocker(cx, config))
        .into_iter()
        .collect();
    let planned = mcp.is_some() && warnings.is_empty();
    let mcp = mcp.unwrap_or_default();
    let servers = mcp.servers.iter().map(server_status).collect();
    let variables = agent_variables(&manifest, &env, settings.as_ref(), config);
    let mut blocked = Problems::default();
    // Settings that do not resolve skip the read: `rules_blocker` reports them.
    let added = settings
        .as_ref()
        .is_some_and(|settings| has_added_instructions(cx, settings, &mut blocked));
    if !has_instructions && !added {
        // `replace` leaves the agent's runs without instructions, as every run of it reports.
        let mode = agent_instructions_mode(config, &name);
        check_without_instructions(cx, &name, config_reference, &mode, &mut blocked);
    }
    // The steps name the agent as given, so they select the version shown; a project by its
    // path, which works from any directory.
    let agent = project.as_deref().unwrap_or(&reference);
    let mut gaps = server_gaps(cx, &identity, agent, &mcp, config);
    gaps.extend(
        blocked
            .found()
            .iter()
            .flat_map(|(_, steps)| steps.iter().cloned()),
    );
    gaps.extend(
        variables
            .iter()
            .filter(|variable| variable.required && !variable.set)
            .map(|variable| variable_gap(cx, agent, variable)),
    );
    let gaps: Vec<RemediationStep> = gaps.iter().map(Remediation::step).collect();
    Ok(ConfigShowAgentDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        // Before `name` moves into `agent`.
        instructions: has_instructions
            .then(|| planned_value(&agent_instructions_mode(config, &name))),
        target: config.and_then(|config| selected_target(config, config_reference)),
        backend: planned_value(&resolve_backend(config, &name, None)),
        vm: vm_settings(config, &name),
        agent: name,
        package: digest.to_string(),
        servers,
        variables,
        complete: planned && gaps.is_empty() && mcp.problems.is_empty() && blocked.is_empty(),
        gaps,
        problems: blocked
            .found()
            .iter()
            .chain(&mcp.problems)
            .filter(|(issue, _)| issue.code != IssueCode::InputMissing)
            .map(|(issue, _)| issue.clone())
            .collect(),
        warnings,
    })
}

/// What the `vm` tables set for the agent `identity`, `[vm]` merged with the agent's table as a
/// run merges them.
fn vm_settings(config: Option<&Configuration>, identity: &str) -> AgentVmSettings {
    let vm = pandra_config::vm_settings(config, identity);
    let agent_ports = config
        .and_then(|config| config.agent(identity))
        .map_or(&[][..], |agent| agent.value.vm.ports.as_slice());
    // `[vm]`'s own paths, which an agent's table cannot set.
    let path = |path: &Located<PathBuf>| Planned {
        value: path.value.to_string_lossy().into_owned(),
        origin: origin(&SetBy::File(path.at.clone())),
    };
    AgentVmSettings {
        image: vm.image.as_ref().map(planned_value),
        cpus: vm.cpus.as_ref().map(planned_value),
        memory: vm.memory.as_ref().map(planned_value),
        kernel: vm.kernel.as_ref().map(path),
        guest: vm.guest.as_ref().map(path),
        ports: vm
            .ports
            .iter()
            .map(|port| {
                let set_by = if agent_ports.iter().any(|own| own.at == port.at) {
                    SetBy::Agent {
                        identity: identity.to_owned(),
                        at: port.at.clone(),
                    }
                } else {
                    SetBy::File(port.at.clone())
                };
                Planned {
                    value: port.value.to_string(),
                    origin: origin(&set_by),
                }
            })
            .collect(),
        tokens: vm
            .tokens
            .iter()
            .map(|(name, token)| planned_token(name, token, config, identity))
            .collect(),
    }
}

/// What `config show agent` reports of a planned server: its grant's state, and what changed
/// since it was allowed.
fn server_status(server: &PlannedServer) -> AgentServerStatus {
    let (state, changes) = match &server.grant {
        GrantState::Allowed => (GrantStateDocument::Allowed, Vec::new()),
        GrantState::NotAllowed { .. } => (GrantStateDocument::NotAllowed, Vec::new()),
        GrantState::NotAssigned => (GrantStateDocument::NotAssigned, Vec::new()),
        GrantState::Changed { changes, .. } => (
            GrantStateDocument::Changed,
            changes
                .iter()
                .map(|change| ChangeDocument {
                    field: field_name(change),
                    allowed: change.allowed.clone(),
                    current: change.current.clone(),
                })
                .collect(),
        ),
    };
    AgentServerStatus {
        server: planned_document(server),
        state,
        changes,
    }
}

/// The variables the manifest declares, each with whether the run's environment sets it and, when
/// the configuration does, where.
fn agent_variables(
    manifest: &Manifest,
    env: &EnvVars,
    settings: Option<&RunSettings>,
    config: Option<&Configuration>,
) -> Vec<AgentVariable> {
    let configured = settings.map_or_default(|settings| settings.environment.as_slice());
    manifest
        .env
        .iter()
        .map(|(var, declaration)| AgentVariable {
            name: var.as_str().to_owned(),
            required: declaration.is_required,
            secret: declaration.is_secret,
            set: env.get(var.as_str()).is_some(),
            configured: configured
                .iter()
                .find(|configured| configured.name == var.as_str())
                .map(|configured| planned_var(configured, config)),
        })
        .collect()
}

/// The steps that fix the problems of the servers: one `config mcp set` per server with missing
/// inputs, the user's to run since it allows the server, then each other problem's own steps. `named` is
/// how the steps name the agent `agent`.
fn server_gaps(
    cx: &Context,
    agent: &Identity,
    named: &str,
    plan: &McpPlan,
    config: Option<&Configuration>,
) -> Vec<Remediation> {
    let pandra = pandra_words(cx);
    let mut proposed = Proposed::new(config);
    let mut gaps: Vec<Remediation> = Vec::new();
    for planned in &plan.servers {
        let missing: Vec<_> = planned
            .inputs
            .iter()
            .filter(|(_, input)| {
                input.source == InputValueSource::Missing && input.decl.is_required
            })
            .collect();
        if missing.is_empty() {
            continue;
        }
        gaps.push(missing_inputs_mcp_set_step(
            &pandra,
            named,
            agent,
            planned.name.as_str(),
            planned.configuration.as_deref(),
            &missing,
            &mut proposed,
        ));
    }
    for (issue, steps) in &plan.problems {
        if issue.code == IssueCode::InputMissing {
            continue;
        }
        for step in steps {
            if !gaps.contains(step) {
                gaps.push(step.clone());
            }
        }
    }
    gaps
}

/// `config set` of a required variable the agent declares and a run would not have.
fn variable_gap(cx: &Context, agent: &str, variable: &AgentVariable) -> Remediation {
    let key = format!("env.{}", variable.name);
    let words: Vec<&str> = if variable.secret {
        vec!["set", "--agent", agent, "--secret", "NAME", &key]
    } else {
        vec!["set", "--agent", agent, &key, "VALUE"]
    };
    Remediation {
        command: config_command(cx, words),
        needs_user: false,
        description: format!("set the variable {}", variable.name),
    }
}
