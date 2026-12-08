//! `pandra config target set`, `use`, `list`, and `remove` on the specification's example.

use std::fs;

use crate::config_common;

use config_common::{EXAMPLE, Setup, block_on, example_with, force_step, steps};
use pandra_ops::{
    Context, ContextOptions, Force, OpError, TargetRemoveRequest, TargetSetRequest,
    TargetUnuseRequest, TargetUseRequest, config_target_ls, config_target_rm, config_target_set,
    config_target_unuse, config_target_use,
};
use pandra_protocol::{
    Effort, ErrorCode, HarnessKind, Identity, LoginMethod, SecretName, ShownCredential,
    TargetSetDocument, WriteAction,
};

fn request(name: &str) -> TargetSetRequest {
    TargetSetRequest {
        name: name.to_owned(),
        harness: None,
        provider: None,
        model: None,
        effort: None,
        args: None,
        harness_features: None,
        login: None,
        base_url: None,
        secret: None,
    }
}

fn target_set(cx: &Context, request: TargetSetRequest) -> Result<TargetSetDocument, OpError> {
    block_on(config_target_set(cx, request))
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
#[expect(clippy::too_many_lines, reason = "one target, changed step by step")]
fn creates_and_merges() {
    let setup = Setup::new(EXAMPLE);
    let cx = setup.cx();
    let created = target_set(
        &cx,
        TargetSetRequest {
            harness: Some(HarnessKind::ClaudeCode),
            model: Some("m".to_owned()),
            login: Some(LoginMethod::Subscription),
            secret: Some(SecretName::try_new("claude-work-token").expect("a name")),
            ..request("work")
        },
    )
    .expect("create");
    assert!(created.created);
    // The new target follows the example's other targets.
    let with = |work: &str| {
        EXAMPLE.replacen(
            "[harnesses.claude-code.env]",
            &format!("{work}\n[harnesses.claude-code.env]"),
            1,
        )
    };
    let mut work = "[targets.work]\nharness = \"claude-code\"\nmodel = \"m\"\nenv.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\n".to_owned();
    assert_eq!(setup.text(), with(&work));
    assert_eq!(
        created.target.credential,
        Some(ShownCredential {
            login: LoginMethod::Subscription,
            provider: "anthropic".to_owned(),
            variable: "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
            secret: "claude-work-token".to_owned()
        })
    );

    target_set(
        &cx,
        TargetSetRequest {
            effort: Some(Effort::High),
            ..request("work")
        },
    )
    .expect("merge");
    work.push_str("effort = \"high\"\n");
    assert_eq!(setup.text(), with(&work));

    let changed = target_set(
        &cx,
        TargetSetRequest {
            harness: Some(HarnessKind::Codex),
            ..request("work")
        },
    )
    .expect("a change of harness keeps the other keys");
    work = work.replace(
        "[targets.work]\nharness = \"claude-code\"",
        "[targets.work]\nharness = \"codex\"",
    );
    assert_eq!(setup.text(), with(&work));
    assert!(!changed.created);
    assert_eq!(changed.action, WriteAction::Set);

    target_set(
        &cx,
        TargetSetRequest {
            args: Some(strings(&["--a"])),
            ..request("work")
        },
    )
    .expect("args");
    target_set(
        &cx,
        TargetSetRequest {
            args: Some(strings(&["--add-dir", "/x"])),
            ..request("work")
        },
    )
    .expect("args replaced");
    work.push_str("args = [\"--add-dir\", \"/x\"]\n");
    assert_eq!(setup.text(), with(&work));

    // A credential of the other kind replaces the one the target had.
    target_set(
        &cx,
        TargetSetRequest {
            harness: Some(HarnessKind::ClaudeCode),
            login: Some(LoginMethod::ApiKey),
            secret: Some(SecretName::try_new("claude-work-token").expect("a name")),
            ..request("work")
        },
    )
    .expect("switch the credential");
    assert!(
        setup
            .text()
            .contains("env.ANTHROPIC_API_KEY = { secret = \"claude-work-token\" }")
    );
    assert_eq!(
        setup.text().matches("env.CLAUDE_CODE_OAUTH_TOKEN").count(),
        1,
        "only claude-work's token is left"
    );

    let setup = Setup::new(EXAMPLE);
    target_set(
        &setup.cx(),
        TargetSetRequest {
            harness_features: Some(strings(&["other-sessions", "account-skills"])),
            ..request("claude-work")
        },
    )
    .expect("features");
    assert_eq!(
        setup.text(),
        example_with(
            "env.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\n",
            "env.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\nharness-features = [\"other-sessions\", \"account-skills\"]\n",
        )
    );

    let error = target_set(&setup.cx(), request("new"))
        .expect_err("no harness")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "creating a target needs --harness (claude-code, codex, pi, antigravity)"
    );
}

