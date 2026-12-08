//! Sessions on the VM backend through the test guest, a real `sshd -i` on this machine that stands
//! for each session's VM: every session starts a VM of its own on a disk of its own, the client's
//! MCP servers are left out, and a destination the VM refuses asks the client, during a turn and
//! between turns.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pandra_ops::{ContextOptions, EndpointRequest, EventSink};
use pandra_protocol::{Backend, Event, HarnessKind, IssueCode};
use pandra_test_support::{
    FakeTool, GuestNet, Scenario, Step, TempDir, ToolAnswer, ToolScenario, assert_secret_absent,
    socket_pair,
};
use serde_json::{Value, json};

use super::{
    Fixture, Offers, after_prompt, answered, initialize, new_session, send_prompt, serving_request,
    stop_reason,
};

/// The version of Claude Code the guest's fake harness reports, which the staged build has.
const VERSION: &str = "2.1.285";

/// What a session's context emitted outside the client's session updates.
#[derive(Debug, Default)]
struct Events(Mutex<Vec<Event>>);

impl EventSink for Events {
    fn emit(&self, event: Event) {
        self.0.lock().expect("not poisoned").push(event);
    }
}

impl Events {
    fn warnings(&self, code: IssueCode) -> Vec<pandra_protocol::Issue> {
        self.0
            .lock()
            .expect("not poisoned")
            .iter()
            .filter_map(|event| match event {
                Event::Warning(issue) if issue.code == code => Some(issue.clone()),
                _ => None,
            })
            .collect()
    }
}

/// A fixture whose sessions run in VMs of the test guest in `guest`, its guest's Claude Code
/// playing `scenario`; with `network`, the VM's network device, whose guest end is returned.
struct VmFixture {
    f: Fixture,
    guest: TempDir,
    options: ContextOptions,
    events: Arc<Events>,
}

impl VmFixture {
    async fn new(scenario: &Scenario, options: ContextOptions) -> Self {
        let f = Fixture::new(scenario).await;
        let guest = TempDir::new();
        let bin = guest.path().join("keychain");
        std::fs::create_dir_all(&bin).expect("the keychain's directory");
        let keychain = FakeTool::install(
            &bin,
            "security",
            &ToolScenario::new([ToolAnswer::fail(
                &["find-generic-password"],
                "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.\n",
                44,
            )]),
        );
        let options = ContextOptions {
            test_guest: Some(pandra_ops::testing::test_guest(guest.path())),
            keychain_program: Some(keychain.path),
            ..options
        };
        let staged = pandra_ops::testing::stage_vm(
            &f.context(),
            (HarnessKind::ClaudeCode, VERSION),
            &f.temp.path().join("vm-parts"),
            &pandra_test_support::workspace_bin("pandra-fake-harness"),
        )
        .expect("stage the VM's parts");
        f.configure(&staged);
        let fixture = Self {
            f,
            guest,
            options,
            events: Arc::default(),
        };
        fixture.play(scenario);
        fixture
    }

    /// [`Self::new`] whose VM has a network, and the guest's end of it.
    async fn networked(scenario: &Scenario) -> (Self, GuestNet) {
        let (host_end, guest_end) = socket_pair().expect("a socket pair");
        let device = Mutex::new(Some(host_end));
        let mut fixture = Self::new(scenario, ContextOptions::default()).await;
        if let Some(test_guest) = fixture.options.test_guest.as_mut() {
            test_guest.network = Some(Arc::new(move || -> OwnedFd {
                device
                    .lock()
                    .expect("the device's lock")
                    .take()
                    .expect("one start takes the device")
            }));
        }
        (fixture, GuestNet::start(guest_end))
    }

    /// The directory of the guest's Claude Code.
    fn guest_harness(&self) -> PathBuf {
        self.f
            .context()
            .dirs()
            .data_dir()
            .join("harnesses/claude-code")
            .join(format!("{VERSION}-linux-arm64"))
    }

    /// Makes the guest's Claude Code play `scenario` from its next start.
    fn play(&self, scenario: &Scenario) {
        std::fs::write(
            self.guest_harness()
                .join(format!("claude{}", pandra_test_support::SCENARIO_SUFFIX)),
            serde_json::to_vec(scenario).expect("a scenario is JSON"),
        )
        .expect("write the scenario");
    }

