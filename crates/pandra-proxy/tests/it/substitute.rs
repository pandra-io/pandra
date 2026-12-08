//! The forms a placeholder is replaced in, through served streams, and the placeholders sent to
//! an origin they are not bound to.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use pandra_fs::NetworkMode;
use pandra_http::NetPolicy;
use pandra_protocol::HeaderForm;
use pandra_proxy::{Binding, Origin, Placeholder, ProxyPlan, Scheme, StreamProxy};
use pandra_secrets::SecretValue;
use pandra_test_support::{HttpResponse, TlsServer};

use super::proxy::{Seen, run_env};
use super::stream::{LOOPBACK, open_at, port_of, send};

/// Two upstreams that answer 200, the bound origin at `localhost` and the other at
/// `127.0.0.1`, which the test certificate also names; a proxy whose plan binds `P`
/// (`Authorization`, `tok`) on the first and `Q` (`authorization`, `Authorization`, `other`) on
/// the second; and the two placeholders.
struct Fixture {
    bound: TlsServer,
    other: TlsServer,
    bound_origin: Origin,
    other_origin: Origin,
    proxy: StreamProxy,
    p: Placeholder,
    q: Placeholder,
    seen: Arc<Seen>,
}

fn fixture() -> Fixture {
    let bound = TlsServer::start(|_| HttpResponse::new(200));
    let other = TlsServer::start(|_| HttpResponse::new(200));
    let bound_origin = Origin::new(Scheme::Https, "localhost", port_of(&bound)).expect("origin");
    let other_origin = Origin::new(Scheme::Https, "127.0.0.1", port_of(&other)).expect("origin");
    let mut plan = ProxyPlan::new();
    let mut bind = |origin: &Origin, value: &str, prefix: &'static str| {
        let binding = Binding {
            origin: origin.clone(),
            header: "authorization".into(),
            form: HeaderForm::Authorization,
            value: SecretValue::new(value.into()),
        };
        plan.add_prefixed(binding, prefix).expect("the binding")
    };
    // P is shaped, as a subscription token's placeholder is.
    let p = bind(&bound_origin, "tok", "sk-ant-oat01-");
    let q = bind(&other_origin, "other", "");
    let policy =
        NetPolicy::from_env(&run_env(&bound.ca_file(), &[]), NetworkMode::Online).expect("policy");
    let seen = Arc::new(Seen::default());
    let events: Arc<Seen> = Arc::clone(&seen);
    let proxy = StreamProxy::try_new(plan, &policy, events).expect("proxy");
    Fixture {
        bound,
        other,
        bound_origin,
        other_origin,
        proxy,
        p,
        q,
        seen,
    }
}

/// `text` in standard base64 with padding.
fn b64(text: &str) -> String {
    STANDARD.encode(text)
}

/// Sends `name: value` to `origin` on a connection of its own and returns the value the
/// upstream `server` received for `name`, which is its newest request.
async fn received(
    fixture: &Fixture,
    origin: &Origin,
    server: &TlsServer,
    name: &str,
    value: &str,
) -> String {
    received_with(fixture, origin, server, name, value, &[]).await
}

/// As [`received`], with `more` headers sent after it.
async fn received_with(
    fixture: &Fixture,
    origin: &Origin,
    server: &TlsServer,
    name: &str,
    value: &str,
    more: &[String],
) -> String {
    let mut tls = open_at(&fixture.proxy, origin, LOOPBACK).await;
    let headers: Vec<String> = std::iter::once(format!("{name}: {value}"))
        .chain(more.iter().cloned())
        .collect();
    let head = send(&mut tls, origin, "/", &headers).await;
    assert!(head.starts_with("HTTP/1.1 200 "), "{name}: {value}: {head}");
    let requests = server.requests();
    let last = requests.last().expect("a request upstream");
    last.header(name).expect("the header arrived").to_owned()
}

