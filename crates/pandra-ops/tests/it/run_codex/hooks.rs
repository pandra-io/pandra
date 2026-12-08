//! The agent's hooks in a headless run on Codex: the codec trusts them before it opens its thread,
//! and a hook Codex does not trust fails the run.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use pandra_protocol::{ErrorCode, Outcome};
use pandra_test_support::{Invocation, Scenario};
use serde_json::{Value, json};

use super::{fixture, request};
use crate::common::runs::RunFixture;

/// The fixture's hook as Codex lists it from the home's `config.toml`.
fn listed() -> Value {
    json!({
        "eventName": "stop",
        "matcher": null,
        "command": "\"$CODEX_HOME/pandra-hooks/run/1\"",
        "timeoutSec": 600,
    })
}

/// A Codex fixture playing `scenario` whose project has one `Stop` hook.
async fn with_hook(scenario: &Scenario) -> RunFixture {
    let f = fixture("", &[], scenario).await;
    f.define("\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/stop.sh\"\n");
    let hooks = f.project().join("hooks");
    fs::create_dir(&hooks).expect("create hooks/");
    let stop = hooks.join("stop.sh");
    fs::write(&stop, "#!/bin/sh\nexit 0\n").expect("write the hook");
    fs::set_permissions(&stop, fs::Permissions::from_mode(0o755)).expect("chmod");
    f
}

/// The methods of the lines `invocation` read, in order.
fn methods(invocation: &Invocation) -> Vec<String> {
    invocation
        .stdin
        .iter()
        .map(|line| {
            let line: Value = serde_json::from_str(line).expect("JSON");
            line["method"].as_str().unwrap_or_default().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_codex_run_trusts_its_hooks_before_its_thread() {
    let f = with_hook(&Scenario::codex_with_hook("Done.", &listed())).await;

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [codex] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        methods(&codex)[..7],
        [
            "initialize",
            "initialized",
            "hooks/list",
            "config/batchWrite",
            "hooks/list",
            "account/read",
            "thread/start",
        ]
    );
    let home = codex.env.get("CODEX_HOME").expect("the harness home");
    let config = fs::read_to_string(format!("{home}/config.toml")).expect("the home's config");
    assert!(
        config.contains("[[hooks.Stop]]") && config.contains("$CODEX_HOME/pandra-hooks/run/1"),
        "{config}"
    );
}

/// Codex names the hooks' file with its home's links resolved, so a data directory reached
/// through a link still matches the hooks Pandra wrote.
#[tokio::test]
async fn a_codex_run_trusts_its_hooks_in_a_linked_data_directory() {
    let f = with_hook(&Scenario::codex_with_hook("Done.", &listed())).await;
    let data = f.temp.path().join("data");
    fs::create_dir(&data).expect("create the data home");
    let link = f.temp.path().join("link");
    std::os::unix::fs::symlink(&data, &link).expect("link the data home");
    let cx = f.context(&[("XDG_DATA_HOME", link.display().to_string())]);

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
}

#[tokio::test]
async fn a_hook_codex_does_not_trust_fails_the_run() {
    let f = with_hook(&Scenario::codex_with_untrusted_hook(&listed())).await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HookTrustFailed, "{error:?}");
    assert!(
        error.message.contains("Stop") && error.message.contains("pandra-hooks/run/1"),
        "{error:?}"
    );
    let [codex] = f.conversations().try_into().expect("one conversation");
    assert!(
        !methods(&codex)
            .iter()
            .any(|method| method == "thread/start"),
        "{:?}",
        methods(&codex)
    );
}
