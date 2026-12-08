//! The harness rules checked against a read configuration: features, credentials, settings, and
//! Pi's model rule.

use pandra_config::{ConfigIssue, HarnessRules, Rule, check_rules};
use pandra_protocol::{
    ArgValue, DefaultModel, DefaultOrigin, HarnessFeature, HarnessKind, OwnedArg,
    SettingsReservation,
};

use super::configuration;
use crate::common::{CLAUDE_RULES_BASE, PI_RULES};

/// Claude Code's rules as the tests need them: one name of each kind.
const FEATURES: &[HarnessFeature] = &[
    HarnessFeature {
        name: "other-sessions",
        description: "other sessions on this machine (ListAgents, SendMessage)",
    },
    HarnessFeature {
        name: "account-connectors",
        description: "connectors of your claude.ai account",
    },
    HarnessFeature {
        name: "account-skills",
        description: "skills synchronized from your claude.ai account",
    },
];

pub(crate) const RULES: HarnessRules = HarnessRules {
    reserved_env: &["CLAUDE_CONFIG_DIR"],
    settings_reserved: &[
        SettingsReservation {
            key: "autoMemoryEnabled",
            reason: "set by Pandra to keep runs apart",
            alternative: None,
        },
        SettingsReservation {
            key: "features.apps",
            reason: "turned on by a feature",
            alternative: None,
        },
    ],
    features: FEATURES,
    owned_args: &[OwnedArg {
        long: "--model",
        short: None,
        value: ArgValue::One,
    }],
    ..CLAUDE_RULES_BASE
};

fn rule_issues(text: &str) -> Vec<(String, u32, Rule)> {
    rule_issues_with(text, &[RULES], &[])
}

fn rule_issues_with(
    text: &str,
    rules: &[HarnessRules],
    defaults: &[DefaultModel],
) -> Vec<(String, u32, Rule)> {
    let (_written, config) = configuration(text);
    check_rules(&config, rules, defaults)
        .into_iter()
        .map(|ConfigIssue { key, line, rule }| (key, line, rule))
        .collect()
}

/// A row of `check_rules_rows`: its name, the file, and the issues as (key, line, rule).
type RuleRow<'a> = (&'a str, &'a str, Vec<(&'a str, u32, Rule)>);

/// Checks each row's file against its issues.
fn assert_rule_rows(rows: Vec<RuleRow<'_>>) {
    for (name, text, expected) in rows {
        let expected: Vec<(String, u32, Rule)> = expected
            .into_iter()
            .map(|(key, line, rule)| (key.to_owned(), line, rule))
            .collect();
        assert_eq!(rule_issues(text), expected, "{name}");
    }
}

