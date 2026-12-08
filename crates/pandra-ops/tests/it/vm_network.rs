//! The network of a VM run under the test guest: the stack on the guest's network device, the
//! host's alias, the refusals, the boot file's network, and the published ports. The rules its
//! preflight builds are in `plan`.

use pandra_ops::{ContextOptions, RunRequest};
use pandra_protocol::{IssueCode, NetworkPreset};
use pandra_test_support::TempDir;

use crate::common::runs::RunFixture;
use crate::common::vm::{find, harness_started, networked, vm_request, waiting, with_guest};

mod plan;

/// `request` with `--network-preset PRESET`, each `--allow-host`, and each `--publish`.
fn with_flags(preset: Option<NetworkPreset>, hosts: &[&str], ports: &[&str]) -> RunRequest {
    let mut request = vm_request();
    request.options.vm.network = preset;
    request.options.vm.allow_hosts = hosts.iter().map(|h| h.parse().expect("a host")).collect();
    request.options.vm.publish = ports.iter().map(|p| p.parse().expect("a port")).collect();
    request
}

/// The run's stack serves the guest's device: an address rule reaches a listener on the host's
/// loopback, so does the host's alias under a `localhost` rule, an address never resolved is
/// reset, and a name no rule allows does not resolve; the boot file carries the network, Git's
/// configuration, and the run's certificate, and the harness's certificate variables name the guest's bundle.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one run, then each thing it served checked"
)]
async fn the_stack_serves_the_guests_network() {
    use std::net::SocketAddrV4;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let port = listener.local_addr().expect("its address").port();
    let serve = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            stream.write_all(b"from the host").await.expect("write");
        }
    });
    let guest = TempDir::new();
    let (f, device) = networked(&guest, &waiting(), "").await;
    let request = with_flags(
        None,
        &[&format!("127.0.0.1:{port}"), &format!("localhost:{port}")],
        &[],
    );
    let net = pandra_test_support::GuestNet::start(device);
    let drive = async {
        harness_started(&f).await;
        let mut read = Vec::new();
        for to in [[127, 0, 0, 1], [192, 168, 127, 254]] {
            let mut stream = net
                .connect(SocketAddrV4::new(to.into(), port))
                .await
                .expect("connected");
            let mut text = String::new();
            stream.read_to_string(&mut text).await.expect("read");
            read.push(text);
        }
        let reset = net
            .connect(SocketAddrV4::new([203, 0, 114, 1].into(), 80))
            .await
            .map(drop)
            .map_err(|error| error.kind());
        let lookup = net.resolve("forbidden.test").await;
        // Read while the run lives: its private directory goes with it.
        let boot: Vec<_> = find(f.temp.path(), "boot.json")
            .iter()
            .map(|path| pandra_guest::boot::read_boot_file(path).expect("the boot file"))
            .collect();
        std::fs::write(crate::common::vm::linux_harness(&f).join("go"), "").expect("go");
        (read, reset, lookup, boot)
    };

    let (outcome, (read, reset, lookup, boot)) = tokio::join!(f.run(request), drive);

    f.assert_ok(&outcome);
    serve.await.expect("served");
    assert_eq!(read, ["from the host", "from the host"]);
    assert_eq!(reset, Err(std::io::ErrorKind::ConnectionRefused));
    assert_eq!(lookup, pandra_test_support::DnsAnswer::NoSuchName);
    let [config] = <[_; 1]>::try_from(boot).expect("one boot file");
    assert_eq!(
        config.network,
        Some(pandra_guest::boot::GuestNetwork {
            address: [192, 168, 127, 2].into(),
            prefix_len: 24,
            gateway: [192, 168, 127, 1].into(),
        })
    );
    let workspace = config
        .mounts
        .iter()
        .find(|mount| mount.name == "workspace")
        .expect("the workspace's share")
        .path
        .display()
        .to_string();
    let files: Vec<(String, String)> = config
        .files
        .iter()
        .map(|file| (file.path.display().to_string(), file.contents.clone()))
        .collect();
    assert_eq!(
        files,
        [
            (
                "/etc/resolv.conf".to_owned(),
                "nameserver 192.168.127.1\n".to_owned()
            ),
            (
                "/etc/hosts".to_owned(),
                "127.0.0.1 localhost UNKNOWN\n127.0.1.1 pandra\n".to_owned()
            ),
            // No identity and no token: the workspace alone, so an image's own never counts.
            (
                "/etc/gitconfig".to_owned(),
                format!("[safe]\n\tdirectory = \"{workspace}\"\n")
            ),
        ]
    );
    let certificate = config.ca_certificate.expect("the run's certificate");
    assert_eq!(
        certificate.matches("-----BEGIN CERTIFICATE-----").count(),
        1
    );
    let started = crate::common::vm::guest_harness(&f).invocations();
    let env = &started.last().expect("the harness started").env;
    for name in [
        "SSL_CERT_FILE",
        "REQUESTS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
        "CODEX_CA_CERTIFICATE",
        "GIT_SSL_CAINFO",
        "CARGO_HTTP_CAINFO",
        "PIP_CERT",
        "BUNDLE_SSL_CA_CERT",
        "npm_config_cafile",
    ] {
        assert_eq!(
            env.get(name).map(String::as_str),
            Some("/run/pandra/ca-bundle.crt"),
            "{name}"
        );
    }
}

