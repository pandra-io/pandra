//! A token for named hosts in a VM run: bound in the run's proxy for each of its hosts on port
//! 443, in the `Authorization` forms Git and API clients send, a destination of the run under
//! every preset, its placeholder in the guest's variable and in Git's credential helper; and
//! nothing of it in a host run.
//!
//! The hosts are reached as in `vm_login`: the run's proxy through the user's proxy, a test proxy
//! that tunnels to one upstream serving every name, and the guest through an address rule with
//! the name in its TLS handshake.

use std::fs;
use std::net::SocketAddrV4;

use base64::Engine as _;
use pandra_ops::{RunRequest, dry_run};
use pandra_protocol::{BackendPlanDocument, Event, IssueCode, NetworkPreset};
use pandra_test_support::{
    ConnectProxy, GuestNet, HttpResponse, TEST_CA_PEM, TempDir, TlsServer, assert_secret_absent,
    named_ca_pem, tls_exchange,
};

use crate::common::runs::RunFixture;
use crate::common::vm::{
    Contexts, find, guest_harness, harness_started, linux_harness, networked_with, vm_request,
    waiting,
};

pub(crate) const VALUE: &str = "gh-token-4e7a";
const TOKENS: &str = "[secrets.gh]\ncommand = \"printf gh-token-4e7a\"\n\n[vm.tokens.github]\nsecret = \"gh\"\nhosts = [\"github.com\", \"api.github.com\"]\nenv = \"GH_TOKEN\"\n";
/// The access token of the host's Claude Code login.
pub(crate) const LOGIN: &str = "sk-ant-oat01-login";
/// The address the guest reaches every name at port 443, which an address rule allows.
const ADDRESS: [u8; 4] = [203, 0, 113, 7];

/// The upstream of every name, the user's proxy that tunnels to it, an upstream of its own at
/// `127.0.0.1` that the run does not decrypt, and the authority that signed the first.
pub(crate) struct Upstreams {
    named: TlsServer,
    proxy: ConnectProxy,
    other: TlsServer,
    files: TempDir,
}

impl Upstreams {
    pub(crate) fn start() -> Upstreams {
        let named = TlsServer::start_named(
            &["github.com", "api.github.com", "api.anthropic.com"],
            |_| HttpResponse::new(200).body("ok"),
        );
        let proxy = ConnectProxy::start(named.port());
        let files = TempDir::new();
        fs::write(files.path().join("ca.pem"), named_ca_pem()).expect("write the authority");
        Upstreams {
            named,
            proxy,
            other: TlsServer::start(|_| HttpResponse::new(200).body("other")),
            files,
        }
    }

    /// The `Authorization` header each request to `host` carried.
    fn sent_to(&self, host: &str) -> Vec<String> {
        self.named
            .requests()
            .iter()
            .filter(|request| request.header("host") == Some(host))
            .map(|request| request.header("authorization").unwrap_or("").to_owned())
            .collect()
    }
}

