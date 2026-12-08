//! How a credential reaches the harness's origin, through the proxy or the environment, and the secret failures.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pandra_ops::RunRequest;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_protocol::{ErrorCode, InteractionMode, Outcome};
use pandra_state::launch_dir;
use pandra_test_support::{
    HttpResponse, Invocation, Scenario, Step, TEST_CA_PEM, TempDir, TlsServer, assert_secret_absent,
};
use serde_json::Value;

use super::{ANSWER, entries, session_of};
use crate::common::runs::{RunFixture, request};

/// The scenario that GETs `url` with the API key header of the harness's environment before it
/// answers, writing the outcome to `fetch.json` beside the program.
fn fetching(url: String) -> Scenario {
    let mut scenario = Scenario::answer(ANSWER);
    scenario.steps.insert(
        0,
        Step::Fetch {
            url,
            headers: BTreeMap::from([(
                "x-api-key".to_owned(),
                "${env:ANTHROPIC_API_KEY}".to_owned(),
            )]),
            record: "fetch.json".to_owned(),
        },
    );
    scenario
}

/// A target `w`, the default, whose API key is the file `key` and whose provider is `base`, with
/// `secret-proxy` set to `secret_proxy`.
fn credential_config(key: &Path, base: &str, secret_proxy: &str) -> String {
    format!(
        r#"[defaults]
target = "w"

[harnesses.claude-code]
secret-proxy = {secret_proxy}

[targets.w]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "k" }}
env.ANTHROPIC_BASE_URL = "{base}"

[secrets.k]
file = "{}"
"#,
        key.display()
    )
}

const REAL_KEY: &str = "sk-ant-api03-real-7f3a9c";

#[tokio::test]
async fn credential_reaches_the_origin_through_the_proxy() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hi"));
    // The canary lives outside the fixture's directory, which must never hold it.
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let ca = server.ca_file();
    let f = RunFixture::builder()
        .scenario(&fetching(server.url("/v1/messages")))
        .vars(&[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
            // A competing credential of the shell, which the target's replaces.
            ("ANTHROPIC_AUTH_TOKEN", "shell-token"),
        ])
        .build()
        .await;
    f.configure(&credential_config(&key, &server.url(""), "true"));

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let fetched: Value =
        serde_json::from_slice(&fs::read(f.bin().join("fetch.json")).expect("the fetch's record"))
            .expect("JSON");
    assert_eq!(fetched["status"], 200, "{fetched}");
    let requests = server.requests();
    assert_eq!(requests[0].header("x-api-key"), Some(REAL_KEY));
    let [start] = f.conversations().try_into().expect("one conversation");
    let placeholder = start.env.get("ANTHROPIC_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert!(
        !start.env.contains_key("ANTHROPIC_AUTH_TOKEN"),
        "{:?}",
        start.env
    );
    let run_id = f.record(&session_of(&outcome)).runs[0].run_id;
    assert!(!launch_dir(&f.data_dir(), &run_id).exists());
    assert_secret_absent(&f.data_dir(), "real-7f3a9c");
    assert_secret_absent(f.temp.path(), "real-7f3a9c");
}

#[tokio::test]
async fn an_env_sourced_credential_leaves_the_harness_environment() {
    // The secret reads the shell's WORK_KEY: the proxy holds the value, and the harness gets
    // only the placeholder, not the variable the value came from.
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hi"));
    let ca = server.ca_file();
    let f = RunFixture::builder()
        .scenario(&fetching(server.url("/v1/messages")))
        .vars(&[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
            ("WORK_KEY", REAL_KEY),
        ])
        .build()
        .await;
    f.configure(&format!(
        "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"k\" }}\nenv.ANTHROPIC_BASE_URL = \"{}\"\n\n[secrets.k]\nenv = \"WORK_KEY\"\n",
        server.url("")
    ));

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(server.requests()[0].header("x-api-key"), Some(REAL_KEY));
    let [start] = f.conversations().try_into().expect("one conversation");
    let placeholder = start.env.get("ANTHROPIC_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert!(!start.env.contains_key("WORK_KEY"), "{:?}", start.env);
}

#[tokio::test]
async fn a_secret_from_env_sets_another_variable() {
    // The secret reads the environment Pandra started with, not a value a layer sets.
    let f = RunFixture::builder()
        .scenario(&Scenario::answer("ok"))
        .vars(&[("GH_TOKEN", "from-shell")])
        .build()
        .await;
    f.configure(
        "[defaults]\ntarget = \"w\"\n\n[defaults.env]\nGH_TOKEN = \"layered\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.GITHUB_TOKEN = { secret = \"gh\" }\n\n[secrets.gh]\nenv = \"GH_TOKEN\"\n",
    );

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        start.env.get("GITHUB_TOKEN").map(String::as_str),
        Some("from-shell")
    );
}

