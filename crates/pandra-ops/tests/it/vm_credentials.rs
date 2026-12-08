//! A VM run's target credential and an MCP server's secret header: placeholders the run's proxy
//! injects on the host, or with `secret-proxy = false` values that enter the VM, and what the
//! guest's connections to their origins and to other hosts meet.
//!
//! The test serves each origin itself at `127.0.0.1` under a name of its own, which the guest
//! reaches through an address rule with the name in its TLS handshake, as the proxy then does.

use std::fs;
use std::net::SocketAddrV4;

use pandra_ops::{RunRequest, dry_run};
use pandra_protocol::{CredentialDelivery, Event, IssueCode, Outcome};
use pandra_test_support::{
    GuestNet, HttpResponse, TEST_CA_PEM, TempDir, TlsServer, named_ca_pem, tls_exchange,
};

use crate::common::runs::RunFixture;
use crate::common::vm::{
    Contexts, find, harness_started, linux_harness, networked_with, vm_request, waiting,
};

const TARGET_KEY: &str = "target-key-7f3a";
const MCP_TOKEN: &str = "mcp-token-9c1e";
pub(crate) const MODELS: &str = "models.example.test";
pub(crate) const NOTES: &str = "notes.example.test";

/// The origins the test serves: the model's, the MCP server's, and another host, which the
/// configuration names nowhere.
pub(crate) struct Upstreams {
    pub(crate) models: TlsServer,
    pub(crate) notes: TlsServer,
    pub(crate) other: TlsServer,
    /// The file of the authority that signed the first two, which the run's proxy trusts.
    ca: TempDir,
}

impl Upstreams {
    pub(crate) fn start() -> Upstreams {
        let ca = TempDir::new();
        fs::write(ca.path().join("ca.pem"), named_ca_pem()).expect("write the authority");
        Upstreams {
            models: TlsServer::start_named(&[MODELS], |_| HttpResponse::new(200).body("models")),
            notes: TlsServer::start_named(&[NOTES], |_| HttpResponse::new(200).body("notes")),
            other: TlsServer::start(|_| HttpResponse::new(200).body("other")),
            ca,
        }
    }

    pub(crate) fn ca_file(&self) -> String {
        self.ca.path().join("ca.pem").display().to_string()
    }
}

/// The harness's `secret-proxy`.
#[derive(Clone, Copy)]
pub(crate) enum SecretProxy {
    On,
    Off,
}

/// The run's configuration after the staged parts, whose last table is the harness's: the
/// harness's `secret-proxy`, a target whose API key and base URL name the model's origin, and
/// the agent's remote server with a secret header, assigned and allowed.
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
command = "printf {TARGET_KEY}"

[secrets.t]
command = "printf {MCP_TOKEN}"

[mcp.notes-work]
inputs.token = {{ secret = "t", format = "Bearer {{}}" }}

[agents."{id}"]
mcp.notes = "notes-work"

[allowed-servers."{id}".notes]
inputs = {{ token = {{ secret = "t", format = "Bearer {{}}" }} }}
url = "https://{NOTES}:{notes}/mcp"
"#
    )
}

/// A VM fixture whose guest waits for `go`, recording its MCP configuration, with the package's
/// remote server at the notes origin; and the guest's network.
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
        vars: &[("SSL_CERT_FILE", &ca)],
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

/// The run's request, with an address rule for each origin the test serves.
pub(crate) fn request(upstreams: &Upstreams) -> RunRequest {
    let mut request = vm_request();
    request.options.vm.allow_hosts = [&upstreams.models, &upstreams.notes, &upstreams.other]
        .iter()
        .map(|server| {
            format!("127.0.0.1:{}", server.port())
                .parse()
                .expect("a destination")
        })
        .collect();
    request
}

/// A request for `/` on `host`, with `header`.
pub(crate) fn get(host: &str, port: u16, header: &str) -> String {
    format!("GET / HTTP/1.1\r\nHost: {host}:{port}\r\n{header}\r\n\r\n")
}

/// Sends `request` from the guest to `127.0.0.1:port` over TLS to `name`, trusting `roots`.
pub(crate) async fn exchange(
    net: &GuestNet,
    port: u16,
    (roots, name): (&[u8], &str),
    request: &str,
) -> std::io::Result<String> {
    let stream = net
        .connect(SocketAddrV4::new([127, 0, 0, 1].into(), port))
        .await?;
    tls_exchange(stream, roots, name, request).await
}

