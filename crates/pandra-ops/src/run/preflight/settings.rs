//! The settings a run checks first: the configuration, the data directory under a sandbox, the
//! run's settings, and why a session cannot be resumed.

use pandra_config::{
    ConfigRead, Configuration, Recorded, ResolveError, RunInputs, RunSettings, SetBy,
    agent_instructions_mode, resolve_run,
};
use pandra_package::Untrusted;
use pandra_project::closest;
use pandra_protocol::{ErrorCode, HarnessKind, InstructionsMode, IssueCode};
use serde_json::json;

use crate::config::load::{default_model_steps, load, load_lenient, problem_list};
use crate::problems::{Problems, issue};
use crate::remedy::{config_command, pandra_command};
use crate::run::mode::lacks_mode;
use crate::run::plan::{PreflightMode, Repeated};
use crate::run::{VmOptions, sandbox};
use crate::{Context, OpError, Remediation};

/// The configuration for a run; a dry run lists an unusable file as a problem and plans without
/// it.
pub(super) fn read_config(
    cx: &Context,
    mode: PreflightMode,
    problems: &mut Problems,
) -> Result<ConfigRead, OpError> {
    if mode == PreflightMode::Run {
        return load(cx);
    }
    let read = load_lenient(cx)?;
    if let ConfigRead::Unreadable(problem) = &read {
        for (issue, steps) in problem_list(cx, problem) {
            problems.add(issue, steps);
        }
        return Ok(ConfigRead::Missing);
    }
    Ok(read)
}

/// Lists, in a dry run, that a sandbox keeps the run from writing the data directory; a run
/// refused it before its preflight.
pub(super) fn sandboxed_data_dir(mode: PreflightMode, cx: &Context, problems: &mut Problems) {
    if mode == PreflightMode::DryRun
        && let Some(issue) = sandbox::check_data_dir(cx)
    {
        problems.add(issue, []);
    }
}

/// The run's settings from the configuration and `inputs`. An unknown `--target` is a problem,
/// and the checks go on without it. A resume passes how its errors name the session, its mode,
/// and its VM options, which the step to a new session repeats.
///
/// # Errors
///
/// `usage_error` for a flag that conflicts with `--target`; on resume, `target_not_found` when
/// the session's target is gone and `target_harness_mismatch` when it names another harness now.
pub(crate) fn run_settings(
    cx: &Context,
    config: Option<&Configuration>,
    inputs: &RunInputs<'_>,
    problems: &mut Problems,
    resumed: Option<(&str, PreflightMode, &VmOptions)>,
) -> Result<RunSettings, OpError> {
    match resolve_run(config, inputs) {
        Ok(settings) => Ok(settings),
        Err(ResolveError::TargetNotFound { name }) => {
            Ok(missed_target(cx, config, inputs, problems, &name))
        }
        Err(ResolveError::TargetConflict {
            target,
            flag,
            flag_value,
            target_value,
        }) => {
            let key = if flag == "--harness" {
                "harness"
            } else {
                "provider"
            };
            Err(OpError::new(
                ErrorCode::UsageError,
                format!(
                    "{flag} {} conflicts with --target {}, whose {key} is {}",
                    Untrusted(&flag_value),
                    Untrusted(&target),
                    Untrusted(&target_value)
                ),
            ))
        }
        Err(ResolveError::ModelRequired {
            harness,
            provider,
            keys,
        }) => Err(model_required(cx, harness, &provider, keys)),
        Err(error) => Err(resume_error(
            cx,
            error,
            inputs,
            resumed.expect("only a resume, which names its session, meets these errors"),
        )),
    }
}

