//! Parsing a destination: each accepted form, the default port, and each refused form.

use std::net::Ipv4Addr;

use pandra_net::{Destination, HostPattern, ParseDestinationError};

fn name(n: &str) -> HostPattern {
    HostPattern::Name(n.to_owned())
}

#[test]
fn accepted_forms_parse_and_print_as_host_and_port() {
    let label_63 = "a".repeat(63);
    // 63 + 1 + 63 + 1 + 63 + 1 + 61 = 253 bytes.
    let name_253 = format!("{label_63}.{label_63}.{label_63}.{}", "b".repeat(61));
    let rows: Vec<(&str, String, HostPattern, u16, String)> = vec![
        (
            "bare name",
            "example.com".into(),
            name("example.com"),
            443,
            "example.com:443".into(),
        ),
        (
            "case and trailing dot",
            "Example.COM.:8443".into(),
            name("example.com"),
            8443,
            "example.com:8443".into(),
        ),
        (
            "wildcard",
            "*.example.com".into(),
            HostPattern::Wildcard("example.com".into()),
            443,
            "*.example.com:443".into(),
        ),
        (
            "address",
            "10.0.0.5:8080".into(),
            HostPattern::Ip(Ipv4Addr::new(10, 0, 0, 5)),
            8080,
            "10.0.0.5:8080".into(),
        ),
        (
            "localhost",
            "localhost:5432".into(),
            HostPattern::Localhost,
            5432,
            "localhost:5432".into(),
        ),
        (
            "single label",
            "intranet".into(),
            name("intranet"),
            443,
            "intranet:443".into(),
        ),
        (
            "two-label wildcard suffix",
            "*.co.uk".into(),
            HostPattern::Wildcard("co.uk".into()),
            443,
            "*.co.uk:443".into(),
        ),
        (
            "a 253-byte name",
            name_253.clone(),
            name(&name_253),
            443,
            format!("{name_253}:443"),
        ),
        (
            "punycode",
            "xn--bcher-kva.example".into(),
            name("xn--bcher-kva.example"),
            443,
            "xn--bcher-kva.example:443".into(),
        ),
        (
            "underscore",
            "_srv.example.com:1".into(),
            name("_srv.example.com"),
            1,
            "_srv.example.com:1".into(),
        ),
        (
            "highest port",
            "example.com:65535".into(),
            name("example.com"),
            65535,
            "example.com:65535".into(),
        ),
    ];
    for (row, input, host, port, display) in rows {
        let parsed: Destination = input.parse().unwrap_or_else(|e| panic!("{row}: {e}"));
        assert_eq!(parsed.host(), &host, "{row}");
        assert_eq!(parsed.port(), port, "{row}");
        assert_eq!(parsed.to_string(), display, "{row}");
        let again: Destination = display
            .parse()
            .unwrap_or_else(|e| panic!("{row} printed: {e}"));
        assert_eq!(again, parsed, "{row}: Display reads back");
    }
}

#[test]
fn refused_forms_name_their_error() {
    use ParseDestinationError::*;
    let label_64 = "a".repeat(64);
    let label_63 = "a".repeat(63);
    // 63 + 1 + 63 + 1 + 63 + 1 + 62 = 254 bytes.
    let name_254 = format!("{label_63}.{label_63}.{label_63}.{}", "b".repeat(62));
    let port = |p: &str| Port { port: p.to_owned() };
    let name = |reason| Name { reason };
    let rows: Vec<(&str, String, ParseDestinationError)> = vec![
        ("empty", String::new(), Empty),
        ("url with scheme", "https://example.com".into(), Url),
        ("url with path", "example.com/x".into(), Url),
        ("bracketed ipv6", "[::1]:443".into(), Ipv6),
        ("bare ipv6", "::1".into(), Ipv6),
        ("port 0", "example.com:0".into(), port("0")),
        ("port past 65535", "example.com:65536".into(), port("65536")),
        ("port not a number", "example.com:x".into(), port("x")),
        ("port with a sign", "example.com:+443".into(), port("+443")),
        (
            "localhost without port",
            "localhost".into(),
            LocalhostWithoutPort,
        ),
        ("bare wildcard", "*".into(), BareWildcard),
        (
            "wildcard in the middle",
            "a.*.example.com".into(),
            WildcardPosition,
        ),
        (
            "wildcard inside a label",
            "a*.example.com".into(),
            WildcardPosition,
        ),
        ("two wildcards", "*.*.example.com".into(), WildcardPosition),
        (
            "wildcard over one label",
            "*.com".into(),
            WildcardTooBroad {
                suffix: "com".into(),
            },
        ),
        ("three numbers", "1.2.3".into(), name("not an IPv4 address")),
        (
            "octet past 255",
            "256.1.1.1".into(),
            name("not an IPv4 address"),
        ),
        (
            "space",
            "ex ample.com".into(),
            name("a label holds a character other than a-z, 0-9, - and _"),
        ),
        (
            "leading hyphen",
            "-a.example.com".into(),
            name("a label starts or ends with -"),
        ),
        (
            "a 64-byte label",
            format!("{label_64}.example.com"),
            name("a label is longer than 63 bytes"),
        ),
        (
            "a 254-byte name",
            name_254,
            name("the name is longer than 253 bytes"),
        ),
        (
            "empty label",
            "a..example.com".into(),
            name("a label is empty"),
        ),
        (
            "non-ascii",
            "b\u{fc}cher.example".into(),
            name("write a non-ASCII name in its xn-- form"),
        ),
    ];
    for (row, input, expected) in rows {
        assert_eq!(input.parse::<Destination>(), Err(expected), "{row}");
    }
}

#[test]
fn an_error_does_not_repeat_the_refused_text() {
    for input in ["example.com:\u{1b}[31m", "*.\u{1b}[31m"] {
        let error = input.parse::<Destination>().expect_err(input);
        assert!(!error.to_string().contains('\u{1b}'), "{input:?}: {error}");
    }
}