#[test]
fn use_sets_defaults_or_agent() {
    let setup = Setup::new(EXAMPLE);
    let cx = setup.cx();
    let document = block_on(config_target_use(
        &cx,
        TargetUseRequest {
            name: "claude-work".to_owned(),
            agent: None,
        },
    ))
    .expect("use");
    assert_eq!(document.previous.as_deref(), Some("claude"));
    assert_eq!(
        setup.text(),
        example_with("target = \"claude\"\n", "target = \"claude-work\"\n")
    );

    let setup = Setup::new(EXAMPLE);
    setup.hold(&[Identity::Oci("ghcr.io/acme/notifier".to_owned())]);
    let document = block_on(config_target_use(
        &setup.cx(),
        TargetUseRequest {
            name: "claude".to_owned(),
            agent: Some("ghcr.io/acme/notifier:1.0.0".to_owned()),
        },
    ))
    .expect("use for an agent");
    assert_eq!(document.agent.as_deref(), Some("ghcr.io/acme/notifier"));
    assert_eq!(document.previous.as_deref(), Some("claude-work"));
    assert_eq!(
        setup.text(),
        example_with(
            "[agents.\"ghcr.io/acme/notifier\"]\ntarget = \"claude-work\"",
            "[agents.\"ghcr.io/acme/notifier\"]\ntarget = \"claude\"",
        )
    );

    // An unknown name is a wrong argument, not a broken file, and nothing is written; the
    // inline form of the table defines a target too.
    for text in [
        EXAMPLE,
        "targets = { work = { harness = \"claude-code\" } }\n",
    ] {
        let setup = Setup::new(text);
        let error = block_on(config_target_use(
            &setup.cx(),
            TargetUseRequest {
                name: "wrok".to_owned(),
                agent: None,
            },
        ))
        .expect_err("an unknown target")
        .to_error_object();
        assert_eq!(error.code, ErrorCode::TargetNotFound);
        assert_eq!(setup.text(), text);
    }
    let setup = Setup::new("targets = { work = { harness = \"claude-code\" } }\n");
    block_on(config_target_use(
        &setup.cx(),
        TargetUseRequest {
            name: "work".to_owned(),
            agent: None,
        },
    ))
    .expect("a target of an inline table");
}

/// What a row of [`unuse_removes_defaults_or_an_agents_target`] gives: the document's `agent`
/// and `removed` with the file left, `None` for a file left as it was, or the error's code with
/// the key of each of its issues.
type Unused = Result<
    (Option<&'static str>, Option<&'static str>, Option<String>),
    (ErrorCode, &'static [&'static str]),
>;

