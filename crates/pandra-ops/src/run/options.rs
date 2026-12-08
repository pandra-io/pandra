//! The preflight's checks of a request's own options: the session name, the resume prompt, and the
//! provider, harness arguments, and output schema.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use pandra_config::{Configuration, RunSettings};
use pandra_harness::{Adapter, PandraSetting};
use pandra_package::Untrusted;
use pandra_protocol::{
    ErrorCode, HarnessKind, InteractionMode, Issue, IssueCode, OwnedArg, PermissionMode,
    SessionName, SessionState, overlaps,
};
use serde_json::json;

use super::driver::refuse_listed_command;
use super::mode::resume_step_mode;
use super::plan::{PlannedHarness, PlannedSchema, Repeated};
use super::prompt::{compose_prompt, read_prompt_choice};
use super::schema::{AnswerValidator, OutputSchema, load_output_schema, parse_output_schema};
use super::{OutputSchemaSource, PreflightMode, ResumePrompt, RunOptions};
use crate::harness::adapter_for;
use crate::problems::{PinnedChange, PinnedStep, Problems, issue};
use crate::remedy::pandra_command;
use crate::session::ancestry::calling_run_id;
use crate::session::{list_sessions, session_selector, unavailable_reason};
use crate::{Context, OpError, Remediation};

/// The options of one invocation that a run and a resume check the same way.
#[derive(Debug, Clone, Copy)]
pub(super) struct RequestOptions<'a> {
    pub(super) provider: Option<&'a str>,
    pub(super) harness_args: &'a [OsString],
    pub(super) output_schema: Option<&'a OutputSchemaSource>,
    pub(super) interaction: InteractionMode,
    /// Whether the target has a credential, which binds only for the adapter's own providers.
    pub(super) credential: bool,
}

impl<'a> RequestOptions<'a> {
    /// The provider and credential as the run uses them. The harness arguments stay the
    /// flags': the target's are checked with the configuration.
    pub(super) fn effective(&self, settings: &'a RunSettings) -> Self {
        Self {
            provider: settings.provider.as_ref().map(|p| p.value.as_str()),
            credential: settings.credential.is_some(),
            ..*self
        }
    }
}

/// For each of the owned flags `found` that a Pandra option sets, the step that sets it with
/// that option, once per option. A flag spelled short is looked up by its long form.
fn pandra_steps(
    found: &[String],
    owned: &[OwnedArg],
    adapter: Option<&'static dyn Adapter>,
) -> Vec<PinnedStep> {
    let options = adapter.map_or(&[][..], |adapter| adapter.pandra_options());
    let mut steps: Vec<PinnedStep> = Vec::new();
    for flag in found {
        let long = owned
            .iter()
            .find(|arg| {
                arg.long == flag || arg.short.is_some_and(|short| *flag == format!("-{short}"))
            })
            .map_or(flag.as_str(), |arg| arg.long);
        let Some(option) = options.iter().find(|option| option.owned == long) else {
            continue;
        };
        let step = match option.sets {
            PandraSetting::SkipPermissions => PinnedStep {
                change: PinnedChange::Permission(Some(PermissionMode::Bypass)),
                needs_user: true,
                description: "skip the harness's permission checks with Pandra's own option"
                    .to_owned(),
            },
            setting => PinnedStep {
                change: PinnedChange::Set(setting),
                needs_user: false,
                description: "set it with Pandra's own option".to_owned(),
            },
        };
        if !steps.contains(&step) {
            steps.push(step);
        }
    }
    steps
}

/// The flags a harness owns: the planned `harness`'s, else its `adapter`'s, which do not depend
/// on the version; none without an adapter.
pub(super) fn owned_args(
    harness: Option<&PlannedHarness>,
    adapter: Option<&'static dyn Adapter>,
) -> &'static [OwnedArg] {
    match (harness, adapter) {
        (Some(harness), _) => harness.capabilities.owned_args,
        (None, Some(adapter)) => adapter.rules().owned_args,
        (None, None) => &[],
    }
}