/// The certificate of the run's authority, from its boot file, read while the run lives.
pub(crate) fn run_ca(f: &RunFixture) -> String {
    let [path] = <[_; 1]>::try_from(find(f.temp.path(), "boot.json")).expect("one boot file");
    pandra_guest::boot::read_boot_file(&path)
        .expect("the boot file")
        .ca_certificate
        .expect("the run's certificate")
}

/// The `placeholder_misplaced` warnings of the run.
fn misplaced(f: &RunFixture) -> Vec<(String, Option<serde_json::Value>)> {
    f.with_events(|events| {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Warning(issue) if issue.code == IssueCode::PlaceholderMisplaced => {
                    Some((issue.message.clone(), issue.details.clone()))
                }
                _ => None,
            })
            .collect()
    })
}

/// The deliveries the dry run plans: the target credential's and the MCP secret input's.
async fn deliveries(f: &RunFixture, upstreams: &Upstreams) -> Vec<Option<CredentialDelivery>> {
    let document = dry_run(&f.context(&[]), request(upstreams))
        .await
        .expect("planned");
    let mut found: Vec<Option<CredentialDelivery>> = document
        .plan
        .credentials
        .iter()
        .map(|credential| Some(credential.delivery))
        .collect();
    found.extend(
        document
            .plan
            .mcp_servers
            .iter()
            .flat_map(|server| &server.inputs)
            .map(|input| input.source.delivery),
    );
    found
}

/// The MCP configuration the guest's harness was given, once it recorded it, and the value of its
/// server's header.
pub(crate) async fn mcp_header(f: &RunFixture) -> (String, String) {
    let recorded = linux_harness(f).join("mcp.json");
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !recorded.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the guest's harness recorded its MCP configuration");
    let text = fs::read_to_string(&recorded).expect("the recorded mcp.json");
    let config: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let header = config["mcpServers"]["notes"]["headers"]["Authorization"]
        .as_str()
        .expect("the server's header")
        .to_owned();
    (text, header)
}

/// With the proxy, the harness holds placeholders, and the run's proxy decrypts only the
/// connections to their origins: each placeholder arrives there as its value, a placeholder sent
/// to the other origin arrives unchanged, twice, with one warning naming the host, a connection to a host
/// the configuration does not bind is relayed with its server's own certificate, and one without
/// a server name is never decrypted.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one run, then each connection the guest made checked"
)]
async fn the_proxy_injects_the_credentials_on_the_host() {
    let upstreams = Upstreams::start();
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &upstreams, SecretProxy::On).await;
    let (models, notes, other) = (
        upstreams.models.port(),
        upstreams.notes.port(),
        upstreams.other.port(),
    );
    let drive = async {
        harness_started(&f).await;
        let started = crate::common::vm::guest_harness(&f).invocations();
        let key = started.last().expect("the harness started").env["ANTHROPIC_API_KEY"].clone();
        let (_, header) = mcp_header(&f).await;
        let ca = run_ca(&f);
        let roots = (ca.as_bytes(), MODELS);
        let answers = [
            exchange(
                &net,
                models,
                roots,
                &get(MODELS, models, &format!("x-api-key: {key}")),
            )
            .await,
            exchange(
                &net,
                notes,
                (ca.as_bytes(), NOTES),
                &get(NOTES, notes, &format!("Authorization: {header}")),
            )
            .await,
            // The target's placeholder to the server's origin.
            exchange(
                &net,
                notes,
                (ca.as_bytes(), NOTES),
                &get(NOTES, notes, &format!("x-api-key: {key}")),
            )
            .await,
            // Again: the warning names the host once.
            exchange(
                &net,
                notes,
                (ca.as_bytes(), NOTES),
                &get(NOTES, notes, &format!("x-api-key: {key}")),
            )
            .await,
        ];
        let relayed = exchange(
            &net,
            other,
            (TEST_CA_PEM, "localhost"),
            &get("localhost", other, "x: y"),
        )
        .await;
        // An IP address sends no server name.
        let nameless = exchange(
            &net,
            models,
            (ca.as_bytes(), "127.0.0.1"),
            &get(MODELS, models, "x: y"),
        )
        .await;
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        (key, header, answers, relayed, nameless)
    };

    let (outcome, (key, header, answers, relayed, nameless)) =
        tokio::join!(f.run(request(&upstreams)), drive);

    f.assert_ok(&outcome);
    assert!(key.starts_with("pandra-ph-"), "{key}");
    assert!(header.starts_with("pandra-ph-"), "{header}");
    for answer in &answers {
        let answer = answer
            .as_ref()
            .unwrap_or_else(|error| panic!("served: {error}: {answers:?}"));
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }
    let to_models = upstreams.models.requests();
    let to_notes = upstreams.notes.requests();
    assert_eq!(to_models.len(), 1, "{to_models:?}");
    assert_eq!(to_models[0].header("x-api-key"), Some(TARGET_KEY));
    assert_eq!(to_notes.len(), 3, "{to_notes:?}");
    assert_eq!(
        to_notes[0].header("authorization"),
        Some(format!("Bearer {MCP_TOKEN}").as_str())
    );
    assert_eq!(to_notes[1].header("x-api-key"), Some(key.as_str()));
    assert_eq!(to_notes[2].header("x-api-key"), Some(key.as_str()));
    assert_eq!(
        misplaced(&f),
        [(
            format!("a placeholder for another host was sent to {NOTES} and passed on unchanged"),
            Some(serde_json::json!({ "host": NOTES })),
        )]
    );
    let relayed = relayed.expect("the other host's own certificate");
    assert!(relayed.ends_with("other"), "{relayed}");
    assert!(
        nameless.is_err(),
        "decrypted without a server name: {nameless:?}"
    );
    assert_eq!(upstreams.other.requests().len(), 1);
    assert_eq!(
        deliveries(&f, &upstreams).await,
        [
            Some(CredentialDelivery::Proxy),
            Some(CredentialDelivery::Proxy)
        ]
    );
}