/// The context a row of [`unuse_removes_defaults_or_an_agents_target`] runs in.
type ContextOf = dyn Fn(&Setup) -> Context;

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn unuse_removes_defaults_or_an_agents_target() {
    let without_default = example_with("[defaults]\ntarget = \"claude\"\n", "[defaults]\n");
    let solo = "[targets.claude]\nharness = \"claude-code\"\n\n[agents.\"ghcr.io/acme/solo\"]\ntarget = \"claude\"\n";
    let no_file = |setup: &Setup| {
        fs::remove_file(setup.file()).expect("remove the file");
        setup.cx()
    };
    let named = |setup: &Setup| {
        setup.cx_with(
            &[],
            ContextOptions {
                config_file: Some(setup.temp.path().join("missing/named.toml")),
                ..ContextOptions::default()
            },
        )
    };
    let rows: Vec<(&str, String, Option<&str>, &ContextOf, Unused)> = vec![
        (
            "default",
            EXAMPLE.to_owned(),
            None,
            &Setup::cx,
            Ok((None, Some("claude"), Some(without_default.clone()))),
        ),
        (
            "default again",
            without_default,
            None,
            &Setup::cx,
            Ok((None, None, None)),
        ),
        (
            "agent by a tagged reference",
            EXAMPLE.to_owned(),
            Some("ghcr.io/acme/notifier:2.0.0"),
            &Setup::cx,
            Ok((
                Some("ghcr.io/acme/notifier"),
                Some("claude-work"),
                Some(example_with(
                    "[agents.\"ghcr.io/acme/notifier\"]\ntarget = \"claude-work\"\n",
                    "[agents.\"ghcr.io/acme/notifier\"]\n",
                )),
            )),
        ),
        (
            "a table left empty",
            solo.to_owned(),
            Some("ghcr.io/acme/solo"),
            &Setup::cx,
            Ok((
                Some("ghcr.io/acme/solo"),
                Some("claude"),
                Some("[targets.claude]\nharness = \"claude-code\"\n".to_owned()),
            )),
        ),
        (
            "no file",
            EXAMPLE.to_owned(),
            None,
            &no_file,
            Ok((None, None, None)),
        ),
        (
            "a named file that does not exist",
            EXAMPLE.to_owned(),
            None,
            &named,
            Ok((None, None, None)),
        ),
        (
            "not set, in a file that breaks an adapter rule",
            "[targets.cc]\nharness = \"claude-code\"\nargs = [\"--verbose\"]\n".to_owned(),
            None,
            &Setup::cx,
            Ok((None, None, None)),
        ),
        (
            "a target the file no longer defines",
            "[defaults]\ntarget = \"gone\"\n\n[targets.cc]\nharness = \"claude-code\"\n".to_owned(),
            None,
            &Setup::cx,
            Ok((
                None,
                Some("gone"),
                // The blank line before the next table stays, as `config unset` leaves it.
                Some("\n[targets.cc]\nharness = \"claude-code\"\n".to_owned()),
            )),
        ),
        (
            "a value that is not a name",
            "[defaults]\ntarget = 123\n".to_owned(),
            None,
            &Setup::cx,
            Err((ErrorCode::ConfigurationInvalid, &["defaults.target"])),
        ),
        (
            "a date where a name belongs",
            "[defaults]\ntarget = 2026-12-01\n".to_owned(),
            None,
            &Setup::cx,
            Err((ErrorCode::ConfigurationInvalid, &["defaults.target"])),
        ),
        (
            "an edit refused by an adapter rule",
            "[defaults]\ntarget = \"cc\"\n\n[targets.cc]\nharness = \"claude-code\"\nargs = [\"--verbose\"]\n"
                .to_owned(),
            None,
            &Setup::cx,
            Err((ErrorCode::ConfigurationInvalid, &["targets.cc.args"])),
        ),
    ];
    for (row, before, agent, cx, expected) in rows {
        let setup = Setup::new(&before);
        let cx = cx(&setup);
        let paths = setup.paths();
        let bytes = fs::read(setup.file()).ok();

        let result = block_on(config_target_unuse(
            &cx,
            TargetUnuseRequest {
                agent: agent.map(str::to_owned),
            },
        ));

        let after = match (result, expected) {
            (Ok(document), Ok((agent, removed, after))) => {
                assert_eq!(
                    (document.agent.as_deref(), document.removed.as_deref()),
                    (agent, removed),
                    "{row}"
                );
                after
            }
            (Err(error), Err((code, keys))) => {
                let error = error.to_error_object();
                let issue_keys: Vec<&str> = error
                    .issues
                    .iter()
                    .filter_map(|issue| issue.details.as_ref()?.get("key")?.as_str())
                    .collect();
                assert_eq!(
                    (error.code, issue_keys.as_slice()),
                    (code, keys),
                    "{row}: {}",
                    error.message
                );
                None
            }
            (result, expected) => panic!("{row}: {result:?}, expected {expected:?}"),
        };
        if let Some(after) = after {
            assert_eq!(setup.text(), after, "{row}");
        } else {
            assert_eq!(setup.paths(), paths, "{row}");
            assert_eq!(fs::read(setup.file()).ok(), bytes, "{row}");
        }
    }
}

