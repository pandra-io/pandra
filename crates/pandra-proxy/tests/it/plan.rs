//! Origins, placeholders, and the bindings a plan accepts.

use std::collections::BTreeSet;

use pandra_protocol::{HeaderForm, LocalEndpoint};
use pandra_proxy::{Binding, Origin, ProxyError, ProxyPlan, Scheme};
use pandra_secrets::SecretValue;

fn binding(origin: &Origin, header: &str, form: HeaderForm, value: &str) -> Binding {
    Binding {
        origin: origin.clone(),
        header: header.to_owned(),
        form,
        value: SecretValue::new(value.to_owned()),
    }
}

#[test]
fn origin_rows() {
    for (url, expect) in [
        (
            "https://api.githubcopilot.com/mcp/",
            ("api.githubcopilot.com", 443, Scheme::Https),
        ),
        (
            "https://MCP.Example.com:8443/x?y#z",
            ("mcp.example.com", 8443, Scheme::Https),
        ),
        (
            "http://127.0.0.1:3000/mcp",
            ("127.0.0.1", 3000, Scheme::Http),
        ),
        ("http://[::1]:3000/", ("::1", 3000, Scheme::Http)),
        ("http://LocalHost/", ("localhost", 80, Scheme::Http)),
        // Any http origin parses; only `add` applies the loopback rule.
        (
            "http://mcp.example.com/",
            ("mcp.example.com", 80, Scheme::Http),
        ),
    ] {
        let origin = Origin::from_url(url).expect(url);
        assert_eq!(
            (origin.host(), origin.port(), origin.scheme()),
            expect,
            "{url}"
        );
    }
    for (url, reason) in [
        ("ftp://x/", "only http and https URLs are supported"),
        ("https://u:p@x/", "user information is not allowed"),
        ("mcp", "not an absolute URL"),
    ] {
        assert!(
            matches!(Origin::from_url(url), Err(ProxyError::InvalidOrigin { reason: r, .. }) if r == reason),
            "{url}: {:?}",
            Origin::from_url(url)
        );
    }
    let display = |url: &str| Origin::from_url(url).expect(url).to_string();
    assert_eq!(display("https://x.example:8443/"), "https://x.example:8443");
    assert_eq!(display("https://x.example/"), "https://x.example");
    assert_eq!(display("http://127.0.0.1:80/"), "http://127.0.0.1");
    assert_eq!(
        Origin::from_url("http://[::1]:3000/")
            .expect("IPv6")
            .authority(),
        "[::1]:3000"
    );
    // The forwarding path applies no loopback rule.
    assert!(Origin::new(Scheme::Http, "mcp.example.com", 80).is_ok());
    assert!(
        matches!(Origin::new(Scheme::Https, "", 443), Err(ProxyError::InvalidOrigin { reason, .. }) if reason == "the URL has no host"),
        "an empty host"
    );
}

