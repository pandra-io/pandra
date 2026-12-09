//! `pandra remove`: a component taken out of `pandra.toml`, chosen on a terminal or named, and
//! the lockfile brought up to date.

use std::path::Path;

use pandra_package::Untrusted;
use pandra_project::{
    ComponentRef, ComponentSelector, DEFINITION_FILE, LockMode, component_labels, select_components,
};
use pandra_protocol::{
    CommandLine, ComponentChange, ErrorCode, HookSummary, RemoveComponentsDocument, SCHEMA_VERSION,
};

use super::{flag_steps, hook, open_definition};
use crate::harness::RESERVED_ENV;
use crate::lock::{Prepinned, change, component_select_error, component_source, resolve_lockfile};
use crate::net::Net;
use crate::project::lock_project;
use crate::remedy::pandra_command;
use crate::resolve::{ResolvedAgent, resolve_in};
use crate::{Answer, Choice, Context, Interaction, OpError, Question, Remediation, Selection};

/// What `pandra remove` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveComponentsRequest {
    /// The component, or `None` to choose one on a terminal.
    pub selector: Option<ComponentSelector>,
}

/// Removes a component from `pandra.toml` in the current directory and brings `pandra.lock`
/// up to date; source files stay.
///
/// # Errors
///
/// `project_not_found`; `component_not_found` or `component_ambiguous` listing the components;
/// and the errors of updating the lockfile and writing. The first two give the step that runs
/// `agent remove` when the argument names an agent the store holds.
pub async fn remove(
    cx: &Context,
    request: RemoveComponentsRequest,
) -> Result<RemoveComponentsDocument, OpError> {
    let dir = cx.current_dir();
    let selector = request.selector.as_ref();
    let (_lock, project) = lock_project(cx, dir)
        .await
        .map_err(|error| agent_step(cx, selector, error))?;
    let definition = project.definition();
    // A hook's file is found by its path from the project's directory, as the entry writes it.
    let hook_selector = match selector {
        Some(ComponentSelector::Hook(file)) => hook::hook_command(dir, Path::new(file))
            .map(|(command, _)| ComponentSelector::Hook(command)),
        _ => None,
    };
    let selector = hook_selector.as_ref().or(selector);
    let components = match selector {
        Some(selector) => select_components(definition, selector).map_err(|error| {
            let error = flag_steps(
                cx,
                definition,
                selector,
                component_select_error(&error),
                (&["remove"], "remove"),
            );
            agent_step(cx, Some(selector), error)
        })?,
        None => vec![pick(cx, &component_labels(definition))?],
    };

    let (_text, mut edit) = open_definition(dir)?;
    // The entries of one list are removed from the last, so each index still names its entry.
    for component in components.iter().rev() {
        edit.remove(component);
    }
    let removed = components
        .iter()
        .map(|component| {
            let source = component_source(definition, component);
            ComponentChange {
                hook: hook_summary_of(definition, component),
                ..change(component, source.as_ref(), None)
            }
        })
        .collect();
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let net = Net::new(cx);
    let pinned = Prepinned::new(cx);
    let pending = Box::pin(resolve_lockfile(
        cx,
        &net,
        &edited_project,
        &LockMode::Sync,
        pinned,
    ))
    .await?;
    let update = pending
        .with_definition(dir.join(DEFINITION_FILE), edited)
        .write(cx)
        .await?;
    Ok(RemoveComponentsDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        removed,
        lockfile: update.changes,
        warnings: update.warnings,
    })
}

/// The event, matcher, and file of `component` when it is a `[[hooks]]` entry of `definition`.
fn hook_summary_of(
    definition: &pandra_project::Definition,
    component: &ComponentRef,
) -> Option<HookSummary> {
    let ComponentRef::Hook { index } = component else {
        return None;
    };
    let entry = definition.hooks().get(usize::try_from(*index).ok()?)?;
    Some(hook::entry_summary(
        entry.event,
        entry.matcher.as_ref(),
        &entry.command,
    ))
}