#[tokio::test]
async fn a_namespaced_variable_an_env_source_reads_is_inherited() {
    // PI_* is a harness namespace runs remove, but a logical secret reads PI_KEY, so agents
    // inherit it as before; another PI_* variable is still removed.
    let f = RunFixture::builder()
        .scenario(&Scenario::answer("ok"))
        .vars(&[("PI_KEY", "dummy-key"), ("PI_OTHER", "x")])
        .build()
        .await;
    f.configure("[secrets.pi-key]\nenv = \"PI_KEY\"\n");

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        start.env.get("PI_KEY").map(String::as_str),
        Some("dummy-key")
    );
    assert!(!start.env.contains_key("PI_OTHER"), "{:?}", start.env);
}

#[tokio::test]
async fn a_gateway_url_that_resolves_empty_is_refused() {
    // The URL comes from a secret whose value is empty: the token must not fall back to the
    // provider's API, with the proxy or without it.
    let inputs = TempDir::new();
    let token = inputs.path().join("t");
    fs::write(&token, "gw-token-7f3a9c").expect("write the token");
    let url = inputs.path().join("u");
    fs::write(&url, "").expect("write the empty URL");
    for secret_proxy in ["true", "false"] {
        let f = RunFixture::with_scenario(&Scenario::answer("ok")).await;
        f.configure(&format!(
            "[defaults]\ntarget = \"g\"\n\n[harnesses.claude-code]\nsecret-proxy = {secret_proxy}\n\n[targets.g]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = {{ secret = \"t\" }}\nenv.ANTHROPIC_BASE_URL = {{ secret = \"u\" }}\n\n[secrets.t]\nfile = \"{}\"\n\n[secrets.u]\nfile = \"{}\"\n",
            token.display(),
            url.display()
        ));

        let outcome = f.run(request()).await;

        assert_ne!(outcome.result.outcome, Outcome::Completed, "{secret_proxy}");
        let error = f.errors().pop().expect("an error");
        assert_eq!(
            error.code,
            ErrorCode::ConfigurationInvalid,
            "{secret_proxy}"
        );
        assert_eq!(
            error.message,
            "the target's gateway URL in ANTHROPIC_BASE_URL is empty, so its token has nowhere to go",
            "{secret_proxy}"
        );
        assert_eq!(
            f.conversations(),
            Vec::<Invocation>::new(),
            "the harness never started: {secret_proxy}"
        );
        // Refused before anything is prepared or begun: no generation, run record, or session.
        for dir in ["environments/agents", "sessions"] {
            assert_eq!(
                entries(&f, dir),
                Vec::<String>::new(),
                "{dir}: {secret_proxy}"
            );
        }
        let records: Vec<String> = entries(&f, "run")
            .into_iter()
            .filter(|name| {
                std::path::Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == "json")
            })
            .collect();
        assert_eq!(records, Vec::<String>::new(), "run records: {secret_proxy}");
    }
}

#[tokio::test]
async fn a_resume_whose_gateway_url_resolves_empty_leaves_the_session() {
    let inputs = TempDir::new();
    let token = inputs.path().join("t");
    fs::write(&token, "gw-token-7f3a9c").expect("write the token");
    let url = inputs.path().join("u");
    fs::write(&url, "https://gw.example").expect("write the URL");
    let f = RunFixture::with_scenario(&Scenario::answer("ok")).await;
    f.configure(&format!(
        "[defaults]\ntarget = \"g\"\n\n[harnesses.claude-code]\nsecret-proxy = false\n\n[targets.g]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = {{ secret = \"t\" }}\nenv.ANTHROPIC_BASE_URL = {{ secret = \"u\" }}\n\n[secrets.t]\nfile = \"{}\"\n\n[secrets.u]\nfile = \"{}\"\n",
        token.display(),
        url.display()
    ));
    let created = f.run(request()).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let session = session_of(&created);
    let before = f.record(&session);
    let runs = entries(&f, "run");
    fs::write(&url, "").expect("empty the URL");

    f.resume(ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    })
    .await;

    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert_eq!(f.record(&session), before, "the session is as it was");
    assert_eq!(entries(&f, "run"), runs, "no run record was written");
    assert_eq!(f.conversations().len(), 1, "the harness started once");
}