#[test]
fn placeholders_are_unique() {
    let mut plan = ProxyPlan::new();
    let origin = Origin::from_url("https://x.example/").expect("origin");
    let a = plan
        .add(binding(&origin, "Authorization", HeaderForm::Bearer, "t"))
        .expect("first");
    let b = plan
        .add(binding(&origin, "X-API-Key", HeaderForm::Whole, "k"))
        .expect("second");
    for p in [&a, &b] {
        assert!(
            p.as_str().starts_with("pandra-ph-") && p.as_str().len() == 42,
            "{p}"
        );
        assert!(
            p.as_str()[10..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{p}"
        );
    }
    assert_ne!(a, b);
    assert_eq!(plan.hosts(), BTreeSet::from(["x.example".to_owned()]));
    assert!(!plan.is_empty());
    assert!(ProxyPlan::new().is_empty());
}

#[test]
fn add_rejects_bad_headers() {
    let origin = Origin::from_url("https://x.example/").expect("origin");
    let mut plan = ProxyPlan::new();
    assert!(
        matches!(
            plan.add(binding(&origin, "X Y", HeaderForm::Whole, "v")),
            Err(ProxyError::HeaderName { header }) if header == "X Y"
        ),
        "a space in the name"
    );
    assert!(
        matches!(
            plan.add(binding(&origin, "Authorization", HeaderForm::Bearer, "a\r\nb")),
            Err(ProxyError::HeaderValue { header, .. }) if header == "authorization"
        ),
        "CR LF in the value"
    );
    assert!(
        matches!(
            plan.add(binding(&origin, "X-API-Key", HeaderForm::Whole, "a\r\nb")),
            Err(ProxyError::HeaderValue { header, .. }) if header == "x-api-key"
        ),
        "CR LF in a whole value"
    );
    assert!(
        matches!(
            plan.add(binding(&origin, "X-API-Key", HeaderForm::Authorization, "v")),
            Err(ProxyError::HeaderName { header }) if header == "X-API-Key"
        ),
        "the Authorization form on another header"
    );
    assert!(plan.is_empty(), "a refused binding is not kept");
}

#[test]
fn add_rejects_plain_http_off_loopback() {
    let mut plan = ProxyPlan::new();
    let remote = Origin::from_url("http://mcp.example.com/").expect("origin");
    assert!(
        matches!(
            plan.add(binding(&remote, "X-API-Key", HeaderForm::Whole, "v")),
            Err(ProxyError::InvalidOrigin { reason, .. }) if reason == "plain http is allowed only for loopback hosts"
        ),
        "plain http to a remote host"
    );
    assert!(plan.is_empty(), "a refused binding is not kept");
    for url in [
        "http://127.0.0.1:3000/",
        "http://[::1]:3000/",
        "http://localhost/",
    ] {
        let origin = Origin::from_url(url).expect(url);
        plan.add(binding(&origin, "X-API-Key", HeaderForm::Whole, "v"))
            .unwrap_or_else(|error| panic!("{url}: {error}"));
    }
}

#[test]
fn add_origin_refuses_a_foreign_placeholder_and_a_remote_plain_origin() {
    let origin = Origin::from_url("https://x.example/").expect("origin");
    let mut plan = ProxyPlan::new();
    plan.add(binding(&origin, "Authorization", HeaderForm::Bearer, "t"))
        .expect("binding");
    let mut other = ProxyPlan::new();
    let foreign = other
        .add(binding(&origin, "Authorization", HeaderForm::Bearer, "t"))
        .expect("binding");
    let mine = plan
        .add(binding(&origin, "X-API-Key", HeaderForm::Whole, "k"))
        .expect("binding");
    let second = Origin::from_url("https://y.example/").expect("origin");

    assert!(
        matches!(
            plan.add_origin(&foreign, second),
            Err(ProxyError::UnknownPlaceholder)
        ),
        "a placeholder of another plan"
    );
    assert!(
        matches!(
            plan.add_origin(&mine, Origin::from_url("http://mcp.example.com/").expect("origin")),
            Err(ProxyError::InvalidOrigin { reason, .. }) if reason == "plain http is allowed only for loopback hosts"
        ),
        "plain http to a remote host"
    );
    assert_eq!(plan.hosts(), BTreeSet::from(["x.example".to_owned()]));
}

#[test]
fn a_local_endpoint_must_be_https() {
    let origin = Origin::from_url("https://x.example/").expect("origin");
    let mut plan = ProxyPlan::new();
    let placeholder = plan
        .add(binding(&origin, "Authorization", HeaderForm::Bearer, "t"))
        .expect("binding");
    for (url, reason) in [
        ("http://127.0.0.1:8080", "a local endpoint must be https"),
        ("not a url", "not an absolute URL"),
    ] {
        let endpoint = LocalEndpoint {
            origin_url: url.to_owned(),
            path: "/oauth/token",
            body_template: "{}",
        };

        let refused = plan.answer_locally(endpoint, &placeholder);

        assert!(
            matches!(&refused, Err(ProxyError::InvalidOrigin { reason: r, .. }) if *r == reason),
            "{url}: {refused:?}"
        );
    }
}