/// With `secret-proxy = false`, the values enter the VM as the configuration hands them over: the
/// target's variable holds its value, the MCP configuration a reference to a variable of the
/// harness's environment, and the run's proxy decrypts nothing, so the guest's connection to the
/// model's origin meets that server's own certificate.
#[tokio::test]
async fn without_the_proxy_the_values_enter_the_vm() {
    let upstreams = Upstreams::start();
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &upstreams, SecretProxy::Off).await;
    let models = upstreams.models.port();
    let drive = async {
        harness_started(&f).await;
        let started = crate::common::vm::guest_harness(&f).invocations();
        let env = started.last().expect("the harness started").env.clone();
        let (text, header) = mcp_header(&f).await;
        let relayed = exchange(
            &net,
            models,
            (named_ca_pem().as_bytes(), MODELS),
            &get(MODELS, models, "x-api-key: as-sent"),
        )
        .await;
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        (env, text, header, relayed)
    };

    let (outcome, (env, text, header, relayed)) = tokio::join!(f.run(request(&upstreams)), drive);

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some(TARGET_KEY)
    );
    assert!(!text.contains(MCP_TOKEN), "{text}");
    assert!(header.contains("${"), "a reference to a variable: {header}");
    assert!(
        env.values().any(|value| value.contains(MCP_TOKEN)),
        "the header's value is in the harness's environment: {env:?}"
    );
    let relayed = relayed.expect("the model's own certificate");
    assert!(relayed.ends_with("models"), "{relayed}");
    let to_models = upstreams.models.requests();
    assert_eq!(to_models[0].header("x-api-key"), Some("as-sent"));
    assert_eq!(
        deliveries(&f, &upstreams).await,
        [
            Some(CredentialDelivery::Environment),
            Some(CredentialDelivery::Environment)
        ]
    );
}

/// A VM run does not hand the guest the Console key the user's global configuration file holds,
/// as it hands the guest no login outside the harness's own login store.
#[tokio::test]
async fn a_vm_run_leaves_the_console_key_on_the_host() {
    let guest = TempDir::new();
    let f =
        crate::common::vm::vm_fixture(guest.path(), &pandra_test_support::Scenario::answer("done"))
            .await;
    let home = f.temp.path().join("home");
    fs::create_dir_all(&home).expect("create the home");
    fs::write(
        home.join(".claude.json"),
        r#"{"primaryApiKey":"sk-ant-api03-vm-canary"}"#,
    )
    .expect("write the global file");

    let outcome = f.run(vm_request()).await;

    f.assert_ok(&outcome);
    let started = crate::common::vm::guest_harness(&f).invocations();
    assert!(
        started
            .iter()
            .all(|start| !start.env.contains_key("ANTHROPIC_API_KEY")),
        "{started:?}"
    );
}