#[test]
fn a_refused_target_names_no_line_for_what_it_wrote() {
    let before = "[targets.w]\nharness = \"claude-code\"\n";
    let setup = Setup::new(before);

    let error = target_set(
        &setup.cx(),
        TargetSetRequest {
            harness: Some(HarnessKind::ClaudeCode),
            login: Some(LoginMethod::ApiKey),
            secret: Some(SecretName::try_new("nope").expect("a name")),
            ..request("w")
        },
    )
    .expect_err("an undefined secret")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert!(
        !error.message.contains("config.toml:")
            && error
                .issues
                .iter()
                .all(|issue| !issue.message.contains("config.toml:")),
        "{error:?}"
    );
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(details["line"], serde_json::Value::Null);
    assert_eq!(setup.text(), before);
}

#[test]
fn a_pi_target_without_a_model_names_the_command_with_model() {
    let before = "[secrets.k]\nenv = \"K\"\n";
    let rows: Vec<(&str, TargetSetRequest, &str)> = vec![
        (
            "a provider",
            TargetSetRequest {
                harness: Some(HarnessKind::Pi),
                provider: Some("openai".to_owned()),
                ..request("p")
            },
            "pandra config target set p --harness pi --provider openai --model MODEL",
        ),
        (
            "a provider and a credential",
            TargetSetRequest {
                harness: Some(HarnessKind::Pi),
                provider: Some("openai".to_owned()),
                login: Some(LoginMethod::ApiKey),
                secret: Some(SecretName::try_new("k").expect("a name")),
                ..request("p")
            },
            "pandra config target set p --harness pi --provider openai --login api-key --secret k --model MODEL",
        ),
    ];
    for (row, target, first) in rows {
        let setup = Setup::new(before);

        let error = target_set(&setup.cx(), target)
            .expect_err(row)
            .to_error_object();

        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{row}");
        let steps: Vec<(&str, &str)> = error
            .remediation
            .iter()
            .map(|step| {
                (
                    step.command.as_deref().unwrap_or_default(),
                    step.description.as_str(),
                )
            })
            .collect();
        assert_eq!(steps, [(first, "give the target a model"),], "{row}");
        assert!(error.remediation[0].needs_user, "{row}");
        // The issue is at the target the write made, which the file does not have.
        assert!(
            !error.message.contains("config.toml:"),
            "{row}: {}",
            error.message
        );
        assert!(
            error
                .issues
                .iter()
                .all(|issue| issue.details.as_ref().is_some_and(|d| d["line"].is_null()))
                && !error.issues.is_empty(),
            "{row}"
        );
        assert_eq!(setup.text(), before, "{row}");
    }
}

#[test]
fn a_feature_the_new_harness_lacks_names_the_unset() {
    // Two features, so two issues, give the step once.
    let before = "[targets.team]\nharness = \"claude-code\"\nharness-features = [\"other-sessions\", \"account-skills\"]\n";
    let setup = Setup::new(before);

    let error = target_set(
        &setup.cx(),
        TargetSetRequest {
            harness: Some(HarnessKind::Codex),
            ..request("team")
        },
    )
    .expect_err("codex has no other-sessions")
    .to_error_object();

    let commands: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        commands,
        ["pandra config unset --target team harness-features"]
    );
    assert_eq!(setup.text(), before);

    // A feature the command itself wrote is not in the file, so unsetting it is no step.
    let error = target_set(
        &setup.cx(),
        TargetSetRequest {
            harness_features: Some(vec!["bogus".to_owned()]),
            ..request("team")
        },
    )
    .expect_err("claude-code has no bogus feature")
    .to_error_object();
    assert_eq!(error.remediation, Vec::new());
    assert_eq!(setup.text(), before);
}