/// A VM fixture with the token, and a Claude Code login on the host, so `api.anthropic.com` is
/// decrypted too.
pub(crate) async fn fixture(guest: &TempDir, upstreams: &Upstreams) -> (RunFixture, GuestNet) {
    let ca = upstreams.files.path().join("ca.pem").display().to_string();
    let proxy = upstreams.proxy.url();
    let contexts = Contexts {
        vars: &[("SSL_CERT_FILE", &ca), ("HTTPS_PROXY", &proxy)],
        ..Contexts::default()
    };
    let (f, device) = networked_with(guest, &waiting(), TOKENS, contexts).await;
    let dir = f.temp.path().join("home/.claude");
    fs::create_dir_all(&dir).expect("the configuration directory");
    fs::write(
        dir.join(".credentials.json"),
        format!(r#"{{"claudeAiOauth":{{"accessToken":"{LOGIN}","expiresAt":4102444800000}}}}"#),
    )
    .expect("write the login");
    (f, GuestNet::start(device))
}

/// The run's request, with an address rule for the address of every name and one for the other
/// upstream.
pub(crate) fn request(upstreams: &Upstreams) -> RunRequest {
    let mut request = vm_request();
    request.options.vm.allow_hosts = [
        format!("{}:443", std::net::Ipv4Addr::from(ADDRESS)),
        format!("127.0.0.1:{}", upstreams.other.port()),
    ]
    .iter()
    .map(|host| host.parse().expect("a destination"))
    .collect();
    request
}

/// Sends `GET /` with `authorization` to `host` at `address`, over TLS to that name trusting
/// `roots`; the status the answer has.
async fn send(
    net: &GuestNet,
    address: SocketAddrV4,
    (roots, host): (&[u8], &str),
    authorization: &str,
) -> String {
    let stream = net.connect(address).await.expect("connected");
    let request =
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nAuthorization: {authorization}\r\n\r\n");
    let answer = tls_exchange(stream, roots, host, &request)
        .await
        .expect("served");
    answer.split_whitespace().nth(1).unwrap_or("").to_owned()
}

fn basic(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

/// The token's placeholder replaces in the token form to `api.github.com` and as the `Basic`
/// password to `github.com`; to a decrypted origin it is not bound to it passes unchanged with
/// one warning, and to a host the run relays it passes unchanged with none; the guest's variable
/// holds it, and Git's configuration offers it to both hosts.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one run, then each request the guest sent"
)]
async fn the_token_is_injected_on_its_hosts() {
    let upstreams = Upstreams::start();
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &upstreams).await;
    let at_443 = SocketAddrV4::new(ADDRESS.into(), 443);
    let other = SocketAddrV4::new([127, 0, 0, 1].into(), upstreams.other.port());
    let drive = async {
        harness_started(&f).await;
        let started = guest_harness(&f).invocations();
        let placeholder = started.last().expect("started").env["GH_TOKEN"].clone();
        let [path] = <[_; 1]>::try_from(find(f.temp.path(), "boot.json")).expect("one boot file");
        let boot = pandra_guest::boot::read_boot_file(&path).expect("the boot file");
        let ca = boot.ca_certificate.clone().expect("the run's certificate");
        let roots = |host| (ca.as_bytes(), host);
        let statuses = [
            send(
                &net,
                at_443,
                roots("api.github.com"),
                &format!("token {placeholder}"),
            )
            .await,
            send(
                &net,
                at_443,
                roots("github.com"),
                &basic("x-access-token", &placeholder),
            )
            .await,
            send(
                &net,
                at_443,
                roots("api.anthropic.com"),
                &format!("Bearer {placeholder}"),
            )
            .await,
            send(
                &net,
                other,
                (TEST_CA_PEM, "localhost"),
                &format!("Bearer {placeholder}"),
            )
            .await,
        ];
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        (placeholder, boot, statuses)
    };

    let (outcome, (placeholder, boot, statuses)) = tokio::join!(f.run(request(&upstreams)), drive);

    f.assert_ok(&outcome);
    assert!(placeholder.starts_with("pandra-ph-"), "{placeholder}");
    assert_eq!(statuses, ["200", "200", "200", "200"]);
    assert_eq!(
        upstreams.sent_to("api.github.com"),
        [format!("token {VALUE}")]
    );
    assert_eq!(
        upstreams.sent_to("github.com"),
        [basic("x-access-token", VALUE)]
    );
    assert_eq!(
        upstreams.sent_to("api.anthropic.com"),
        [format!("Bearer {placeholder}")]
    );
    let other_sent: Vec<Option<String>> = upstreams
        .other
        .requests()
        .iter()
        .map(|request| request.header("authorization").map(str::to_owned))
        .collect();
    assert_eq!(other_sent, [Some(format!("Bearer {placeholder}"))]);
    let misplaced: Vec<String> = f.with_events(|events| {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Warning(issue) if issue.code == IssueCode::PlaceholderMisplaced => {
                    Some(issue.message.clone())
                }
                _ => None,
            })
            .collect()
    });
    assert_eq!(
        misplaced,
        ["a placeholder for another host was sent to api.anthropic.com and passed on unchanged"]
    );
    let gitconfig: Vec<&str> = boot
        .files
        .iter()
        .filter(|file| file.path == std::path::Path::new("/etc/gitconfig"))
        .map(|file| file.contents.as_str())
        .collect();
    let [gitconfig] = gitconfig.as_slice() else {
        panic!("one /etc/gitconfig: {gitconfig:?}");
    };
    for host in ["github.com", "api.github.com"] {
        assert!(
            gitconfig.contains(&format!("[credential \"https://{host}\"]")),
            "{gitconfig}"
        );
    }
    assert_eq!(
        gitconfig.matches(placeholder.as_str()).count(),
        2,
        "{gitconfig}"
    );
    assert_secret_absent(&f.data_dir(), VALUE);
    assert!(!f.events().contains(VALUE));
}

