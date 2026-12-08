//! A VM run without a target credential uses the host's login through a placeholder: the token
//! is read on the host before the run, bound in the run's proxy, read again when the provider
//! answers `401`, at most once a minute, and an expired one stops the run with the host's steps.
//!
//! The login's origin is `https://api.anthropic.com`, which the test cannot serve on port 443:
//! the run's proxy reaches it through the user's proxy (`HTTPS_PROXY`), a test proxy that tunnels
//! every `CONNECT` to the test's upstream, and the guest reaches the name through an address rule
//! with the name in its TLS handshake.

use std::fs;
use std::net::SocketAddrV4;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_ops::{ContextOptions, RunRequest, dry_run};
use pandra_protocol::{ErrorCode, IssueCode, NetworkPreset};
use pandra_test_support::{
    ConnectProxy, FakeTool, GuestNet, HttpResponse, Scenario, TempDir, TlsServer, ToolAnswer,
    ToolScenario, assert_secret_absent, named_ca_pem, tls_exchange,
};

use crate::common::runs::RunFixture;
use crate::common::sessions::{START, TestClock};
use crate::common::vm::{
    Contexts, find, guest_harness, harness_started, linux_harness, networked_with, vm_request,
    waiting,
};

mod acp;
mod antigravity;
mod codex;
mod pi;
mod tui;

const HOST: &str = "api.anthropic.com";
/// The address the guest connects to for the login's origin, which an address rule allows.
const ADDRESS: [u8; 4] = [203, 0, 113, 7];
const V1: &str = "sk-ant-oat01-host-token-v1-5d2e";
const V2: &str = "sk-ant-oat01-host-token-v2-8b41";
/// A refresh token every fixture holds, which must reach nothing.
const REFRESH: &str = "refresh-secret-91c4";
/// The keychain item's arguments for the user `u` of the default directory.
const FIND_ITEM: &[&str] = &[
    "find-generic-password",
    "-s",
    "Claude Code-credentials",
    "-a",
    "u",
];
/// What `security` prints when the keychain has no such item, with its exit code 44.
const NOT_FOUND: &str =
    "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.\n";

/// Claude Code's login with `token`, expiring `expires` seconds after the test clock's start.
fn credentials(token: &str, expires: u64) -> String {
    serde_json::json!({
        "claudeAiOauth": {
            "accessToken": token,
            "refreshToken": REFRESH,
            "expiresAt": (START + expires) * 1000,
        }
    })
    .to_string()
}

/// Claude Code's login with `token` and an expiry in 2100, for a run on the system's clock.
fn renewed(token: &str) -> String {
    serde_json::json!({ "claudeAiOauth": { "accessToken": token, "expiresAt": 4_102_444_800_000_u64 } })
        .to_string()
}

/// A keychain without the item.
fn no_item() -> ToolScenario {
    ToolScenario::new([ToolAnswer::fail(FIND_ITEM, NOT_FOUND, 44)])
}

/// A keychain whose item holds `token`, expiring an hour after the start.
fn item(token: &str) -> ToolScenario {
    ToolScenario::new([ToolAnswer::ok(FIND_ITEM, &credentials(token, 3600))])
}

/// A keychain whose item holds `token`, expiring [`LONG_EXPIRY`] seconds after the start.
fn long_item(token: &str) -> ToolScenario {
    ToolScenario::new([ToolAnswer::ok(FIND_ITEM, &credentials(token, LONG_EXPIRY))])
}

/// What stands for the provider and the user's proxy: an upstream for `api.anthropic.com` that
/// answers `200` to the token it accepts, as a bearer token or an API key, and `401` to any
/// other, the proxy that tunnels to it,
/// the authority that signed the upstream, the test clock, and the fake keychain.
struct Provider {
    upstream: TlsServer,
    accepted: Arc<Mutex<String>>,
    proxy: ConnectProxy,
    files: TempDir,
    clock: Arc<TestClock>,
    security: FakeTool,
}