/// The prompt a resume sends: `--prompt` is required, except for a TUI, which sends nothing then
/// and whose plan's prompt is empty. `None` after reporting why there is none.
pub(super) fn check_resume_prompt(
    choice: ResumePrompt,
    mode: InteractionMode,
    problems: &mut Problems,
) -> Option<String> {
    let base = match read_prompt_choice(&choice.into(), None) {
        Ok(base) => base,
        Err(issue) => {
            problems.add(issue, []);
            return None;
        }
    };
    let prompt = compose_prompt(base.as_deref(), &[]);
    if prompt.is_none() && mode == InteractionMode::Tui {
        return Some(String::new());
    }
    if prompt.is_none() {
        let message = "a headless resume needs a prompt; pass --prompt TEXT";
        problems.add(
            issue(IssueCode::PromptMissing, message.to_owned(), json!({})),
            [],
        );
    }
    prompt
}

/// No session has `name` yet. The record's creation checks again under the store-wide lock;
/// this check reports the clash with the other problems before anything is built. The step that
/// continues the session that has the name repeats `repeated`, whose permission mode the caller
/// gives in place of the option of `options`, in the mode [`resume_step_mode`] picks for that
/// session from `config`. When a run works on that session, a step before it
/// waits for that run to end, and when that run is the one this invocation runs in, the issue
/// says so and has no step; when no run works on it, a second step removes the session, which
/// frees the name. A session that cannot be resumed, or whose removal was
/// interrupted, gets only the removal.
///
/// # Errors
///
/// The errors of listing the sessions.
pub(super) fn check_name(
    cx: &Context,
    name: &SessionName,
    options: &RunOptions,
    (repeated, config): (Repeated, Option<&Configuration>),
    problems: &mut Problems,
) -> Result<(), OpError> {
    let listing = list_sessions(cx)?;
    let Some(taken) = listing
        .sessions
        .iter()
        .find(|record| record.name.as_ref() == Some(name))
    else {
        return Ok(());
    };
    let (permission, needs_user) = resume_step_mode(cx, config, taken, repeated.permission);
    let repeated = Repeated {
        permission,
        ..repeated
    };
    // Removing deletes the session's records, so it is the user's step.
    let remove = |description: &str| Remediation {
        command: pandra_command(cx, ["session", "remove", &session_selector(taken)]),
        needs_user: true,
        description: description.to_owned(),
    };
    let resume = || Remediation {
        command: pandra_command(
            cx,
            ["resume", &session_selector(taken)]
                .into_iter()
                .chain(repeated.args())
                .chain(options.detach.then_some("--detach"))
                .chain(["--prompt", "..."]),
        ),
        needs_user,
        description: repeated.describe(
            "continue the session that has the name",
            "dry-run the resume of the session that has the name",
        ),
    };
    // A malformed `PANDRA_RUN_ID` names no run here; the nested checks refuse it on their own.
    let enclosing = taken.owner.is_some() && calling_run_id(cx).ok().flatten() == taken.owner;
    let steps = match taken.state {
        // The run this invocation runs in waits for it, so neither a wait nor a resume could end.
        SessionState::Creating | SessionState::Active if enclosing => Vec::new(),
        // Resume refuses a session that a run works on until that run ends, and `session remove`
        // refuses it.
        SessionState::Creating | SessionState::Active => vec![
            Remediation {
                command: pandra_command(cx, ["session", "wait", &session_selector(taken)]),
                needs_user: false,
                description: "wait for the run that works on the session to end".to_owned(),
            },
            resume(),
        ],
        SessionState::Idle => vec![
            resume(),
            remove("remove that session and start a new one with the name"),
        ],
        // These hold the name until `session remove` removes them, since resume refuses them.
        SessionState::Unavailable => vec![remove(&format!(
            "remove the session that holds the name; {}",
            unavailable_reason(taken)
        ))],
        SessionState::Removing => vec![remove("finish removing the session that holds the name")],
    };
    problems.add(
        issue(
            IssueCode::SessionNameTaken,
            format!(
                "session {} has the name {name} already{}",
                taken.id,
                if enclosing {
                    ", and the run this invocation runs in works on it"
                } else {
                    ""
                }
            ),
            json!({ "name": name, "session_id": taken.id }),
        ),
        steps,
    );
    Ok(())
}

