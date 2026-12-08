use std::sync::{Arc, Mutex};

use pandra_fs::{EnvVars, NetworkMode};
use pandra_http::NetPolicy;
use pandra_net::{Egress, Refusal, RefusalReason, Target};
use pandra_protocol::{Event, Issue, IssueCode};
use pandra_proxy::{ProxyEvents, ProxyPlan, StreamProxy};
use pandra_test_support::{TempDir, hermetic_env};
use tokio::io::AsyncReadExt as _;

use super::{MAX_REFUSED_DESTINATIONS, RunEgress, limits_for};

#[derive(Debug)]
struct NoEvents;

impl ProxyEvents for NoEvents {
    fn connection_failed(&self, _: pandra_proxy::ConnectionFailure) {}
}

/// The events an egress emits.
#[derive(Debug, Default)]
pub(super) struct Recorded(Mutex<Vec<Event>>);

impl crate::EventSink for Recorded {
    fn emit(&self, event: Event) {
        self.0.lock().expect("not poisoned").push(event);
    }
}

impl Recorded {
    pub(super) fn warnings(&self) -> Vec<Issue> {
        self.0
            .lock()
            .expect("not poisoned")
            .iter()
            .filter_map(|event| match event {
                Event::Warning(issue) => Some(issue.clone()),
                _ => None,
            })
            .collect()
    }
}

/// An egress of a session named `s1`, whose warnings go to the returned record.
pub(super) fn recorded_egress() -> (RunEgress, Arc<Recorded>, TempDir) {
    let temp = TempDir::new();
    let recorded = Arc::new(Recorded::default());
    let cx = crate::testing::ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("a context")
        .with_events(Arc::<Recorded>::clone(&recorded));
    let id = "abcdef0123456789abcdef0123456789".parse().expect("an ID");
    let mut session = pandra_state::testing::session_record(cx.dirs().data_dir(), id);
    session.name = Some("s1".parse().expect("a name"));
    let policy = NetPolicy::from_env(&EnvVars::default(), NetworkMode::Online).expect("a policy");
    let proxy =
        StreamProxy::try_new(ProxyPlan::default(), &policy, Arc::new(NoEvents)).expect("a proxy");
    let egress = RunEgress::new(&cx, (policy, Arc::new(proxy)), &session);
    (egress, recorded, temp)
}

fn egress() -> RunEgress {
    recorded_egress().0
}

fn refusal(host: &str, port: Option<u16>) -> Refusal {
    Refusal {
        host: host.to_owned(),
        port,
        reason: RefusalReason::NotAllowed,
    }
}

fn recorded(egress: &RunEgress) -> Vec<(String, Option<u16>)> {
    egress
        .refusals()
        .into_iter()
        .map(|refusal| (refusal.host, refusal.port))
        .collect()
}

/// A destination is recorded once, by its host and port.
#[test]
fn a_destination_is_recorded_once() {
    let egress = egress();

    for (host, port) in [
        ("example.com", Some(80)),
        ("example.com", Some(80)),
        ("example.com", Some(81)),
        ("forbidden.test", None),
    ] {
        egress.refused(&refusal(host, port));
    }

    assert_eq!(
        recorded(&egress),
        [
            ("example.com".to_owned(), Some(80)),
            ("example.com".to_owned(), Some(81)),
            ("forbidden.test".to_owned(), None),
        ]
    );
    assert_eq!(egress.refused_beyond_limit(), 0);
}

/// Past the record's bound, refusals of new destinations are counted, and a recorded one changes
/// nothing.
#[test]
fn refusals_past_the_record_are_counted() {
    let egress = egress();
    for index in 0..MAX_REFUSED_DESTINATIONS {
        egress.refused(&refusal(&format!("h{index}.test"), Some(443)));
    }

    for index in 0..5 {
        egress.refused(&refusal(&format!("more{index}.test"), Some(443)));
    }
    egress.refused(&refusal("h0.test", Some(443)));

    let recorded = recorded(&egress);
    assert_eq!(recorded.len(), 1000);
    assert_eq!(recorded.last(), Some(&("h999.test".to_owned(), Some(443))));
    assert_eq!(egress.refused_beyond_limit(), 5);
}

/// The host's alias reaches a listener on the host's 127.0.0.1, and nothing is decrypted.
#[tokio::test]
async fn the_host_alias_reaches_the_loopback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let port = listener.local_addr().expect("its address").port();
    let served = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        tokio::io::AsyncWriteExt::write_all(&mut stream, b"host")
            .await
            .expect("write");
    });
    let egress = egress();
    let target = Target {
        name: None,
        addr: [192, 168, 127, 254].into(),
        port,
    };

    let mut stream = egress.dial(&target).await.expect("dialed");
    let mut read = String::new();
    stream.read_to_string(&mut read).await.expect("read");

    assert_eq!(read, "host");
    served.await.expect("served");
    assert!(!egress.intercept(&target));
    assert!(!egress.decrypts_port(443));
}

/// The guest's and the published connections share the descriptors the process may open, past
/// those it keeps for itself and the run's listeners, each within the stack's own bound, and none
/// once spent.
#[test]
fn limits_follow_the_descriptor_limit() {
    let rows = [
        ("spent by the reserve", Some(256), 0, (0, 0)),
        ("no listener", Some(300), 0, (44, 0)),
        ("a few listeners", Some(600), 10, (167, 167)),
        ("one listener, little left", Some(300), 1, (22, 21)),
        ("no listener, past the most", Some(1280), 0, (1024, 0)),
        ("one listener, ample", Some(1280), 1, (767, 256)),
        ("the raised limit", Some(4096), 256, (1024, 256)),
        ("no limit", None, 256, (1024, 256)),
    ];
    for (name, soft, listeners, (connections, published)) in rows {
        let limits = limits_for(soft, listeners);
        assert_eq!(
            (limits.connections, limits.published),
            (connections, published),
            "{name}"
        );
    }
}

/// A refused destination new to the record is warned of once, with its message, the guest's host
/// escaped, and its details; a destination refused again is not.
#[test]
fn a_new_destination_is_warned_of_once() {
    let (egress, recorded, _temp) = recorded_egress();

    egress.refused(&refusal("ex\u{1b}ample.com", Some(8443)));
    egress.refused(&refusal("ex\u{1b}ample.com", Some(8443)));
    egress.refused(&Refusal {
        host: "forbidden.test".to_owned(),
        port: None,
        reason: RefusalReason::NameNotAllowed,
    });

    let warnings: Vec<(IssueCode, String, Option<serde_json::Value>)> = recorded
        .warnings()
        .into_iter()
        .map(|issue| (issue.code, issue.message, issue.details))
        .collect();
    assert_eq!(
        warnings,
        [
            (
                IssueCode::DestinationRefused,
                "refused a connection to ex\\u{1b}ample.com:8443: the destination is not allowed"
                    .to_owned(),
                Some(serde_json::json!({
                    "host": "ex\u{1b}ample.com",
                    "port": 8443,
                    "allow_command": "pandra policy allow host s1 'ex\u{1b}ample.com:8443'",
                })),
            ),
            (
                IssueCode::DestinationRefused,
                "refused the lookup of forbidden.test: the name is not allowed".to_owned(),
                Some(serde_json::json!({
                    "host": "forbidden.test",
                    "port": null,
                    "allow_command": "pandra policy allow host s1 forbidden.test",
                })),
            ),
        ]
    );
}