impl Provider {
    fn start(keychain: &ToolScenario) -> Provider {
        Provider::start_at(HOST, V1, keychain)
    }

    /// A provider for `host` that accepts `token` at first.
    fn start_at(host: &str, token: &str, keychain: &ToolScenario) -> Provider {
        let accepted = Arc::new(Mutex::new(token.to_owned()));
        let accepts = Arc::clone(&accepted);
        let upstream = TlsServer::start_named(&[host], move |request| {
            let token = accepts.lock().expect("the token's lock").clone();
            let wanted = format!("Bearer {token}");
            if request.header("authorization") == Some(wanted.as_str())
                || request.header("x-api-key") == Some(token.as_str())
            {
                HttpResponse::new(200).body("ok")
            } else {
                HttpResponse::new(401).body("no")
            }
        });
        let proxy = ConnectProxy::start(upstream.port());
        let files = TempDir::new();
        fs::write(files.path().join("ca.pem"), named_ca_pem()).expect("write the authority");
        fs::create_dir(files.path().join("bin")).expect("the keychain's directory");
        let security = FakeTool::install(&files.path().join("bin"), "security", keychain);
        Provider {
            upstream,
            accepted,
            proxy,
            files,
            clock: Arc::new(TestClock(AtomicU64::new(START))),
            security,
        }
    }

    fn accept(&self, token: &str) {
        token.clone_into(&mut self.accepted.lock().expect("the token's lock"));
    }

    /// The `Authorization` header of each request the provider got.
    fn sent(&self) -> Vec<String> {
        self.upstream
            .requests()
            .iter()
            .map(|request| request.header("authorization").unwrap_or("").to_owned())
            .collect()
    }

    /// How many times the keychain was read.
    fn keychain_reads(&self) -> usize {
        self.security.calls().len()
    }
}

/// A VM fixture whose guest plays `scenario`, with `provider` standing for the network and the
/// keychain, and Claude Code's `.credentials.json` holding `file` when given.
async fn fixture(
    guest: &TempDir,
    provider: &Provider,
    scenario: &Scenario,
    file: Option<&str>,
) -> (RunFixture, GuestNet) {
    fixture_with(guest, provider, scenario, file, &provider.security.path).await
}

/// [`fixture`] with `keychain` as the keychain's program.
async fn fixture_with(
    guest: &TempDir,
    provider: &Provider,
    scenario: &Scenario,
    file: Option<&str>,
    keychain: &std::path::Path,
) -> (RunFixture, GuestNet) {
    let ca = provider.files.path().join("ca.pem").display().to_string();
    let proxy = provider.proxy.url();
    let clock: Arc<dyn pandra_fs::Clock> = Arc::<TestClock>::clone(&provider.clock);
    let contexts = Contexts {
        vars: &[
            ("SSL_CERT_FILE", &ca),
            ("HTTPS_PROXY", &proxy),
            ("USER", "u"),
        ],
        options: ContextOptions {
            keychain_program: Some(keychain.to_owned()),
            ..ContextOptions::default()
        },
        clock: Some(clock),
    };
    let (f, device) = networked_with(guest, scenario, "", contexts).await;
    if let Some(text) = file {
        write_credentials(&f, text);
    }
    (f, GuestNet::start(device))
}

/// Writes Claude Code's `.credentials.json` in the fixture's home.
fn write_credentials(f: &RunFixture, text: &str) {
    let dir = f.temp.path().join("home/.claude");
    fs::create_dir_all(&dir).expect("the configuration directory");
    fs::write(dir.join(".credentials.json"), text).expect("write the login");
}

/// The run's request, with an address rule for the address the guest reaches the login's origin
/// at.
fn request() -> RunRequest {
    let mut request = vm_request();
    request.options.vm.allow_hosts = vec![
        format!("{}:443", std::net::Ipv4Addr::from(ADDRESS))
            .parse()
            .expect("a destination"),
    ];
    request
}