/// Refuses a run in a mode the harness's version does not offer.
fn check_interaction(harness: &PlannedHarness, mode: InteractionMode, problems: &mut Problems) {
    if harness.capabilities.interactions.contains(&mode) {
        return;
    }
    let program = harness.adapter.program_name();
    let shown = match mode {
        InteractionMode::Headless => "headless runs",
        InteractionMode::Tui => "the TUI (`--tui`)",
        InteractionMode::Acp => "the Agent Client Protocol (`--acp`)",
    };
    problems.add(
        issue(
            IssueCode::HarnessVersionUnsupported,
            format!("`{program}` {} cannot run {shown}", harness.version),
            json!({ "program": program, "version": harness.version.as_str(), "mode": mode }),
        ),
        [],
    );
    // The same command meets the same version again.
    problems.omit_rerun();
}

/// Refuses a first prompt that a headless run's `harness` would read as one of its commands, by
/// the harness's rule that needs none of the commands it reports, such as a leading `/` on a
/// harness that may run any of them. It runs before the package is approved, so a refused prompt
/// leaves no approval; the driver checks the reported commands before the prompt is sent. A dry
/// run plans the refusal as a problem.
///
/// # Errors
///
/// `prompt_is_command` naming the command, in a run.
pub(super) fn refuse_first_command(
    harness: Option<HarnessKind>,
    (interaction, prompt): (InteractionMode, Option<&str>),
    mode: PreflightMode,
    problems: &mut Problems,
) -> Result<(), OpError> {
    let (Some(adapter), Some(prompt)) = (harness.and_then(adapter_for), prompt) else {
        return Ok(());
    };
    if interaction == InteractionMode::Tui {
        return Ok(());
    }
    let Err(error) = refuse_listed_command(&[], adapter.literal_prompts(), prompt) else {
        return Ok(());
    };
    if mode == PreflightMode::Run {
        return Err(error);
    }
    let details = error.details().cloned().unwrap_or_default();
    problems.add(
        issue(
            IssueCode::PromptIsCommand,
            error.message().to_owned(),
            details,
        ),
        [],
    );
    Ok(())
}

/// Refuses a first prompt that the harness's terminal interface would run as one of its commands,
/// such as Claude Code's `/clear`, since a TUI run hands it over as typed. It runs before any
/// question is asked or anything installed, which a refused prompt must not cause; without a
/// harness or a prompt there is nothing to check.
///
/// # Errors
///
/// `prompt_is_command` naming the command.
pub(super) fn refuse_command(
    harness: Option<&PlannedHarness>,
    mode: InteractionMode,
    prompt: Option<&str>,
) -> Result<(), OpError> {
    let (Some(harness), Some(prompt)) = (harness, prompt) else {
        return Ok(());
    };
    if mode != InteractionMode::Tui {
        return Ok(());
    }
    let Some(command) = harness.adapter.terminal_command(prompt) else {
        return Ok(());
    };
    Err(OpError::new(
        ErrorCode::PromptIsCommand,
        format!(
            "the harness's TUI would run the prompt as its command {}; reword the prompt, or pass --headless to send it as text",
            Untrusted(&command)
        ),
    )
    .with_details(json!({ "command": command })))
}

