//! `config target set --login`: a credential written under the variable its provider and login
//! method use, and the picker of the harness's methods.

use std::sync::{Arc, Mutex};

use pandra_ops::{
    Answer, ContextOptions, Interaction, OpError, PromptError, Prompter, Question,
    TargetSetRequest, config_target_set, target_secret,
};
use pandra_protocol::{ErrorCode, HarnessKind, LoginMethod, SecretName};

use crate::config_common::{Setup, block_on};

/// A file with the one secret the targets name.
const SECRETS: &str = "[secrets.s]\nenv = \"S\"\n";

fn set(
    login: Option<LoginMethod>,
    provider: Option<&str>,
    base_url: Option<&str>,
) -> TargetSetRequest {
    TargetSetRequest {
        name: "t".to_owned(),
        harness: Some(HarnessKind::ClaudeCode),
        provider: provider.map(str::to_owned),
        model: None,
        effort: None,
        args: None,
        harness_features: None,
        login,
        base_url: base_url.map(str::to_owned),
        secret: Some(SecretName::try_new("s").expect("a name")),
    }
}

#[test]
fn credential_methods_write_their_variable() {
    let rows: [(&str, TargetSetRequest, &str); 3] = [
        (
            "api-key",
            set(Some(LoginMethod::ApiKey), None, None),
            "env.ANTHROPIC_API_KEY = { secret = \"s\" }\n",
        ),
        (
            "subscription",
            set(Some(LoginMethod::Subscription), None, None),
            "env.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"s\" }\n",
        ),
        (
            "gateway",
            set(Some(LoginMethod::Gateway), None, Some("https://gw.example")),
            "env.ANTHROPIC_AUTH_TOKEN = { secret = \"s\" }\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\n",
        ),
    ];
    for (name, request, written) in rows {
        let setup = Setup::new(SECRETS);
        block_on(config_target_set(&setup.cx(), request)).expect(name);
        assert_eq!(
            setup.text(),
            format!("[targets.t]\nharness = \"claude-code\"\n{written}\n{SECRETS}"),
            "{name}"
        );
    }

    let setup = Setup::new(SECRETS);
    let error = block_on(config_target_set(
        &setup.cx(),
        set(Some(LoginMethod::ApiKey), Some("openai"), None),
    ))
    .map_err(|error: OpError| error.to_error_object())
    .expect_err("Claude Code has no openai login");
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "claude-code has no such login; it has: anthropic api-key (ANTHROPIC_API_KEY); \
         anthropic subscription (CLAUDE_CODE_OAUTH_TOKEN); \
         anthropic gateway (ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL)"
    );
    assert_eq!(setup.text(), SECRETS, "nothing was written");

    let error = block_on(config_target_set(
        &setup.cx(),
        TargetSetRequest {
            secret: None,
            ..set(Some(LoginMethod::Subscription), None, None)
        },
    ))
    .map_err(|error: OpError| error.to_error_object())
    .expect_err("--login goes with the credential's secret");
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "--login goes with --secret NAME, the credential's secret"
    );
    assert_eq!(setup.text(), SECRETS, "nothing was written");

    for base_url in [None, Some("")] {
        let error = block_on(config_target_set(
            &setup.cx(),
            set(Some(LoginMethod::Gateway), None, base_url),
        ))
        .map_err(|error: OpError| error.to_error_object())
        .expect_err("a gateway's token goes to its base URL");
        assert_eq!(error.code, ErrorCode::UsageError, "{base_url:?}");
        assert_eq!(
            error.message, "anthropic gateway on claude-code needs --base-url, the gateway's URL",
            "{base_url:?}"
        );
        assert_eq!(setup.text(), SECRETS, "nothing was written: {base_url:?}");
    }

    let error = block_on(config_target_set(
        &setup.cx(),
        set(Some(LoginMethod::ApiKey), None, Some("https://gw.example")),
    ))
    .map_err(|error: OpError| error.to_error_object())
    .expect_err("only a gateway takes a base URL");
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(setup.text(), SECRETS, "nothing was written");
}

