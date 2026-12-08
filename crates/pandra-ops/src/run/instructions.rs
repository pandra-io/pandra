//! Whether an agent's instructions can replace the harness's, the check that the run preflight
//! and `agent list` share, and whether the harness takes them as written.

use pandra_config::{Location, Resolved, SetBy};
use pandra_harness::Adapter;
use pandra_package::{Escaped, INSTRUCTIONS, Package, Untrusted};
use pandra_protocol::{AddedSource, Event, InstructionsMode, IssueCode};
use serde_json::json;

use super::added::Added;
use super::plan::PreflightMode;

use crate::config::template::key;
use crate::problems::{Problems, issue};
use crate::remedy::config_command;
use crate::{Context, Remediation};

/// Runs `replace` as `append` on a harness that cannot replace its instructions (`adapter`), and
/// warns with `instructions_mode_adjusted` before a run's prompt.
pub(crate) fn run_as_harness_can(
    cx: &Context,
    adapter: Option<&dyn Adapter>,
    mode: &mut Resolved<InstructionsMode>,
    preflight: PreflightMode,
) {
    let Some(adapter) = adapter else {
        return;
    };
    if mode.value != InstructionsMode::Replace || adapter.replaces_instructions() {
        return;
    }
    mode.value = InstructionsMode::Append;
    if preflight == PreflightMode::Run {
        cx.emit(Event::Warning(issue(
            IssueCode::InstructionsModeAdjusted,
            format!(
                "{} cannot replace its built-in instructions, so the run gives the agent's \
                 instructions in append mode",
                adapter.display_name()
            ),
            json!({"requested": "replace", "applied": "append"}),
        )));
    }
}

/// Reports `instructions_missing` when `mode` is `replace` for a new session of the agent
/// `identity`, whose run gets no instructions, with the step naming it by `config_reference`.
/// Only the agent's key can set `replace` for a new session; a resume is checked by
/// [`check_resume_without_instructions`].
pub(crate) fn check_without_instructions(
    cx: &Context,
    identity: &str,
    config_reference: &str,
    mode: &Resolved<InstructionsMode>,
    problems: &mut Problems,
) {
    if mode.value == InstructionsMode::Replace
        && let SetBy::Agent { at, .. } = &mode.origin
    {
        let (issue, step) = instructions_missing(cx, identity, config_reference, at);
        problems.add(issue, [step]);
    }
}

/// Reports `instructions_missing` when `mode` is `replace` for a resume of the session `label`
/// that gets no instructions, such as after its `AGENTS.md` was emptied. No command fixes it: the
/// user restores the instructions or their source.
pub(crate) fn check_resume_without_instructions(
    label: &str,
    mode: &Resolved<InstructionsMode>,
    problems: &mut Problems,
) {
    if mode.value == InstructionsMode::Replace {
        problems.add(
            issue(
                IssueCode::InstructionsMissing,
                format!(
                    "session {}: instructions-mode is \"replace\", but the run gets no instructions",
                    Untrusted(label)
                ),
                json!({"key": "instructions-mode", "session": label}),
            ),
            [],
        );
    }
}

/// Reports `instructions_undeliverable` for each of the agent's own instructions, its package's
/// `instructions.md` and its preloaded skills, and of the Pandra-level `AGENTS.md`, whose text the
/// run's harness would not take as written in the run's interaction, naming the file. No command
/// fixes it: the user changes the text, or runs in another interaction.
pub(crate) fn check_undeliverable(package: &Package, added: &Added, problems: &mut Problems) {
    let Some(adapter) = added.adapter else {
        return;
    };
    let pandra = added
        .instructions
        .iter()
        .filter(|text| text.source == AddedSource::Pandra)
        .flat_map(|text| text.paths.iter().zip(&text.parts))
        .map(|(path, part)| (path.to_string_lossy().into_owned(), part.as_bytes()));
    let own = package
        .tree()
        .file(INSTRUCTIONS)
        .map(|file| (INSTRUCTIONS.to_owned(), file.contents()));
    let preloads = added
        .preloads
        .text
        .as_ref()
        .map(|text| ("the preloaded skills".to_owned(), text.as_bytes()));
    for (file, text) in pandra.chain(own).chain(preloads) {
        if let Some(reason) = adapter.undeliverable_instructions(text, added.interaction) {
            problems.add(
                issue(
                    IssueCode::InstructionsUndeliverable,
                    format!(
                        "{}: the harness cannot be given these instructions in this run: {reason}",
                        Escaped(&file)
                    ),
                    json!({"file": file}),
                ),
                [],
            );
        }
    }
}

/// The problem of `replace`, written at `at`, for the agent `identity`, whose package has no
/// instructions, with the step that removes the key from the file `cx` reads.
fn instructions_missing(
    cx: &Context,
    identity: &str,
    config_reference: &str,
    at: &Location,
) -> (pandra_protocol::Issue, Remediation) {
    let file = at.file.display().to_string();
    let issue = issue(
        IssueCode::InstructionsMissing,
        format!(
            "{}:{}: instructions-mode is \"replace\" for {}, but the agent has no instructions",
            Escaped(&file),
            at.line,
            Untrusted(identity)
        ),
        json!({
            "key": format!("agents.{}.instructions-mode", key(identity)),
            "file": file,
            "line": at.line,
        }),
    );
    let step = Remediation {
        command: config_command(
            cx,
            ["unset", "--agent", config_reference, "instructions-mode"],
        ),
        needs_user: false,
        description: "remove the setting, which this agent cannot use".to_owned(),
    };
    (issue, step)
}
