//! The checks around the run itself: its preparing phase, the harness's root rule, the run's
//! place among nested runs, the client certificate, the harness's environment, and the prompt.

use std::ffi::{OsStr, OsString};

use pandra_config::{
    ConfigPath, ConfigRead, Configuration, HarnessDownloads, HarnessPin, RunSettings, SetBy,
};
use pandra_fs::EnvVars;
use pandra_harness::managed::ReleaseVersion;
use pandra_harness::{Adapter, RootRule};
use pandra_protocol::{
    Backend, Event, HarnessKind, InteractionMode, Issue, IssueCode, PermissionMode, Phase, RunId,
};
use pandra_state::{NestedLimits, RunAncestry};
use serde_json::json;

use super::{Agent, Checked, PinnedPermission, Requested, User, root_rule};
use crate::agent::{AgentFacts, agent_checks};
use crate::config::load::rules_problem;
use crate::config::nested::{Invocation, invocation};
use crate::harness::{adapter_for, missing_problem};
use crate::problems::{Problems, issue};
use crate::remedy::{config_command, config_command_elsewhere};
use crate::run::env;
use crate::run::hooks::check_hooks;
use crate::run::installation::{self, HarnessPlan, HarnessSources, InstallConsent, pinned_version};
use crate::run::mcp::plan_servers;
use crate::run::mode::{alternatives, check_mode};
use crate::run::plan::{PlannedHarness, PreflightMode};
use crate::run::prompt::{PROMPT_FILE, compose_prompt, package_prompt, read_prompt_choice};
use crate::run::vm::plan::plan_vm_harness;
use crate::run::{PromptChoice, RunRequest};
use crate::session::{ancestry, read_only_sessions};
use crate::vm::HarnessVersionBy;
use crate::{Context, OpError, Remediation};

/// Starts the preparing phase of a run: the agent is built and its settings resolved, so a check
/// that refuses the run fails that phase, not the build. A dry run prepares nothing.
fn announce_preparing(cx: &Context, mode: PreflightMode) {
    if mode == PreflightMode::Run {
        cx.emit(Event::Progress {
            phase: Phase::Preparing,
            subject: None,
        });
    }
}

