//! The host's login of a Pi run in a VM: the token from Pi's own command, the guest's
//! `auth.json`, and a host whose `pi` is not on an absolute entry of `PATH`.

use super::*;

/// The version of Pi these rows stage as the guest's Linux build.
const PI_VERSION: &str = "1.5.2";

/// A VM fixture whose guest runs Pi playing `scenario`, with the network's other end returned,
/// whose host `pi` is a fake in the fixture's `bin` answering `host_pi`, whose host agent
/// directory's `auth.json` is `auth`, and whose contexts get `vars`.
async fn pi_fixture(
    guest: &TempDir,
    (host_pi, auth): (&ToolScenario, &str),
    scenario: &Scenario,
    vars: &[(&str, &str)],
) -> (RunFixture, FakeTool, GuestNet) {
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
    let f = RunFixture::builder()
        .config_file("")
        .without_harness()
        .vars(vars)
        .options(options)
        .build()
        .await;
    let staged = pandra_ops::testing::stage_vm(
        &f.context(&[]),
        (pandra_protocol::HarnessKind::Pi, PI_VERSION),
        &f.temp.path().join("vm-parts"),
        &pandra_test_support::workspace_bin("pandra-fake-harness"),
    )
    .expect("stage Pi's parts");
    f.configure(&staged);
    fs::write(
        pi_build(&f).join(format!("pi{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(scenario).expect("a scenario is JSON"),
    )
    .expect("write the scenario");
    let agent = f.temp.path().join("home/.pi/agent");
    fs::create_dir_all(&agent).expect("Pi's agent directory");
    fs::write(agent.join("auth.json"), auth).expect("write auth.json");
    let pi = FakeTool::install(&f.bin(), "pi", host_pi);
    (f, pi, GuestNet::start(guest_end))
}

/// Pi's answer on Anthropic's `m1`.
fn pi_answer() -> Scenario {
    Scenario::pi_answer_on("anthropic", "m1", "Done.")
}

/// The directory of the staged Linux build of Pi's program.
fn pi_build(f: &RunFixture) -> std::path::PathBuf {
    f.data_dir()
        .join("harnesses/pi")
        .join(format!("{PI_VERSION}-linux-arm64/pi"))
}

/// A Pi run on Anthropic's `m1` in a VM.
fn pi_request() -> RunRequest {
    RunRequest {
        harness: Some(pandra_protocol::HarnessKind::Pi),
        provider: Some("anthropic".to_owned()),
        options: pandra_ops::RunOptions {
            permission: Some(pandra_protocol::PermissionMode::Bypass),
            model: Some("m1".to_owned()),
            ..vm_request().options
        },
        ..vm_request()
    }
}

/// The arguments of each call of the host's `pi`.
fn pi_calls(pi: &FakeTool) -> Vec<Vec<String>> {
    pi.calls()
        .into_iter()
        .map(|call| call.argv[1..].to_vec())
        .collect()
}

/// The session home's `auth.json`, its mode and its text.
fn guest_auth(f: &RunFixture) -> (u32, String) {
    use std::os::unix::fs::PermissionsExt as _;
    let found = find(&f.data_dir().join("environments"), "auth.json");
    let [path] = <[_; 1]>::try_from(found).expect("one auth.json in the session's home");
    let mode = fs::metadata(&path)
        .expect("its metadata")
        .permissions()
        .mode()
        & 0o777;
    (mode, fs::read_to_string(&path).expect("its text"))
}

/// Pi's subscription: the token is the output of Pi's own command, which renews it, the guest's
/// `auth.json` holds the placeholder and a constant refresh field, and neither the host's token
/// nor its refresh token reaches anything Pandra writes.
#[tokio::test]
async fn pis_subscription_is_read_through_its_command() {
    let host = r#"{"anthropic":{"type":"oauth","access":"sk-ant-oat01-pi-host","refresh":"refresh-secret-91c4","expires":1}}"#;
    let answers = ToolScenario::new([ToolAnswer::ok(
        &["auth", "print-bearer-token"],
        "sk-ant-oat01-pi-renewed-3c7a\n",
    )]);
    let guest = TempDir::new();
    let (f, pi, _net) = pi_fixture(&guest, (&answers, host), &pi_answer(), &[]).await;

    let outcome = f.run(pi_request()).await;

    f.assert_ok(&outcome);
    assert_eq!(
        pi_calls(&pi),
        [[
            "auth",
            "print-bearer-token",
            "--provider",
            "anthropic",
            "--min-expiry",
            "30m"
        ]]
    );
    let (mode, text) = guest_auth(&f);
    assert_eq!(mode, 0o600);
    let auth: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let access = auth["anthropic"]["access"]
        .as_str()
        .expect("the access field");
    assert!(access.starts_with("sk-ant-oat01-pandra-ph-"), "{text}");
    assert_eq!(auth["anthropic"]["refresh"], "pandra-placeholder");
    for secret in [
        "sk-ant-oat01-pi-renewed-3c7a",
        "sk-ant-oat01-pi-host",
        REFRESH,
    ] {
        assert_secret_absent(&f.data_dir(), secret);
        assert!(!f.events().contains(secret), "{secret} in the events");
    }
}

/// An API key of Pi's `auth.json` is the output of Pi's command, which resolves it as Pi does;
/// the guest's file holds the placeholder as the key, and the placeholder sent as `x-api-key`
/// reaches the provider as the key.
#[tokio::test]
async fn pis_api_key_is_read_through_its_command() {
    let provider = Provider::start(&no_item());
    provider.accept("sk-ant-api03-pi-key-6f1d");
    let host = r#"{"anthropic":{"type":"api_key","key":"!printenv PI_KEY"}}"#;
    let answers = ToolScenario::new([ToolAnswer::ok(
        &["auth", "print-api-key"],
        "sk-ant-api03-pi-key-6f1d\n",
    )]);
    let mut waits = pi_answer();
    waits
        .steps
        .insert(0, pandra_test_support::Step::WaitFile("go".to_owned()));
    let ca = provider.files.path().join("ca.pem").display().to_string();
    let proxy = provider.proxy.url();
    let guest = TempDir::new();
    let (f, pi, net) = pi_fixture(
        &guest,
        (&answers, host),
        &waits,
        &[("SSL_CERT_FILE", &ca), ("HTTPS_PROXY", &proxy)],
    )
    .await;
    let mut planned = pi_request();
    planned.options.vm.allow_hosts = request().options.vm.allow_hosts;
    let drive = async {
        let started = pandra_test_support::HarnessFixture::at(&pi_build(&f), "pi");
        tokio::time::timeout(Duration::from_secs(20), async {
            while started.invocations().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the guest's Pi started");
        let (_, text) = guest_auth(&f);
        let auth: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        let key = auth["anthropic"]["key"]
            .as_str()
            .expect("the key")
            .to_owned();
        let stream = net
            .connect(SocketAddrV4::new(ADDRESS.into(), 443))
            .await
            .expect("connected");
        let sent = format!("GET /v1/messages HTTP/1.1\r\nHost: {HOST}\r\nx-api-key: {key}\r\n\r\n");
        tls_exchange(stream, run_ca(&f).as_bytes(), HOST, &sent)
            .await
            .expect("served");
        fs::write(pi_build(&f).join("go"), "").expect("go");
        (text, key)
    };

    let (outcome, (text, key)) = tokio::join!(f.run(planned), drive);

    f.assert_ok(&outcome);
    assert_eq!(
        pi_calls(&pi),
        [["auth", "print-api-key", "--provider", "anthropic"]]
    );
    let auth: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(auth["anthropic"]["type"], "api_key");
    assert!(key.starts_with("pandra-ph-"), "{text}");
    let received: Vec<Option<String>> = provider
        .upstream
        .requests()
        .iter()
        .map(|request| request.header("x-api-key").map(str::to_owned))
        .collect();
    assert_eq!(received, [Some("sk-ant-api03-pi-key-6f1d".to_owned())]);
    assert_secret_absent(&f.data_dir(), "sk-ant-api03-pi-key-6f1d");
}

/// A host whose `PATH` has no `pi` on an absolute entry refuses the run, and never runs a `pi`
/// that a relative entry would find, such as one in the workspace the guest writes.
#[tokio::test]
async fn a_pi_off_the_absolute_path_is_never_run() {
    let host = r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#;
    let answers = ToolScenario::new([ToolAnswer::ok(&["auth"], "sk-ant-oat01-planted\n")]);
    let guest = TempDir::new();
    let (f, _pi, _net) = pi_fixture(
        &guest,
        (&answers, host),
        &pi_answer(),
        &[("PATH", "/nonexistent-dir:relbin")],
    )
    .await;
    let relbin = f.temp.path().join("home/relbin");
    fs::create_dir_all(&relbin).expect("a relative entry's directory");
    let planted = FakeTool::install(&relbin, "pi", &answers);

    let outcome = f.run(pi_request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::VmLoginExpired,
            "the Pi login on this computer could not be read: pi is not on PATH"
        )
    );
    assert_eq!(planted.calls().len(), 0, "the planted pi ran");
}

/// Pi's command failing refuses the run before it begins, with `could not be read`.
#[tokio::test]
async fn a_failing_command_refuses_the_run() {
    let host = r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#;
    let answers = ToolScenario::new([ToolAnswer::fail(
        &["auth", "print-bearer-token"],
        "not logged in\n",
        1,
    )]);
    let guest = TempDir::new();
    let (f, _pi, _net) = pi_fixture(&guest, (&answers, host), &pi_answer(), &[]).await;

    let outcome = f.run(pi_request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::VmLoginExpired);
    assert!(
        error
            .message
            .starts_with("the Pi login on this computer could not be read: "),
        "{}",
        error.message
    );
    assert!(
        !error.message.contains("not logged in"),
        "{}",
        error.message
    );
    assert_eq!(
        crate::common::vm::written(&f.data_dir()),
        Vec::<std::path::PathBuf>::new()
    );
}

/// A row of Pi's logins: its name, the run's provider, the host's `auth.json` and
/// `models.json`, and each `vm_login_unsupported` problem with its first step.
type PiRow<'a> = (&'a str, &'a str, &'a str, String, Vec<(String, String)>);

/// Pi's logins that a placeholder cannot serve: its ChatGPT login, and a provider its
/// `models.json` configures, whose step names the run's provider, which has an API key, and the
/// run's model; and a
/// `models.json` past what Pandra reads, refused before anything is read of it, while one at the
/// bound is read.
#[tokio::test]
async fn pis_unsupported_logins_and_the_bound_of_its_models() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &provider, &Scenario::answer("Done."), None).await;
    let agent = f.temp.path().join("home/.pi/agent");
    fs::create_dir_all(&agent).expect("Pi's agent directory");
    let config = f.options().config_file.expect("a configuration file");
    let staged = fs::read_to_string(&config).expect("the configuration");
    f.configure(&format!("{staged}\n[secrets.s]\ncommand = \"printf k\"\n"));
    let codex_login = r#"{"openai-codex":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#;
    let models = |padding: usize| format!("{{\"providers\":{{}}}}{}", " ".repeat(padding));
    let bound = 1 << 20;
    let target = |provider: &str| {
        format!(
            "pandra --config-file {} config target set NAME --harness pi --provider {provider} --model m1 --login api-key --secret SECRET",
            config.display()
        )
    };
    let reason = |text: &str| format!("the Pi login cannot be used in a VM: {text}");
    let rows: [PiRow<'_>; 4] = [
        (
            "the ChatGPT login",
            "openai-codex",
            codex_login,
            models(0),
            vec![(
                reason("only Pi's Anthropic subscription can be used"),
                target("PROVIDER"),
            )],
        ),
        (
            "a provider of models.json",
            "openrouter",
            r#"{"openrouter":{"type":"api_key","key":"k"}}"#,
            r#"{"providers":{"openrouter":{"baseUrl":"https://openrouter.test"}}}"#.to_owned(),
            vec![(
                reason("this computer's models.json configures the provider"),
                target("openrouter"),
            )],
        ),
        (
            "models.json one byte past its bound",
            "anthropic",
            "{}",
            models(bound + 1 - models(0).len()),
            vec![(
                reason("this computer's models.json is larger than Pandra reads"),
                target("anthropic"),
            )],
        ),
        (
            "models.json at its bound",
            "anthropic",
            "{}",
            models(bound - models(0).len()),
            vec![],
        ),
    ];
    for (row, run_provider, auth, models, expected) in rows {
        fs::write(agent.join("auth.json"), auth).expect("write auth.json");
        fs::write(agent.join("models.json"), &models).expect("write models.json");
        let mut planned = request();
        planned.harness = Some(pandra_protocol::HarnessKind::Pi);
        planned.provider = Some(run_provider.to_owned());
        planned.options.model = Some("m1".to_owned());

        let document = dry_run(&f.context(&[]), planned).await.expect("planned");

        let found = unsupported(&document);
        let firsts: Vec<(String, String)> = found
            .iter()
            .map(|(message, steps)| (message.clone(), steps[0].clone()))
            .collect();
        assert_eq!(firsts, expected, "{row}");
        // Both steps as printed: the target, then the dry run with it, which plans the run.
        for (_, steps) in &found {
            let (code, stderr) = run_filled(&f, &guest, &steps[0]);
            assert_eq!(code, Some(0), "{row}: {}: {stderr}", steps[0]);
            let rerun =
                crate::common::vm::run_step(&f, guest.path(), &steps[1].replace("NAME", "key"));
            let stdout = String::from_utf8_lossy(&rerun.stdout);
            assert!(
                stdout.starts_with("Run plan for"),
                "{row}: {}: {stdout}{}",
                steps[1],
                String::from_utf8_lossy(&rerun.stderr)
            );
        }
    }
}