    /// The context of the endpoint, its events kept.
    fn context(&self) -> pandra_ops::Context {
        self.f
            .context_with("reviewer", self.options.clone())
            .with_events(Arc::<Events>::clone(&self.events))
    }

    /// The marker the guest's stop leaves.
    fn stopped(&self) -> PathBuf {
        self.guest.path().join("stopped")
    }

    /// Serves the agent on the VM backend, with `options` changed by `change`, to `script`.
    async fn serving<F, T>(&self, change: impl FnOnce(&mut EndpointRequest), script: F) -> T
    where
        F: AsyncFnOnce(&mut pandra_test_support::AcpClient) -> T,
    {
        let mut endpoint = super::request(None);
        endpoint.options.backend = Some(Backend::Vm);
        change(&mut endpoint);
        serving_request(&self.f, self.context(), endpoint, script).await
    }

    /// The policy `policy list` shows for `session`.
    async fn policy(&self, session: &str) -> Vec<String> {
        let document = pandra_ops::policy_ls_in(&self.context(), session, self.f.temp.path())
            .await
            .expect("the session's policy");
        destinations(&document)
    }
}

/// The destinations of `document`'s network.
fn destinations(document: &pandra_protocol::PolicyDocument) -> Vec<String> {
    document
        .network
        .as_ref()
        .expect("a network")
        .destinations
        .iter()
        .map(|d| d.destination.clone())
        .collect()
}

/// Closes `session` and waits for the answer.
async fn close(client: &mut pandra_test_support::AcpClient, session: &str) -> Value {
    let id = client
        .request("session/close", json!({"sessionId": session}))
        .await;
    client.until_response(&id).await.1
}

/// The error object of a failed answer.
fn error_data(answer: &Value) -> &Value {
    &answer["error"]["data"]
}

#[tokio::test]
async fn a_vm_session_answers_a_prompt() {
    let v = VmFixture::new(&Scenario::answer("Done."), ContextOptions::default()).await;

    let session = v
        .serving(
            |_| {},
            async |client| {
                initialize(client, Offers::Nothing).await;
                let session = new_session(client, &v.f.work_text()).await;
                let prompt = send_prompt(client, &session, "Go.").await;
                let (_, answer) = client.until_response(&prompt).await;
                assert_eq!(stop_reason(&answer), "end_turn");
                session
            },
        )
        .await;

    assert_eq!(v.f.record(&session).backend(), Backend::Vm);
}

#[tokio::test]
async fn two_sessions_are_two_vms() {
    let v = VmFixture::new(&Scenario::answer("Done."), ContextOptions::default()).await;

    let (first, second, answer) = v
        .serving(
            |_| {},
            async |client| {
                initialize(client, Offers::Nothing).await;
                let first = new_session(client, &v.f.work_text()).await;
                let second = new_session(client, &v.f.work_text()).await;
                let prompt = send_prompt(client, &first, "Go.").await;
                client.until_response(&prompt).await;
                let closed = close(client, &first).await;
                assert!(closed.get("error").is_none(), "{closed}");
                let prompt = send_prompt(client, &second, "Go.").await;
                let (_, answer) = client.until_response(&prompt).await;
                // Read while the second is open: one without a conversation goes at the end.
                (v.f.record(&first), v.f.record(&second), answer)
            },
        )
        .await;

    assert_eq!(stop_reason(&answer), "end_turn");
    let (one, two) = (
        first.vm_disk().expect("a disk"),
        second.vm_disk().expect("a disk"),
    );
    assert_ne!(one, two, "each session has a disk of its own");
    assert_eq!(first.state, pandra_protocol::SessionState::Idle);
}

#[tokio::test]
async fn a_closed_session_stops_its_vm() {
    let v = VmFixture::new(&Scenario::answer("Done."), ContextOptions::default()).await;

    v.serving(
        |_| {},
        async |client| {
            initialize(client, Offers::Nothing).await;
            let session = new_session(client, &v.f.work_text()).await;
            assert!(
                !v.stopped().exists(),
                "the VM runs while the session is open"
            );
            let prompt = send_prompt(client, &session, "Go.").await;
            client.until_response(&prompt).await;
            close(client, &session).await;
            assert!(v.stopped().exists(), "the guest was stopped by the close");
        },
    )
    .await;
}

