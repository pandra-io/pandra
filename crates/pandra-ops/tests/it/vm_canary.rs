//! No credential the run's proxy injects enters the VM: a VM run with a target key, an MCP
//! server's secret header, and an `env` secret, whose two injected values appear only in the
//! upstream request to their own origin; a run with the host's Claude Code login and a token for
//! named hosts, whose values appear in nothing the run writes; and with `secret-proxy = false`
//! the target key only in the harness's environment and the launch script that exports it.
//!
//! The target's values come from the context's variables, so no file the test writes holds them.

use std::fs;
use std::path::Path;

use base64::Engine as _;
use pandra_test_support::{GuestNet, TempDir, assert_secret_absent, files_holding};

use crate::common::runs::RunFixture;
use crate::common::vm::{
    Contexts, find, guest_harness, harness_started, linux_harness, networked_with, waiting,
};
use crate::vm_credentials::{
    MODELS, NOTES, SecretProxy, Upstreams, exchange, get, mcp_header, request, run_ca,
};
use crate::vm_tokens::{LOGIN, VALUE as TOKEN};

const TARGET: &str = "CANARY-TARGET-7f3a";
const MCP: &str = "CANARY-MCP-9c1e";
const GRANTED: &str = "GRANTED-ENV-22b0";

/// The run's configuration after the staged parts, whose last table is the harness's: the
/// harness's `secret-proxy`, a target whose API key and base URL name the model's origin, the
/// agent's remote server with a secret header, and an `env` entry of the agent from a secret.
fn config(f: &RunFixture, upstreams: &Upstreams, secret_proxy: SecretProxy) -> String {
    let secret_proxy = matches!(secret_proxy, SecretProxy::On);
    let models = upstreams.models.port();
    let notes = upstreams.notes.port();
    let id = f.identity();
    format!(
        r#"secret-proxy = {secret_proxy}

[defaults]
target = "w"

[targets.w]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "k" }}
env.ANTHROPIC_BASE_URL = "https://{MODELS}:{models}"

[secrets.k]
env = "HOST_TARGET"

[secrets.t]
env = "HOST_MCP"

[secrets.g]
env = "HOST_GRANTED"

[mcp.notes-work]
inputs.token = {{ secret = "t", format = "Bearer {{}}" }}

[agents."{id}"]
mcp.notes = "notes-work"
env.GRANTED = {{ secret = "g" }}

[allowed-servers."{id}".notes]
inputs = {{ token = {{ secret = "t", format = "Bearer {{}}" }} }}
url = "https://{NOTES}:{notes}/mcp"
"#
    )
}

/// A VM fixture whose guest waits for `go`, recording its MCP configuration, with the package's
/// remote server at the notes origin and the three values in the context's variables; and the
/// guest's network.
async fn fixture(
    guest: &TempDir,
    upstreams: &Upstreams,
    secret_proxy: SecretProxy,
) -> (RunFixture, GuestNet) {
    let scenario = waiting()
        .with_mcp_status(vec![vec![
            serde_json::json!({"name": "notes", "status": "connected"}),
        ]])
        .recording_file("--mcp-config", "mcp.json");
    let ca = upstreams.ca_file();
    let contexts = Contexts {
        vars: &[
            ("SSL_CERT_FILE", &ca),
            ("HOST_TARGET", TARGET),
            ("HOST_MCP", MCP),
            ("HOST_GRANTED", GRANTED),
        ],
        ..Contexts::default()
    };
    let (f, device) = networked_with(guest, &scenario, "", contexts).await;
    f.define(&format!(
        "\n[mcp-servers.notes]\nurl = \"https://{NOTES}:{}/mcp\"\nheaders.Authorization = \"{{token}}\"\n\n[mcp-servers.notes.inputs.token]\nsecret = true\nrequired = true\n",
        upstreams.notes.port()
    ));
    let staged = fs::read_to_string(f.options().config_file.expect("a configuration file"))
        .expect("the staged configuration");
    f.configure(&format!("{staged}{}", config(&f, upstreams, secret_proxy)));
    (f, GuestNet::start(device))
}

/// The two injected values, each also in its base64 form.
fn injected() -> [String; 4] {
    let base64 = |value| base64::engine::general_purpose::STANDARD.encode(value);
    [
        TARGET.to_owned(),
        base64(TARGET),
        MCP.to_owned(),
        base64(MCP),
    ]
}