/// The checks a run and a resume share, after the agent and its settings: the agent's own
/// checks, the configuration's rules for the harness, the harness's version, the root rule, the
/// credential's client certificate conflict, and the nesting. `problems` holds what resolving the
/// settings and the instructions found, which in a run refuses it before the harness is planned.
#[expect(
    clippy::too_many_lines,
    reason = "the checks in the order the preflight lists their problems"
)]
pub(super) async fn shared_checks<'a>(
    cx: &'a Context,
    config: &ConfigRead,
    run_id: &'a RunId,
    facts: &AgentFacts<'_>,
    requested: &Requested<'_>,
    mut problems: Problems,
    mode: PreflightMode,
) -> Result<Checked<'a>, OpError> {
    announce_preparing(cx, mode);
    let settings = requested.settings;
    let kind = settings.harness().expect("the preflight chose a harness");
    let adapter = adapter_for(kind);
    // Before anything is installed: the modes a harness has do not depend on its version.
    let pinned_harness = check_mode(kind, settings.permission.value, &mut problems);
    if let Some(adapter) = adapter {
        let hooks = facts.manifest.map_or(&[][..], |manifest| &manifest.hooks);
        check_hooks(
            adapter.display_name(),
            adapter.hook_events(),
            hooks,
            &settings.hooks,
            &facts.identity.to_string(),
            &mut problems,
        );
    }
    // A step another problem builds from the pinned command runs in the first mode the harness
    // has, `read-only` on Pi, rather than skipping its permission checks.
    let mut pinned_permission = pinned_harness.map_or(PinnedPermission::AsGiven, |harness| {
        PinnedPermission::Replaced(alternatives(harness).next())
    });
    // A run that `problems` already refuses starts and installs nothing and opens no sessions:
    // the harness is not planned and the nesting is not read.
    let refused = mode == PreflightMode::Run && !problems.is_empty();
    let merged = env::probe_env(cx.env_vars(), settings);
    let sources = HarnessSources {
        flag: requested.harness_version,
        pin: settings.harness_pin.as_ref(),
        config: config.configuration(),
    };
    let checks = agent_checks(cx, kind, facts, &merged, Some(settings), &sources);
    // The harness's problem goes where `agent_checks` would list it, before the variables.
    let harness_at = problems.found().len() + checks.harness_at;
    problems.append(checks.problems);
    if let Some((issue, steps)) = config
        .configuration()
        .and_then(|config| rules_problem(cx, config))
    {
        problems.add(issue, steps);
    }
    // A configuration file that does not exist is not passed on; a named one that is missing
    // already failed above.
    let config_file = cx
        .config_path()
        .filter(|_| !matches!(config, ConfigRead::Missing))
        .map(ConfigPath::path);
    let mut planned = HarnessPlan::default();
    // Without an installed harness, its problem goes where the harness's would.
    let selection = checks.harness.filter(|_| !requested.harness_missing);
    if requested.harness_missing {
        let (issue, steps) = missing_problem(cx);
        problems.insert(harness_at, issue, steps);
    }
    let vm_version = (settings.backend.value == Backend::Vm)
        .then(|| vm_harness_version(kind, requested))
        .flatten();
    let mut vm_harness = None;
    if !refused
        && let Some(adapter) = adapter
        && (selection.is_some() || vm_version.is_some())
    {
        let env_base = harness_env(cx, adapter, settings, run_id, config_file);
        if settings.backend.value == Backend::Vm {
            // The guest runs the harness's Linux build, and nothing is installed on the host.
            (planned, vm_harness) =
                plan_vm_harness(cx, adapter, selection, vm_version, mode, &env_base).await?;
        } else if let Some(selection) = selection {
            let terms = install_terms(config.configuration(), &problems, requested);
            planned =
                installation::plan_harness(cx, adapter, selection, terms, mode, &env_base).await?;
        }
        if let Some(problem) = planned.problem.take() {
            insert_harness_problem(&mut problems, harness_at, problem, requested);
        }
        // The root rule reads only the sandbox variable the harness would get and starts
        // nothing, so the dry run checks it too.
        if let Some(harness) = &planned.harness
            && add_root_rule(
                cx,
                harness,
                &env_base,
                settings,
                facts.config_reference,
                &mut problems,
            )
        {
            pinned_permission = PinnedPermission::Replaced(Some(PermissionMode::Auto));
        }
    }
    // After the harness and the configuration's rules: the servers' problems follow theirs.
    let mcp = facts
        .manifest
        .zip(adapter)
        .map_or_default(|(manifest, adapter)| {
            plan_servers(
                manifest,
                settings,
                config.configuration(),
                &merged,
                cx.dirs(),
                adapter,
                facts,
            )
        });
    problems.extend(mcp.problems.iter().cloned());
    // No step renames a package's server, so every run of the same package meets the name again.
    if mcp
        .problems
        .iter()
        .any(|(issue, _)| issue.code == IssueCode::McpServerNameReserved)
    {
        problems.omit_package_reruns();
    }
    check_client_cert(cx, adapter, settings, &merged, &mut problems);
    let run_ancestry = if refused {
        None
    } else {
        run_ancestry(cx, run_id, settings, mode, &mut problems)?
    };
    Ok(Checked {
        problems,
        harness: planned.harness,
        adapter,
        installation: planned.installation,
        at_start: planned.at_start,
        chosen_by: planned.chosen_by,
        pinned_permission,
        pinned_harness,
        offered: pinned_harness.map_or_default(|harness| alternatives(harness).collect()),
        ancestry: run_ancestry,
        config_file,
        mcp,
        pending: planned.pending,
        vm_harness,
    })
}

/// The environment `adapter`'s harness gets in a run with `settings`, which its version probe
/// runs in.
pub(crate) fn harness_env(
    cx: &Context,
    adapter: &dyn Adapter,
    settings: &RunSettings,
    run_id: &RunId,
    config_file: Option<&std::path::Path>,
) -> Vec<(OsString, OsString)> {
    let keep = env::kept(adapter, &settings.env_sources);
    let run_env = env::run_env(
        adapter,
        &keep,
        &settings.removals,
        env::configured_for_probe(settings),
        env::nested(cx, run_id, config_file),
    );
    env::child_env_of(cx.env_vars(), &run_env, Vec::new())
}

/// The harness version a VM run names: `--harness-version`, else the configuration's pinned
/// version; `None` when neither names one, so the host's installation tells it.
fn vm_harness_version(
    kind: HarnessKind,
    requested: &Requested<'_>,
) -> Option<(ReleaseVersion, HarnessVersionBy)> {
    if let Some(version) = requested.harness_version {
        return Some((version.clone(), HarnessVersionBy::Flag));
    }
    pinned_vm_version(kind, requested.settings)
        .map(|version| (version, HarnessVersionBy::Selection))
}