/// The certificate of the run's authority, from its boot file, read while the run lives.
fn run_ca(f: &RunFixture) -> String {
    let [path] = <[_; 1]>::try_from(find(f.temp.path(), "boot.json")).expect("one boot file");
    pandra_guest::boot::read_boot_file(&path)
        .expect("the boot file")
        .ca_certificate
        .expect("the run's certificate")
}

/// The guest's placeholder in `CLAUDE_CODE_OAUTH_TOKEN`.
fn placeholder(f: &RunFixture) -> String {
    let started = guest_harness(f).invocations();
    started.last().expect("the harness started").env["CLAUDE_CODE_OAUTH_TOKEN"].clone()
}

/// The status the provider gave to a request from the guest that carries `placeholder`.
async fn ask(net: &GuestNet, ca: &str, placeholder: &str) -> String {
    ask_at(net, ca, (HOST, "/v1/messages"), placeholder).await
}

/// The status `host` gave to a request for `path` from the guest that carries `placeholder`.
async fn ask_at(net: &GuestNet, ca: &str, (host, path): (&str, &str), placeholder: &str) -> String {
    let stream = net
        .connect(SocketAddrV4::new(ADDRESS.into(), 443))
        .await
        .expect("connected");
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {placeholder}\r\n\r\n"
    );
    let answer = tls_exchange(stream, ca.as_bytes(), host, &request)
        .await
        .expect("served");
    answer
        .split_whitespace()
        .nth(1)
        .expect("a status")
        .to_owned()
}

/// Asks until the provider answers `200`, as a guest retries a rejected request.
async fn ask_until_accepted(net: &GuestNet, ca: &str, placeholder: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while ask(net, ca, placeholder).await != "200" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the provider accepted the token");
}

/// Lets the guest's harness answer.
fn go(f: &RunFixture) {
    fs::write(linux_harness(f).join("go"), "").expect("go");
}

/// A dry run plans the login's host without reading the token, under `minimal` and
/// `strict`; the run reads the token once before the first request, which carries it, a
/// renewed token read after a `401` replaces it, and no refresh token reaches anything.
#[tokio::test]
async fn the_hosts_token_reaches_the_provider_and_a_renewed_one_replaces_it() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &provider, &waiting(), Some(&credentials(V1, 3600))).await;
    for preset in [None, Some(NetworkPreset::Strict)] {
        let mut planned = request();
        planned.options.vm.network = preset;
        let document = dry_run(&f.context(&[]), planned).await.expect("planned");
        let pandra_protocol::BackendPlanDocument::Vm(vm) = &document.plan.backend else {
            panic!("a VM plan");
        };
        assert_eq!(
            vm.login.as_ref().map(|login| login.hosts.clone()),
            Some(vec![format!("{HOST}:443")]),
            "{preset:?}"
        );
        let network = document.plan.network.expect("a network");
        assert!(
            network
                .destinations
                .iter()
                .any(|d| d.destination == format!("{HOST}:443") && d.source == "login"),
            "{preset:?}: {network:?}"
        );
    }
    assert_eq!(provider.keychain_reads(), 0, "a dry run reads no token");
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        let reads_before_first = provider.keychain_reads();
        let first = ask(&net, &ca, &placeholder).await;
        provider.accept(V2);
        write_credentials(&f, &credentials(V2, 3600));
        ask_until_accepted(&net, &ca, &placeholder).await;
        go(&f);
        (placeholder, reads_before_first, first)
    };

    let (outcome, (placeholder, reads_before_first, first)) = tokio::join!(f.run(request()), drive);

    f.assert_ok(&outcome);
    assert!(
        placeholder.starts_with("sk-ant-oat01-pandra-ph-"),
        "{placeholder}"
    );
    assert_eq!(reads_before_first, 1, "one read before the first request");
    assert_eq!(first, "200");
    let sent = provider.sent();
    assert_eq!(
        sent.first().map(String::as_str),
        Some(format!("Bearer {V1}").as_str())
    );
    assert_eq!(
        sent.last().map(String::as_str),
        Some(format!("Bearer {V2}").as_str())
    );
    assert!(
        sent.iter()
            .all(|header| header == &format!("Bearer {V1}") || header == &format!("Bearer {V2}")),
        "{sent:?}"
    );
    assert_eq!(provider.proxy.authorities()[0], format!("{HOST}:443"));
    assert_secret_absent(&f.data_dir(), REFRESH);
    assert_secret_absent(&f.data_dir(), V1);
    assert!(!f.events().contains(REFRESH) && !f.events().contains(V1));
}