/// A free port on the host's loopback, and a listener holding another.
fn held_port() -> std::net::TcpListener {
    std::net::TcpListener::bind("127.0.0.1:0").expect("a held port")
}

/// A port in use refuses a run and a resume with `vm_port_in_use` before anything is recorded or
/// started, and its one step is the run's own command with the busy port's `--publish` written
/// `PORT:<GUEST_PORT>`; the step keeps the run's other flags.
#[tokio::test]
async fn a_port_in_use_refuses_the_run() {
    let held = held_port();
    let busy = held.local_addr().expect("its address").port();
    let guest = TempDir::new();
    let f = crate::common::vm::vm_fixture(
        guest.path(),
        &pandra_test_support::Scenario::answer("Done."),
    )
    .await;
    let flags = with_flags(None, &["a.test"], &[&format!("{busy}:3000")]);

    let outcome = f.run(flags.clone()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, pandra_protocol::ErrorCode::VmPortInUse);
    assert!(
        error
            .message
            .starts_with(&format!("cannot bind 127.0.0.1:{busy}: ")),
        "{}",
        error.message
    );
    assert_eq!(
        error.details,
        Some(serde_json::json!({ "host_port": busy, "guest_port": 3000 }))
    );
    let [step] = error.remediation.as_slice() else {
        panic!("one step: {:?}", error.remediation);
    };
    let command = step.command.clone().expect("a command");
    assert!(
        command.contains("--allow-host a.test:443 --publish PORT:3000"),
        "{command}"
    );
    assert!(step.needs_user);
    assert_eq!(
        crate::common::vm::written(&f.data_dir()),
        Vec::<std::path::PathBuf>::new(),
        "nothing recorded"
    );
    assert_eq!(
        crate::common::vm::guest_harness(&f).invocations().len(),
        0,
        "the harness never started"
    );

    // The step as printed, a free port in place of PORT, through the binary, starts the run
    // with the run's other flags and the port published.
    let free = || {
        let free = held_port();
        let port = free.local_addr().expect("its address").port();
        drop(free);
        port
    };
    let port = free();
    let id = crate::common::vm::run_printed(
        &f,
        guest.path(),
        &command.replace("PORT", &port.to_string()),
    );
    assert_eq!(
        published(&f, &id),
        (
            NetworkPreset::Minimal,
            vec!["a.test:443".to_owned()],
            vec![format!("{port}:3000")]
        )
    );

    // A resume of a session on the VM is refused the same way, and the session stays as it was;
    // its step, as printed, resumes the session with the port published.
    let before = f.record(&id);
    let mut resume = crate::common::vm::resume_request(&id);
    resume.options.vm.network = Some(NetworkPreset::Strict);
    resume.options.vm.allow_hosts = vec!["c.test:8443".parse().expect("a destination")];
    resume.options.vm.publish = vec![format!("{busy}:3000").parse().expect("a port")];

    let resumed = f.resume(resume).await;

    assert_eq!(resumed.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, pandra_protocol::ErrorCode::VmPortInUse);
    assert_eq!(f.record(&id), before, "the session is unchanged");
    let command = error.remediation[0].command.clone().expect("a command");
    let port = free();
    let out = crate::common::vm::run_step(
        &f,
        guest.path(),
        &command.replace("PORT", &port.to_string()),
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        published(&f, &id),
        (
            NetworkPreset::Strict,
            vec!["c.test:8443".to_owned()],
            vec![format!("{port}:3000")]
        )
    );
    drop(held);
}