/// The version of `kind` the configuration pins in `settings`, which a VM run's guest runs;
/// `None` for no pin, a path, or a version that is not one, the selection's problem.
pub(crate) fn pinned_vm_version(
    kind: HarnessKind,
    settings: &RunSettings,
) -> Option<ReleaseVersion> {
    match settings.harness_pin.as_ref()? {
        HarnessPin::Version(written) => pinned_version(kind, written).ok(),
        HarnessPin::Path(_) => None,
    }
}

/// The downloads a run may make, and whether it may install a missing harness: not after a
/// check before the harness's refused it, and without asking when the person picked it.
fn install_terms(
    config: Option<&Configuration>,
    problems: &Problems,
    requested: &Requested<'_>,
) -> (HarnessDownloads, InstallConsent) {
    let consent = if !problems.is_empty() {
        InstallConsent::Withheld
    } else if requested.install_chosen {
        InstallConsent::Given
    } else {
        InstallConsent::Ask
    };
    (installation::downloads_of(config), consent)
}

/// Puts the harness's problem at `at`. A version `--harness-version` named that the adapter does
/// not run goes in without its steps and with no rerun: unpinning does not change it, and the
/// rerun repeats the flag.
fn insert_harness_problem(
    problems: &mut Problems,
    at: usize,
    (issue, steps): (Issue, Vec<Remediation>),
    requested: &Requested<'_>,
) {
    if issue.code == IssueCode::HarnessVersionUnsupported && requested.harness_version.is_some() {
        problems.insert(at, issue, Vec::new());
        problems.omit_rerun();
    } else {
        problems.insert(at, issue, steps);
    }
}

/// Adds the root rule's problem for `harness`, whose environment is `env_base`, when it refuses
/// the run of the agent `--agent config_reference` names; whether it did.
fn add_root_rule(
    cx: &Context,
    harness: &PlannedHarness,
    env_base: &[(OsString, OsString)],
    settings: &RunSettings,
    config_reference: &str,
    problems: &mut Problems,
) -> bool {
    let sandbox = match harness.capabilities.bypass_as_root {
        RootRule::RefusedUnless { variable, .. } => env_value(env_base, variable),
        RootRule::Allowed => None,
    };
    let Some((issue, steps)) = root_rule(
        current_user(),
        settings.permission.value,
        sandbox,
        &harness.capabilities.bypass_as_root,
    ) else {
        return false;
    };
    // A configured `bypass` first gets the step that changes the table it came from, for every
    // later run, then the run in `auto`; the pinned rerun is that same run, so it is not listed
    // again.
    let configured = configured_auto_step(cx, &settings.permission.origin, config_reference);
    problems.add_with_pinned(issue, configured.into_iter().collect(), steps);
    true
}

/// The step that sets `permission-mode` to `auto` in the table `origin` names, for the user,
/// since it changes every later run; in a nested invocation, on the file the run read, outside
/// the agent.
/// The agent's own table is named by `config_reference`.
pub(super) fn configured_auto_step(
    cx: &Context,
    origin: &SetBy,
    config_reference: &str,
) -> Option<Remediation> {
    let args = match origin {
        SetBy::Defaults(_) => vec!["defaults.permission-mode".to_owned()],
        SetBy::Agent { .. } => {
            vec![
                "--agent".to_owned(),
                config_reference.to_owned(),
                "permission-mode".to_owned(),
            ]
        }
        SetBy::Harness { kind, .. } => vec![format!("harnesses.{}.permission-mode", kind.as_str())],
        _ => return None,
    };
    let args = std::iter::once("set".to_owned())
        .chain(args)
        .chain(["auto".to_owned()]);
    let (command, description) = match invocation(cx) {
        Invocation::TopLevel => (
            config_command(cx, args),
            "stop skipping permissions in the configuration",
        ),
        Invocation::Nested => (
            config_command_elsewhere(cx, args),
            "stop skipping permissions in the configuration; this command runs outside the agent",
        ),
    };
    Some(Remediation {
        command,
        needs_user: true,
        description: description.to_owned(),
    })
}

/// The run's place among nested runs, within the configuration's limits; `None` in a dry run
/// that has no sessions to read, or after a limit refused the run.
fn run_ancestry(
    cx: &Context,
    run_id: &RunId,
    settings: &RunSettings,
    mode: PreflightMode,
    problems: &mut Problems,
) -> Result<Option<(RunAncestry, NestedLimits)>, OpError> {
    if !may_open_sessions(cx, mode) {
        return Ok(None);
    }
    let limits_at_root = root_limits(settings);
    // Read only, so a refused run leaves nothing behind: the run makes the sessions' directories
    // once it begins.
    let sessions = read_only_sessions(cx)?;
    Ok(
        match ancestry(cx, sessions.as_ref(), run_id, limits_at_root) {
            Ok(found) => Some(found),
            Err(error) => {
                // Rerun from where it ran, the command meets the same depth again.
                if error.issue.code == IssueCode::NestingDepthExceeded {
                    problems.omit_rerun();
                }
                problems.add(error.issue, error.remediation);
                None
            }
        },
    )
}