/// The settings of a run whose `--target` names no target: the problem, with the step that lists
/// the targets, and the settings resolved without the target.
fn missed_target(
    cx: &Context,
    config: Option<&Configuration>,
    inputs: &RunInputs<'_>,
    problems: &mut Problems,
    name: &str,
) -> RunSettings {
    let known: Vec<&str> =
        config.map_or_default(|config| config.targets.keys().map(String::as_str).collect());
    let targets = if known.is_empty() {
        "there are none".to_owned()
    } else {
        let shown: Vec<String> = known.iter().map(|n| Untrusted(n).to_string()).collect();
        format!("the targets are: {}", shown.join(", "))
    };
    let suggestion = closest(name, &known).map_or_else(String::new, |close| {
        format!("; did you mean `{}`?", Untrusted(close))
    });
    let message = format!(
        "--target {} names no target; {targets}{suggestion}",
        Untrusted(&name)
    );
    problems.add(
        issue(
            IssueCode::TargetNotFound,
            message,
            json!({ "target": name }),
        ),
        [Remediation {
            command: config_command(cx, ["target", "list"]),
            needs_user: false,
            description: "list the targets".to_owned(),
        }],
    );
    // The rerun would name the same target.
    problems.omit_rerun();
    // The checks go on with no target at all, rather than with one the flag replaced:
    // a recorded session without a target selects none.
    let without = RunInputs {
        target: None,
        resume: inputs
            .harness
            .or(inputs.implicit_harness)
            .map(|harness| Recorded {
                target: None,
                harness,
                instructions_mode: inputs
                    .resume
                    .as_ref()
                    .map_or(InstructionsMode::Append, |recorded| {
                        recorded.instructions_mode
                    }),
            }),
        ..inputs.clone()
    };
    // A `--provider` that needs a model the target might have given is no error of its
    // own yet: the target is the problem reported, so the checks go on without it.
    let resolved = match resolve_run(config, &without) {
        Err(ResolveError::ModelRequired { .. }) => resolve_run(
            config,
            &RunInputs {
                provider: None,
                ..without
            },
        ),
        resolved => resolved,
    };
    let mut settings = resolved.unwrap_or_else(|error| {
        unreachable!("no target cannot fail to resolve otherwise: {error}")
    });
    // The made-up record above is for the target alone: a new run keeps the agent's mode,
    // and its harness comes from `--harness` or the caller, not from a session.
    if inputs.resume.is_none() {
        settings.instructions_mode = agent_instructions_mode(config, inputs.identity);
        settings.set_harness_origin(if inputs.harness.is_some() {
            SetBy::Flag("--harness")
        } else {
            SetBy::Default
        });
    }
    settings
}

/// The usage error of `--provider` without `--model` on a harness that needs a model with
/// `provider`, with the steps that make the provider the harness's default.
fn model_required(
    cx: &Context,
    harness: HarnessKind,
    provider: &str,
    keys: Option<(&'static str, &'static str)>,
) -> OpError {
    OpError::usage(format!(
        "{harness} needs a model with a provider; add --model MODEL"
    ))
    .with_remediations(
        keys.into_iter()
            .flat_map(|keys| default_model_steps(cx, harness, provider, keys)),
    )
}

/// How the approval is settled: as `mode` says, except that a run its harness refuses for its
/// permission mode asks and writes nothing, as a dry run, since it will not start.
pub(super) fn approval_mode(settings: &RunSettings, mode: PreflightMode) -> PreflightMode {
    match settings.harness() {
        Some(kind) if lacks_mode(kind, settings.permission.value) => PreflightMode::DryRun,
        _ => mode,
    }
}

/// The error of a resumed session whose recorded target is gone or names another harness now,
/// for a resume in `mode`.
fn resume_error(
    cx: &Context,
    error: ResolveError,
    inputs: &RunInputs<'_>,
    (session, mode, vm): (&str, PreflightMode, &VmOptions),
) -> OpError {
    match error {
        ResolveError::RecordedTargetMissing { name } => {
            let recorded = inputs
                .resume
                .expect("only a resume has a recorded target")
                .harness;
            OpError::new(
                ErrorCode::TargetNotFound,
                format!(
                    "{session} was created with target \"{}\", which no longer exists",
                    Untrusted(&name)
                ),
            )
            .with_remediation(Remediation {
                command: config_command(cx, ["target", "list"]),
                needs_user: true,
                description: "list the targets".to_owned(),
            })
            .with_remediation(Remediation {
                command: config_command(
                    cx,
                    [
                        "target".to_owned(),
                        "set".to_owned(),
                        name,
                        "--harness".to_owned(),
                        recorded.to_string(),
                    ],
                ),
                needs_user: true,
                description: "define the target again".to_owned(),
            })
        }
        ResolveError::RecordedHarnessMismatch {
            name,
            recorded,
            now,
        } => {
            let repeated = Repeated {
                mode,
                permission: inputs.permission,
            };
            OpError::new(
                ErrorCode::TargetHarnessMismatch,
                format!(
                    "target \"{}\" now runs on {now}; {session} was created on {recorded}",
                    Untrusted(&name)
                ),
            )
            .with_remediation(Remediation {
                command: pandra_command(
                    cx,
                    super::agent::new_session_args(
                        inputs.identity,
                        Some(&name),
                        (inputs.recorded_backend.unwrap_or_default(), vm),
                        repeated,
                    ),
                ),
                needs_user: false,
                description: repeated.describe("start a new session", "dry-run a new session"),
            })
        }
        ResolveError::TargetNotFound { .. }
        | ResolveError::TargetConflict { .. }
        | ResolveError::ModelRequired { .. } => {
            unreachable!("a resume names no --target, and the caller maps a missing model")
        }
    }
}