#[tokio::test]
async fn an_agent_base_url_gets_only_the_placeholder() {
    // The target binds the credential to its own origin; the agent's layer moves the harness's
    // base URL elsewhere, which then receives the placeholder and never the key.
    let target = TlsServer::start(|_| HttpResponse::new(200).body("hi"));
    let elsewhere = TlsServer::start(|_| HttpResponse::new(401));
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let ca = elsewhere.ca_file();
    let f = RunFixture::builder()
        .scenario(&fetching(elsewhere.url("/v1/messages")))
        .vars(&[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
        ])
        .build()
        .await;
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    f.configure(&format!(
        "{}\n[agents.\"{}\"]\nenv.ANTHROPIC_BASE_URL = \"{}\"\n",
        credential_config(&key, &target.url(""), "true"),
        identity.display(),
        elsewhere.url("")
    ));

    f.run(request()).await;

    let requests = elsewhere.requests();
    let sent = requests[0].header("x-api-key").expect("the header");
    assert!(sent.starts_with("pandra-ph-"), "{sent}");
    assert_eq!(target.requests(), []);
    assert_secret_absent(&f.data_dir(), "real-7f3a9c");
}

#[tokio::test]
async fn an_inherited_base_url_that_a_layer_repeats_gets_only_the_placeholder() {
    // The target names no base URL, and the shell and the agent's layer name the same one: the
    // layer keeps the variable in the run, but only the target moves the credential, so the URL
    // receives the placeholder.
    let elsewhere = TlsServer::start(|_| HttpResponse::new(401));
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let ca = elsewhere.ca_file();
    let url = elsewhere.url("");
    let f = RunFixture::builder()
        .scenario(&fetching(elsewhere.url("/v1/messages")))
        .vars(&[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
            ("ANTHROPIC_BASE_URL", url.as_str()),
        ])
        .build()
        .await;
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    f.configure(&format!(
        "{}\n[agents.\"{}\"]\nenv.ANTHROPIC_BASE_URL = \"{url}\"\n",
        credential_config(&key, "", "true").replace("env.ANTHROPIC_BASE_URL = \"\"\n", ""),
        identity.display(),
    ));

    f.run(request()).await;

    let requests = elsewhere.requests();
    let sent = requests[0].header("x-api-key").expect("the header");
    assert!(sent.starts_with("pandra-ph-"), "{sent}");
    assert_secret_absent(&f.data_dir(), "real-7f3a9c");
}

#[tokio::test]
async fn another_variable_passes_as_its_value() {
    // A secret in a variable that is no credential of the harness reaches it as its value: Pandra
    // does not know where the harness sends it.
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let f = RunFixture::with_scenario(&Scenario::answer("ok")).await;
    f.configure(&format!(
        "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.AWS_BEARER_TOKEN_BEDROCK = {{ secret = \"k\" }}\n\n[secrets.k]\nfile = \"{}\"\n",
        key.display()
    ));

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        start
            .env
            .get("AWS_BEARER_TOKEN_BEDROCK")
            .map(String::as_str),
        Some(REAL_KEY)
    );
    assert!(
        !start.env.contains_key("HTTPS_PROXY"),
        "no proxy: {:?}",
        start.env
    );
}

#[tokio::test]
async fn credential_is_in_the_environment_without_the_proxy() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hi"));
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let ca = server.ca_file();
    let f = RunFixture::builder()
        .scenario(&fetching(server.url("/v1/messages")))
        .vars(&[("SSL_CERT_FILE", ca.to_str().expect("UTF-8"))])
        .build()
        .await;
    f.configure(&credential_config(&key, &server.url(""), "false"));

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert!(!start.env.contains_key("HTTPS_PROXY"), "{:?}", start.env);
    assert_eq!(
        start.env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some(REAL_KEY)
    );
    assert_eq!(server.requests()[0].header("x-api-key"), Some(REAL_KEY));
    // The fake's own record under bin/ captures the environment it was given on purpose.
    assert_secret_absent(&f.data_dir(), "real-7f3a9c");
    assert_secret_absent(&f.temp.path().join("home"), "real-7f3a9c");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one block per failure, run and resume"
)]
async fn secret_failures_name_the_secret() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    let missing = f.temp.path().join("absent");
    let failing = "echo 'gh: no oauth token found for github.com' >&2; exit 1";
    let config = format!(
        r#"[targets.file]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "k" }}

[targets.cmd]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "gh" }}