#[tokio::test]
async fn a_failed_start_stops_the_vm() {
    let options = ContextOptions {
        failpoints: [pandra_ops::Failpoint::AfterVmStarted].into(),
        ..ContextOptions::default()
    };
    let v = VmFixture::new(&Scenario::answer("Done."), options).await;

    let answer = v
        .serving(
            |_| {},
            async |client| {
                initialize(client, Offers::Nothing).await;
                let id = client
                    .request(
                        "session/new",
                        json!({"cwd": v.f.work_text(), "mcpServers": []}),
                    )
                    .await;
                client.until_response(&id).await.1
            },
        )
        .await;

    assert_eq!(error_data(&answer)["code"], "launch_failed", "{answer}");
    assert!(v.stopped().exists(), "the guest was stopped");
    let listed = pandra_state::Sessions::open(v.context().dirs())
        .expect("the sessions")
        .list()
        .expect("listed");
    assert!(
        listed.iter().all(|listed| !matches!(listed,
            pandra_state::Listed::Record(record) if record.state == pandra_protocol::SessionState::Active)),
        "{listed:?}"
    );
}

#[tokio::test]
async fn client_servers_are_left_out_with_one_warning() {
    let v = VmFixture::new(&Scenario::answer("Done."), ContextOptions::default()).await;
    let canary = "canary-7f3a91";

    let run = v
        .serving(|_| {}, async |client| {
            initialize(client, Offers::Nothing).await;
            let servers = json!([
                {"name": "local", "command": "/bin/true", "args": [canary], "env": []},
                {"type": "http", "name": "remote", "url": format!("https://mcp.example/{canary}"), "headers": []},
            ]);
            let id = client
                .request(
                    "session/new",
                    json!({"cwd": v.f.work_text(), "mcpServers": servers}),
                )
                .await;
            let (_, answer) = client.until_response(&id).await;
            let session = answer["result"]["sessionId"]
                .as_str()
                .unwrap_or_else(|| panic!("a session: {answer}"));
            // Checked while the session is open: one without a conversation goes at the end.
            assert_secret_absent(v.context().dirs().data_dir(), canary);
            let record = v.f.record(session);
            pandra_state::Sessions::open(v.context().dirs())
                .expect("the sessions")
                .read_run(&record.runs.last().expect("a run").run_id)
                .expect("read the run")
                .expect("a run record")
        })
        .await;

    let warnings = v.events.warnings(IssueCode::RuntimeMcpNotSupportedInVm);
    let [warning] = warnings.as_slice() else {
        panic!("one warning: {warnings:?}");
    };
    assert_eq!(
        warning.details,
        Some(json!({"servers": ["local", "remote"]}))
    );
    assert_eq!(
        warning.message,
        r#"MCP servers the client provides are not started in a VM: "local", "remote""#
    );
    assert!(
        run.runtime_mcp_servers.is_empty(),
        "{:?}",
        run.runtime_mcp_servers
    );
}

/// A guest's lookup of `name`, which the VM's rules refuse.
async fn refuse(net: &GuestNet, name: &str) {
    assert_eq!(
        net.resolve(name).await,
        pandra_test_support::DnsAnswer::NoSuchName,
        "{name} is refused"
    );
}