#[test]
fn check_rules_rows() {
    let reserved = |why: &str| Rule::ReservedEnvName {
        why: why.to_owned(),
    };
    let rows: Vec<RuleRow<'_>> = vec![
        (
            "pandra names",
            "[defaults.env]\nPANDRA_X = \"1\"",
            vec![(
                "defaults.env.PANDRA_X",
                2,
                reserved("PANDRA_* is set by Pandra"),
            )],
        ),
        (
            "an agent's token's variable",
            "[secrets.gh]\nenv = \"V\"\n\n[agents.\"a\".vm.tokens.t]\nsecret = \"gh\"\nhosts = [\"github.com\"]\nenv = \"PANDRA_X\"",
            vec![(
                "agents.\"a\".vm.tokens.t.env",
                7,
                reserved("PANDRA_* is set by Pandra"),
            )],
        ),
        (
            "adapter names",
            "[harnesses.claude-code.env]\nCLAUDE_CONFIG_DIR = \"/x\"",
            vec![(
                "harnesses.claude-code.env.CLAUDE_CONFIG_DIR",
                2,
                reserved("set by Pandra for claude-code"),
            )],
        ),
        (
            "credential variables",
            "[agents.\"a\"]\nenv.ANTHROPIC_API_KEY = \"k\"",
            vec![(
                "agents.\"a\".env.ANTHROPIC_API_KEY",
                2,
                reserved("a target's credential; set it with `pandra config target set --login`"),
            )],
        ),
        (
            "namespaces are not reserved",
            "[harnesses.claude-code.env]\nCLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = \"1\"",
            vec![],
        ),
        (
            "reserved settings",
            "[harnesses.claude-code.settings]\nautoMemoryEnabled = true",
            vec![(
                "harnesses.claude-code.settings.autoMemoryEnabled",
                2,
                Rule::SettingsReserved {
                    reason: "set by Pandra to keep runs apart".into(),
                    alternative: None,
                },
            )],
        ),
        (
            "other settings",
            "[harnesses.claude-code.settings]\ncleanupPeriodDays = 7",
            vec![],
        ),
        (
            "a harness's own name is no feature",
            "[targets.t]\nharness = \"claude-code\"\nharness-features = [\"ListAgents\"]",
            vec![(
                "targets.t.harness-features",
                3,
                Rule::FeatureUnknown {
                    harness: HarnessKind::ClaudeCode,
                    feature: "ListAgents".into(),
                    supported: FEATURES.to_vec(),
                },
            )],
        ),
        (
            "known features",
            "[targets.t]\nharness = \"claude-code\"\nharness-features = [\"other-sessions\", \"account-connectors\", \"account-skills\"]",
            vec![],
        ),
        (
            "overlapping args",
            "[targets.t]\nharness = \"claude-code\"\nargs = [\"--model\", \"x\"]",
            vec![(
                "targets.t.args",
                3,
                Rule::ArgsOverlap {
                    overlaps: vec!["--model".into()],
                },
            )],
        ),
        (
            "kinds without rules are unchecked",
            "[targets.t]\nharness = \"codex\"\nharness-features = [\"anything\"]",
            vec![],
        ),
    ];
    assert_rule_rows(rows);
}

#[test]
fn target_credential_rows() {
    let rows: Vec<RuleRow<'_>> = vec![
        (
            "a target's credential",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"s\" }\n[secrets.s]\nenv = \"X\"",
            vec![],
        ),
        (
            "a literal credential",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = \"sk-ant-1\"",
            vec![(
                "targets.x.env.ANTHROPIC_API_KEY",
                3,
                Rule::LiteralCredential,
            )],
        ),
        (
            "one credential",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"s\" }\nenv.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"s\" }\n[secrets.s]\nenv = \"X\"",
            vec![("targets.x.env", 4, Rule::OneCredential)],
        ),
        (
            "a gateway's token without its base URL",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"s\" }\n[secrets.s]\nenv = \"X\"",
            vec![(
                "targets.x.env.ANTHROPIC_AUTH_TOKEN",
                3,
                Rule::GatewayBaseUrlMissing {
                    variable: "ANTHROPIC_BASE_URL",
                },
            )],
        ),
        (
            "a gateway's token with an empty base URL",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"s\" }\nenv.ANTHROPIC_BASE_URL = \"\"\n[secrets.s]\nenv = \"X\"",
            vec![(
                "targets.x.env.ANTHROPIC_AUTH_TOKEN",
                3,
                Rule::GatewayBaseUrlMissing {
                    variable: "ANTHROPIC_BASE_URL",
                },
            )],
        ),
        (
            "a gateway's token with its base URL",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"s\" }\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\n[secrets.s]\nenv = \"X\"",
            vec![],
        ),
        (
            "another variable from an env-source secret",
            "[targets.x]\nharness = \"claude-code\"\nenv.GH = { secret = \"s\" }\n[secrets.s]\nenv = \"X\"",
            vec![],
        ),
        (
            "an agent's variable from an env-source secret",
            "[agents.\"a\"]\nenv.GITHUB_TOKEN = { secret = \"gh\" }\n[secrets.gh]\nenv = \"GITHUB_TOKEN\"",
            vec![],
        ),
    ];
    assert_rule_rows(rows);
}