/// The preset, added destinations, and published ports the last run of `id` recorded.
fn published(
    f: &RunFixture,
    id: &pandra_protocol::SessionId,
) -> (NetworkPreset, Vec<String>, Vec<String>) {
    let record = f.record(id);
    let vm = f
        .sessions()
        .read_run(&record.runs.last().expect("a run").run_id)
        .expect("read the run")
        .expect("a run record")
        .vm
        .expect("the run's VM");
    (vm.network, vm.allow_hosts, vm.publish)
}

/// A refused bind frees the ports bound before it.
#[tokio::test]
async fn a_refused_bind_frees_the_ports_before_it() {
    // Both held until both are known, so the two ports differ.
    let free = held_port();
    let held = held_port();
    let free_port = free.local_addr().expect("its address").port();
    let busy = held.local_addr().expect("its address").port();
    let guest = TempDir::new();
    let f = crate::common::vm::vm_fixture(
        guest.path(),
        &pandra_test_support::Scenario::answer("Done."),
    )
    .await;
    drop(free);

    let outcome = f
        .run(with_flags(
            None,
            &[],
            &[&format!("{free_port}:3001"), &format!("{busy}:3000")],
        ))
        .await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(f.last_error().code, pandra_protocol::ErrorCode::VmPortInUse);
    std::net::TcpListener::bind(("127.0.0.1", free_port)).expect("the first port is free again");
    drop(held);
}

/// A busy port the configuration publishes is named with its table's file and line, and gets no
/// step.
#[tokio::test]
async fn a_configured_port_in_use_names_its_table() {
    // Both held until both are known, so the two ports differ.
    let free = held_port();
    let held = held_port();
    let free_port = free.local_addr().expect("its address").port();
    let busy = held.local_addr().expect("its address").port();
    drop(free);
    let guest = TempDir::new();
    let f = crate::common::vm::vm_fixture(
        guest.path(),
        &pandra_test_support::Scenario::answer("Done."),
    )
    .await;
    // The staged parts' `[vm]` table holds the kernel and guest, so the agent's table publishes.
    let file = f
        .options()
        .config_file
        .expect("the fixture's configuration file");
    let staged = std::fs::read_to_string(&file).expect("the configuration");
    f.configure(&format!(
        "{staged}\n[agents.\"{}\".vm]\nports = [\"{busy}:3000\"]\n",
        f.identity()
    ));

    let outcome = f
        .run(with_flags(None, &[], &[&format!("{free_port}:3001")]))
        .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, pandra_protocol::ErrorCode::VmPortInUse);
    assert!(
        error.message.contains("; it is published by the ports of ")
            && error.message.contains(" line "),
        "{}",
        error.message
    );
    assert_eq!(error.remediation, Vec::new());
    drop(held);
}

