//! Which harness a run uses when neither a target nor `--harness` selects one: the supported
//! harnesses on `PATH`, else those with a managed harness; one is used, several are asked
//! about on a terminal, and with none a terminal is asked which one to install.

use pandra_config::{Configuration, HarnessPin, ResolveError, RunInputs, resolve_run};
use pandra_fs::find_program;
use pandra_harness::managed::ManagedHarnesses;
use pandra_protocol::{ErrorCode, HarnessKind, Issue, IssueCode, PermissionMode};
use serde_json::json;

use super::install::configured_pin;
use super::registry::adapter_for;
use crate::config::load::load_lenient;
use crate::config::target::{
    TargetSetRequest, TargetUseRequest, config_target_set, config_target_use,
};
use crate::prompt::{Answer, Choice, ConfirmDefault, PromptError, Question, Selection};
use crate::run::installation::{downloads_of, install_step, managed_entry, missing_reason};
use crate::run::mode::modes_text;
use crate::{Context, Interaction, OpError, Remediation};

/// Whether the caller may ask on a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    /// It may: `run`, which also offers to keep the harness picked as the default.
    Terminal,
    /// It may ask which harness, and offers to keep nothing: `sync`, which never changes the
    /// configuration.
    Choose,
    /// It may not: a dry run, which asks nothing, and the ACP endpoint, whose standard input
    /// carries the protocol.
    Never,
}

/// Where a candidate was found, as the picker shows it.
const ON_PATH: &str = "PATH";
const MANAGED: &str = "managed";
const PINNED_PATH: &str = "path";

/// The harnesses a run may use without being told: those with an adapter whose program is on
/// `PATH` or that the configuration pins, else those with a managed harness, in the order
/// of [`HarnessKind::ALL`]. No program is started to build the list, and a store that cannot be
/// read has no installation.
fn candidates(cx: &Context, config: Option<&Configuration>) -> Vec<HarnessKind> {
    let with_adapter = || {
        HarnessKind::ALL
            .into_iter()
            .filter_map(|kind| adapter_for(kind).map(|adapter| (kind, adapter)))
    };
    let on_path: Vec<HarnessKind> = with_adapter()
        .filter(|(kind, adapter)| {
            // A pin is the choice of that harness, which a run downloads on first use.
            configured_pin(config, *kind).is_some()
                || find_program(adapter.program_name(), cx.env_vars()).is_some()
        })
        .map(|(kind, _)| kind)
        .collect();
    if !on_path.is_empty() {
        return on_path;
    }
    let store = ManagedHarnesses::new(cx.dirs());
    with_adapter()
        .filter(|(kind, adapter)| {
            store
                .list(*kind, managed_entry(*adapter), None)
                .is_ok_and(|found| !found.is_empty())
        })
        .map(|(kind, _)| kind)
        .collect()
}

/// The harness of a listing that never asks, such as `agent list`, chosen as a run that cannot
/// ask chooses it ([`choose_harness`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    /// The only candidate; with none, the first harness with an adapter, standing in for a
    /// missing one; with several, the first, standing in for the other checks.
    pub(crate) implicit: Implicit,
    /// With several candidates, the run's `harness_ambiguous` as an issue: no harness is chosen.
    pub(crate) ambiguous: Option<Issue>,
    /// With several candidates, the ones after `implicit`; otherwise empty.
    pub(crate) others: Vec<Implicit>,
}

/// The harness a run that cannot ask would take when nothing selects one ([`Listed`]).
pub(crate) fn listed_harness(cx: &Context, config: Option<&Configuration>) -> Listed {
    let found = candidates(cx, config);
    match found.as_slice() {
        [] => Listed {
            implicit: stand_in(),
            ambiguous: None,
            others: Vec::new(),
        },
        [only] => Listed {
            implicit: self::found(*only),
            ambiguous: None,
            others: Vec::new(),
        },
        [first, others @ ..] => {
            let error = ambiguous(&found);
            Listed {
                implicit: self::found(*first),
                ambiguous: Some(Issue {
                    code: IssueCode::HarnessAmbiguous,
                    message: error.message().to_owned(),
                    details: error.details().cloned(),
                }),
                others: others.iter().copied().map(self::found).collect(),
            }
        }
    }
}