/// An authentication retry that comes while the run waits for the harness's background work,
/// the host's login kept, leaves the harness to retry with the value the keeper replaces: the
/// follow-up completes and gives the answer.
#[tokio::test]
async fn a_retry_during_the_wait_for_background_work_goes_on() {
    use pandra_test_support::{background_tasks, follow_up, local_agent};
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let mut steps = vec![
        pandra_test_support::Step::Emit(serde_json::json!({
            "type": "system",
            "subtype": "api_retry",
            "error": "authentication_failed",
            "session_id": "${arg:--session-id|--resume}",
        })),
        pandra_test_support::Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up("DONE", serde_json::json!({})));
    let scenario = Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", steps);
    let (f, _net) = fixture(&guest, &provider, &scenario, Some(&credentials(V1, 3600))).await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let texts: Vec<Option<String>> = f.answers().into_iter().map(|answer| answer.text).collect();
    assert_eq!(texts, [Some("DONE".to_owned())]);
}

/// The re-reads a guest can cause are bounded: the first `401` reads the store, whose new token
/// the next request carries; then four more `401`s and one 59 seconds after that read read
/// nothing, whatever the store holds, and one 60 seconds after it reads the store again.
#[tokio::test]
async fn a_rejected_token_is_read_again_at_most_once_a_minute() {
    let provider = Provider::start(&item(V1));
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &provider, &waiting(), None).await;
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        provider.security.set_scenario(&item(V2));
        provider.accept(V2);
        // The read ended once a request carries the token it found.
        ask_until_accepted(&net, &ca, &placeholder).await;
        let after_first = provider.keychain_reads();
        provider
            .security
            .set_scenario(&item("sk-ant-oat01-host-token-v3-0a9f"));
        provider.accept("sk-ant-oat01-host-token-v3-0a9f");
        let mut statuses = Vec::new();
        for _ in 0..4 {
            statuses.push(ask(&net, &ca, &placeholder).await);
        }
        provider.clock.set(START + 59);
        statuses.push(ask(&net, &ca, &placeholder).await);
        let within = provider.keychain_reads();
        provider.clock.set(START + 60);
        ask_until_accepted(&net, &ca, &placeholder).await;
        go(&f);
        (after_first, statuses, within)
    };

    let (outcome, (after_first, statuses, within)) = tokio::join!(f.run(request()), drive);

    f.assert_ok(&outcome);
    assert_eq!(after_first, 2, "the preflight's read and the first 401's");
    assert_eq!(statuses, ["401"; 5]);
    assert_eq!(within, 2, "no read within the interval");
    assert_eq!(
        provider.keychain_reads(),
        3,
        "one read at the interval's end"
    );
}

