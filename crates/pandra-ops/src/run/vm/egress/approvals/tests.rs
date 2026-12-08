use pandra_harness::{AllowScope, HarnessRequest, RequestAnswer};
use pandra_net::{Egress as _, Refusal, RefusalReason};
use serde_json::json;
use tokio::sync::mpsc;

use super::super::tests::recorded_egress;
use super::*;
use crate::policy::{PolicyCall, PolicyChange};
use crate::run::driver::requests::{RelayedRequest, Requests};

/// An egress that asks through a relay, with the relay's and the handler's receivers.
struct Asked {
    egress: RunEgress,
    relay: mpsc::Receiver<RelayedRequest>,
    calls: mpsc::Receiver<PolicyCall>,
    _temp: pandra_test_support::TempDir,
}

fn asked() -> Asked {
    let (egress, _, temp) = recorded_egress();
    let (Requests::Relay(sender), relay) = Requests::relay() else {
        unreachable!("a relay");
    };
    let (handler, calls) = mpsc::channel(crate::policy::POLICY_QUEUE);
    egress.ask_through(sender, handler);
    Asked {
        egress,
        relay,
        calls,
        _temp: temp,
    }
}

fn refusal(host: &str, port: Option<u16>, reason: RefusalReason) -> Refusal {
    Refusal {
        host: host.to_owned(),
        port,
        reason,
    }
}

/// A refused name at the TLS layer asks with the network tool, the destination in the title and
/// the input, and the session scope; either allow sends the destination to the handler.
#[tokio::test]
async fn a_refused_connection_asks() {
    for scope in [AllowScope::Session, AllowScope::Once] {
        let mut asked = asked();
        let refused = refusal(
            "blocked.example.com",
            Some(443),
            RefusalReason::ServerNameNotAllowed,
        );

        asked.egress.refused(&refused);
        let relayed = asked.relay.try_recv().expect("asked");

        let HarnessRequest::Permission {
            tool,
            title,
            input,
            call,
            session_scope,
        } = &relayed.request
        else {
            panic!("a permission request: {:?}", relayed.request);
        };
        assert_eq!(
            (tool.as_str(), title.as_str(), input, call, session_scope),
            (
                "pandra:network",
                "Allow network access to blocked.example.com:443",
                &Some(json!({"host": "blocked.example.com", "port": 443})),
                &None,
                &true
            ),
            "{scope:?}"
        );
        relayed
            .answer
            .send(RequestAnswer::Allow { scope })
            .expect("answered");
        let call = asked.calls.recv().await.expect("a call");
        assert_eq!(
            call.change,
            PolicyChange::AllowHosts(vec![
                "blocked.example.com:443".parse().expect("a destination")
            ]),
            "{scope:?}"
        );
    }
}

/// A name refused at lookup has no port, and is offered on 443.
#[tokio::test]
async fn a_name_that_did_not_resolve_is_offered_on_443() {
    let mut asked = asked();

    asked.egress.refused(&refusal(
        "registry.npmjs.org",
        None,
        RefusalReason::NameNotAllowed,
    ));
    let relayed = asked.relay.try_recv().expect("asked");
    let HarnessRequest::Permission { title, .. } = &relayed.request else {
        panic!("a permission request");
    };
    let title = title.clone();
    relayed
        .answer
        .send(RequestAnswer::Allow {
            scope: AllowScope::Session,
        })
        .expect("answered");
    let call = asked.calls.recv().await.expect("a call");

    assert_eq!(title, "Allow network access to registry.npmjs.org:443");
    assert_eq!(
        call.change,
        PolicyChange::AllowHosts(vec![
            "registry.npmjs.org:443".parse().expect("a destination")
        ])
    );
}

/// Refuses 16 distinct names, which fill every place a request waits in, and returns them.
fn fill(asked: &mut Asked, prefix: &str) -> Vec<RelayedRequest> {
    (0..MAX_WAITING_DESTINATIONS)
        .map(|index| {
            asked.egress.refused(&refusal(
                &format!("{prefix}{index}.example.com"),
                Some(443),
                RefusalReason::NotAllowed,
            ));
            asked.relay.try_recv().expect("asked")
        })
        .collect()
}