/// The first harness with an adapter, standing in for a missing one.
fn stand_in() -> Implicit {
    Implicit {
        kind: HarnessKind::ALL
            .into_iter()
            .find(|kind| adapter_for(*kind).is_some())
            .expect("the build has an adapter"),
        missing: true,
        install: false,
    }
}

/// The harness among `candidates`: the only one; with several, the one picked on a terminal
/// (and, if the person says so, saved as the default target); with none, the one picked on a
/// terminal to install, which the caller installs once its checks pass ([`Implicit::install`]).
///
/// # Errors
///
/// `harness_ambiguous` with the candidates in `details.candidates` when several cannot be asked
/// about, and `preflight_failed` with the issue `harness_not_found` when none is installed and
/// none can be installed now; neither carries steps, which the caller adds for its command. The
/// errors of saving the default.
async fn choose_harness(
    cx: &Context,
    candidates: &[HarnessKind],
    ask: Ask,
) -> Result<Implicit, OpError> {
    let asking = ask != Ask::Never && cx.interaction() == Interaction::Terminal;
    match candidates {
        [] if asking => install_one(cx),
        [_, _, ..] if asking => pick(cx, candidates, ask).await.map(found),
        _ => unasked(candidates),
    }
}

/// The harness among `candidates` when nothing can be asked: the only one, else the errors of
/// [`choose_harness`].
fn unasked(candidates: &[HarnessKind]) -> Result<Implicit, OpError> {
    match candidates {
        [only] => Ok(found(*only)),
        [] => Err(not_found()),
        several => Err(ambiguous(several)),
    }
}

/// An installed harness that was chosen.
fn found(kind: HarnessKind) -> Implicit {
    Implicit {
        kind,
        missing: false,
        install: false,
    }
}

/// The placeholder a step writes for the harness the user chooses, as in `--harness HARNESS`.
pub(crate) const HARNESS_PLACEHOLDER: &str = "HARNESS";

/// `harness_ambiguous` for `candidates`.
fn ambiguous(candidates: &[HarnessKind]) -> OpError {
    let names: Vec<&str> = candidates.iter().map(|kind| kind.as_str()).collect();
    OpError::new(
        ErrorCode::HarnessAmbiguous,
        format!(
            "several harnesses are installed ({}); choose one with --harness",
            names.join(", ")
        ),
    )
    .with_details(json!({ "candidates": names }))
}

/// `preflight_failed` with the issue `harness_not_found`.
fn not_found() -> OpError {
    let message = "no harness is installed";
    OpError::new(ErrorCode::PreflightFailed, message).with_issue(Issue {
        code: IssueCode::HarnessNotFound,
        message: message.to_owned(),
        details: None,
    })
}

/// [`not_found`] where one of `candidates` can be installed: it names them in its issue's message
/// and in its `details.candidates`, for a step with `--harness HARNESS`.
pub(crate) fn none_installed(candidates: &[HarnessKind]) -> OpError {
    let names: Vec<&str> = candidates.iter().map(|kind| kind.as_str()).collect();
    let message = format!(
        "no harness is installed; choose one to install with --harness ({})",
        names.join(", ")
    );
    OpError::new(ErrorCode::PreflightFailed, message.clone()).with_issue(Issue {
        code: IssueCode::HarnessNotFound,
        message,
        details: Some(json!({ "candidates": names })),
    })
}

/// How a picker shows `kind`: its name, and the modes it runs in when `auto` is not among them.
pub(crate) fn label(kind: HarnessKind) -> String {
    match adapter_for(kind).map(|adapter| adapter.rules().permission_modes) {
        Some(modes) if !modes.contains(&PermissionMode::Auto) => {
            format!("{kind} (runs in {})", modes_text(modes))
        }
        _ => kind.as_str().to_owned(),
    }
}

/// The harnesses Pandra can install, in order.
pub(crate) fn installable() -> Vec<HarnessKind> {
    HarnessKind::ALL
        .into_iter()
        .filter(|kind| adapter_for(*kind).and_then(|a| a.releases()).is_some())
        .collect()
}

