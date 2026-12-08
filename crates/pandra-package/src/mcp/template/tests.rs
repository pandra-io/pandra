use proptest::prelude::{Strategy, any, prop, prop_assert, prop_oneof, proptest};
use serde_json::{Map, Value, json};

use super::expand::{Expander, Resolved, expand_package, shown_url};
use super::*;
use crate::mcp::input::Sites;
use crate::mcp::method::{Method, MethodBody};
use crate::mcp::support::{
    Execution, PackageExecution, RemoteExecution, UnsupportedParts, support,
};

mod arguments;
mod bundle;

const WORKSPACE: &str = "/ws";

/// The typed view of `base` with the top-level fields of `changes` set.
fn execution(base: Value, changes: Value) -> Execution {
    let (Value::Object(mut body), Value::Object(changes)) = (base, changes) else {
        panic!("test bodies are objects");
    };
    body.extend(changes);
    let body = if body.contains_key("registryType") {
        MethodBody::Package(body)
    } else {
        MethodBody::Remote(body)
    };
    let method = Method {
        id: "test:id".into(),
        body,
    };
    support(&method)
        .execution()
        .cloned()
        .expect("test method is supported")
}

fn package(base: Value, changes: Value) -> PackageExecution {
    match execution(base, changes) {
        Execution::Package(package) => package,
        other => panic!("not a package: {other:?}"),
    }
}

fn npm(changes: Value) -> PackageExecution {
    let base = json!({
        "registryType": "npm",
        "identifier": "pkg",
        "version": "1.0.0",
        "transport": {"type": "stdio"}
    });
    package(base, changes)
}

fn oci(changes: Value) -> PackageExecution {
    let base = json!({
        "registryType": "oci",
        "identifier": "ghcr.io/x/y:1.4.0",
        "transport": {"type": "stdio"}
    });
    package(base, changes)
}

fn remote(changes: Value) -> RemoteExecution {
    let base = json!({"type": "streamable-http", "url": "https://h/mcp"});
    match execution(base, changes) {
        Execution::Remote(remote) => remote,
        other => panic!("not a remote: {other:?}"),
    }
}

fn values(pairs: &[(&str, InputValue)]) -> BTreeMap<String, InputValue> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

fn text_values(pairs: &[(&str, &str)]) -> BTreeMap<String, InputValue> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), InputValue::Text((*value).to_owned())))
        .collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// Expands `template` as the value of an environment variable that has one variable for each
/// of `values`, and returns the text.
fn expand_text(template: &str, values: &[(&str, &str)]) -> String {
    let mut env_var = json!({"name": "X", "value": template});
    if !values.is_empty() {
        let variables: Map<String, Value> = values
            .iter()
            .map(|(name, _)| ((*name).to_owned(), json!({})))
            .collect();
        env_var["variables"] = Value::Object(variables);
    }
    let execution = npm(json!({ "environmentVariables": [env_var] }));
    let expanded = expand_package(&execution, &text_values(values), WORKSPACE).unwrap();
    let [(_, value)] = expanded.env_vars.as_slice() else {
        panic!("{template}: {expanded:?}");
    };
    value.to_text().unwrap()
}

/// The arguments after `npx` of an npm package with `changes`.
fn npm_args(
    changes: Value,
    values: &BTreeMap<String, InputValue>,
) -> Result<Vec<String>, ExpandError> {
    expand_package(&npm(changes), values, WORKSPACE).map(|expanded| expanded.args)
}

fn remote_url(url: &str, values: &[(&str, &str)]) -> Result<String, ExpandError> {
    let variables: Map<String, Value> = values
        .iter()
        .map(|(name, _)| ((*name).to_owned(), json!({})))
        .collect();
    let remote = remote(json!({"url": url, "variables": variables}));
    expand_remote(&remote, &text_values(values), WORKSPACE).map(|expanded| expanded.url)
}

#[test]
fn expands_literal_braces_the_workspace_and_placeholders() {
    assert_eq!(expand_text("a{{b}}c", &[]), "a{b}c");
    assert_eq!(
        expand_text("Bearer {token}", &[("token", "abc")]),
        "Bearer abc"
    );
    assert_eq!(expand_text("${WORKSPACE}/data", &[]), "/ws/data");
    assert_eq!(expand_text("${HOME}/x", &[]), "${HOME}/x");
}