/// `error`, when it is `project_not_found` or `component_not_found`, with the step that removes
/// the agent `selector` names from the store, when the store holds it, for a user who typed
/// `pandra remove` meaning `pandra agent remove`. The lookup is the one `agent remove` makes of
/// a local name, a digest, or a reference with its tag or ref, so a bare OCI identity gets no step;
/// it reads the store without creating it, and a lookup that fails leaves `error` as it is.
fn agent_step(cx: &Context, selector: Option<&ComponentSelector>, error: OpError) -> OpError {
    let Some(ComponentSelector::Skill(text)) = selector else {
        return error;
    };
    if !matches!(
        error.code(),
        ErrorCode::ProjectNotFound | ErrorCode::ComponentNotFound
    ) || !matches!(
        resolve_in(&cx.for_planning(), text, None),
        Ok(ResolvedAgent::Stored(_))
    ) {
        return error;
    }
    error.with_remediation(Remediation {
        command: pandra_command(cx, ["agent", "remove", text.as_str()]),
        needs_user: false,
        description: "remove the agent from the store".to_owned(),
    })
}

/// Picks a component to remove on a terminal, or fails saying how to name one and listing them.
fn pick(cx: &Context, labels: &[(ComponentRef, String)]) -> Result<ComponentRef, OpError> {
    if labels.is_empty() {
        return Err(OpError::new(
            ErrorCode::ComponentNotFound,
            "pandra.toml has no component to remove",
        ));
    }
    if cx.interaction() != Interaction::Terminal {
        let available: Vec<String> = labels
            .iter()
            .map(|(_, label)| Untrusted(label).to_string())
            .collect();
        // One step for each kind there is, so the message stays the list alone.
        let has = |kind: fn(&ComponentRef) -> bool| labels.iter().any(|(found, _)| kind(found));
        let steps = [
            (
                has(|found| matches!(found, ComponentRef::Skill { .. })),
                &["NAME"][..],
                "remove a skill",
            ),
            (
                has(|found| matches!(found, ComponentRef::Instructions { .. })),
                &["--instructions", "SOURCE"],
                "remove instructions",
            ),
            (
                has(|found| matches!(found, ComponentRef::Prompt)),
                &["--prompt"],
                "remove the prompt",
            ),
            (
                has(|found| matches!(found, ComponentRef::Plugin { .. })),
                &["--plugin", "NAME"],
                "remove a plugin",
            ),
            (
                has(|found| matches!(found, ComponentRef::Hook { .. })),
                &["--hook", "FILE"],
                "remove a hook",
            ),
        ];
        let mut error = OpError::new(
            ErrorCode::UsageError,
            format!(
                "`remove` needs the component to remove; available: {}",
                available.join(", ")
            ),
        );
        for (_, options, description) in steps.into_iter().filter(|(present, ..)| *present) {
            error = error.with_remediation(Remediation {
                command: CommandLine::new(["pandra", "remove"].iter().chain(options).copied()),
                needs_user: false,
                description: description.to_owned(),
            });
        }
        return Err(error);
    }
    let answer = cx.prompter().ask(&Question::Select {
        message: "Which component to remove?".to_owned(),
        header: vec!["COMPONENT".to_owned()],
        choices: labels
            .iter()
            .map(|(_, label)| Choice {
                cells: vec![label.clone()],
            })
            .collect(),
        selection: Selection::One,
        cuttable: vec![0],
        checked: Vec::new(),
        kept: 0,
    })?;
    let chosen = match answer {
        Answer::Selected(indices) => indices.first().and_then(|index| labels.get(*index)),
        _ => None,
    };
    chosen
        .map(|(component, _)| component.clone())
        .ok_or_else(|| OpError::new(ErrorCode::Interrupted, "no component was chosen"))
}
