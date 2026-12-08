//! The hooks a run gives its harness, what the run and its dry run say about them, and the check
//! that the harness can deliver every event they use.

use std::collections::BTreeMap;

use pandra_config::{Resolved, RunSettings};
use pandra_package::{Hook, HookEvent, Package, Untrusted};
use pandra_protocol::{Event, IssueCode, Planned, PlannedHooks};
use serde_json::{Value, json};

use super::dry_run::origin;
use super::plan::RunPlan;
use crate::Context;

use crate::approval::text::hook_summary;
use crate::config::template::key;
use crate::problems::{PinnedChange, PinnedStep, Problems, issue};

/// The hooks a run of `package` gives the harness: the package's, or none when `settings` turn them
/// off. The prepare and the launch both read them here, so the harness's settings and the
/// generation's wrappers agree.
pub(crate) fn run_hooks<'a>(package: &'a Package, settings: &RunSettings) -> &'a [Hook] {
    if settings.hooks.value {
        &package.manifest().hooks
    } else {
        &[]
    }
}

/// Says that the hooks of `plan`'s package do not run, when its settings turn them off, with
/// each hook under `-v`.
pub(super) fn hooks_off(cx: &Context, plan: &RunPlan) {
    let hooks = &plan.agent.package().manifest().hooks;
    if plan.settings.hooks.value || hooks.is_empty() {
        return;
    }
    let lines = if cx.verbosity() > 0 {
        hooks.iter().map(|hook| hook_summary(hook).line()).collect()
    } else {
        Vec::new()
    };
    cx.emit(Event::HooksOff {
        count: hooks.len(),
        hooks: lines,
    });
}

/// Marks `hooks: false` in the environment's `identity` when `settings` turn off the hooks of a
/// package that has some, so such a run gets an environment of its own, whose generation has no
/// wrappers; every other run's identity stays as it was.
pub(super) fn mark_hooks_off(
    package: &Package,
    settings: &RunSettings,
    identity: &mut BTreeMap<String, Value>,
) {
    if !settings.hooks.value && !package.manifest().hooks.is_empty() {
        identity.insert("hooks".to_owned(), Value::Bool(false));
    }
}

/// Whether the run would run the agent's hooks, and the hooks themselves.
pub(super) fn planned_hooks(settings: &RunSettings, hooks: &[Hook]) -> Planned<PlannedHooks> {
    Planned {
        value: PlannedHooks {
            on: settings.hooks.value,
            hooks: hooks.iter().map(hook_summary).collect(),
        },
        origin: origin(&settings.hooks.origin),
    }
}

/// Adds a `hook_event_unsupported` problem for each of `hooks` whose event `harness` does not
/// deliver (`delivered`), while the run's `hooks` setting has them on. Each names the hook and the harness, and the
/// settings that turn the hooks of the agent `identity` off for every run; its step is the run
/// again with `--no-hooks`.
pub(crate) fn check_hooks(
    harness: &str,
    delivered: &[HookEvent],
    hooks: &[Hook],
    setting: &Resolved<bool>,
    identity: &str,
    problems: &mut Problems,
) {
    if !setting.value {
        return;
    }
    for hook in hooks.iter().filter(|hook| !delivered.contains(&hook.event)) {
        let line = hook_summary(hook).line();
        // The identity is the user's own reference, written as the TOML key the file takes.
        let message = format!(
            "{harness} does not deliver the event of the hook {}; to turn the agent's hooks off for every run, set hooks = false under [agents.{}], or under [defaults] for every agent",
            Untrusted(&line),
            key(identity),
        );
        let details = json!({
            "harness": harness,
            "event": hook.event.as_str(),
            "hook": line,
        });
        problems.add_pinned(
            issue(IssueCode::HookEventUnsupported, message, details),
            vec![PinnedStep {
                change: PinnedChange::NoHooks,
                needs_user: false,
                description: "run without the agent's hooks".to_owned(),
            }],
        );
    }
}

#[cfg(test)]
mod tests {
    use pandra_config::SetBy;
    use pandra_package::{HookRun, PackagePath};
    use pandra_protocol::{InteractionMode, Issue};
    use pandra_test_support::{TempDir, hermetic_env};

    use super::*;
    use crate::run::plan::{PinnedOptions, PinnedPrompt, PreflightMode, pinned_command};
    use crate::run::{RemoveOnExit, RunOptions};
    use crate::testing::ContextBuilder;