/// The dry run plans both hosts with the token's source under `strict`, and lists the token
/// with its hosts and variable.
#[tokio::test]
async fn the_dry_run_plans_the_tokens_hosts() {
    let upstreams = Upstreams::start();
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &upstreams).await;
    let mut planned = request(&upstreams);
    planned.options.vm.network = Some(NetworkPreset::Strict);

    let document = dry_run(&f.context(&[]), planned).await.expect("planned");

    let network = document.plan.network.expect("a network");
    let tokens: Vec<(&str, &str)> = network
        .destinations
        .iter()
        .filter(|d| d.source.starts_with("token"))
        .map(|d| (d.destination.as_str(), d.source.as_str()))
        .collect();
    assert_eq!(
        tokens,
        [
            ("github.com:443", "token github"),
            ("api.github.com:443", "token github")
        ]
    );
    let BackendPlanDocument::Vm(vm) = document.plan.backend else {
        panic!("a VM plan");
    };
    let listed: Vec<(String, Vec<String>, Option<String>)> = vm
        .tokens
        .iter()
        .map(|token| (token.name.clone(), token.hosts.clone(), token.env.clone()))
        .collect();
    assert_eq!(
        listed,
        [(
            "github".to_owned(),
            vec!["github.com".to_owned(), "api.github.com".to_owned()],
            Some("GH_TOKEN".to_owned())
        )]
    );
}

/// A host run with the table binds nothing and reads no token: its secret, whose command would
/// fail, is never read, and the harness has no variable for it.
#[tokio::test]
async fn a_host_run_has_no_token() {
    let f = RunFixture::new().await;
    f.configure(
        "[secrets.gh]\ncommand = \"exit 3\"\n\n[vm.tokens.github]\nsecret = \"gh\"\nhosts = [\"github.com\"]\nenv = \"GH_TOKEN\"\n",
    );

    let outcome = f.run(crate::common::runs::request()).await;

    f.assert_ok(&outcome);
    let [start] = f.conversations().try_into().expect("one conversation");
    assert!(!start.env.contains_key("GH_TOKEN"), "{:?}", start.env);
}

/// A boot file longer than the guest reads is refused before it is written, with the tokens'
/// hosts named as what made it long, and no machine starts.
#[tokio::test]
async fn a_boot_file_past_its_bound_is_refused() {
    let labels = format!("{0}.{0}.{0}", "a".repeat(60));
    let hosts: Vec<String> = (0..1024)
        .map(|index| format!("\"h{index:04}.{labels}.test\""))
        .collect();
    let config = format!(
        "[secrets.gh]\ncommand = \"printf gh-token-4e7a\"\n\n[vm.tokens.many]\nsecret = \"gh\"\nhosts = [{}]\n",
        hosts.join(", ")
    );
    let guest = TempDir::new();
    let f = crate::common::vm::vm_fixture_with(
        guest.path(),
        &pandra_test_support::Scenario::answer("Done."),
        pandra_ops::ContextOptions::default(),
        &config,
    )
    .await;

    let outcome = f.run(vm_request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, pandra_protocol::ErrorCode::VmStartFailed);
    assert!(
        error.message.contains(
            " more than the 1048576 the guest reads; the hosts of the tokens for named hosts"
        ),
        "{}",
        error.message
    );
    assert_eq!(guest_harness(&f).invocations().len(), 0, "nothing started");
    assert!(
        find(f.temp.path(), "boot.json").is_empty(),
        "no boot file written"
    );
}
