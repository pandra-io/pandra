//! The steps that give a run's harness a login: its own sign-in, started by `pandra harness
//! login`, or a target with an API key.

use std::collections::BTreeSet;

use pandra_config::RunSettings;
use pandra_harness::{Adapter, SignInProvider, UnusableKeyFix};
use pandra_protocol::{CommandLine, Event, Issue, IssueCode, LoginMethod};
use serde_json::json;

use crate::problems::{PinnedChange, PinnedStep};
use crate::remedy::{config_command, option_args, pandra_command_elsewhere};
use crate::run::plan::PinnedCommand;
use crate::{Context, Remediation};

/// What the steps that give a run's harness a login are made of, built where the
/// configuration file's options are known.
#[derive(Debug, Clone)]
pub(crate) struct LoginSteps {
    /// `pandra harness login NAME`, with `--provider` and the run's provider, or `PROVIDER`,
    /// for a harness whose sign-in names a provider.
    pub(crate) harness_login: CommandLine,
    /// The step that writes a target with an API key.
    pub(crate) target: Remediation,
    /// The arguments of `target`'s command after `pandra config`.
    pub(crate) target_args: Vec<String>,
    /// The harness's kind and display name, which the step that turns its secret proxy off
    /// names.
    pub(crate) harness: (&'static str, &'static str),
}

impl LoginSteps {
    pub(crate) fn new(cx: &Context, adapter: &dyn Adapter, settings: &RunSettings) -> LoginSteps {
        let mut args = vec![
            "harness".to_owned(),
            "login".to_owned(),
            adapter.kind().as_str().to_owned(),
        ];
        if adapter.sign_in().provider == SignInProvider::Required {
            let provider = settings.provider.as_ref().map(|p| p.value.as_str());
            args.extend(option_args("--provider", provider.unwrap_or("PROVIDER")));
        }
        let target_args = target_args(adapter, settings);
        LoginSteps {
            // The user runs it in a shell of their own, which may not choose the same file.
            harness_login: pandra_command_elsewhere(cx, args),
            target: target_remediation(cx, target_args.clone()),
            target_args,
            harness: (adapter.kind().as_str(), adapter.display_name()),
        }
    }

    /// Signing in, described by `description`, then `again` when given, then the target, then
    /// the run on it when `pinned` takes `--target`.
    pub(crate) fn steps(
        &self,
        description: &str,
        again: Option<Remediation>,
        pinned: &PinnedCommand,
    ) -> Vec<Remediation> {
        let sign_in = Remediation {
            command: self.harness_login.clone(),
            needs_user: true,
            description: description.to_owned(),
        };
        std::iter::once(sign_in)
            .chain(again)
            .chain([self.target.clone()])
            .chain(on_target_step(pinned))
            .collect()
    }

    /// The steps of the warning that a key the harness keeps is not used: a target that holds
    /// the key; the target's base URL when `fix` names one; the secret proxy off for the
    /// harness when `fix` asks for it; then the run on the target when `pinned` takes
    /// `--target`.
    pub(crate) fn unusable_key_steps(
        &self,
        cx: &Context,
        fix: UnusableKeyFix,
        pinned: &PinnedCommand,
    ) -> Vec<Remediation> {
        let target = Remediation {
            command: config_command(cx, self.target_args.clone()),
            needs_user: true,
            description: "keep the key in a target instead".to_owned(),
        };
        let base_url = fix.base_url.map(|variable| Remediation {
            command: config_command(
                cx,
                [
                    "set".to_owned(),
                    "--target".to_owned(),
                    "NAME".to_owned(),
                    format!("env.{variable}"),
                    "URL".to_owned(),
                ],
            ),
            needs_user: true,
            description: "give the target your base URL".to_owned(),
        });
        let (kind, display_name) = self.harness;
        let proxy_off = fix.proxy_off.then(|| Remediation {
            command: config_command(
                cx,
                [
                    "set".to_owned(),
                    format!("harnesses.{kind}.secret-proxy"),
                    "false".to_owned(),
                ],
            ),
            needs_user: true,
            description: format!("turn the secret proxy off for {display_name}"),
        });
        std::iter::once(target)
            .chain(base_url)
            .chain(proxy_off)
            .chain(on_target_step(pinned))
            .collect()
    }

    /// Emits the warning `code` about the harness's login, with `steps` as its remediation.
    pub(crate) fn warn(
        &self,
        cx: &Context,
        code: IssueCode,
        message: String,
        steps: &[Remediation],
    ) {
        let steps: Vec<_> = steps.iter().map(Remediation::step).collect();
        cx.emit(Event::Warning(Issue {
            code,
            message,
            details: Some(json!({ "harness": self.harness.0, "remediation": steps })),
        }));
    }
}

/// The run on the target the user writes, when `pinned` takes `--target`.
fn on_target_step(pinned: &PinnedCommand) -> Option<Remediation> {
    pinned.takes(PinnedChange::Target).then(|| {
        PinnedStep {
            change: PinnedChange::Target,
            needs_user: true,
            description: "run with that target".to_owned(),
        }
        .resolve(pinned)
    })
}

/// The step that writes a target with an API key for `adapter`'s harness.
pub(crate) fn target_step(
    cx: &Context,
    adapter: &dyn Adapter,
    settings: &RunSettings,
) -> Remediation {
    target_remediation(cx, target_args(adapter, settings))
}

fn target_remediation(cx: &Context, args: Vec<String>) -> Remediation {
    Remediation {
        command: config_command(cx, args),
        needs_user: true,
        description: "use a target with an API key".to_owned(),
    }
}

/// The arguments after `pandra config` that write a target with an API key for `adapter`'s
/// harness, with the run's provider and model where the target needs them.
fn target_args(adapter: &dyn Adapter, settings: &RunSettings) -> Vec<String> {
    let mut args: Vec<String> = [
        "target",
        "set",
        "NAME",
        "--harness",
        adapter.kind().as_str(),
    ]
    .map(str::to_owned)
    .to_vec();
    let rules = adapter.rules();
    let providers: BTreeSet<&str> = rules
        .credential_methods
        .iter()
        .map(|method| method.provider)
        .collect();
    let provider = settings.provider.as_ref().map(|p| p.value.as_str());
    if providers.len() > 1 {
        let with_key = provider.filter(|provider| {
            rules
                .credential_methods
                .iter()
                .any(|method| method.provider == *provider && method.method == LoginMethod::ApiKey)
        });
        args.extend([
            "--provider".to_owned(),
            with_key.unwrap_or("PROVIDER").to_owned(),
        ]);
    }
    if rules.provider_requires_model {
        let model = settings
            .model
            .as_ref()
            .map_or("MODEL", |m| m.value.as_str());
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    args.extend(["--login", "api-key", "--secret", "SECRET"].map(str::to_owned));
    args
}