/// Asks which harness to install: the answer is the decision, so the run installs its newest
/// stable release once its checks pass, and asks nothing more. Offline or with `[harnesses]
/// downloads = "manual"` nothing is asked.
fn install_one(cx: &Context) -> Result<Implicit, OpError> {
    let config = load_lenient(cx)?;
    let choices = installable();
    if choices.is_empty() || missing_reason(cx, downloads_of(config.configuration())).is_some() {
        return Err(not_found());
    }
    let question = Question::Select {
        message: "No harness is installed. Which one should Pandra install?".to_owned(),
        header: vec!["HARNESS".to_owned()],
        choices: choices
            .iter()
            .map(|kind| Choice {
                cells: vec![label(*kind)],
            })
            .collect(),
        selection: Selection::One,
        cuttable: vec![0],
        checked: Vec::new(),
        kept: 0,
    };
    let Some(kind) = selected(cx, &question, &choices)? else {
        return Err(not_found());
    };
    Ok(Implicit {
        kind,
        missing: false,
        install: true,
    })
}

/// Asks which of `candidates` to use, then, for `run` ([`Ask::Terminal`]), whether to keep it as
/// the default.
async fn pick(cx: &Context, candidates: &[HarnessKind], ask: Ask) -> Result<HarnessKind, OpError> {
    let config = load_lenient(cx)?;
    let config = config.configuration();
    let question = Question::Select {
        message: if ask == Ask::Choose {
            "Several harnesses are installed. Which one should Pandra prepare for?"
        } else {
            "Several harnesses are installed. Which one should this run use?"
        }
        .to_owned(),
        header: vec!["HARNESS".to_owned(), "SOURCE".to_owned()],
        choices: candidates
            .iter()
            .map(|kind| Choice {
                cells: vec![label(*kind), source(cx, config, *kind).to_owned()],
            })
            .collect(),
        selection: Selection::One,
        cuttable: vec![1],
        checked: Vec::new(),
        kept: 0,
    };
    let Some(kind) = selected(cx, &question, candidates)? else {
        return Err(ambiguous(candidates));
    };
    // The default is a target in the configuration file, so without one nothing is asked.
    if ask == Ask::Terminal && cx.require_config_file().is_ok() {
        let keep = Question::Confirm {
            message: format!("Use {kind} by default from now on?"),
            default: ConfirmDefault::No,
        };
        match cx.prompter().ask(&keep) {
            Ok(Answer::Yes) => save_default(cx, kind).await?,
            Ok(Answer::Cancelled | Answer::Back) => {
                return Err(OpError::new(
                    ErrorCode::Interrupted,
                    "cancelled; no default was saved",
                ));
            }
            Ok(_) | Err(_) => {}
        }
    }
    Ok(kind)
}

/// Where a run of `kind` finds it, as `harness list` names the sources: a pinned path, a pinned
/// version (managed), the program on `PATH`, else a managed harness.
fn source(cx: &Context, config: Option<&Configuration>, kind: HarnessKind) -> &'static str {
    let on_path = || {
        adapter_for(kind)
            .is_some_and(|adapter| find_program(adapter.program_name(), cx.env_vars()).is_some())
    };
    match configured_pin(config, kind) {
        Some(HarnessPin::Path(_)) => PINNED_PATH,
        None if on_path() => ON_PATH,
        Some(HarnessPin::Version(_)) | None => MANAGED,
    }
}