    const ALL: &[HookEvent] = &[HookEvent::SessionStart, HookEvent::PreToolUse];

    fn hook(event: HookEvent, path: &str) -> Hook {
        Hook {
            event,
            matcher: None,
            run: HookRun::File(PackagePath::try_new(path).expect("a package path")),
            timeout: None,
        }
    }

    const ON: Resolved<bool> = Resolved {
        value: true,
        origin: SetBy::Default,
    };

    /// The name of a row, the verb, the pinned target, the interaction, and the steps' words.
    type StepRow<'a> = (
        &'a str,
        &'a str,
        &'a str,
        InteractionMode,
        &'a [&'a [&'a str]],
    );

    fn issues(hooks: &[Hook], setting: &Resolved<bool>) -> Vec<Issue> {
        let mut problems = Problems::default();
        check_hooks("Pi", ALL, hooks, setting, "ghcr.io/acme/a", &mut problems);
        problems.into_issues()
    }

    #[test]
    fn an_undelivered_event_is_a_problem() {
        let stop = hook(HookEvent::Stop, "hooks/agents/a/stop.sh");
        let prompt = hook(HookEvent::UserPromptSubmit, "hooks/agents/a/prompt.sh");
        let start = hook(HookEvent::SessionStart, "hooks/agents/a/start.sh");
        let one = issues(std::slice::from_ref(&stop), &ON);
        assert_eq!(
            one.iter().map(|issue| issue.code).collect::<Vec<_>>(),
            [IssueCode::HookEventUnsupported]
        );
        assert_eq!(
            one[0].message,
            "Pi does not deliver the event of the hook Stop runs hooks/agents/a/stop.sh; to turn the agent's hooks off for every run, set hooks = false under [agents.\"ghcr.io/acme/a\"], or under [defaults] for every agent"
        );
        let two = issues(&[stop.clone(), start.clone(), prompt], &ON);
        assert_eq!(two.len(), 2, "{two:?}");
        assert!(
            two[1]
                .message
                .contains("UserPromptSubmit runs hooks/agents/a/prompt.sh")
        );
        assert_eq!(
            issues(
                std::slice::from_ref(&stop),
                &Resolved {
                    value: false,
                    origin: SetBy::Flag("--no-hooks"),
                },
            ),
            []
        );
        assert_eq!(issues(&[start], &ON), []);
    }

    #[test]
    fn the_step_reruns_without_hooks() {
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let options = RunOptions {
            model: Some("m".to_owned()),
            ..RunOptions::default()
        };
        let rows: [StepRow<'_>; 3] = [
            (
                "run",
                "run",
                "agent",
                InteractionMode::Headless,
                &[&[
                    "pandra",
                    "run",
                    "agent",
                    "--model",
                    "m",
                    "--no-hooks",
                    "--headless",
                    "--prompt",
                    "hi",
                ]],
            ),
            (
                "resume",
                "resume",
                "s",
                InteractionMode::Headless,
                &[&[
                    "pandra",
                    "resume",
                    "s",
                    "--model",
                    "m",
                    "--no-hooks",
                    "--headless",
                    "--prompt",
                    "hi",
                ]],
            ),
            // An ACP client starts the endpoint and retries its own request, so a command that
            // starts another endpoint fixes nothing: the message names the settings.
            ("an ACP session", "run", "agent", InteractionMode::Acp, &[]),
        ];
        for (name, verb, target, interaction, want) in rows {
            let pinned = pinned_command(
                &cx,
                verb,
                target,
                PinnedOptions {
                    workspace: None,
                    output_schema: None,
                    provider: None,
                    target: None,
                    harness: None,
                    interaction,
                    prompt: Some(PinnedPrompt::Text("hi")),
                    prompt_append: &[],
                    mode: PreflightMode::Run,
                    name: None,
                    remove: RemoveOnExit::Keep,
                    harness_args: &[],
                    options: &options,
                },
            );
            let mut problems = Problems::default();
            let stop = hook(HookEvent::Stop, "hooks/agents/a/stop.sh");
            check_hooks("Pi", ALL, &[stop], &ON, "a", &mut problems);
            problems
                .resolve_pinned(|step| pinned.takes(step.change).then(|| step.resolve(&pinned)));
            let found = problems.into_found();
            let commands: Vec<&[String]> =
                found[0].1.iter().map(|step| step.command.args()).collect();
            assert_eq!(commands, want, "{name}");
        }
    }
}