#[tokio::test]
async fn a_refused_connection_asks_the_client() {
    let scenario = after_prompt(
        [Step::WaitFile("go".to_owned())]
            .into_iter()
            .chain(answered("Done.")),
    );
    let (v, net) = VmFixture::networked(&scenario).await;
    let go = v.guest_harness().join("go");

    let session = Box::pin(v.serving(
        |_| {},
        async |client| {
            initialize(client, Offers::Nothing).await;
            let session = new_session(client, &v.f.work_text()).await;
            let prompt = send_prompt(client, &session, "Go.").await;
            refuse(&net, "blocked.example.com").await;
            let (_, asked) = client.until_request("session/request_permission").await;
            assert_eq!(
                asked["params"]["toolCall"]["title"],
                "Allow network access to blocked.example.com:443",
                "{asked}"
            );
            client
                .respond(
                    &asked["id"],
                    json!({"outcome": {"outcome": "selected", "optionId": "allow_always"}}),
                )
                .await;
            // The allow reaches the run before the turn ends.
            tokio::time::timeout(super::PATIENCE, async {
                while !v
                    .policy(&session)
                    .await
                    .contains(&"blocked.example.com:443".to_owned())
                {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the destination is allowed");
            std::fs::write(&go, "").expect("go");
            client.until_response(&prompt).await;
            session
        },
    ))
    .await;

    assert!(
        v.policy(&session)
            .await
            .contains(&"blocked.example.com:443".to_owned()),
        "kept on the session's disk"
    );
}

#[tokio::test]
async fn a_refusal_between_turns_asks_at_once() {
    let (v, net) = VmFixture::networked(&Scenario::answer("Done.")).await;

    v.serving(
        |_| {},
        async |client| {
            initialize(client, Offers::Nothing).await;
            let session = new_session(client, &v.f.work_text()).await;
            let prompt = send_prompt(client, &session, "Go.").await;
            client.until_response(&prompt).await;
            refuse(&net, "blocked.example.com").await;
            let (_, asked) = tokio::time::timeout(
                super::PATIENCE,
                client.until_request("session/request_permission"),
            )
            .await
            .expect("asked without a prompt");
            assert_eq!(
                asked["params"]["toolCall"]["title"],
                "Allow network access to blocked.example.com:443"
            );
            client
                .respond(
                    &asked["id"],
                    json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}}),
                )
                .await;
        },
    )
    .await;
}

#[tokio::test]
async fn a_disconnect_counts_as_a_rejection() {
    let (v, net) = VmFixture::networked(&Scenario::answer("Done.")).await;

    let session = v
        .serving(
            |_| {},
            async |client| {
                initialize(client, Offers::Nothing).await;
                let session = new_session(client, &v.f.work_text()).await;
                let prompt = send_prompt(client, &session, "Go.").await;
                client.until_response(&prompt).await;
                refuse(&net, "blocked.example.com").await;
                client.until_request("session/request_permission").await;
                // The script returns: the client's input closes while the request waits.
                session
            },
        )
        .await;

    assert!(
        !v.policy(&session)
            .await
            .contains(&"blocked.example.com:443".to_owned()),
        "nothing was allowed"
    );
}

#[tokio::test]
async fn a_policy_change_between_prompts_applies_at_once() {
    let (v, _net) = VmFixture::networked(&Scenario::answer("Done.")).await;

    let session = Box::pin(v.serving(
        |_| {},
        async |client| {
            initialize(client, Offers::Nothing).await;
            let session = new_session(client, &v.f.work_text()).await;
            let prompt = send_prompt(client, &session, "Go.").await;
            client.until_response(&prompt).await;
            let request = pandra_ops::PolicyAllowHost {
                session: session.clone(),
                destinations: vec!["example.org".to_owned()],
                save: pandra_ops::SavePolicy::SessionOnly,
            };
            let allowed = tokio::time::timeout(
                super::PATIENCE,
                pandra_ops::policy_allow_host_in(&v.context(), request, v.f.temp.path()),
            )
            .await
            .expect("answered between prompts")
            .expect("allowed");
            assert!(
                destinations(&allowed).contains(&"example.org:443".to_owned()),
                "{allowed:?}"
            );
            session
        },
    ))
    .await;

    assert!(
        v.policy(&session)
            .await
            .contains(&"example.org:443".to_owned()),
        "kept on the session's disk"
    );
}

#[tokio::test]
async fn a_port_in_use_has_no_step() {
    let (v, _net) = VmFixture::networked(&Scenario::answer("Done.")).await;
    let held = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = held.local_addr().expect("its address").port();

    let answer = v
        .serving(
            |endpoint| {
                endpoint.options.vm.publish =
                    vec![format!("{port}:8080").parse().expect("a published port")];
            },
            async |client| {
                initialize(client, Offers::Nothing).await;
                let id = client
                    .request(
                        "session/new",
                        json!({"cwd": v.f.work_text(), "mcpServers": []}),
                    )
                    .await;
                client.until_response(&id).await.1
            },
        )
        .await;

    let data = error_data(&answer);
    assert_eq!(data["code"], "vm_port_in_use", "{answer}");
    assert!(
        data["message"]
            .as_str()
            .is_some_and(|message| message.contains(&port.to_string())),
        "{answer}"
    );
    assert!(
        data["remediation"].as_array().is_none_or(Vec::is_empty),
        "no step: {answer}"
    );
}