#[test]
fn rejects_malformed_templates() {
    for (text, want) in [
        ("{unterminated", TemplateError::Unclosed { offset: 0 }),
        ("a}b", TemplateError::UnmatchedClose { offset: 1 }),
        ("{}", TemplateError::EmptyPlaceholder { offset: 0 }),
    ] {
        assert_eq!(Template::parse(text), Err(want), "{text}");
    }
}

#[test]
fn substituted_values_are_not_expanded_again() {
    assert_eq!(expand_text("a{x}", &[("x", "{y}")]), "a{y}");
    assert_eq!(
        expand_text("a{x}", &[("x", "${WORKSPACE}")]),
        "a${WORKSPACE}"
    );
}

#[test]
fn an_absent_optional_input_omits_its_element_and_empties_its_url_part() {
    let execution = npm(json!({
        "packageArguments": [
            {"type": "named", "name": "--level"},
            {"type": "positional", "value": "kept"}
        ],
        "environmentVariables": [{"name": "LEVEL", "value": "x{level}", "variables": {"level": {}}}]
    }));
    let expanded = expand_package(&execution, &BTreeMap::new(), WORKSPACE).unwrap();
    assert_eq!(expanded.args, ["-y", "pkg@1.0.0", "kept"]);
    assert!(expanded.env_vars.is_empty(), "{expanded:?}");

    let execution = remote(json!({
        "url": "https://h/mcp?q={q}",
        "variables": {"q": {}},
        "headers": [{"name": "X-Tenant", "value": "t-{tenant}", "variables": {"tenant": {}}}]
    }));
    assert_eq!(
        expand_remote(&execution, &BTreeMap::new(), WORKSPACE),
        Ok(ExpandedRemote {
            url: "https://h/mcp?q=".into(),
            headers: vec![],
        })
    );
}

#[test]
fn a_shown_url_needs_no_header_value() {
    let execution = remote(json!({
        "url": "https://{region}.search.example/mcp",
        "variables": {"region": {"default": "us"}},
        "headers": [{"name": "Authorization", "isRequired": true, "isSecret": true}]
    }));
    assert_eq!(
        expand_remote(&execution, &BTreeMap::new(), WORKSPACE).map(|expanded| expanded.url),
        Err(ExpandError::MissingRequired {
            name: "Authorization".into()
        })
    );
    assert_eq!(
        shown_url(&execution, &BTreeMap::new(), WORKSPACE),
        Ok("https://us.search.example/mcp".to_owned())
    );
}

#[test]
fn arguments_take_fixed_values_then_user_values_then_defaults() {
    let changes = json!({"packageArguments": [
        {"type": "named", "name": "--port", "value": "8080"},
        {"type": "positional", "valueHint": "dir"},
        {"type": "positional", "valueHint": "a", "default": "default-a"},
        {"type": "positional", "valueHint": "b", "default": "default-b"},
        {"type": "positional", "valueHint": "c", "value": "fixed-c"}
    ]});
    let values = text_values(&[("dir", "/tmp/x"), ("a", "user-a"), ("c", "user-c")]);
    assert_eq!(
        npm_args(changes, &values),
        Ok(strings(&[
            "-y",
            "pkg@1.0.0",
            "--port=8080",
            "/tmp/x",
            "user-a",
            "default-b",
            "fixed-c"
        ]))
    );
}

#[test]
fn only_inputs_that_are_used_need_a_value() {
    // A value with no placeholder is fixed whatever its variables declare.
    let changes = json!({"packageArguments": [
        {"type": "positional", "value": "fixed", "variables": {"unused": {"isRequired": true}}}
    ]});
    assert_eq!(
        npm_args(changes, &BTreeMap::new()),
        Ok(strings(&["-y", "pkg@1.0.0", "fixed"]))
    );
}

#[test]
fn runner_command_lines() {
    const DIGEST: &str = "sha256:c7e2a0f8b1d34e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7";
    let pypi = package(
        json!({"registryType": "pypi", "transport": {"type": "stdio"}}),
        json!({"identifier": "mcp-server-fetch", "version": "2025.4.7"}),
    );
    let image = format!("ghcr.io/x/y@{DIGEST}");
    for (execution, want) in [
        (pypi, strings(&["uvx", "mcp-server-fetch==2025.4.7"])),
        // An image without a tag or a digest takes `version` as its tag.
        (
            oci(json!({"identifier": "ghcr.io/x/y", "version": "1.4.0"})),
            strings(&["docker", "run", "-i", "--rm", "ghcr.io/x/y:1.4.0"]),
        ),
        (
            oci(json!({ "identifier": image })),
            strings(&["docker", "run", "-i", "--rm", &image]),
        ),
    ] {
        let expanded = expand_package(&execution, &BTreeMap::new(), WORKSPACE).unwrap();
        let argv: Vec<String> = std::iter::once(expanded.program)
            .chain(expanded.args)
            .collect();
        assert_eq!(argv, want, "{execution:?}");
    }
}

