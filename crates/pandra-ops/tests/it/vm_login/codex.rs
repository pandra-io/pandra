//! The host's ChatGPT login of a Codex run in a VM: the access token of `auth.json` at ChatGPT's
//! backend, and its `exp`, read before the run and when the backend rejects the token.

use pandra_test_support::Step;
use serde_json::json;

use super::*;

/// The version of Codex these rows stage as the guest's Linux build.
const CODEX_VERSION: &str = "0.167.2";

const CHATGPT: &str = "chatgpt.com";

/// The backend's path a guest's Codex asks.
const RESPONSES: &str = "/backend-api/codex/responses";

/// A dummy JWT whose payload's `exp` is an hour after the test clock's start; its signature is
/// not valid.
const LIVE: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjE3OTQyNzI0MDB9.sig-not-valid";

/// Another dummy JWT with the same `exp`, which the host's Codex renewed the login to.
const RENEWED: &str =
    "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjE3OTQyNzI0MDAsIm4iOjJ9.sig-not-valid";

/// A dummy JWT whose payload's `exp` is an hour before the test clock's start.
const EXPIRED: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjE3OTQyNjUyMDB9.sig-not-valid";

/// The refresh token of every fixture, which must reach nothing.
const CODEX_REFRESH: &str = "rt_refresh-secret-5a8e";

/// A ChatGPT login of `auth.json` with `access` as its access token.
fn chatgpt_login(access: &str) -> String {
    json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "id_token": "h.e30.s",
            "access_token": access,
            "refresh_token": CODEX_REFRESH,
            "account_id": "acct-0c4f",
        },
        "last_refresh": "2026-11-12T00:00:00Z",
    })
    .to_string()
}