#[test]
fn dotted_settings_reservations() {
    let rows: Vec<RuleRow<'_>> = vec![
        (
            "a dotted reservation under a header",
            "[harnesses.claude-code.settings.features]\napps = true",
            vec![(
                "harnesses.claude-code.settings.features.apps",
                1,
                Rule::SettingsReserved {
                    reason: "turned on by a feature".into(),
                    alternative: None,
                },
            )],
        ),
        (
            "a dotted reservation inline",
            "[harnesses.claude-code.settings]\nfeatures = { apps = true }",
            vec![(
                "harnesses.claude-code.settings.features.apps",
                2,
                Rule::SettingsReserved {
                    reason: "turned on by a feature".into(),
                    alternative: None,
                },
            )],
        ),
        (
            "another key of a reserved table",
            "[harnesses.claude-code.settings]\nfeatures = { other = true }",
            vec![],
        ),
    ];
    assert_rule_rows(rows);
}

/// An issue of `check_rules`: the key, its line, and the rule.
type Found = (String, u32, Rule);

#[test]
fn a_provider_needs_a_model_on_pi() {
    let provider = "[targets.p]\nharness = \"pi\"\nprovider = \"openai\"\n";
    let credential = "[targets.p]\nharness = \"pi\"\nenv.OPENAI_API_KEY = { secret = \"s\" }\n[secrets.s]\nenv = \"X\"\n";
    let defaults = |provider: &str| DefaultModel {
        kind: HarnessKind::Pi,
        provider: provider.to_owned(),
        model: "gpt-5".to_owned(),
        origin: DefaultOrigin::Configuration,
    };
    let required = |from_credential: bool| Rule::ModelRequired {
        harness: HarnessKind::Pi,
        provider: "openai".to_owned(),
        credential: from_credential,
        keys: Some(("defaultProvider", "defaultModel")),
    };
    let rows: Vec<(&str, String, Vec<DefaultModel>, Vec<Found>)> = vec![
        (
            "a provider without a model or defaults",
            provider.to_owned(),
            vec![],
            vec![("targets.p".to_owned(), 1, required(false))],
        ),
        (
            "a credential without a model or defaults",
            credential.to_owned(),
            vec![],
            vec![("targets.p".to_owned(), 1, required(true))],
        ),
        (
            "a provider an OpenAI credential contradicts, with the provider's defaults",
            "[targets.p]\nharness = \"pi\"\nprovider = \"anthropic\"\nenv.OPENAI_API_KEY = { secret = \"s\" }\n[secrets.s]\nenv = \"X\"\n".to_owned(),
            vec![defaults("anthropic")],
            vec![("targets.p".to_owned(), 1, required(true))],
        ),
        (
            "a provider and defaults of that provider",
            provider.to_owned(),
            vec![defaults("openai")],
            vec![],
        ),
        (
            "a credential and defaults of its provider",
            credential.to_owned(),
            vec![defaults("openai")],
            vec![],
        ),
        (
            "a provider and defaults of another provider",
            provider.to_owned(),
            vec![defaults("anthropic")],
            vec![("targets.p".to_owned(), 1, required(false))],
        ),
        (
            "another provider with a model",
            "[targets.c]\nharness = \"pi\"\nprovider = \"openai-codex\"\nmodel = \"gpt-6.1-sol\"\n"
                .to_owned(),
            vec![],
            vec![],
        ),
    ];
    for (name, text, defaults, expected) in rows {
        assert_eq!(
            rule_issues_with(&text, &[PI_RULES], &defaults),
            expected,
            "{name}"
        );
    }
    // Only a harness whose rules say so takes other providers; a harness without rules here
    // takes only its own.
    for (text, key, expected) in [
        (
            "[targets.c]\nharness = \"claude-code\"\nprovider = \"openai-codex\"\n",
            "targets.c.provider",
            "anthropic",
        ),
        (
            "[targets.x]\nharness = \"codex\"\nprovider = \"anthropic\"\n",
            "targets.x.provider",
            "openai",
        ),
    ] {
        assert_eq!(
            rule_issues_with(text, &[PI_RULES], &[]),
            [(key.to_owned(), 3, Rule::InvalidValue { expected })],
            "{text}"
        );
    }
}
