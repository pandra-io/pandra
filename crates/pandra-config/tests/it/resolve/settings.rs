//! The settings a run takes besides its target and layers: the permission mode, harness
//! arguments, features, instructions mode, and default model.

use std::ffi::OsString;

use pandra_config::{
    Configuration, HarnessPin, Located, Recorded, ResolveError, Resolved, RunInputs, SetBy,
    resolve_run,
};
use pandra_protocol::{
    DefaultModel, DefaultOrigin, HarnessKind, HarnessRules, InstructionsMode, PermissionMode,
};

use super::{at, config, inputs, resolve, target_by};

const PERMISSIONS: &str = r#"[defaults]
permission-mode = "bypass"

[nested]
max-depth = 3

[harnesses.claude-code]
version = "2.1.300"

[targets.t]
harness = "claude-code"
args = ["--add-dir", "/x"]
harness-features = ["other-sessions"]

[agents."a"]
permission-mode = "auto"
"#;

#[test]
fn args_features_settings_and_pin() {
    let config = config(PERMISSIONS);
    let flags = [OsString::from("--verbose")];
    let settings = resolve(
        &config,
        &RunInputs {
            target: Some("t"),
            harness_args: &flags,
            ..inputs("a")
        },
    );
    assert_eq!(
        settings.harness_args,
        [
            Resolved {
                value: OsString::from("--add-dir"),
                origin: target_by("t", 12)
            },
            Resolved {
                value: OsString::from("/x"),
                origin: target_by("t", 12)
            },
            Resolved {
                value: OsString::from("--verbose"),
                origin: SetBy::Flag("--")
            },
        ]
    );
    assert_eq!(
        settings.harness_features,
        [Resolved {
            value: "other-sessions".to_owned(),
            origin: target_by("t", 13)
        }]
    );
    assert_eq!(
        settings.harness_pin,
        Some(HarnessPin::Version(Located::new(
            "2.1.300".to_owned(),
            at(8)
        )))
    );
    assert_eq!(
        settings.secret_proxy,
        Resolved {
            value: true,
            origin: SetBy::Default
        }
    );
    assert_eq!(
        settings.nested.max_depth,
        Resolved {
            value: 3,
            origin: SetBy::File(at(5))
        }
    );
}

#[test]
fn instructions_mode_is_the_agents_key() {
    let config = config("[agents.\"a\"]\ninstructions-mode = \"replace\"\n");
    assert_eq!(
        resolve(&config, &inputs("a")).instructions_mode,
        Resolved {
            value: InstructionsMode::Replace,
            origin: SetBy::Agent {
                identity: "a".to_owned(),
                at: at(2),
            },
        }
    );
    let default = Resolved {
        value: InstructionsMode::Append,
        origin: SetBy::Default,
    };
    assert_eq!(resolve(&config, &inputs("b")).instructions_mode, default);
    assert_eq!(
        resolve_run(None, &inputs("a"))
            .expect("resolves")
            .instructions_mode,
        default
    );

    // A resume takes the mode the session recorded, whatever the configuration says now.
    let resume = |mode| RunInputs {
        resume: Some(Recorded {
            target: None,
            harness: HarnessKind::ClaudeCode,
            instructions_mode: mode,
        }),
        implicit_harness: Some(HarnessKind::ClaudeCode),
        ..inputs("a")
    };
    assert_eq!(
        resolve(&config, &resume(InstructionsMode::Append)).instructions_mode,
        Resolved {
            value: InstructionsMode::Append,
            origin: SetBy::Session,
        }
    );
    assert_eq!(
        resolve_run(None, &resume(InstructionsMode::Replace))
            .expect("resolves")
            .instructions_mode,
        Resolved {
            value: InstructionsMode::Replace,
            origin: SetBy::Session,
        }
    );
}

/// Pi's rules as the resolution needs them: an `OpenAI` key, and a provider needs a model.
const PI_RULES: &[HarnessRules] = &[crate::common::PI_RULES];