#[test]
fn a_gateway_token_in_the_dropped_form_gets_its_url_step() {
    let setup = Setup::new(SECRETS);
    let request = TargetSetRequest {
        secret: None,
        ..set(None, None, None)
    };
    // A named file that does not exist yet, which the command would create, holds no target.
    // Named by the variable, which the steps do not repeat.
    let missing = setup.temp.path().join("new.toml");
    let missing = missing.to_str().expect("a UTF-8 path");
    let rows = [
        ("a file without the target", setup.cx()),
        (
            "a named file not created yet",
            setup.cx_with(
                &[("PANDRA_CONFIG_FILE", missing)],
                ContextOptions::default(),
            ),
        ),
    ];
    for (name, cx) in rows {
        let error = target_secret(&cx, &request, "env.ANTHROPIC_AUTH_TOKEN=s")
            .map_err(|error: OpError| error.to_error_object())
            .expect_err(name);
        assert_eq!(error.code, ErrorCode::UsageError, "{name}");
        let steps: Vec<(&str, &str)> = error
            .remediation
            .iter()
            .map(|step| {
                (
                    step.description.as_str(),
                    step.command.as_deref().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            steps,
            [
                (
                    "set the target's other keys (1 of 3)",
                    "pandra config target set t --harness claude-code"
                ),
                (
                    "set the gateway's URL (2 of 3)",
                    "pandra config set --target t env.ANTHROPIC_BASE_URL URL"
                ),
                (
                    "set ANTHROPIC_AUTH_TOKEN to the secret (3 of 3)",
                    "pandra config set --target t env.ANTHROPIC_AUTH_TOKEN --secret s"
                ),
            ],
            "{name}"
        );
    }
}

#[test]
fn a_new_login_drops_the_gateways_base_url() {
    let setup = Setup::new(SECRETS);
    block_on(config_target_set(
        &setup.cx(),
        set(Some(LoginMethod::Gateway), None, Some("https://gw.example")),
    ))
    .expect("the gateway");
    block_on(config_target_set(
        &setup.cx(),
        set(Some(LoginMethod::ApiKey), None, None),
    ))
    .expect("the API key");
    assert_eq!(
        setup.text(),
        format!(
            "[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"s\" }}\n\n{SECRETS}"
        )
    );
}

/// Picks the second row and keeps each question's rows.
#[derive(Debug, Default)]
struct Picking(Mutex<Vec<Vec<Vec<String>>>>);

impl Prompter for Picking {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        if let Question::Select { choices, .. } = question {
            let rows = choices.iter().map(|choice| choice.cells.clone()).collect();
            self.0.lock().expect("not poisoned").push(rows);
        }
        Ok(Answer::Selected(vec![1]))
    }
}

#[test]
fn the_picker_lists_the_methods() {
    let setup = Setup::new(SECRETS);
    let prompter = Arc::new(Picking::default());
    let cx = setup
        .cx_with(
            &[],
            ContextOptions {
                interaction: Interaction::Terminal,
                ..ContextOptions::default()
            },
        )
        .with_prompter(Arc::<Picking>::clone(&prompter));

    block_on(config_target_set(&cx, set(None, None, None))).expect("picked");

    let rows = |labels: &[&str]| -> Vec<Vec<String>> {
        labels
            .iter()
            .map(|label| vec![(*label).to_owned()])
            .collect()
    };
    assert_eq!(
        *prompter.0.lock().expect("not poisoned"),
        [rows(&[
            "anthropic api-key (ANTHROPIC_API_KEY)",
            "anthropic subscription (CLAUDE_CODE_OAUTH_TOKEN)",
            "anthropic gateway (ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL)",
        ])]
    );
    assert!(
        setup
            .text()
            .contains("env.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"s\" }\n"),
        "{}",
        setup.text()
    );
}

#[test]
fn a_new_target_asks_for_its_harness() {
    let setup = Setup::new(SECRETS);
    let prompter = Arc::new(Picking::default());
    let cx = setup
        .cx_with(
            &[],
            ContextOptions {
                interaction: Interaction::Terminal,
                ..ContextOptions::default()
            },
        )
        .with_prompter(Arc::<Picking>::clone(&prompter));

    let request = TargetSetRequest {
        harness: None,
        ..set(Some(LoginMethod::ApiKey), None, None)
    };
    block_on(config_target_set(&cx, request.clone())).expect("picked");

    let asked = prompter.0.lock().expect("not poisoned").clone();
    assert_eq!(asked.len(), 1, "only the harness is asked for");
    let names: Vec<&str> = asked[0].iter().map(|row| row[0].as_str()).collect();
    assert_eq!(names[..2], ["claude-code", "codex"]);
    assert!(names[2].starts_with("pi"), "{names:?}");
    assert_eq!(
        setup.text(),
        format!(
            "[targets.t]\nharness = \"codex\"\nenv.CODEX_API_KEY = {{ secret = \"s\" }}\n\n{SECRETS}"
        )
    );

    // An existing target keeps its harness and asks nothing.
    block_on(config_target_set(&cx, request.clone())).expect("merged");
    assert_eq!(prompter.0.lock().expect("not poisoned").len(), 1);

    // Without a terminal the error names the harnesses, and its step keeps the other flags.
    let setup = Setup::new(SECRETS);
    let error = block_on(config_target_set(&setup.cx(), request))
        .map_err(|error: OpError| error.to_error_object())
        .expect_err("nobody to ask");
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "creating a target needs --harness (claude-code, codex, pi, antigravity)"
    );
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some("pandra config target set t --harness HARNESS --login api-key --secret s")
    );
    assert_eq!(setup.text(), SECRETS, "nothing was written");

    // Without a terminal, --login without --secret is refused before the harness is needed.
    let error = block_on(config_target_set(
        &setup.cx(),
        TargetSetRequest {
            harness: None,
            secret: None,
            ..set(Some(LoginMethod::ApiKey), None, None)
        },
    ))
    .map_err(|error: OpError| error.to_error_object())
    .expect_err("nobody to ask for the secret");
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::UsageError,
            "--login goes with --secret NAME, the credential's secret"
        )
    );
    assert_eq!(setup.text(), SECRETS, "nothing was written");
}