/// The adapter's setting for a guest wins over the configuration's in a VM run, and the
/// configuration's reaches a host run as written.
#[tokio::test]
async fn the_guest_setting_wins_in_the_vm() {
    let setting = "[harnesses.claude-code.env]\nCLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = \"0\"\n";
    let guest = TempDir::new();
    let f = crate::common::vm::vm_fixture_with(
        guest.path(),
        &pandra_test_support::Scenario::answer("Done."),
        ContextOptions::default(),
        setting,
    )
    .await;
    let host = RunFixture::builder().config_file(setting).build().await;

    let in_vm = f.run(vm_request()).await;
    let on_host = host.run(crate::common::runs::request()).await;

    f.assert_ok(&in_vm);
    host.assert_ok(&on_host);
    let value = |invocations: Vec<pandra_test_support::Invocation>| {
        invocations.last().and_then(|started| {
            started
                .env
                .get("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
                .cloned()
        })
    };
    assert_eq!(
        value(crate::common::vm::guest_harness(&f).invocations()),
        Some("1".to_owned())
    );
    assert_eq!(value(host.harness().invocations()), Some("0".to_owned()));
}

/// The guest refuses `203.0.114.1:80` twice and `203.0.114.2:81` once, then lets the harness go.
async fn refuse_three(f: &RunFixture, net: &pandra_test_support::GuestNet) {
    use std::net::SocketAddrV4;
    harness_started(f).await;
    for (to, port) in [
        ([203, 0, 114, 1], 80),
        ([203, 0, 114, 1], 80),
        ([203, 0, 114, 2], 81),
    ] {
        let refused = net.connect(SocketAddrV4::new(to.into(), port)).await;
        assert_eq!(
            refused.map(drop).map_err(|error| error.kind()),
            Err(std::io::ErrorKind::ConnectionRefused),
            "{to:?}:{port} is reset"
        );
    }
    std::fs::write(crate::common::vm::linux_harness(f).join("go"), "").expect("go");
}

/// A VM run of `scenario` whose guest refuses three connections to two destinations, with
/// `--allow-host a.test` and a published port, which it returns.
async fn refusing_run(
    guest: &TempDir,
    scenario: &pandra_test_support::Scenario,
) -> (RunFixture, pandra_ops::RunOutcome, u16) {
    let free = held_port();
    let port = free.local_addr().expect("its address").port();
    drop(free);
    let (f, device) = networked(guest, scenario, "").await;
    let net = pandra_test_support::GuestNet::start(device);
    let request = with_flags(None, &["a.test"], &[&format!("{port}:3000")]);
    let (outcome, ()) = tokio::join!(f.run(request), refuse_three(&f, &net));
    (f, outcome, port)
}

/// The outcome's refused destinations and the warnings the run gave.
fn refusals(
    f: &RunFixture,
    outcome: &pandra_ops::RunOutcome,
) -> (Vec<(String, Option<u16>)>, Vec<String>) {
    let refused = outcome
        .refused
        .iter()
        .map(|refused| (refused.host.clone(), refused.port))
        .collect();
    let warnings = f.with_events(|events| {
        events
            .iter()
            .filter_map(|event| match event {
                pandra_protocol::Event::Warning(issue)
                    if issue.code == IssueCode::DestinationRefused =>
                {
                    Some(issue.message.clone())
                }
                _ => None,
            })
            .collect()
    });
    (refused, warnings)
}

const REFUSED: [(&str, u16); 2] = [("203.0.114.1", 80), ("203.0.114.2", 81)];

fn expected_refusals() -> (Vec<(String, Option<u16>)>, Vec<String>) {
    (
        REFUSED
            .iter()
            .map(|(host, port)| ((*host).to_owned(), Some(*port)))
            .collect(),
        vec![
            "refused a connection to 203.0.114.1:80: the address was not resolved for an allowed name".to_owned(),
            "refused a connection to 203.0.114.2:81: the address was not resolved for an allowed name".to_owned(),
        ],
    )
}

/// A VM run reports its network: the session event's preset and count, a warning per refused
/// destination, the run record's preset, added destinations, and ports, and the result's count
/// past the record; a host run's session event has none.
#[tokio::test]
async fn a_vm_run_reports_its_network() {
    let guest = TempDir::new();
    let (f, outcome, port) = refusing_run(&guest, &waiting()).await;

    f.assert_ok(&outcome);
    assert_eq!(refusals(&f, &outcome), expected_refusals());
    assert!(!outcome.session_removed);
    assert!(
        outcome
            .refused
            .iter()
            .all(|refused| refused.allow_command.is_some()),
        "{:?}",
        outcome.refused
    );
    assert_eq!(outcome.result.refused_beyond_limit, 0);
    let network = f.with_events(|events| {
        events.iter().find_map(|event| match event {
            pandra_protocol::Event::Session { started, .. } => Some(started.network),
            _ => None,
        })
    });
    assert_eq!(
        network,
        Some(Some(pandra_protocol::SessionNetwork {
            preset: NetworkPreset::Minimal,
            // `a.test` and the host login's origin.
            destinations: 2,
        }))
    );
    let id = outcome.result.session_id.expect("a session");
    let record = f.record(&id);
    let run = f
        .sessions()
        .read_run(&record.runs.last().expect("a run").run_id)
        .expect("read the run")
        .expect("a run record")
        .vm
        .expect("the run's VM");
    assert_eq!(
        (run.network, run.allow_hosts, run.publish),
        (
            NetworkPreset::Minimal,
            vec!["a.test:443".to_owned()],
            vec![format!("{port}:3000")]
        )
    );

    // A host run's session event has no network.
    let host = RunFixture::new().await;
    host.assert_ok(&host.run(crate::common::runs::request()).await);
    let network = host.with_events(|events| {
        events.iter().find_map(|event| match event {
            pandra_protocol::Event::Session { started, .. } => Some(started.network),
            _ => None,
        })
    });
    assert_eq!(network, Some(None));
}

/// The refusals are listed when the harness then fails, as on every path once the launch began.
#[tokio::test]
async fn the_refusals_are_listed_when_the_harness_fails() {
    use pandra_test_support::{Scenario, Step};
    let guest = TempDir::new();
    // The harness exits during its turn, without an answer.
    let scenario = Scenario::claude_taking([Step::WaitFile("go".to_owned()), Step::Exit(1)]);

    let (f, outcome, _) = refusing_run(&guest, &scenario).await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(refusals(&f, &outcome), expected_refusals());
    // The session, which never had a conversation, is gone, so no command allows for it.
    assert!(outcome.session_removed);
    assert_eq!(
        outcome
            .refused
            .iter()
            .map(|refused| refused.allow_command.clone())
            .collect::<Vec<_>>(),
        [None, None]
    );
}

/// Pi's guest setting wins in the VM over the user's environment, which a host run of Pi keeps.
#[tokio::test]
async fn pis_guest_setting_wins_in_the_vm() {
    use pandra_test_support::{HarnessFixture, Scenario};
    let guest = TempDir::new();
    let scenario = Scenario::pi_answer("Done.");
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&scenario)
        .config_file("")
        .options(with_guest(guest.path(), ContextOptions::default()))
        .build()
        .await;
    let staged = pandra_ops::testing::stage_vm(
        &f.context(&[]),
        (pandra_protocol::HarnessKind::Pi, "1.5.2"),
        &f.temp.path().join("vm-parts"),
        &pandra_test_support::workspace_bin("pandra-fake-harness"),
    )
    .expect("stage the VM's parts");
    // The staged pin goes to the VM run's configuration only: the host run reads the host's Pi.
    let linux = f.data_dir().join("harnesses/pi/1.5.2-linux-arm64/pi");
    std::fs::write(
        linux.join(format!("pi{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(&scenario).expect("a scenario is JSON"),
    )
    .expect("write the guest's scenario");
    let cx = f.context(&[("PI_TELEMETRY", "1".to_owned())]);

    // Pi runs in bypass or read-only, as its runs in run_pi.rs do.
    let bypass = |mut request: pandra_ops::RunRequest| {
        request.harness = Some(pandra_protocol::HarnessKind::Pi);
        request.options.permission = Some(pandra_protocol::PermissionMode::Bypass);
        request
    };

    let on_host = f.run_in(&cx, bypass(crate::common::runs::request())).await;
    f.configure(&staged);
    let in_vm = f.run_in(&cx, bypass(vm_request())).await;

    f.assert_ok(&on_host);
    f.assert_ok(&in_vm);
    let value = |invocations: Vec<pandra_test_support::Invocation>| {
        invocations
            .last()
            .and_then(|started| started.env.get("PI_TELEMETRY").cloned())
    };
    assert_eq!(value(f.harness().invocations()), Some("1".to_owned()));
    assert_eq!(
        value(HarnessFixture::at(&linux, "pi").invocations()),
        Some("0".to_owned())
    );
}