/// A VM fixture whose guest runs Codex playing `scenario`, with `provider` standing for ChatGPT's
/// backend and the user's proxy, the host's `auth.json` holding `auth`, and a host `codex` in the
/// fixture's `bin`.
async fn codex_fixture(
    guest: &TempDir,
    provider: &Provider,
    scenario: &Scenario,
    auth: &str,
) -> (RunFixture, GuestNet) {
    let (host_end, guest_end) = pandra_test_support::socket_pair().expect("a socket pair");
    let device = Mutex::new(Some(host_end));
    let mut options = crate::common::vm::with_guest(guest.path(), ContextOptions::default());
    if let Some(test_guest) = options.test_guest.as_mut() {
        test_guest.network = Some(Arc::new(move || {
            device
                .lock()
                .expect("the device's lock")
                .take()
                .expect("one start takes the device")
        }));
    }
    let ca = provider.files.path().join("ca.pem").display().to_string();
    let proxy = provider.proxy.url();
    let clock: Arc<dyn pandra_fs::Clock> = Arc::<TestClock>::clone(&provider.clock);
    let f = RunFixture::builder()
        .config_file("")
        .without_harness()
        .vars(&[("SSL_CERT_FILE", &ca), ("HTTPS_PROXY", &proxy)])
        .options(options)
        .clock(clock)
        .build()
        .await;
    let staged = pandra_ops::testing::stage_vm(
        &f.context(&[]),
        (pandra_protocol::HarnessKind::Codex, CODEX_VERSION),
        &f.temp.path().join("vm-parts"),
        &pandra_test_support::workspace_bin("pandra-fake-harness"),
    )
    .expect("stage Codex's parts");
    f.configure(&staged);
    fs::write(
        codex_build(&f).join(format!("codex{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(scenario).expect("a scenario is JSON"),
    )
    .expect("write the scenario");
    let home = f.temp.path().join("home/.codex");
    fs::create_dir_all(&home).expect("Codex's directory");
    fs::write(home.join("auth.json"), auth).expect("write auth.json");
    FakeTool::install(&f.bin(), "codex", &ToolScenario::new([]));
    (f, GuestNet::start(guest_end))
}

/// The directory of the staged Linux build of Codex's program.
fn codex_build(f: &RunFixture) -> std::path::PathBuf {
    f.data_dir()
        .join("harnesses/codex")
        .join(format!("{CODEX_VERSION}-linux-arm64/bin"))
}

/// The guest's Codex and the placeholder its start received in `PANDRA_CODEX_API_KEY`, once it
/// started.
async fn codex_placeholder(f: &RunFixture) -> String {
    let codex = pandra_test_support::HarnessFixture::at(&codex_build(f), "codex");
    tokio::time::timeout(Duration::from_secs(20), async {
        while codex.invocations().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the guest's Codex started");
    codex.invocations()[0].env["PANDRA_CODEX_API_KEY"].clone()
}

/// Codex's run that answers once the turn started and `then` played: the steps of
/// [`Scenario::codex_headless`] with `then` after the answer to `turn/start`.
fn codex_turn(then: Vec<Step>) -> Scenario {
    let mut scenario = Scenario::codex_headless("Done.");
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { pattern, .. } if pattern["method"] == "turn/start"))
        .expect("the turn's request");
    // After the request and its answer.
    let at = started + 2;
    scenario.steps.splice(at..at, then);
    scenario
}

/// A Codex run in a VM.
fn codex_request() -> RunRequest {
    RunRequest {
        harness: Some(pandra_protocol::HarnessKind::Codex),
        ..request()
    }
}

/// The guest's placeholder carries the host's access token to ChatGPT's backend, and no
/// refresh token reaches anything.
#[tokio::test]
async fn the_chatgpt_login_reaches_the_backend() {
    let provider = Provider::start_at(CHATGPT, LIVE, &no_item());
    let guest = TempDir::new();
    let scenario = codex_turn(vec![Step::WaitFile("go".to_owned())]);
    let (f, net) = codex_fixture(&guest, &provider, &scenario, &chatgpt_login(LIVE)).await;
    let drive = async {
        let placeholder = codex_placeholder(&f).await;
        let status = ask_at(&net, &run_ca(&f), (CHATGPT, RESPONSES), &placeholder).await;
        fs::write(codex_build(&f).join("go"), "").expect("go");
        (placeholder, status)
    };

    let (outcome, (placeholder, status)) = tokio::join!(f.run(codex_request()), drive);

    f.assert_ok(&outcome);
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert_eq!(status, "200");
    assert_eq!(provider.sent(), [format!("Bearer {LIVE}")]);
    assert_eq!(provider.proxy.authorities()[0], format!("{CHATGPT}:443"));
    for secret in [LIVE, CODEX_REFRESH] {
        assert_secret_absent(&f.data_dir(), secret);
        assert!(!f.events().contains(secret), "{secret} in the events");
    }
}

/// A token whose `exp` is before the clock's now refuses the run before it begins, with the
/// host's `codex login` first, and the backend never hears of it.
#[tokio::test]
async fn an_expired_chatgpt_login_refuses_the_run() {
    let provider = Provider::start_at(CHATGPT, EXPIRED, &no_item());
    let guest = TempDir::new();
    let (f, _net) = codex_fixture(
        &guest,
        &provider,
        &Scenario::codex_headless("Done."),
        &chatgpt_login(EXPIRED),
    )
    .await;

    let outcome = f.run(codex_request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::VmLoginExpired,
            "the Codex login on this computer has expired"
        )
    );
    let first = error.remediation[0].command.clone().unwrap_or_default();
    let config = f.options().config_file.expect("a configuration file");
    assert_eq!(
        first,
        format!(
            "pandra --config-file {} harness login codex",
            config.display()
        )
    );
    assert_eq!(provider.sent(), Vec::<String>::new());
    assert_eq!(
        crate::common::vm::written(&f.data_dir()),
        Vec::<std::path::PathBuf>::new()
    );
}

/// A token whose `exp` passes while the run goes on, the host's `auth.json` unchanged, stops the
/// run at the backend's next `401` with `vm_login_expired`: the host's `codex login`, then the
/// resume of the session, which stays; both requests carried the host's token.
#[tokio::test]
async fn a_chatgpt_login_that_expired_midway_stops_the_run() {
    let provider = Provider::start_at(CHATGPT, LIVE, &no_item());
    let guest = TempDir::new();
    let interrupted = json!({"id": "turn-1", "items": [], "status": "interrupted", "error": null});
    // The thread's record, which a real Codex has written by then, makes the session resumable.
    let scenario = codex_turn(vec![
        Step::WriteFile {
            path: "${env:CODEX_HOME}/sessions/rollout-c0de.jsonl".to_owned(),
            contents: "{}\n".to_owned(),
        },
        Step::expect(json!({"method": "turn/interrupt", "id": 5})),
        Step::Emit(json!({"id": 5, "result": {}})),
        Step::Emit(json!({
            "method": "turn/completed",
            "params": {"threadId": pandra_test_support::CODEX_THREAD, "turn": interrupted},
        })),
        Step::WaitEof,
        Step::Exit(0),
    ]);
    let (f, net) = codex_fixture(&guest, &provider, &scenario, &chatgpt_login(LIVE)).await;
    let drive = async {
        let placeholder = codex_placeholder(&f).await;
        let ca = run_ca(&f);
        let first = ask_at(&net, &ca, (CHATGPT, RESPONSES), &placeholder).await;
        provider.clock.set(START + 7200);
        provider.accept("another token");
        let second = ask_at(&net, &ca, (CHATGPT, RESPONSES), &placeholder).await;
        (first, second)
    };

    let (outcome, (first, second)) = tokio::join!(f.run(codex_request()), drive);

    assert_eq!((first.as_str(), second.as_str()), ("200", "401"));
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::VmLoginExpired,
            "the Codex login on this computer has expired"
        )
    );
    let steps: Vec<(String, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.clone().unwrap_or_default(), step.needs_user))
        .collect();
    let id = outcome.result.session_id.expect("a session");
    let config = f.options().config_file.expect("a configuration file");
    assert_eq!(
        steps.len(),
        4,
        "the sign-in, the resume, a target, and the run on it"
    );
    assert_eq!(
        steps[..2],
        [
            (
                format!(
                    "pandra --config-file {} harness login codex",
                    config.display()
                ),
                true
            ),
            (
                format!(
                    "pandra --config-file {} resume {id} --prompt ...",
                    config.display()
                ),
                false
            ),
        ]
    );
    assert!(
        f.record(&id).resumable,
        "the session stays and can be resumed"
    );
    assert_eq!(
        provider.sent(),
        [format!("Bearer {LIVE}"), format!("Bearer {LIVE}")]
    );
}

