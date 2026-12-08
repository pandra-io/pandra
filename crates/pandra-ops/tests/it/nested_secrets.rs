//! A secret that a nested run cannot read because its parent run removed the source: the error
//! says why, marks itself nested, and gives the two sources a nested run reads itself.

use pandra_ops::{Context, RunRequest};
use pandra_protocol::{ErrorCode, Outcome};
use pandra_test_support::{FakeTool, ToolScenario};
use serde_json::json;

use crate::common::runs::{RunFixture, fnox, recorded_fnox, request};
use crate::common::steps;

/// A store credential that must never appear in an error.
const VALUE: &str = "value-7f3a9c";

/// A target whose credential is the secret `name`.
fn target(name: &str) -> RunRequest {
    RunRequest {
        target: Some(name.to_owned()),
        ..request()
    }
}

/// Runs the project once at the top level and returns a context nested in that run, with the
/// variables a parent run passes, and `extra`.
async fn nested_in_a_run(f: &RunFixture, extra: &[(&str, String)]) -> Context {
    let top = f.run(request()).await;
    assert_eq!(top.result.outcome, Outcome::Completed, "{}", f.events());
    let session = top.result.session_id.expect("a session");
    let record = f
        .sessions()
        .read(&session)
        .expect("a readable record")
        .expect("a record");
    let mut vars = vec![
        ("PANDRA_RUN_ID", record.runs[0].run_id.to_string()),
        ("PANDRA_CONFIG_FILE", config_file(f)),
    ];
    vars.extend(extra.iter().cloned());
    f.context(&vars)
}

/// The configuration file, which a parent run passes to its children.
fn config_file(f: &RunFixture) -> String {
    f.temp
        .path()
        .join("home/.config/pandra/config.toml")
        .display()
        .to_string()
}

#[tokio::test]
async fn a_removed_credential_source_is_named() {
    // The parent run removed GH_TOKEN, which its target's credential is read from.
    let f = RunFixture::new().await;
    f.configure(
        "[targets.gh]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"gh\" }\n\n\
         [secrets.gh]\nenv = \"GH_TOKEN\"\n",
    );
    let nested = nested_in_a_run(&f, &[]).await;
    f.run_in(&nested, target("gh")).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::SecretMissing);
    assert_eq!(
        error.message,
        "secret \"gh\" comes from GH_TOKEN, which a nested run does not receive; give it a keychain or file source, or run it outside the agent"
    );
    assert_eq!(error.details, Some(json!({"nested": true})));
}

#[tokio::test]
async fn a_removed_override_is_named() {
    let f = RunFixture::new().await;
    f.configure(
        "[targets.gh]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"gh\" }\n\n\
         [secrets.gh]\nfile = \"missing\"\n",
    );
    let nested = nested_in_a_run(&f, &[]).await;
    f.run_in(&nested, target("gh")).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::SecretMissing);
    let missing = f.temp.path().join("home/.config/pandra/missing");
    assert_eq!(
        error.message,
        format!(
            "secret \"gh\" (file {}) has no value, and PANDRA_SECRET_GH, which would override \
             it, does not reach a nested run; give it a keychain or file source, or run it outside the agent",
            missing.display()
        )
    );
    assert_eq!(error.details, Some(json!({"nested": true})));
    assert_eq!(
        error.issues[0]
            .details
            .as_ref()
            .map(|details| &details["nested"]),
        Some(&json!(true))
    );
    // The user runs the steps outside the agent, where PANDRA_CONFIG_FILE may not be set.
    let config = config_file(&f);
    assert_eq!(
        steps(&error),
        [(
            Some(format!(
                "pandra --config-file {config} config secret set gh --keychain"
            )),
            true
        ),]
    );
}

#[tokio::test]
async fn a_removed_store_sign_in_is_named() {
    let f = RunFixture::new().await;
    let scenario = fnox(recorded_fnox("onepassword-auth-failed"));
    let _fnox = FakeTool::install(&f.bin(), "fnox", &scenario);
    // fnox runs `op`, which only needs to be found.
    let _op = FakeTool::install(&f.bin(), "op", &ToolScenario::default());
    f.configure(&format!(
        "[fnox]\npath = \"{}\"\n\n[targets.op]\nharness = \"claude-code\"\n\
         env.ANTHROPIC_API_KEY = {{ secret = \"op\" }}\n\n[secrets.op]\n1password = \"op://Work/Api/key\"\n",
        f.bin().join("fnox").display()
    ));

    let nested = nested_in_a_run(&f, &[]).await;
    f.run_in(&nested, target("op")).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::SecretStoreUnavailable);
    assert_eq!(
        error.message,
        "secret \"op\" comes from 1Password, whose sign-in a nested run does not receive; \
         give it a keychain or file source, or run it outside the agent"
    );
    assert_eq!(error.details, Some(json!({"nested": true})));
    let config = config_file(&f);
    assert_eq!(
        steps(&error),
        [(
            Some(format!(
                "pandra --config-file {config} config secret set op --keychain"
            )),
            true
        ),]
    );

    // A nested run that has the store's credential after all, and a top-level run, fail on the
    // store's own sign-in; the credential never reaches the error.
    for (row, cx) in [
        (
            "nested with a credential",
            nested_in_a_run(&f, &[("OP_SERVICE_ACCOUNT_TOKEN", VALUE.to_owned())]).await,
        ),
        ("top level", f.context(&[])),
    ] {
        f.run_in(&cx, target("op")).await;
        let error = f.last_error();
        assert_eq!(error.code, ErrorCode::SecretStoreUnavailable, "{row}");
        assert_eq!(error.details, None, "{row}");
        assert_eq!(
            error.issues[0]
                .details
                .as_ref()
                .map(|details| details.get("nested")),
            Some(None),
            "{row}"
        );
        assert_eq!(
            steps(&error),
            [(Some("op signin".to_owned()), true)],
            "{row}"
        );
        let shown = serde_json::to_string(&error).expect("JSON");
        assert!(!shown.contains(VALUE), "{row}: {shown}");
    }
}
