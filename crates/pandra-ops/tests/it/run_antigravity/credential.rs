//! A target's Gemini API key on Antigravity CLI: the proxy sends it as `X-Goog-Api-Key` to the
//! target's own base URL, and a run drops a base URL that only the shell sets.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pandra_protocol::Outcome;
use pandra_test_support::{HttpResponse, Scenario, Step, TempDir, TlsServer, assert_secret_absent};

use super::{ANSWER, request};
use crate::common::runs::RunFixture;

const REAL_KEY: &str = "AIzaSy-real-key-4c1e";

/// A target `g`, the default, whose Gemini API key is the file `key`, with `base` lines.
fn gemini_target(key: &Path, base: &str) -> String {
    format!(
        "[defaults]\ntarget = \"g\"\n\n[targets.g]\nharness = \"antigravity\"\nenv.GEMINI_API_KEY = {{ secret = \"k\" }}\n{base}\n[secrets.k]\nfile = \"{}\"\n",
        key.display()
    )
}

/// `agy`'s answer after a GET of `url` with the key of its environment in `X-Goog-Api-Key`.
fn fetching(url: String) -> Scenario {
    let mut scenario = Scenario::agy_answer(ANSWER);
    scenario.steps.insert(
        0,
        Step::Fetch {
            url,
            headers: BTreeMap::from([(
                "X-Goog-Api-Key".to_owned(),
                "${env:GEMINI_API_KEY}".to_owned(),
            )]),
            record: "fetch.json".to_owned(),
        },
    );
    scenario
}

/// The key reaches the target's `GOOGLE_GEMINI_BASE_URL` in the header `agy` sends it in, while
/// `agy` holds only a placeholder.
#[tokio::test]
async fn a_gemini_key_reaches_the_target_s_base_url_as_its_header() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hi"));
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let ca = server.ca_file();
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&fetching(server.url("/v1beta/models")))
        .config_file("")
        .vars(&[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
        ])
        .build()
        .await;
    let base = format!("env.GOOGLE_GEMINI_BASE_URL = \"{}\"\n", server.url(""));
    f.configure(&gemini_target(&key, &base));

    let outcome = f
        .run(pandra_ops::RunRequest {
            harness: None,
            ..request()
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let requests = server.requests();
    assert_eq!(requests[0].header("x-goog-api-key"), Some(REAL_KEY));
    let [start] = f.conversations().try_into().expect("one conversation");
    let placeholder = start.env.get("GEMINI_API_KEY").expect("the variable");
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert_secret_absent(&f.data_dir(), "real-key-4c1e");
}

/// A base URL the shell sets, which the target does not, leaves the run, so `agy` sends the key
/// to Google, the origin the proxy binds it to.
#[tokio::test]
async fn a_base_url_only_the_shell_sets_leaves_the_run() {
    let inputs = TempDir::new();
    let key = inputs.path().join("k");
    fs::write(&key, REAL_KEY).expect("write the key");
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .config_file("")
        .vars(&[("GOOGLE_GEMINI_BASE_URL", "https://elsewhere.example.com")])
        .build()
        .await;
    f.configure(&gemini_target(&key, ""));

    let outcome = f
        .run(pandra_ops::RunRequest {
            harness: None,
            ..request()
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(start.env.get("GOOGLE_GEMINI_BASE_URL"), None);
}