/// Checks the options of one invocation against `harness`: the harness can talk to Pandra the way
/// the run asks at its version, the provider is one the adapter offers, the harness arguments
/// repeat none of the adapter's, and the output schema passes the rules every harness shares and
/// the adapter's own. Without a planned harness (not found, at a version that cannot run, or
/// not planned in a run another problem refuses), the checks that need it are skipped, and the
/// harness arguments are checked against the `adapter`'s owned flags.
/// Returns the schema when one was given and passed.
///
/// # Errors
///
/// `prompt_is_command` for a first prompt the harness's TUI would run as its command.
pub(super) fn check_options(
    cx: &Context,
    options: &RequestOptions<'_>,
    (harness, adapter): (Option<&PlannedHarness>, Option<&'static dyn Adapter>),
    prompt: Option<&str>,
    problems: &mut Problems,
) -> Result<Option<PlannedSchema>, OpError> {
    if let Some(harness) = harness {
        check_interaction(harness, options.interaction, problems);
    }
    refuse_command(harness, options.interaction, prompt)?;
    if let Some(capabilities) = harness.map(|harness| &harness.capabilities) {
        // A harness that takes other providers takes them with its own login, never with a
        // target's credential.
        if let Some(provider) = options.provider
            && !capabilities.providers.contains(&provider)
            && (!capabilities.other_providers || options.credential)
        {
            let message = if capabilities.other_providers {
                format!(
                    "a target's credential logs in only to {}; the harness logs in to {} with its own login",
                    capabilities.providers.join(", "),
                    Untrusted(provider)
                )
            } else {
                format!(
                    "the harness has no model provider {}; it has: {}",
                    Untrusted(provider),
                    capabilities.providers.join(", ")
                )
            };
            problems.add(
                issue(
                    IssueCode::ProviderUnsupported,
                    message,
                    json!({ "provider": provider, "providers": capabilities.providers }),
                ),
                [],
            );
        }
    }
    // The owned arguments do not depend on the version, so a harness that is not planned has
    // its adapter's, and a run refused for another reason does not step to one refused again.
    let owned = owned_args(harness, adapter);
    let found = overlaps(options.harness_args, owned);
    if !found.is_empty() {
        let shown: Vec<String> = found
            .iter()
            .map(|flag| Untrusted(flag).to_string())
            .collect();
        let mut steps = pandra_steps(&found, owned, adapter);
        // The root rule has refused `bypass` already, so a step to it would meet the same
        // refusal.
        if problems.has(IssueCode::BypassRequiresNonRoot) {
            steps.retain(|step| {
                step.change != PinnedChange::Permission(Some(PermissionMode::Bypass))
            });
        }
        problems.add_pinned(
            issue(
                IssueCode::HarnessArgsOverlap,
                format!(
                    "the harness arguments repeat flags Pandra owns: {}",
                    shown.join(", ")
                ),
                json!({ "overlaps": found }),
            ),
            steps,
        );
    }
    let Some(source) = options.output_schema else {
        return Ok(None);
    };
    let loaded = match source {
        OutputSchemaSource::File(path) => load_output_schema(&cx.current_dir().join(path)),
        OutputSchemaSource::Value(value) => parse_output_schema(
            Path::new("value"),
            &serde_json::to_vec(value).expect("a JSON value serializes"),
        ),
    };
    let schema = match loaded {
        Ok(schema) => schema,
        Err(issue) => {
            problems.add(issue, []);
            return Ok(None);
        }
    };
    if let Some(issue) = harness.and_then(|harness| schema_issue(harness, &schema)) {
        problems.add(issue, []);
        return Ok(None);
    }
    match AnswerValidator::new(&schema) {
        Ok(validator) => Ok(Some(PlannedSchema {
            schema,
            validator: Arc::new(validator),
        })),
        Err(issue) => {
            problems.add(issue, []);
            Ok(None)
        }
    }
}

/// The `output_schema_unsupported` issue when `harness` cannot make its final answer match
/// `schema`: the schema uses keywords its own structured answers cannot enforce.
pub(crate) fn schema_issue(harness: &PlannedHarness, schema: &OutputSchema) -> Option<Issue> {
    let kind = harness.adapter.kind().as_str();
    let unsupported = harness.adapter.check_output_schema(&schema.value);
    if unsupported.is_empty() {
        return None;
    }
    let shown: Vec<String> = unsupported
        .iter()
        .map(|keyword| format!("`{}`", Untrusted(keyword)))
        .collect();
    let message = format!(
        "the output schema uses keywords {kind} cannot enforce: {}",
        shown.join(", ")
    );
    Some(issue(
        IssueCode::OutputSchemaUnsupported,
        message,
        json!({ "keywords": unsupported }),
    ))
}

#[cfg(test)]
mod tests {
    use pandra_harness::HarnessVersion;
    use pandra_protocol::{CommandLine, HarnessKind};
    use pandra_test_support::{TempDir, hermetic_env};

    use super::*;
    use crate::harness::adapter_for;
    use crate::testing::ContextBuilder;

    /// Claude Code as planned at a version that runs every mode.
    fn claude() -> PlannedHarness {
        let adapter = adapter_for(HarnessKind::ClaudeCode).expect("adapter");
        let version = HarnessVersion::new(2, 1, 285);
        PlannedHarness {
            adapter,
            path: "claude".into(),
            capabilities: adapter.capabilities(&version),
            version,
            extra_env: Vec::new(),
        }
    }

    /// A version that lacks the mode the run asks for is refused, with no rerun to suggest, since
    /// the same command would meet the same version.
    #[test]
    fn a_mode_the_harness_lacks_is_unsupported() {
        let mut harness = claude();
        harness.capabilities.interactions = &[InteractionMode::Headless];
        let mut problems = Problems::default();

        check_interaction(&harness, InteractionMode::Headless, &mut problems);
        assert!(problems.is_empty(), "a mode it offers passes");
        check_interaction(&harness, InteractionMode::Tui, &mut problems);

        let [(issue, steps)] = problems.found() else {
            panic!("one problem: {:?}", problems.found());
        };
        assert_eq!(issue.code, IssueCode::HarnessVersionUnsupported);
        assert_eq!(
            issue.message,
            "`claude` 2.1.285 cannot run the TUI (`--tui`)"
        );
        assert_eq!(
            issue.details,
            Some(json!({"program": "claude", "version": "2.1.285", "mode": "tui"}))
        );
        assert!(steps.is_empty(), "{steps:?}");
        assert!(!problems.rerun_works());
    }

    /// Once the root rule has refused `bypass`, an owned flag that skips the permission checks
    /// gets no step to `--permission-mode bypass`, which would meet the same refusal, while an
    /// owned flag another option sets keeps its step.
    #[test]
    fn after_the_root_refusal_an_owned_bypass_flag_steps_to_no_bypass() {
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let harness = claude();
        let args: [OsString; 2] = ["--dangerously-skip-permissions".into(), "--model=x".into()];
        let options = RequestOptions {
            provider: None,
            harness_args: &args,
            output_schema: None,
            interaction: InteractionMode::Headless,
            credential: false,
        };
        let mut problems = Problems::default();
        problems.add(
            issue(
                IssueCode::BypassRequiresNonRoot,
                "refused as root".to_owned(),
                json!({}),
            ),
            [],
        );

        check_options(
            &cx,
            &options,
            (Some(&harness), Some(harness.adapter)),
            None,
            &mut problems,
        )
        .expect("no prompt to refuse");
        problems.resolve_pinned(|step| {
            Some(Remediation {
                command: CommandLine::new(["pandra"]),
                needs_user: step.needs_user,
                description: step.description.clone(),
            })
        });

        let [_, (overlap, steps)] = problems.found() else {
            panic!("two problems: {:?}", problems.found());
        };
        assert_eq!(overlap.code, IssueCode::HarnessArgsOverlap);
        let steps: Vec<_> = steps
            .iter()
            .map(|step| (step.description.as_str(), step.needs_user))
            .collect();
        assert_eq!(steps, [("set it with Pandra's own option", false)]);
    }
}