/// The kind the person picked from `question`, `None` when nobody answered.
///
/// # Errors
///
/// `interrupted` when the person cancelled the question.
fn selected(
    cx: &Context,
    question: &Question,
    kinds: &[HarnessKind],
) -> Result<Option<HarnessKind>, OpError> {
    match cx.prompter().ask(question) {
        Ok(Answer::Selected(picked)) => Ok(picked.first().and_then(|i| kinds.get(*i)).copied()),
        Ok(Answer::Cancelled | Answer::Back) => Err(OpError::new(
            ErrorCode::Interrupted,
            "no harness was chosen",
        )),
        Ok(_) | Err(PromptError::NotInteractive) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The name of a target saved for `kind`: the harness's name, or the first of `<name>-default`,
/// `<name>-default-2`, and so on that no target of `config` has.
///
/// # Panics
///
/// Never: it tries one more name than `config` has targets, so one is free.
pub fn default_target_name(config: Option<&Configuration>, kind: HarnessKind) -> String {
    let taken = |name: &str| config.is_some_and(|config| config.targets.contains_key(name));
    // One more name than there are targets, so one is free.
    let targets = config.map_or(0, |config| config.targets.len());
    std::iter::once(kind.as_str().to_owned())
        .chain(std::iter::once(format!("{kind}-default")))
        .chain((2..=targets + 1).map(|n| format!("{kind}-default-{n}")))
        .find(|name| !taken(name))
        .expect("more names than targets")
}

/// [`default_target_name`] of `kind` for the file as it is now: the name a frontend offers for a
/// new target of `kind`.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that cannot be parsed.
pub fn proposed_target_name(cx: &Context, kind: HarnessKind) -> Result<String, OpError> {
    let config = load_lenient(cx)?;
    Ok(default_target_name(config.configuration(), kind))
}

/// Writes a target of `kind` named by [`default_target_name`] and makes it every run's default.
async fn save_default(cx: &Context, kind: HarnessKind) -> Result<(), OpError> {
    let config = load_lenient(cx)?;
    let name = default_target_name(config.configuration(), kind);
    // Boxed: a target's save would otherwise grow the future of every run that asks.
    Box::pin(config_target_set(
        cx,
        TargetSetRequest {
            name: name.clone(),
            harness: Some(kind),
            ..TargetSetRequest::default()
        },
    ))
    .await?;
    Box::pin(config_target_use(
        cx,
        TargetUseRequest { name, agent: None },
    ))
    .await?;
    Ok(())
}

/// The harness of a run that neither a target nor `--harness` selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Implicit {
    /// The harness; with `missing`, the one that stands in for the checks.
    pub(crate) kind: HarnessKind,
    /// None is installed and none could be installed now: the run lists [`missing_problem`]
    /// instead of `kind`'s installation.
    pub(crate) missing: bool,
    /// The person picked `kind` to install: the run installs its newest stable release once its
    /// checks pass, without another question.
    pub(crate) install: bool,
}

/// The problem of a run with no harness installed: `harness_not_found`, naming each harness
/// Pandra installs, with one install step whose `HARNESS` the user picks.
pub(crate) fn missing_problem(cx: &Context) -> (Issue, Vec<Remediation>) {
    let kinds = installable();
    let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
    let labels: Vec<String> = kinds.iter().map(|kind| label(*kind)).collect();
    let issue = Issue {
        code: IssueCode::HarnessNotFound,
        message: format!(
            "no harness is installed; Pandra can install {}",
            labels.join(", ")
        ),
        details: Some(json!({ "harnesses": names })),
    };
    let step = install_step(cx, HARNESS_PLACEHOLDER, None, None, "install one of them");
    (issue, vec![step])
}

/// The harness a run of `inputs`, whose implicit harness is unset, takes when neither a target
/// nor `--harness` selects one; `None` when one does. `ask` says whether a terminal is asked. With no candidate
/// that can be had now, the harness is missing and the first harness with an adapter stands in
/// for the checks. A `--target` that names nothing, which the preflight reports, asks nothing
/// and takes the harness [`listed_harness`] gives. `run_with` is the run's command on one
/// harness, which `harness_ambiguous` lists per candidate.
///
/// # Errors
///
/// As [`choose_harness`], with `harness_ambiguous` ending with `run_with`, the run's command with
/// `--harness HARNESS`.
pub(crate) async fn implicit_run_harness(
    cx: &Context,
    config: Option<&Configuration>,
    inputs: &RunInputs<'_>,
    ask: Ask,
    run_with: impl FnOnce() -> Remediation,
) -> Result<Option<Implicit>, OpError> {
    let selects = match resolve_run(config, inputs) {
        Ok(settings) => settings.harness().is_some(),
        // A target that names nothing is the person's choice of harness, misspelled: the
        // preflight reports it, so nothing is asked, and the checks go on with the harness a
        // listing shows, unless `--harness` selects one.
        Err(ResolveError::TargetNotFound { .. }) if inputs.harness.is_none() => {
            return Ok(Some(listed_harness(cx, config).implicit));
        }
        // The preflight reports the conflict itself.
        Err(_) => true,
    };
    if selects {
        return Ok(None);
    }
    let found = candidates(cx, config);
    match choose_harness(cx, &found, ask).await {
        Ok(chosen) => Ok(Some(chosen)),
        Err(error) if error.code() == ErrorCode::PreflightFailed => Ok(Some(stand_in())),
        Err(error) if error.code() == ErrorCode::HarnessAmbiguous => {
            Err(error.with_remediation(run_with()))
        }
        Err(error) => Err(error),
    }
}