#[test]
fn oci_passes_package_arguments_after_the_image() {
    let execution = oci(json!({
        "packageArguments": [{"type": "positional", "value": "stdio"}],
        "environmentVariables": [{"name": "A", "value": "1"}]
    }));
    assert_eq!(
        expand_package(&execution, &BTreeMap::new(), WORKSPACE).map(|expanded| expanded.args),
        Ok(strings(&[
            "run",
            "-i",
            "--rm",
            "-e",
            "A",
            "ghcr.io/x/y:1.4.0",
            "stdio"
        ]))
    );
}

#[test]
fn opaque_values_stay_pieces_in_env_vars_and_headers() {
    let execution = remote(json!({"headers": [{
        "name": "Authorization",
        "value": "Bearer {token}",
        "variables": {"token": {"isRequired": true, "isSecret": true}}
    }]}));
    let expanded = expand_remote(
        &execution,
        &values(&[("token", InputValue::Opaque)]),
        WORKSPACE,
    )
    .unwrap();
    let [(name, value)] = expanded.headers.as_slice() else {
        panic!("{expanded:?}");
    };
    assert_eq!(name, "Authorization");
    assert_eq!(
        value.pieces(),
        [
            Piece::Text("Bearer ".into()),
            Piece::Opaque {
                input: "token".into()
            }
        ]
    );
    assert_eq!(value.to_text(), None);

    let execution = npm(json!({"environmentVariables": [{"name": "TOKEN", "isSecret": true}]}));
    let expanded = expand_package(
        &execution,
        &values(&[("TOKEN", InputValue::Opaque)]),
        WORKSPACE,
    )
    .unwrap();
    assert_eq!(
        expanded.env_vars,
        [(
            "TOKEN".to_owned(),
            Expanded(vec![Piece::Opaque {
                input: "TOKEN".into()
            }])
        )]
    );
}

#[test]
fn expansion_output_is_bounded() {
    // `{a}` repeated `count` times, where `a` defaults to `value`: a few bytes of package that
    // expand to `count` times as many.
    let repeated = |count: usize| "{a}".repeat(count);
    let variables = |value: &str| json!({"a": {"default": value}});
    let kib = "x".repeat(1024);
    let too_large = |result| {
        matches!(
            result,
            Err(ExpandError::TooLarge {
                max: MAX_EXPANDED_BYTES,
                ..
            })
        )
    };
    let argument = |count| {
        let arguments =
            json!([{"type": "positional", "value": repeated(count), "variables": variables(&kib)}]);
        expand_package(
            &npm(json!({ "packageArguments": arguments })),
            &BTreeMap::new(),
            WORKSPACE,
        )
        .map(|_| ())
    };
    // 1,024 KiB is the limit itself.
    assert_eq!(argument(1024), Ok(()));
    assert!(too_large(argument(1025)));
    // 350 spaces of 1,000 bytes: 350,000 bytes as written, three times as many encoded.
    let url = remote(json!({
        "url": format!("https://h/{}", repeated(350)),
        "variables": variables(&" ".repeat(1000))
    }));
    assert!(too_large(
        expand_remote(&url, &BTreeMap::new(), WORKSPACE).map(|_| ())
    ));
}

#[test]
fn a_fixed_value_is_counted_before_it_is_built() {
    // 1.2 MB of `${WORKSPACE}` that a 4 KiB workspace would make 400 MB.
    let workspace = format!("/{}", "w".repeat(4095));
    let arguments = json!([{
        "type": "positional",
        "value": "{a}",
        "variables": {"a": {"value": "${WORKSPACE}".repeat(100_000)}}
    }]);
    let execution = npm(json!({ "packageArguments": arguments }));
    assert!(matches!(
        expand_package(&execution, &BTreeMap::new(), &workspace),
        Err(ExpandError::TooLarge { .. })
    ));
    // The value was refused by its length, without being written out.
    let parts = UnsupportedParts::default();
    let sites = Sites::whole_package(&execution, &parts);
    let expander = Expander::new(&sites, &BTreeMap::new(), &workspace).unwrap();
    assert!(matches!(
        expander.elements(&sites.elements),
        Err(ExpandError::TooLarge { .. })
    ));
    let Some(Resolved::Fixed(fixed)) = expander.values.get("a") else {
        panic!("`a` is fixed: {:?}", expander.values);
    };
    assert_eq!(fixed.text.get(), None);
}