#[test]
fn target_ls_refuses_a_literal_credential() {
    let setup = Setup::new(
        "[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = \"dummy-secret\"\n",
    );

    let error = block_on(config_target_ls(&setup.cx()))
        .expect_err("a credential written as text")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let steps: Vec<(&str, &str)> = error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.as_deref().unwrap_or_default(),
                step.description.as_str(),
            )
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("pandra config secret set w-key --keychain", "store it"),
            (
                "pandra config target set w --login api-key --secret w-key",
                "use it"
            ),
        ]
    );
}

#[test]
fn rm_rules() {
    let setup = Setup::new(EXAMPLE);
    let cx = setup.cx();
    let remove = |name: &str| {
        block_on(config_target_rm(
            &cx,
            TargetRemoveRequest {
                name: name.to_owned(),
                force: Force::No,
            },
        ))
    };
    let error = remove("claude-work")
        .expect_err("still referenced")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert_eq!(
        error.message,
        "target \"claude-work\" is still used, so it was not removed"
    );
    assert_eq!(
        steps(&error),
        force_step("pandra config target remove claude-work --force")
    );
    assert_eq!(
        error.issues[0].message,
        "config.toml:42: \"agents.\"ghcr.io/acme/notifier\".target\" names target \"claude-work\""
    );
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(
        (details["key"].as_str(), details["line"].as_u64()),
        (Some("agents.\"ghcr.io/acme/notifier\".target"), Some(42))
    );
    assert_eq!(setup.text(), EXAMPLE);

    let without_reference = example_with("target = \"claude-work\"\n", "");
    let setup = Setup::new(&without_reference);
    let cx = setup.cx();
    block_on(config_target_rm(
        &cx,
        TargetRemoveRequest {
            name: "claude-work".to_owned(),
            force: Force::No,
        },
    ))
    .expect("removed");
    assert_eq!(
        setup.text(),
        without_reference.replace(
            "[targets.claude-work]\nharness = \"claude-code\"\nmodel = \"claude-opus-5-5\"\nenv.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\n\n",
            ""
        )
    );

    let error = block_on(config_target_rm(
        &cx,
        TargetRemoveRequest {
            name: "nope".to_owned(),
            force: Force::No,
        },
    ))
    .expect_err("no such target")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::TargetNotFound);
}

#[test]
fn rm_force_removes_what_names_it() {
    const USED: &str = "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\n\n[targets.x]\nharness = \"claude-code\"\n\n[agents.a]\ntarget = \"w\"\nenv.K = \"v\"\n\n[agents.b]\ntarget = \"w\"\n\n[agents.\"ghcr.io/acme/c\"]\ntarget = \"x\"\n";
    let force = |setup: &Setup, name: &str| {
        block_on(config_target_rm(
            &setup.cx(),
            TargetRemoveRequest {
                name: name.to_owned(),
                force: Force::Yes,
            },
        ))
    };

    let setup = Setup::new(USED);
    let removed = force(&setup, "w").expect("removed");
    assert_eq!(
        removed.unset,
        ["defaults.target", "agents.a.target", "agents.b.target"]
    );
    assert_eq!(
        setup.text(),
        "\n[targets.x]\nharness = \"claude-code\"\n\n[agents.a]\nenv.K = \"v\"\n\n[agents.\"ghcr.io/acme/c\"]\ntarget = \"x\"\n"
    );

    let setup = Setup::new("[targets.w]\nharness = \"claude-code\"\n");
    assert_eq!(
        force(&setup, "w").expect("removed").unset,
        Vec::<String>::new()
    );
    assert_eq!(setup.text(), "");

    let setup = Setup::new(USED);
    let error = force(&setup, "nope").expect_err("no such target");
    assert_eq!(error.to_error_object().code, ErrorCode::TargetNotFound);
    assert_eq!(setup.text(), USED);

    let broken = format!("{USED}\n[targets.y]\nharness = \"bogus\"\n");
    let setup = Setup::new(&broken);
    let error = force(&setup, "w").expect_err("the file breaks a rule");
    assert_eq!(
        error.to_error_object().code,
        ErrorCode::ConfigurationInvalid
    );
    assert_eq!(setup.text(), broken);
}