/// A read that runs takes every `401` that comes while it runs: two at once read the store once.
#[tokio::test]
async fn two_401s_at_once_read_once() {
    let keychain = TempDir::new();
    let held = held_keychain(keychain.path(), V1);
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture_with(&guest, &provider, &waiting(), None, &held).await;
    let calls = || {
        fs::read_to_string(keychain.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        fs::remove_file(keychain.path().join("release")).expect("hold the next read");
        fs::write(keychain.path().join("item"), credentials(V2, 3600)).expect("a new token");
        provider.accept(V2);
        let both = tokio::join!(ask(&net, &ca, &placeholder), ask(&net, &ca, &placeholder));
        tokio::time::timeout(Duration::from_secs(20), async {
            while calls() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a 401 started a read");
        fs::write(keychain.path().join("release"), "").expect("release the read");
        ask_until_accepted(&net, &ca, &placeholder).await;
        go(&f);
        both
    };

    let (outcome, both) = tokio::join!(f.run(request()), drive);

    f.assert_ok(&outcome);
    assert_eq!(both, ("401".to_owned(), "401".to_owned()));
    assert_eq!(calls(), 2, "the preflight's read and one for both 401s");
}

/// A fake `security` in `dir` that records each call in `calls`, waits until `release` exists,
/// and prints the login in `item` (by absolute paths: the keychain gets the run's `PATH`), which starts as `token`'s; `release` exists at first.
fn held_keychain(dir: &std::path::Path, token: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(dir.join("item"), credentials(token, 3600)).expect("the item");
    fs::write(dir.join("release"), "").expect("released");
    let program = dir.join("security");
    let dir = dir.display();
    fs::write(
        &program,
        format!(
            "#!/bin/sh\necho call >> '{dir}/calls'\nwhile [ ! -e '{dir}/release' ]; do /bin/sleep 0.02; done\n/bin/cat '{dir}/item'\n"
        ),
    )
    .expect("write the keychain");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("executable");
    program
}

/// What a test does to the host's login file while the run goes on.
#[derive(Clone, Copy)]
enum Change {
    Remove,
    /// A directory in its place, which the next read fails to read.
    Unreadable,
}

fn change_login(f: &RunFixture, change: Change) {
    let path = f.temp.path().join("home/.claude/.credentials.json");
    match change {
        Change::Remove => fs::remove_file(&path).expect("remove the login"),
        Change::Unreadable => {
            fs::remove_file(&path).expect("remove the login");
            fs::create_dir(&path).expect("a directory in its place");
        }
    }
}

/// How far the clock moves per attempt: a read that ended at any attempt is two attempts from
/// past the interval, a 401 sent while one ended one attempt, still inside it; the at most 400
/// attempts of 20 seconds stay before [`LONG_EXPIRY`], when such a test's logins expire.
const STEP: u64 = 30;
const LONG_EXPIRY: u64 = 100_000;

/// A `401` whose store answers with no new token leaves the run going while the bound token has
/// not expired: the same token without an expiry, no login at all with or without a known
/// expiry, and a store that fails before the expiry. The keeper is seen still keeping the login
/// afterwards: a minute later a `401` reads the store again, whose new token the request after
/// carries.
#[tokio::test]
async fn a_401_without_a_new_token_leaves_the_run_going() {
    let no_expiry = ToolScenario::new([ToolAnswer::ok(
        FIND_ITEM,
        &serde_json::json!({ "claudeAiOauth": { "accessToken": V1 } }).to_string(),
    )]);
    let failing = ToolScenario::new([ToolAnswer::fail(FIND_ITEM, "the keychain is locked\n", 51)]);
    let rows = [
        ("the same token without expiresAt", &no_expiry, &no_expiry),
        ("no login, no expiry", &no_expiry, &no_item()),
        ("no login before the expiry", &long_item(V1), &no_item()),
        (
            "a store that fails before the expiry",
            &long_item(V1),
            &failing,
        ),
    ];
    for (row, before, after) in rows {
        let provider = Provider::start(before);
        let guest = TempDir::new();
        let (f, net) = fixture(&guest, &provider, &waiting(), None).await;
        let drive = async {
            harness_started(&f).await;
            let placeholder = placeholder(&f);
            let ca = run_ca(&f);
            provider.security.set_scenario(after);
            provider.accept("other");
            let status = ask(&net, &ca, &placeholder).await;
            // The fake keychain reads its answer before it records the call, so once the call is
            // recorded, the read gets `after` whatever the test changes next.
            tokio::time::timeout(Duration::from_secs(20), async {
                while provider.keychain_reads() < 2 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the 401 read the store");
            provider.security.set_scenario(&long_item(V2));
            provider.accept(V2);
            // The keeper takes the time a read ended after the call is recorded: the clock moves
            // on with each attempt until one passes the interval, whenever the read ended.
            tokio::time::timeout(Duration::from_secs(20), async {
                for attempt in 0.. {
                    provider.clock.set(START + 61 + STEP * attempt);
                    if ask(&net, &ca, &placeholder).await == "200" {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("the provider accepted the renewed token");
            go(&f);
            status
        };

        let (outcome, status) = tokio::join!(f.run(request()), drive);

        assert_eq!(status, "401", "{row}");
        f.assert_ok(&outcome);
        assert_eq!(provider.keychain_reads(), 3, "{row}");
    }
}

/// A renewed token that has already expired stops the run and is never sent.
#[tokio::test]
async fn a_renewed_token_that_has_expired_stops_the_run() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture(
        &guest,
        &provider,
        &Scenario::slow_until_interrupt(),
        Some(&credentials(V1, 3600)),
    )
    .await;
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        write_credentials(&f, &credentials(V2, 0));
        provider.accept(V2);
        ask(&net, &ca, &placeholder).await
    };

    let (outcome, status) = tokio::join!(f.run(request()), drive);

    assert_eq!(status, "401");
    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(f.last_error().code, ErrorCode::VmLoginExpired);
    assert!(
        provider.sent().iter().all(|sent| !sent.contains(V2)),
        "{:?}",
        provider.sent()
    );
}

/// A store that has no login any more, or that cannot be read, once the bound token's own
/// expiry passed, stops the run: the host did not renew it.
#[tokio::test]
async fn an_unrenewed_login_stops_the_run_after_its_expiry() {
    let rows = [
        (
            "no login",
            Change::Remove,
            "the Claude Code login on this computer has expired",
        ),
        (
            "a read that fails",
            Change::Unreadable,
            "the Claude Code login on this computer could not be read: ",
        ),
    ];
    for (row, change, message) in rows {
        let provider = Provider::start(&no_item());
        let guest = TempDir::new();
        let (f, net) = fixture(
            &guest,
            &provider,
            &Scenario::slow_until_interrupt(),
            Some(&credentials(V1, 3600)),
        )
        .await;
        let drive = async {
            harness_started(&f).await;
            let placeholder = placeholder(&f);
            let ca = run_ca(&f);
            change_login(&f, change);
            provider.clock.set(START + 7200);
            provider.accept("expired");
            ask(&net, &ca, &placeholder).await
        };

        // A run the keeper fails to stop would wait for its harness without end.
        let run = tokio::time::timeout(Duration::from_secs(20), f.run(request()));
        let (outcome, status) = tokio::join!(run, drive);
        let outcome = outcome.expect("the run stopped");

        assert_eq!(status, "401", "{row}");
        assert_eq!(outcome.exit_code(), 1, "{row}");
        let error = f.last_error();
        assert_eq!(error.code, ErrorCode::VmLoginExpired, "{row}");
        assert!(
            error.message.starts_with(message),
            "{row}: {}",
            error.message
        );
    }
}

/// A `401` after the token's known expiry passed, the store still holding it, stops the run with
/// `vm_login_expired`: the sign-in, then the resume of the session, which stays, then a target.
#[tokio::test]
async fn a_token_that_expired_midway_stops_the_run() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture(
        &guest,
        &provider,
        &Scenario::slow_until_interrupt(),
        Some(&credentials(V1, 3600)),
    )
    .await;
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        let first = ask(&net, &ca, &placeholder).await;
        provider.clock.set(START + 7200);
        provider.accept("expired");
        let second = ask(&net, &ca, &placeholder).await;
        (first, second)
    };

    let (outcome, (first, second)) = tokio::join!(f.run(request()), drive);

    assert_eq!((first.as_str(), second.as_str()), ("200", "401"));
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::VmLoginExpired);
    assert_eq!(
        error.message,
        "the Claude Code login on this computer has expired"
    );
    let steps: Vec<(String, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.clone().unwrap_or_default(), step.needs_user))
        .collect();
    let id = outcome.result.session_id.expect("a session");
    let config = f.options().config_file.expect("a configuration file");
    let config = config.display();
    assert_eq!(
        steps[..3],
        [
            (
                format!("pandra --config-file {config} harness login claude-code"),
                true
            ),
            (
                format!("pandra --config-file {config} resume {id} --prompt ..."),
                false
            ),
            (
                format!(
                    "pandra --config-file {config} config target set NAME --harness claude-code --login api-key --secret SECRET"
                ),
                true
            ),
        ]
    );
    assert_eq!(steps.len(), 4, "{steps:?}");
    assert!(steps[3].0.contains(" --target NAME "), "{steps:?}");
    assert!(
        f.sessions().list().expect("listed").len() == 1,
        "the session stays"
    );

    // The second step as printed, once the user renewed the login, goes on with the session.
    write_credentials(&f, &renewed(V2));
    crate::common::vm::play_in_guest(&f, &Scenario::answer("Done."));
    let out = crate::common::vm::run_step(&f, guest.path(), &steps[1].0);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What the preflight's read refuses before anything is recorded: a keychain that fails other
/// than by missing the item, a login file that is not JSON, and a token that has expired; each
/// is `vm_login_expired` with the sign-in first and the run's own command second.
#[tokio::test]
async fn an_unusable_login_refuses_the_run_before_it_begins() {
    let failing = ToolScenario::new([ToolAnswer::fail(FIND_ITEM, "the keychain is locked\n", 51)]);
    let mut past_bound = credentials(V1, 3600);
    past_bound.push_str(&" ".repeat(64 * 1024 + 1 - past_bound.len()));
    let rows: [(&str, ToolScenario, &str, &str); 4] = [
        (
            "a keychain that fails",
            failing,
            "",
            "the Claude Code login on this computer could not be read: ",
        ),
        (
            "a file that is not JSON",
            no_item(),
            "not json",
            "the Claude Code login on this computer could not be parsed: ",
        ),
        (
            "an expired token",
            no_item(),
            &credentials(V1, 0),
            "the Claude Code login on this computer has expired",
        ),
        (
            "a file one byte past its bound",
            no_item(),
            &past_bound,
            "the Claude Code login on this computer could not be read: it is longer than 65536 bytes",
        ),
    ];
    for (row, keychain, file, message) in rows {
        let provider = Provider::start(&keychain);
        let guest = TempDir::new();
        let file = (!file.is_empty()).then_some(file);
        // A guest that answers at once, so a run that should have been refused ends.
        let (f, _net) = fixture(&guest, &provider, &Scenario::answer("Done."), file).await;

        let outcome = f.run(request()).await;

        assert_eq!(outcome.exit_code(), 1, "{row}");
        let error = f.last_error();
        assert_eq!(error.code, ErrorCode::VmLoginExpired, "{row}");
        assert!(
            error.message.starts_with(message),
            "{row}: {}",
            error.message
        );
        assert_eq!(error.issues[0].code, IssueCode::VmLoginExpired, "{row}");
        let commands: Vec<String> = error
            .remediation
            .iter()
            .map(|step| step.command.clone().unwrap_or_default())
            .collect();
        let config = f.options().config_file.expect("a configuration file");
        let config = config.display();
        assert_eq!(commands.len(), 4, "{row}: {commands:?}");
        assert_eq!(
            [&commands[0], &commands[2]],
            [
                &format!("pandra --config-file {config} harness login claude-code"),
                &format!(
                    "pandra --config-file {config} config target set NAME --harness claude-code --login api-key --secret SECRET"
                ),
            ],
            "{row}"
        );
        assert!(commands[1].contains(" run . "), "{row}: {commands:?}");
        assert!(
            commands[3].contains(" --target NAME "),
            "{row}: {commands:?}"
        );
        assert_eq!(
            crate::common::vm::written(&f.data_dir()),
            Vec::<std::path::PathBuf>::new(),
            "{row}: nothing recorded"
        );
        assert_eq!(provider.upstream.requests().len(), 0, "{row}");

        // The second step as printed, once the user renewed the login, runs.
        write_credentials(&f, &renewed(V2));
        let out = crate::common::vm::run_step(&f, guest.path(), &commands[1]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{row}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// No item and no file give no guest login: the guest's harness reports itself not logged in,
/// and the run's step signs in with `pandra harness login`, on the host.
#[tokio::test]
async fn no_login_leaves_the_harness_to_sign_in_on_the_host() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &provider, &Scenario::logged_out(), None).await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessNotLoggedIn);
    let first = error.remediation[0].command.clone().unwrap_or_default();
    let config = f.options().config_file.expect("a configuration file");
    assert_eq!(
        first,
        format!(
            "pandra --config-file {} harness login claude-code",
            config.display()
        )
    );
    let started = guest_harness(&f).invocations();
    assert!(
        !started[0].env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"),
        "no placeholder without a login"
    );
}

/// The `vm_login_unsupported` problem of a document, with its steps' commands.
fn unsupported(document: &pandra_protocol::DryRunDocument) -> Vec<(String, Vec<String>)> {
    document
        .problems
        .iter()
        .filter(|problem| problem.issue.code == IssueCode::VmLoginUnsupported)
        .map(|problem| {
            (
                problem.issue.message.clone(),
                problem
                    .remediation
                    .iter()
                    .filter_map(|step| step.command.clone())
                    .collect(),
            )
        })
        .collect()
}

/// `printed` with each placeholder filled, then run through the binary; its exit code and error
/// output.
fn run_filled(f: &RunFixture, guest: &TempDir, printed: &str) -> (Option<i32>, String) {
    let filled = printed
        .replace("NAME", "key")
        .replace("PROVIDER", "anthropic")
        .replace("MODEL", "claude-sonnet-4-5")
        .replace("SECRET", "s");
    let out = crate::common::vm::run_step(f, guest.path(), &filled);
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A login of Claude Code's settings, its `apiKeyHelper`, does not carry into a VM: the run is
/// refused with `vm_login_unsupported`, whose steps, run as printed with their placeholders
/// filled, make a target with an API key and run with it.
#[tokio::test]
async fn a_login_outside_the_store_names_a_target_with_an_api_key() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &provider, &Scenario::answer("Done."), None).await;
    let settings = f.temp.path().join("home/.claude");
    fs::create_dir_all(&settings).expect("the configuration directory");
    fs::write(
        settings.join("settings.json"),
        r#"{"apiKeyHelper": "/bin/echo k"}"#,
    )
    .expect("write the settings");
    let config = f.options().config_file.expect("a configuration file");
    let staged = fs::read_to_string(&config).expect("the configuration");
    f.configure(&format!("{staged}\n[secrets.s]\ncommand = \"printf k\"\n"));

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    let issue = &error.issues[0];
    assert_eq!(
        (issue.code, issue.message.as_str()),
        (
            IssueCode::VmLoginUnsupported,
            "the Claude Code login cannot be used in a VM: this computer's Claude Code logs in with its settings' apiKeyHelper"
        )
    );
    let steps: Vec<String> = error
        .remediation
        .iter()
        .filter_map(|step| step.command.clone())
        .collect();
    assert_eq!(
        steps[0],
        format!(
            "pandra --config-file {} config target set NAME --harness claude-code --login api-key --secret SECRET",
            config.display()
        )
    );
    assert!(steps[1].contains(" --target NAME "), "{steps:?}");
    for step in &steps[..2] {
        let (code, stderr) = run_filled(&f, &guest, step);
        assert_eq!(code, Some(0), "{step}: {stderr}");
    }
}

/// A login the keychain holds is read from there, and Claude Code's fallback file is never
/// opened: a fallback that cannot be read, here a FIFO no one writes, does not stop the run.
#[tokio::test]
async fn the_keychains_login_needs_no_fallback_file() {
    let provider = Provider::start(&item(V1));
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &provider, &Scenario::answer("Done."), None).await;
    let dir = f.temp.path().join("home/.claude");
    fs::create_dir_all(&dir).expect("the configuration directory");
    let made = std::process::Command::new("mkfifo")
        .arg(dir.join(".credentials.json"))
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "a FIFO");

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(provider.keychain_reads(), 1);
}