/// With the proxy, the target key and the MCP header are each in the one upstream request to
/// their own origin and in nothing the run wrote, in the fixture's directories, the test guest's,
/// the events, or the answers the guest read; the `env` secret is in the harness's environment.
#[tokio::test]
async fn no_injected_credential_enters_the_vm() {
    let upstreams = Upstreams::start();
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &upstreams, SecretProxy::On).await;
    let (models, notes) = (upstreams.models.port(), upstreams.notes.port());
    let drive = async {
        harness_started(&f).await;
        let started = guest_harness(&f).invocations();
        let env = started.last().expect("the harness started").env.clone();
        let (_, header) = mcp_header(&f).await;
        let ca = run_ca(&f);
        let answers = [
            exchange(
                &net,
                models,
                (ca.as_bytes(), MODELS),
                &get(
                    MODELS,
                    models,
                    &format!("x-api-key: {}", env["ANTHROPIC_API_KEY"]),
                ),
            )
            .await,
            exchange(
                &net,
                notes,
                (ca.as_bytes(), NOTES),
                &get(NOTES, notes, &format!("Authorization: {header}")),
            )
            .await,
        ];
        // While the run lives, so its private directory is there too.
        for value in injected() {
            assert_secret_absent(f.temp.path(), &value);
            assert_secret_absent(guest.path(), &value);
        }
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        (env, answers)
    };

    let (outcome, (env, answers)) = tokio::join!(f.run(request(&upstreams)), drive);

    f.assert_ok(&outcome);
    let answers: Vec<String> = answers
        .into_iter()
        .map(|answer| answer.expect("served"))
        .collect();
    assert_eq!(env.get("GRANTED").map(String::as_str), Some(GRANTED));
    let to_models = upstreams.models.requests();
    let to_notes = upstreams.notes.requests();
    assert_eq!(to_models.len(), 1, "{to_models:?}");
    assert_eq!(to_models[0].header("x-api-key"), Some(TARGET));
    assert_eq!(to_notes.len(), 1, "{to_notes:?}");
    assert_eq!(
        to_notes[0].header("authorization"),
        Some(format!("Bearer {MCP}").as_str())
    );
    assert!(!format!("{to_models:?}").contains(MCP), "{to_models:?}");
    assert!(!format!("{to_notes:?}").contains(TARGET), "{to_notes:?}");
    let events = f.events();
    for value in injected() {
        assert_secret_absent(f.temp.path(), &value);
        assert_secret_absent(guest.path(), &value);
        assert!(!events.contains(&value), "{value} in the events");
        assert!(
            !answers.iter().any(|answer| answer.contains(&value)),
            "{value} in an answer"
        );
    }
}

/// The values of the host's Claude Code login and of a token for named hosts, each also in its
/// base64 form, are in nothing the run writes, while it lives and after: the guest's variables hold
/// placeholders, and the run's private directory and the harness home are in the data directory,
/// which the run's configuration and the host's login file are not.
#[tokio::test]
async fn neither_the_login_nor_a_token_enters_the_vm() {
    let upstreams = crate::vm_tokens::Upstreams::start();
    let guest = TempDir::new();
    let (f, _net) = crate::vm_tokens::fixture(&guest, &upstreams).await;
    let base64 = |value| base64::engine::general_purpose::STANDARD.encode(value);
    let values = [
        LOGIN.to_owned(),
        base64(LOGIN),
        TOKEN.to_owned(),
        base64(TOKEN),
    ];
    let drive = async {
        harness_started(&f).await;
        let started = guest_harness(&f).invocations();
        let env = started.last().expect("the harness started").env.clone();
        assert_eq!(
            find(&f.data_dir(), "boot.json").len(),
            1,
            "the boot file is scanned"
        );
        for value in &values {
            assert_secret_absent(&f.data_dir(), value);
            assert_secret_absent(guest.path(), value);
        }
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        env
    };

    let (outcome, env) = tokio::join!(f.run(crate::vm_tokens::request(&upstreams)), drive);

    f.assert_ok(&outcome);
    for variable in ["CLAUDE_CODE_OAUTH_TOKEN", "GH_TOKEN"] {
        assert!(
            env.get(variable)
                .is_some_and(|value| value.contains("pandra-ph-")),
            "{variable}: {env:?}"
        );
    }
    let events = f.events();
    for value in &values {
        assert!(
            !env.values().any(|held| held.contains(value.as_str())),
            "{value} in the environment"
        );
        assert_secret_absent(&f.data_dir(), value);
        assert_secret_absent(guest.path(), value);
        assert!(!events.contains(value.as_str()), "{value} in the events");
    }
}

/// With `secret-proxy = false`, the target key enters the VM as a value: it is in the harness's
/// environment, and among the files only in the launch script that exports it and the fake
/// harness's record of that environment.
#[tokio::test]
async fn without_the_proxy_the_key_is_only_in_the_harness_environment() {
    let upstreams = Upstreams::start();
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &upstreams, SecretProxy::Off).await;
    let drive = async {
        harness_started(&f).await;
        let started = guest_harness(&f).invocations();
        let env = started.last().expect("the harness started").env.clone();
        // While the run lives, so its private directory is there too.
        let mut live = files_holding(f.temp.path(), TARGET);
        live.extend(files_holding(guest.path(), TARGET));
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        (env, live)
    };

    let (outcome, (env, mut found)) = tokio::join!(f.run(request(&upstreams)), drive);

    f.assert_ok(&outcome);
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some(TARGET)
    );
    // The fake harness's record of its environment, and the launch script that exports it, in
    // the run's private directory.
    found.sort();
    let [recorded, script] = found.as_slice() else {
        panic!("two files: {found:?}");
    };
    assert_eq!(recorded, &linux_harness(&f).join("claude.record.jsonl"));
    let launch = script
        .parent()
        .and_then(Path::parent)
        .expect("the launch directory");
    assert_eq!(
        (
            script.file_name(),
            script.parent().and_then(Path::file_name),
            launch.parent()
        ),
        (
            Some("0.sh".as_ref()),
            Some("guest".as_ref()),
            Some(f.data_dir().join("tmp").as_path())
        ),
        "{script:?}"
    );
    assert!(
        launch
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("launch-")),
        "{script:?}"
    );
    assert_eq!(
        files_holding(f.temp.path(), TARGET),
        [linux_harness(&f).join("claude.record.jsonl")]
    );
    assert!(!f.events().contains(TARGET));
}