#[test]
fn ls_lists_targets() {
    let setup = Setup::new(EXAMPLE);
    let document = block_on(config_target_ls(&setup.cx())).expect("ls");
    let rows: Vec<(&str, HarnessKind, Option<&str>, Option<&ShownCredential>)> = document
        .targets
        .iter()
        .map(|listed| {
            let target = &listed.target;
            (
                target.name.as_str(),
                target.harness,
                target.model.as_deref(),
                target.credential.as_ref(),
            )
        })
        .collect();
    let token = ShownCredential {
        login: LoginMethod::Subscription,
        provider: "anthropic".to_owned(),
        variable: "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
        secret: "claude-work-token".to_owned(),
    };
    assert_eq!(
        rows,
        [
            ("claude", HarnessKind::ClaudeCode, None, None),
            (
                "claude-work",
                HarnessKind::ClaudeCode,
                Some("claude-opus-5-5"),
                Some(&token)
            ),
        ]
    );
    let defaults: Vec<(&str, bool)> = document
        .targets
        .iter()
        .map(|listed| (listed.target.name.as_str(), listed.default))
        .collect();
    assert_eq!(defaults, [("claude", true), ("claude-work", false)]);
}

#[test]
fn a_login_of_several_providers_needs_one() {
    let setup = Setup::new(EXAMPLE);
    let error = target_set(
        &setup.cx(),
        TargetSetRequest {
            harness: Some(HarnessKind::Pi),
            login: Some(LoginMethod::ApiKey),
            secret: Some(SecretName::try_new("claude-work-token").expect("a name")),
            ..request("p")
        },
    )
    .expect_err("which provider")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert!(error.message.contains("--provider"), "{}", error.message);

    // A target holding a key as text: its variable names the provider, so the remediation's step
    // `config target set p --login api-key --secret p-key` works.
    let literal = Setup::new(
        "[targets.p]\nharness = \"pi\"\nmodel = \"gpt-5\"\nenv.OPENAI_API_KEY = \"sk-x\"\n\n[secrets.p-key]\nenv = \"K\"\n",
    );
    target_set(
        &literal.cx(),
        TargetSetRequest {
            login: Some(LoginMethod::ApiKey),
            secret: Some(SecretName::try_new("p-key").expect("a name")),
            ..request("p")
        },
    )
    .expect("the variable names the provider");
    assert!(
        literal
            .text()
            .contains("env.OPENAI_API_KEY = { secret = \"p-key\" }"),
        "{}",
        literal.text()
    );
}

#[test]
fn target_list_names_the_agents_that_select_it() {
    let setup = Setup::new(
        "[defaults]\ntarget = \"a\"\n\n[targets.a]\nharness = \"claude-code\"\n\n\
         [targets.b]\nharness = \"claude-code\"\n\n[agents.z]\ntarget = \"b\"\n\n\
         [agents.x]\ntarget = \"a\"\n\n[agents.y]\ntarget = \"b\"\n",
    );
    let document = block_on(config_target_ls(&setup.cx())).expect("ls");
    let used_by: Vec<(&str, Vec<&str>)> = document
        .targets
        .iter()
        .map(|listed| {
            (
                listed.target.name.as_str(),
                listed.used_by.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        used_by,
        [("a", vec!["default", "x"]), ("b", vec!["y", "z"])]
    );
}