#[test]
fn an_omitted_element_is_not_counted() {
    // The first argument refers to an optional input without a value, so it is left out, and
    // its 1 MiB of text does not count against the second.
    let arguments = json!([
        {"type": "positional", "value": format!("{}{{opt}}", "x".repeat(MAX_EXPANDED_BYTES)), "variables": {"opt": {}}},
        {"type": "positional", "value": "kept"}
    ]);
    assert_eq!(
        npm_args(json!({ "packageArguments": arguments }), &BTreeMap::new()),
        Ok(strings(&["-y", "pkg@1.0.0", "kept"]))
    );
}

#[test]
fn a_header_value_with_a_control_character_is_refused() {
    let execution = remote(json!({"headers": [{"name": "X-Tenant"}]}));
    for (value, want) in [
        (
            "a\r\nX-Injected: 1",
            Err(ExpandError::HeaderValue {
                name: "X-Tenant".into(),
            }),
        ),
        ("a\tb", Ok(())),
    ] {
        let values = text_values(&[("X-Tenant", value)]);
        assert_eq!(
            expand_remote(&execution, &values, WORKSPACE).map(|_| ()),
            want,
            "{value:?}"
        );
    }
}

#[test]
fn opaque_values_are_refused_in_arguments_and_urls() {
    let opaque = |name: &str| values(&[(name, InputValue::Opaque)]);
    assert_eq!(
        npm_args(
            json!({"packageArguments": [{"type": "positional", "valueHint": "dir"}]}),
            &opaque("dir")
        ),
        Err(ExpandError::OpaqueOutsideEnvOrHeader { name: "dir".into() })
    );
    let execution = remote(json!({"url": "https://h/{p}", "variables": {"p": {}}}));
    assert_eq!(
        expand_remote(&execution, &opaque("p"), WORKSPACE),
        Err(ExpandError::OpaqueOutsideEnvOrHeader { name: "p".into() })
    );
}

#[test]
fn values_must_be_given_and_fit_choices_and_format() {
    use ExpandError::*;
    use InputFormat::{Boolean, Number};
    let name = || "V".to_owned();
    let bad = |format| {
        Err(BadFormat {
            name: name(),
            format,
        })
    };
    let number = json!({"name": "V", "format": "number"});
    let boolean = json!({"name": "V", "format": "boolean"});
    for (env_var, value, want) in [
        (
            json!({"name": "V", "isRequired": true}),
            None,
            Err(MissingRequired { name: name() }),
        ),
        (
            json!({"name": "V", "choices": ["info", "debug"]}),
            Some("trace"),
            Err(NotAChoice {
                name: name(),
                value: Some("trace".into()),
            }),
        ),
        (
            json!({"name": "V", "isSecret": true, "choices": ["info", "debug"]}),
            Some("trace"),
            Err(NotAChoice {
                name: name(),
                value: None,
            }),
        ),
        (
            json!({"name": "V", "choices": ["info", "debug"]}),
            Some("debug"),
            Ok(()),
        ),
        (number.clone(), Some("abc"), bad(Number)),
        (number.clone(), Some("1."), bad(Number)),
        (number.clone(), Some("01"), bad(Number)),
        (number.clone(), Some("1e"), bad(Number)),
        (number.clone(), Some("+1"), bad(Number)),
        (number.clone(), Some("-1.5e3"), Ok(())),
        (number, Some("1e3"), Ok(())),
        (
            // The default is checked like a value the user gives.
            json!({"name": "V", "format": "number", "default": "abc"}),
            None,
            bad(Number),
        ),
        (
            // A value fixed by the author is not checked.
            json!({"name": "V", "format": "number", "value": "abc"}),
            None,
            Ok(()),
        ),
        (boolean.clone(), Some("yes"), bad(Boolean)),
        (boolean, Some("true"), Ok(())),
    ] {
        let values = value.map_or_else(BTreeMap::new, |value| text_values(&[("V", value)]));
        let execution = npm(json!({ "environmentVariables": [env_var] }));
        assert_eq!(
            expand_package(&execution, &values, WORKSPACE).map(|_| ()),
            want,
            "{env_var} {value:?}"
        );
    }
}