[targets.both]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "k" }}
env.TOKEN = {{ secret = "gh" }}

[targets.codex-ca]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "cx" }}

[targets.gateway]
harness = "claude-code"
env.ANTHROPIC_API_KEY = {{ secret = "gh" }}
env.ANTHROPIC_BASE_URL = "http://gwuser:gwpass-7f3a@gw.example"

[secrets.k]
file = "{}"

[secrets.gh]
command = "{failing}"

[secrets.cx]
env = "CODEX_CA_CERTIFICATE"
"#,
        missing.display()
    );
    f.configure(&config);
    let target = |name: &str| RunRequest {
        target: Some(name.to_owned()),
        ..request()
    };

    let outcome = f.run(target("file")).await;
    // The secrets are read before the run begins, so a failure leaves no session behind.
    assert_eq!(outcome.result.session_id, None);
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::SecretMissing);
    assert_eq!(
        error.message,
        format!("secret \"k\" (file {}): no value there", missing.display())
    );

    f.run(target("cmd")).await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::SecretUnreadable);
    assert_eq!(
        error.message,
        format!(
            "`{failing}` failed (exit 1), so secret \"gh\" could not be read\n  gh: no oauth token found for github.com"
        )
    );
    assert_eq!(error.remediation, []);

    f.run(target("both")).await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.message, "2 secrets could not be read");
    // Not every failure is a missing value, so the first failure's code.
    assert_eq!(error.code, ErrorCode::SecretUnreadable);
    assert_eq!(error.issues.len(), 2, "{:?}", error.issues);

    // A plain-http base URL off loopback is refused, and its user information is not repeated.
    f.configure(&config.replace(failing, "printf v"));
    f.run(target("gateway")).await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let shown = serde_json::to_string(&error).expect("JSON");
    assert!(!shown.contains("gwpass"), "{shown}");
    assert!(shown.contains("http://gw.example"), "{shown}");
    // A base URL that does not parse may carry a gateway's token, so it is not shown.
    f.configure(&config.replace(failing, "printf v").replace(
        "http://gwuser:gwpass-7f3a@gw.example",
        "gw.example/tok-9c1e?key=q-41d2",
    ));
    f.run(target("gateway")).await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert_eq!(
        error.message,
        "the target's credential cannot go to the URL in ANTHROPIC_BASE_URL: not an absolute URL"
    );
    assert_eq!(
        (error.issues[0].message.as_str(), &error.issues[0].details),
        (
            "ANTHROPIC_BASE_URL is not an origin the proxy can send the credential to",
            &Some(serde_json::json!({ "variable": "ANTHROPIC_BASE_URL", "origin": null }))
        )
    );
    let shown = serde_json::to_string(&error).expect("JSON");
    assert!(
        !shown.contains("9c1e") && !shown.contains("41d2"),
        "{shown}"
    );
    f.configure(&config);

    // A nested run of the same configuration: its parent removed CODEX_* from its environment.
    let parent = f.run(request()).await;
    let parent_run = f.record(&session_of(&parent)).runs[0].run_id;
    let nested_cx = f.context(&[("PANDRA_RUN_ID", parent_run.to_string())]);

    f.run_in(&nested_cx, target("codex-ca")).await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::SecretMissing);
    assert_eq!(
        error.message,
        "secret \"cx\" comes from CODEX_CA_CERTIFICATE, which a nested run does not receive; give it a keychain or file source, or run it outside the agent"
    );
    let commands: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(commands, ["pandra config secret set cx --keychain",]);

    // A session created at the top level, where the variable is set, resumed by a nested run.
    // The proxy reads the variable as a certificate file, so it holds one.
    let ca = f.temp.path().join("ca.pem");
    fs::write(&ca, TEST_CA_PEM).expect("write the certificate");
    let top = f.context(&[(
        "CODEX_CA_CERTIFICATE",
        ca.to_str().expect("UTF-8").to_owned(),
    )]);
    let created = f.run_in(&top, target("codex-ca")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let resume = ResumeRequest {
        session: SessionChoice::Named(session_of(&created).to_string()),
        prompt: ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    };
    f.resume_in(&nested_cx, resume).await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(
        error.message,
        "secret \"cx\" comes from CODEX_CA_CERTIFICATE, which a nested run does not receive; give it a keychain or file source, or run it outside the agent"
    );
}