/// The nested limits of a top-level run under `settings`, which its nested runs inherit.
fn root_limits(settings: &RunSettings) -> NestedLimits {
    NestedLimits {
        max_depth: settings.nested.max_depth.value,
    }
}

/// Whether the checks may read the sessions: a run reads them, and a dry run only where they
/// exist, since otherwise there is no session to find (a nested run finds the ones its parent
/// made). Neither creates their directories.
pub(super) fn may_open_sessions(cx: &Context, mode: PreflightMode) -> bool {
    mode == PreflightMode::Run || cx.dirs().data_dir().join("sessions").is_dir()
}

/// The conflict of a client certificate and the proxy: a client certificate, named by the variable of `adapter` that holds one,
/// cannot pass through the proxy that replaces the target's credential. A harness without an
/// adapter in this build has no such variable.
fn check_client_cert(
    cx: &Context,
    adapter: Option<&dyn Adapter>,
    settings: &RunSettings,
    merged: &EnvVars,
    problems: &mut Problems,
) {
    let Some(adapter) = adapter else {
        return;
    };
    let Some(variable) = adapter.client_cert_env() else {
        return;
    };
    if settings.credential.is_some()
        && settings.secret_proxy.value
        && merged.get(variable).is_some()
    {
        problems.add(
            issue(
                IssueCode::ClientCertWithProxy,
                format!(
                    "a client certificate ({variable}) cannot be used while Pandra's proxy replaces the target's credential"
                ),
                json!({ "variable": variable }),
            ),
            [Remediation {
                command: config_command(
                    cx,
                    [
                        "set".to_owned(),
                        format!("harnesses.{}.secret-proxy", adapter.kind().as_str()),
                        "false".to_owned(),
                    ],
                ),
                needs_user: false,
                description: "send the credential in an environment variable instead".to_owned(),
            }],
        );
    }
}

/// The value of `name` in `env`.
fn env_value<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsStr> {
    env.iter()
        .find(|(var, _)| var == name)
        .map(|(_, value)| value.as_os_str())
}

/// The user the process runs as. The only place the user ID is read.
fn current_user() -> User {
    if rustix::process::getuid().is_root() {
        User::Root
    } else {
        User::Other
    }
}

/// Finds the prompt to send. `None` after reporting why there is none, and in a dry run that would
/// read it from standard input, which a dry run never reads: the plan says where it comes from.
pub(super) fn check_prompt(
    request: &RunRequest,
    agent: &Agent,
    mode: PreflightMode,
    problems: &mut Problems,
) -> Option<String> {
    if mode == PreflightMode::DryRun && matches!(request.prompt, PromptChoice::Stdin(_)) {
        return None;
    }
    let mut packaged = None;
    if request.prompt == PromptChoice::Package {
        match package_prompt(agent.package()).map(std::str::from_utf8) {
            Some(Ok(text)) => packaged = Some(text),
            Some(Err(_)) => {
                problems.add(
                    issue(
                        IssueCode::PromptInvalid,
                        format!("{PROMPT_FILE} of the agent is not valid UTF-8"),
                        json!({ "file": PROMPT_FILE }),
                    ),
                    [],
                );
                return None;
            }
            None => {}
        }
    }
    let base = match read_prompt_choice(&request.prompt, packaged) {
        Ok(base) => base,
        Err(issue) => {
            problems.add(issue, []);
            return None;
        }
    };
    let prompt = compose_prompt(base.as_deref(), &request.prompt_append);
    // A TUI with nothing to send opens idle; its plan's prompt is then empty.
    if prompt.is_none() && request.interaction == InteractionMode::Tui {
        return Some(String::new());
    }
    if prompt.is_none() {
        let message = match request.prompt {
            PromptChoice::Package => "the agent has no prompt; pass --prompt TEXT",
            PromptChoice::Text(_) | PromptChoice::Stdin(_) => {
                "the prompt is empty; pass --prompt TEXT"
            }
        };
        problems.add(
            issue(IssueCode::PromptMissing, message.to_owned(), json!({})),
            [],
        );
    }
    prompt
}