#[test]
fn url_values_are_percent_encoded() {
    for (url, value, want) in [
        ("https://h/{p}", "a b/c", "https://h/a%20b%2Fc"),
        ("https://h/x?q={p}", "a&b", "https://h/x?q=a%26b"),
        ("https://h/{p}", "é", "https://h/%C3%A9"),
        ("https://h/{p}", "aZ09-._~", "https://h/aZ09-._~"),
    ] {
        assert_eq!(
            remote_url(url, &[("p", value)]),
            Ok(want.to_owned()),
            "{url} {value}"
        );
    }
    // A dot segment, which would remove `a` from the path, encoded or not.
    assert_eq!(
        remote_url("https://h/a/{p}/b", &[("p", "..")]),
        Err(ExpandError::DotSegment { name: "p".into() })
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn expanded_urls_are_checked() {
    use ExpandError::*;
    let invalid = |url: &str| Err(InvalidUrl { url: url.into() });
    let not_absolute = || {
        Err(BaseUrlNotAbsolute {
            name: "base".into(),
        })
    };
    for (url, base, want) in [
        ("{base}/mcp", Some("https://h"), Ok("https://h/mcp".into())),
        ("{base}?q=x", Some("https://h"), Ok("https://h?q=x".into())),
        ("{base}/mcp", Some("h"), not_absolute()),
        // A scheme alone is an absolute URI, but it does not make up the scheme and
        // authority, even though the expanded URL would be valid.
        ("{base}//h/mcp", Some("https:"), not_absolute()),
        (
            "{base}.example/mcp",
            Some("https://h"),
            invalid("https%3A%2F%2Fh.example/mcp"),
        ),
        (
            "{base}/mcp",
            Some("https://u@h"),
            invalid("https://u@h/mcp"),
        ),
        (
            "{base}",
            Some("https://h/mcp#x"),
            invalid("https://h/mcp#x"),
        ),
        ("ftp://h/mcp", None, invalid("ftp://h/mcp")),
        ("https://h/a b", None, invalid("https://h/a b")),
        (
            "http://localhost\\@evil.com/mcp",
            None,
            invalid("http://localhost\\@evil.com/mcp"),
        ),
        ("https://h/100%", None, invalid("https://h/100%")),
        ("https://h/a[b]", None, invalid("https://h/a[b]")),
        ("https:///h/mcp", None, invalid("https:///h/mcp")),
        // Numeric hosts other than dotted-decimal IPv4, which WHATWG URL parsers read as
        // 127.0.0.1 while RFC 3986 parsers read a name.
        (
            "http://0177.0.0.1/mcp",
            None,
            invalid("http://0177.0.0.1/mcp"),
        ),
        ("http://127.1/mcp", None, invalid("http://127.1/mcp")),
        (
            "http://0x7f000001/mcp",
            None,
            invalid("http://0x7f000001/mcp"),
        ),
        (
            "http://0X7F000001/mcp",
            None,
            invalid("http://0X7F000001/mcp"),
        ),
        // One spelling per host: an ASCII DNS name lowercased, its path left as written, and
        // IPv6 in RFC 5952 form.
        (
            "https://NOTES.Example.com/MCP",
            None,
            Ok("https://notes.example.com/MCP".into()),
        ),
        (
            "http://LOCALHOST:8080/mcp",
            None,
            Ok("http://localhost:8080/mcp".into()),
        ),
        (
            "{base}/mcp",
            Some("https://NOTES.example.com"),
            Ok("https://notes.example.com/mcp".into()),
        ),
        (
            "http://[0:0:0:0:0:0:0:1]/mcp",
            None,
            invalid("http://[0:0:0:0:0:0:0:1]/mcp"),
        ),
        // Hosts that are not DNS names: a character outside letters, digits, and `-`, and a
        // label of 64 characters.
        (
            "https://a_b.example/mcp",
            None,
            invalid("https://a_b.example/mcp"),
        ),
        // A label neither starts nor ends with `-`.
        (
            "https://-a.example/mcp",
            None,
            invalid("https://-a.example/mcp"),
        ),
        (
            "https://a-.example/mcp",
            None,
            invalid("https://a-.example/mcp"),
        ),
        (
            &format!("https://{}.example/mcp", "a".repeat(64)),
            None,
            invalid(&format!("https://{}.example/mcp", "a".repeat(64))),
        ),
        (
            "http://example.com/mcp",
            None,
            Err(InsecureUrl {
                url: "http://example.com/mcp".into(),
            }),
        ),
        (
            "http://127.0.0.1:8080/mcp",
            None,
            Ok("http://127.0.0.1:8080/mcp".into()),
        ),
        (
            "http://localhost/mcp",
            None,
            Ok("http://localhost/mcp".into()),
        ),
        ("http://[::1]/mcp", None, Ok("http://[::1]/mcp".into())),
    ] {
        let values: Vec<(&str, &str)> = base.map(|base| ("base", base)).into_iter().collect();
        assert_eq!(remote_url(url, &values), want, "{url} {base:?}");
    }
}

/// A host label in the spellings URL parsers read differently: numbers in decimal, octal, and hex,
/// `localhost` in lower, mixed, and upper case, A-labels, percent-encoding, full-width letters, an
/// empty label, and short runs of the characters those spellings use.
fn host_label() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(
            &[
                "127",
                "0",
                "1",
                "0177",
                "256",
                "4294967295",
                "0x7f",
                "0X7F",
                "0x",
                "localhost",
                "LocalHost",
                "LOCALHOST",
                "example",
                "xn--a",
                "xn--ls8h",
                "XN--LS8H",
                "%31",
                "",
                "\u{ff4c}\u{ff4f}\u{ff43}\u{ff41}\u{ff4c}\u{ff48}\u{ff4f}\u{ff53}\u{ff54}",
            ][..]
        )
        .prop_map(str::to_owned),
        "[0-9a-fnx%-]{1,4}",
    ]
}