/// A rejection, a dismissal, and a dropped answer allow nothing, and free their place: with
/// every place taken, a refusal is asked once one of them is answered so.
#[tokio::test]
async fn an_answer_other_than_allow_allows_nothing() {
    type Answer = Box<dyn FnOnce(RelayedRequest)>;
    let rows: [(&str, Answer); 3] = [
        (
            "deny",
            Box::new(|relayed: RelayedRequest| {
                let message = "no".to_owned();
                relayed
                    .answer
                    .send(RequestAnswer::Deny { message })
                    .expect("answered");
            }),
        ),
        (
            "cancel",
            Box::new(|relayed: RelayedRequest| {
                relayed
                    .answer
                    .send(RequestAnswer::Cancel)
                    .expect("answered");
            }),
        ),
        ("dropped", Box::new(drop)),
    ];
    for (row, answer) in rows {
        let mut asked = asked();
        let mut waiting = fill(&mut asked, "w");
        asked.egress.refused(&refusal(
            "seventeen.example.com",
            Some(443),
            RefusalReason::NotAllowed,
        ));
        assert!(
            asked.relay.try_recv().is_err(),
            "{row}: every place is taken"
        );

        answer(waiting.remove(0));
        // The current-thread runtime runs the woken task that reads the answer here.
        tokio::task::yield_now().await;
        asked.egress.refused(&refusal(
            "eighteen.example.com",
            Some(443),
            RefusalReason::NotAllowed,
        ));

        assert!(asked.relay.try_recv().is_ok(), "{row}: a place was freed");
        assert!(asked.calls.try_recv().is_err(), "{row}: nothing allowed");
    }
}

/// With 17 names refused and none answered, 16 requests wait and the 17th is only reported.
#[tokio::test]
async fn the_seventeenth_waits_for_nobody() {
    let mut asked = asked();

    for index in 0..17 {
        asked.egress.refused(&refusal(
            &format!("n{index}.example.com"),
            Some(443),
            RefusalReason::NotAllowed,
        ));
    }

    let mut count = 0;
    while asked.relay.try_recv().is_ok() {
        count += 1;
    }
    assert_eq!(count, 16);
}

/// A refusal that allowing a destination would not fix is never asked.
#[tokio::test]
async fn what_allowing_would_not_fix_is_not_asked() {
    let rows = [
        (
            "resolves to local",
            refusal(
                "internal.example.com",
                Some(443),
                RefusalReason::ResolvesToLocal([10, 0, 0, 5].into()),
            ),
        ),
        (
            "local address",
            refusal("10.0.0.5", Some(22), RefusalReason::LocalAddress),
        ),
        (
            "not TLS",
            refusal("plain.example.com", Some(80), RefusalReason::NotTls),
        ),
        (
            "no server name",
            refusal("203.0.113.5", Some(443), RefusalReason::NoServerName),
        ),
        // The stack refuses the host's alias on a port no rule names as `localhost`.
        (
            "the host's loopback",
            refusal("localhost", Some(22), RefusalReason::NotAllowed),
        ),
        (
            "the host's alias",
            refusal("host.pandra.internal", None, RefusalReason::NameNotAllowed),
        ),
    ];
    for (row, refused) in rows {
        let mut asked = asked();

        asked.egress.refused(&refused);

        assert!(asked.relay.try_recv().is_err(), "{row}");
    }
}

/// A name refused at lookup and then on port 443 is asked about once.
#[tokio::test]
async fn a_destination_is_asked_once() {
    let mut asked = asked();

    asked.egress.refused(&refusal(
        "blocked.example.com",
        None,
        RefusalReason::NameNotAllowed,
    ));
    asked.egress.refused(&refusal(
        "blocked.example.com",
        Some(443),
        RefusalReason::NotResolved,
    ));

    assert!(asked.relay.try_recv().is_ok());
    assert!(asked.relay.try_recv().is_err(), "asked once");
}

/// Widening to `open` lets the guest reach every public name on every port, not only look it up.
#[test]
fn open_lets_public_names_connect() {
    let (egress, _, _temp) = recorded_egress();
    let plan = |preset| NetworkPlan {
        preset,
        destinations: Vec::new(),
        publish: Vec::new(),
    };
    egress.keep_plan(
        plan(NetworkPreset::Minimal),
        vec![(NetworkPreset::Open, Ok(plan(NetworkPreset::Open)))],
        Vec::new(),
    );
    let rules = Rules::new(pandra_net::Scope::Listed, Vec::new());

    let open = egress.widened(NetworkPreset::Open, "s1").expect("wider");
    egress.set_preset(&rules, open);

    assert!(rules.allows_name("public.example.com", 8080));
}