fn pi_default(provider: &str, origin: DefaultOrigin) -> DefaultModel {
    DefaultModel {
        kind: HarnessKind::Pi,
        provider: provider.to_owned(),
        model: "gpt-5".to_owned(),
        origin,
    }
}

/// A row of [`a_default_model_fills_the_plan`]: its name, the configuration, the run, the
/// defaults, and the provider and model, or a missing model.
type DefaultRow<'a> = (
    &'a str,
    &'a Configuration,
    RunInputs<'a>,
    Vec<DefaultModel>,
    Result<(Option<Resolved<String>>, Option<Resolved<String>>), ()>,
);

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of the default model's cases"
)]
fn a_default_model_fills_the_plan() {
    let host = DefaultOrigin::HostSettings("/home/user/.pi/agent/settings.json".into());
    let by = |key: &'static str, origin: &DefaultOrigin| SetBy::HarnessDefault {
        kind: HarnessKind::Pi,
        key,
        origin: origin.clone(),
    };
    let credential = config(
        "[targets.k]\nharness = \"pi\"\nenv.OPENAI_API_KEY = { secret = \"s\" }\n\n[secrets.s]\nenv = \"X\"\n",
    );
    let empty = config("");
    let resolved = |value: &str, origin: &SetBy| {
        Some(Resolved {
            value: value.to_owned(),
            origin: origin.clone(),
        })
    };
    let pi = |target: Option<&'static str>, provider, model| RunInputs {
        identity: "a",
        target,
        harness: target.is_none().then_some(HarnessKind::Pi),
        provider,
        model,
        adapters: PI_RULES,
        ..RunInputs::default()
    };
    let rows: Vec<DefaultRow<'_>> = vec![
        (
            "--provider openai and its defaults",
            &empty,
            pi(None, Some("openai"), None),
            vec![pi_default("openai", DefaultOrigin::Configuration)],
            Ok((
                resolved("openai", &SetBy::Flag("--provider")),
                resolved("gpt-5", &by("defaultModel", &DefaultOrigin::Configuration)),
            )),
        ),
        (
            "--provider openai and defaults of another provider",
            &empty,
            pi(None, Some("openai"), None),
            vec![pi_default("anthropic", DefaultOrigin::Configuration)],
            Err(()),
        ),
        (
            "a credential for openai and its defaults",
            &credential,
            pi(Some("k"), None, None),
            vec![pi_default("openai", DefaultOrigin::Configuration)],
            Ok((
                None,
                resolved("gpt-5", &by("defaultModel", &DefaultOrigin::Configuration)),
            )),
        ),
        (
            "nothing named and defaults from the host",
            &empty,
            pi(None, None, None),
            vec![pi_default("openai", host.clone())],
            Ok((
                resolved("openai", &by("defaultProvider", &host)),
                resolved("gpt-5", &by("defaultModel", &host)),
            )),
        ),
        (
            "nothing named and no defaults",
            &empty,
            pi(None, None, None),
            vec![],
            Ok((None, None)),
        ),
        (
            "--model and defaults",
            &empty,
            pi(None, None, Some("x")),
            vec![pi_default("openai", host.clone())],
            Ok((None, resolved("x", &SetBy::Flag("--model")))),
        ),
        (
            "a resume with nothing named, which keeps the conversation's model",
            &empty,
            RunInputs {
                resume: Some(Recorded {
                    target: None,
                    harness: HarnessKind::Pi,
                    instructions_mode: InstructionsMode::Append,
                }),
                ..pi(None, None, None)
            },
            vec![pi_default("openai", host.clone())],
            Ok((None, None)),
        ),
    ];
    for (name, config, request, defaults, want) in rows {
        let request = RunInputs {
            defaults: &defaults,
            ..request
        };
        let got = resolve_run(Some(config), &request)
            .map(|settings| (settings.provider, settings.model))
            .map_err(|error| {
                assert!(
                    matches!(error, ResolveError::ModelRequired { .. }),
                    "{name}: {error:?}"
                );
            });
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn permission_order() {
    let layers = [
        ("defaults", "[defaults]\npermission-mode = \"bypass\"\n"),
        ("harness", "[harnesses.pi]\npermission-mode = \"auto\"\n"),
        ("agent", "[agents.\"a\"]\npermission-mode = \"read-only\"\n"),
    ];
    let rows: [(
        &str,
        usize,
        Option<PermissionMode>,
        Resolved<PermissionMode>,
    ); 4] = [
        (
            "defaults",
            1,
            None,
            Resolved {
                value: PermissionMode::Bypass,
                origin: SetBy::Defaults(at(2)),
            },
        ),
        (
            "the harness over the defaults",
            2,
            None,
            Resolved {
                value: PermissionMode::Auto,
                origin: SetBy::Harness {
                    kind: HarnessKind::Pi,
                    at: at(4),
                },
            },
        ),
        (
            "the agent over the harness",
            3,
            None,
            Resolved {
                value: PermissionMode::ReadOnly,
                origin: SetBy::Agent {
                    identity: "a".to_owned(),
                    at: at(6),
                },
            },
        ),
        (
            "the option over the agent",
            3,
            Some(PermissionMode::Auto),
            Resolved {
                value: PermissionMode::Auto,
                origin: SetBy::Flag("--permission-mode"),
            },
        ),
    ];
    for (name, count, permission, want) in rows {
        let text: String = layers[..count].iter().map(|(_, layer)| *layer).collect();
        let config = config(&text);
        let settings = resolve(
            &config,
            &RunInputs {
                harness: Some(HarnessKind::Pi),
                permission,
                adapters: PI_RULES,
                ..inputs("a")
            },
        );
        assert_eq!(settings.permission, want, "{name}");
    }
    // Another harness's permission is not Pi's.
    let other = config("[harnesses.claude-code]\npermission-mode = \"bypass\"\n");
    let settings = resolve(
        &other,
        &RunInputs {
            harness: Some(HarnessKind::Pi),
            adapters: PI_RULES,
            ..inputs("a")
        },
    );
    assert_eq!(
        settings.permission,
        Resolved {
            value: PermissionMode::Auto,
            origin: SetBy::Default,
        }
    );
}

#[test]
fn hooks_resolve_from_the_flag_the_agent_and_defaults() {
    let defaults = "[defaults]\nhooks = false\n";
    let agent = "[defaults]\nhooks = false\n\n[agents.\"ghcr.io/acme/a\"]\nhooks = true\n";
    let inline =
        "defaults = { hooks = false }\nagents = { \"ghcr.io/acme/a\" = { hooks = true } }\n";
    let agent_origin = |line| SetBy::Agent {
        identity: "ghcr.io/acme/a".to_owned(),
        at: at(line),
    };
    let rows = [
        ("nothing", "", false, true, SetBy::Default),
        ("defaults", defaults, false, false, SetBy::Defaults(at(2))),
        (
            "defaults written inline",
            "defaults = { hooks = false }\n",
            false,
            false,
            SetBy::Defaults(at(1)),
        ),
        (
            "the agent over defaults",
            agent,
            false,
            true,
            agent_origin(5),
        ),
        (
            "the agent written inline",
            inline,
            false,
            true,
            agent_origin(2),
        ),
        (
            "the flag over the agent",
            agent,
            true,
            false,
            SetBy::Flag("--no-hooks"),
        ),
    ];
    for (name, text, no_hooks, value, origin) in rows {
        let config = config(text);
        let settings = resolve(
            &config,
            &RunInputs {
                no_hooks,
                ..inputs("ghcr.io/acme/a")
            },
        );
        assert_eq!(settings.hooks, Resolved { value, origin }, "{name}");
    }
}