/// A name with a loopback spelling joined to another label, as `localhost.example.com` and
/// `127.0.0.1.example.com` are, which a check of how a host starts or ends lets through.
fn near_loopback() -> impl Strategy<Value = String> {
    (
        prop::sample::select(&["localhost", "LocalHost", "127.0.0.1"][..]),
        prop::sample::select(&[".", "-", ""][..]),
        host_label(),
        any::<bool>(),
    )
        .prop_map(|(loopback, joint, label, first)| {
            if first {
                format!("{loopback}{joint}{label}")
            } else {
                format!("{label}{joint}{loopback}")
            }
        })
}

/// A host: dot-separated labels, a name next to a loopback spelling, an IPv4 address in
/// dotted-decimal form, four octets some of which are spelled as WHATWG reads them and RFC 3986
/// does not, or an IPv6 address in brackets in one of several spellings.
fn url_host() -> impl Strategy<Value = String> {
    prop_oneof![
        2 => prop::collection::vec(host_label(), 1..5).prop_map(|labels| labels.join(".")),
        2 => near_loopback(),
        2 => prop::collection::vec(prop::sample::select(&["0", "1", "127", "255"][..]), 4)
            .prop_map(|octets| octets.join(".")),
        2 => prop::collection::vec(
            prop::sample::select(&["0", "1", "127", "01", "0177", "0x7f"][..]),
            4
        )
        .prop_map(|octets| octets.join(".")),
        1 => prop::sample::select(
            &[
                "[::1]",
                "[0::1]",
                "[0:0:0:0:0:0:0:1]",
                "[::127.0.0.1]",
                "[::ffff:127.0.0.1]",
            ][..]
        )
        .prop_map(str::to_owned),
        1 => "\\[[0-9a-f:.]{0,16}\\]",
    ]
}

/// Whether `ours`, the host `check_url` reads, is `theirs`, the host a WHATWG URL parser reads.
fn same_host(ours: Option<UrlHost<'_>>, theirs: Option<&url::Host<&str>>) -> bool {
    match (ours, theirs) {
        (Some(UrlHost::Name(ours)), Some(url::Host::Domain(theirs))) => ours == *theirs,
        (Some(UrlHost::Ipv4(ours)), Some(url::Host::Ipv4(theirs))) => ours == *theirs,
        (Some(UrlHost::Ipv6(ours)), Some(url::Host::Ipv6(theirs))) => ours == *theirs,
        _ => false,
    }
}