/// A token the backend rejects, while the host's `auth.json` already holds a renewed one: the
/// keeper reads it at the first `401` and the guest's next request carries it, and Codex's retry
/// of the rejected credential does not end the turn, which then completes.
#[tokio::test]
async fn a_rejected_chatgpt_token_is_replaced_and_the_turn_goes_on() {
    let provider = Provider::start_at(CHATGPT, RENEWED, &no_item());
    let guest = TempDir::new();
    let retrying = json!({
        "method": "error",
        "params": {
            "error": {"message": "unexpected status 401 Unauthorized", "codexErrorInfo": {"responseStreamDisconnected": {"httpStatusCode": 401}}},
            "willRetry": true,
            "threadId": pandra_test_support::CODEX_THREAD,
            "turnId": "turn-1",
        },
    });
    let scenario = codex_turn(vec![
        Step::WaitFile("retry".to_owned()),
        Step::Emit(retrying),
        Step::WaitFile("go".to_owned()),
    ]);
    let (f, net) = codex_fixture(&guest, &provider, &scenario, &chatgpt_login(LIVE)).await;
    let drive = async {
        let placeholder = codex_placeholder(&f).await;
        let ca = run_ca(&f);
        let auth = f.temp.path().join("home/.codex/auth.json");
        fs::write(&auth, chatgpt_login(RENEWED)).expect("the renewed login");
        let first = ask_at(&net, &ca, (CHATGPT, RESPONSES), &placeholder).await;
        fs::write(codex_build(&f).join("retry"), "").expect("retry");
        tokio::time::timeout(Duration::from_secs(20), async {
            while ask_at(&net, &ca, (CHATGPT, RESPONSES), &placeholder).await != "200" {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the renewed token was accepted");
        fs::write(codex_build(&f).join("go"), "").expect("go");
        first
    };

    let (outcome, first) = tokio::join!(f.run(codex_request()), drive);

    assert_eq!(first, "401");
    f.assert_ok(&outcome);
    let sent = provider.sent();
    assert_eq!(sent.first(), Some(&format!("Bearer {LIVE}")));
    assert_eq!(sent.last(), Some(&format!("Bearer {RENEWED}")));
}