#[tokio::test]
async fn the_authorization_form_replaces_only_its_shapes() {
    let fixture = fixture();
    let p = fixture.p.as_str();
    let q = fixture.q.as_str();
    let replaced = [
        ("Bearer", format!("Bearer {p}"), "Bearer tok".to_owned()),
        ("bearer", format!("bearer {p}"), "bearer tok".to_owned()),
        ("token", format!("token {p}"), "token tok".to_owned()),
        ("TOKEN", format!("TOKEN {p}"), "TOKEN tok".to_owned()),
        (
            "Basic with a user",
            format!("Basic {}", b64(&format!("x-access-token:{p}"))),
            "Basic eC1hY2Nlc3MtdG9rZW46dG9r".to_owned(),
        ),
        (
            "basic with an empty user",
            format!("basic {}", b64(&format!(":{p}"))),
            "Basic OnRvaw==".to_owned(),
        ),
    ];
    let kept = [
        (
            "the placeholder as the user",
            format!("Basic {}", b64(&format!("{p}:pw"))),
        ),
        (
            "another placeholder",
            format!("Basic {}", b64(&format!("u:{q}"))),
        ),
        (
            "a longer password",
            format!("Basic {}", b64(&format!("u:x{p}"))),
        ),
        ("no colon", format!("Basic {}", b64(&format!("u{p}")))),
        ("not base64", "Basic !!!".to_owned()),
        ("two spaces", format!("Bearer  {p}")),
        ("more after it", format!("Bearer {p} x")),
        ("another scheme", format!("Digest {p}")),
        ("bare", p.to_owned()),
    ];

    for (row, sent, expected) in replaced {
        let got = received(
            &fixture,
            &fixture.bound_origin,
            &fixture.bound,
            "authorization",
            &sent,
        )
        .await;
        assert_eq!(got, expected, "{row}");
    }
    for (row, sent) in kept {
        let got = received(
            &fixture,
            &fixture.bound_origin,
            &fixture.bound,
            "authorization",
            &sent,
        )
        .await;
        assert_eq!(got, sent, "{row}");
    }
    let other_header = format!("Bearer {p}");
    let got = received(
        &fixture,
        &fixture.bound_origin,
        &fixture.bound,
        "x-other",
        &other_header,
    )
    .await;
    assert_eq!(got, other_header, "another header");
    assert_eq!(
        fixture.seen.misplaced(),
        ["localhost"],
        "only the other origin's placeholder, in the Basic password of one row, is misplaced"
    );
}

#[tokio::test]
async fn a_placeholder_on_another_origin_is_passed_on_and_reported() {
    let fixture = fixture();
    let p = fixture.p.as_str();
    let bearer = format!("Bearer {p}");
    let note = format!("see {p}");

    let got = received(
        &fixture,
        &fixture.other_origin,
        &fixture.other,
        "authorization",
        &bearer,
    )
    .await;
    assert_eq!(got, bearer);
    assert_eq!(fixture.seen.misplaced(), ["127.0.0.1"]);

    // Two headers with the placeholder: one report for the request.
    let got = received_with(
        &fixture,
        &fixture.other_origin,
        &fixture.other,
        "x-note",
        &note,
        &[format!("x-more: {p}")],
    )
    .await;
    assert_eq!(got, note);
    assert_eq!(fixture.seen.misplaced(), ["127.0.0.1", "127.0.0.1"]);

    // As the password of a `Basic` credential, as Git sends it.
    let basic = format!("Basic {}", b64(&format!("x-access-token:{p}")));
    let got = received(
        &fixture,
        &fixture.other_origin,
        &fixture.other,
        "authorization",
        &basic,
    )
    .await;
    assert_eq!(got, basic);
    assert_eq!(
        fixture.seen.misplaced(),
        ["127.0.0.1", "127.0.0.1", "127.0.0.1"]
    );
}

#[tokio::test]
async fn a_fragment_of_a_placeholder_or_a_basic_user_is_not_misplaced() {
    let fixture = fixture();
    let p = fixture.p.as_str();
    let unshaped = p
        .strip_prefix("sk-ant-oat01-")
        .expect("a shaped placeholder");
    let rows = [
        (
            "without its shape prefix",
            "x-note",
            format!("see {unshaped}"),
        ),
        (
            "as the user of a Basic credential",
            "authorization",
            format!("Basic {}", b64(&format!("{p}:pw"))),
        ),
    ];

    for (row, name, value) in rows {
        let got = received(
            &fixture,
            &fixture.other_origin,
            &fixture.other,
            name,
            &value,
        )
        .await;

        assert_eq!(got, value, "{row}");
        assert_eq!(fixture.seen.misplaced(), Vec::<String>::new(), "{row}");
    }
}