/// Whether a WHATWG URL parser reads `host` as this machine.
fn whatwg_loopback(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(name) => *name == "localhost",
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    }
}

proptest! {
    /// reqwest connects with a WHATWG URL parser, which reads some hosts differently from RFC 3986.
    /// A URL that parser cannot read, such as one whose host is the A-label `xn--a`, is never
    /// connected to, so only the URLs it reads are compared.
    #[test]
    fn an_accepted_url_has_the_host_whatwg_reads(
        scheme in prop::sample::select(&["http", "https"][..]),
        host in url_host(),
        rest in prop_oneof![
            3 => prop::sample::select(&["", "/mcp", ":8080/mcp", ":", "?q", "?@evil.com"][..]),
            1 => prop::sample::select(
                &["#x", "@evil.com", ":80@evil.com", "\\@evil.com", "\t.evil.com"][..]
            ),
        ],
    ) {
        let url = format!("{scheme}://{host}{rest}");
        if let Ok(checked) = check_url(url.clone())
            && let Ok(parsed) = url::Url::parse(&checked)
        {
            let ours = checked
                .split_once("://")
                .and_then(|(_, after)| Authority::split(after))
                .and_then(|(authority, _)| UrlHost::new(authority.host));
            let theirs = parsed.host();
            prop_assert!(
                same_host(ours, theirs.as_ref()),
                "{url} is accepted as {checked} with the host {ours:?}, which WHATWG reads as {theirs:?}"
            );
            prop_assert!(
                scheme == "https" || theirs.as_ref().is_some_and(whatwg_loopback),
                "{url} is accepted over http, but WHATWG reads its host as {theirs:?}"
            );
        }
    }
}

#[test]
fn ports_are_tcp_ports_or_empty() {
    for (url, valid) in [
        // Empty, which means the scheme's default port.
        ("https://h:/mcp", true),
        ("https://h:65535/mcp", true),
        ("https://h:65536/mcp", false),
    ] {
        let want = if valid {
            Ok(url.to_owned())
        } else {
            Err(ExpandError::InvalidUrl { url: url.into() })
        };
        assert_eq!(remote_url(url, &[]), want, "{url}");
    }
}

#[test]
fn template_expand_rows() {
    let parse = |text: &str| Template::parse(text).expect("a template");
    let expand = |template: Template, values: &BTreeMap<String, InputValue>| {
        expand_together([&template], values, "/w").map(|mut all| all.remove(0))
    };
    let workspace = expand(parse("--dir=${WORKSPACE}/x"), &BTreeMap::new());
    assert_eq!(
        workspace,
        Ok(Expanded(vec![Piece::Text("--dir=/w/x".into())])),
        "workspace"
    );
    let opaque = expand(parse("{token}"), &values(&[("token", InputValue::Opaque)]));
    assert_eq!(
        opaque,
        Ok(Expanded(vec![Piece::Opaque {
            input: "token".into()
        }])),
        "opaque"
    );
    // A value is substituted as it is: its own ${WORKSPACE} stays text.
    let literal = expand(parse("a{v}"), &text_values(&[("v", "${WORKSPACE}")]));
    assert_eq!(
        literal,
        Ok(Expanded(vec![Piece::Text("a${WORKSPACE}".into())])),
        "value as it is"
    );
    let missing = expand(parse("{nope}"), &BTreeMap::new());
    assert_eq!(
        missing,
        Err(ExpandError::MissingRequired {
            name: "nope".into()
        }),
        "missing"
    );
    // Sixteen copies of a 64 KiB value are one byte past the budget only with the prefix.
    let big = "x".repeat(64 * 1024);
    let sixteen = "{v}".repeat(16);
    let fits = expand(parse(&sixteen), &text_values(&[("v", &big)]));
    assert!(fits.is_ok(), "exactly 1 MiB fits");
    let over = expand(parse(&format!("a{sixteen}")), &text_values(&[("v", &big)]));
    assert_eq!(
        over,
        Err(ExpandError::TooLarge {
            len: MAX_EXPANDED_BYTES + 1,
            max: MAX_EXPANDED_BYTES
        }),
        "one byte past the budget"
    );
    // Opaque values are not counted.
    let opaque_many = expand(
        parse(&format!("{sixteen}{{t}}")),
        &values(&[("v", InputValue::Text(big)), ("t", InputValue::Opaque)]),
    );
    assert!(opaque_many.is_ok(), "opaque values are exempt");
}
