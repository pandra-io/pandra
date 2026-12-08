//! Compiling Pandra's server forms into the package specification's servers, and choosing the
//! default method.

use std::collections::BTreeMap;

use pandra_mcp::{
    CompileError, InputAdjustment, MethodChoice, NativeForm, NativeInput, NativeServer,
    PackageKind, RemoteKind, choose_method, compile_command, compile_native, compile_registry,
};
use pandra_package::{
    Digest, EnvVarName, ExpandError, InputProblem, InputValue, McpServer, Method, MethodBody,
    MethodId, Piece, TemplateError, Unsupported,
};
use pandra_test_support::github_server;
use serde_json::{Value, json};

fn server(form: NativeForm) -> NativeServer {
    NativeServer {
        name: "x".parse().expect("a server name"),
        required: false,
        form,
    }
}

fn package(kind: PackageKind, name: &str, version: &str, args: &[&str]) -> NativeForm {
    NativeForm::Package {
        kind,
        name: name.to_owned(),
        version: version.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: Vec::new(),
        inputs: BTreeMap::new(),
    }
}

fn remote(url: &str, transport: RemoteKind) -> NativeForm {
    NativeForm::Remote {
        url: url.to_owned(),
        transport,
        headers: Vec::new(),
        inputs: BTreeMap::new(),
    }
}

/// The body of the one method of a compiled server.
fn body(compiled: &McpServer) -> Value {
    let [method] = compiled.methods.as_slice() else {
        panic!("one method: {compiled:?}");
    };
    match &method.body {
        MethodBody::Package(map) | MethodBody::Remote(map) => Value::Object(map.clone()),
        MethodBody::Bundle(_) => panic!("a bundle: {compiled:?}"),
    }
}

fn registry(method: Option<&str>, adjustments: &[(&str, InputAdjustment)]) -> NativeServer {
    server(NativeForm::Registry {
        name: "io.github.github/github-mcp-server".to_owned(),
        version: Some("1.4.0".to_owned()),
        registry_url: "https://registry.modelcontextprotocol.io".to_owned(),
        method: method.map(str::to_owned),
        adjustments: adjustments
            .iter()
            .map(|(name, adjustment)| ((*name).to_owned(), adjustment.clone()))
            .collect(),
    })
}

fn compile_github(form: &NativeServer) -> Result<McpServer, CompileError> {
    compile_registry(
        form,
        &github_server("1.4.0"),
        "https://registry.modelcontextprotocol.io",
        "1.4.0",
        &Digest::sha256(b"entry"),
    )
}

/// The method of `body`, a remote when it has a `url` and no `registryType`.
fn method(body: Value) -> Method {
    let Value::Object(map) = body else {
        panic!("a method body is an object");
    };
    let body = if map.contains_key("registryType") {
        MethodBody::Package(map)
    } else {
        MethodBody::Remote(map)
    };
    Method {
        id: MethodId::for_body(&body).expect("an id"),
        body,
    }
}

fn copied(methods: Vec<Method>) -> McpServer {
    McpServer {
        bundle: None,
        default: methods[0].id.clone(),
        methods,
        registry: None,
        required: false,
    }
}

#[test]
fn compiles_the_spec_examples() {
    let time = server(NativeForm::Package {
        kind: PackageKind::Npm,
        name: "@modelcontextprotocol/server-time".to_owned(),
        version: "1.0.0".to_owned(),
        args: vec!["--local-timezone={timezone}".to_owned()],
        env: Vec::new(),
        inputs: BTreeMap::from([(
            "timezone".to_owned(),
            NativeInput {
                description: Some("IANA time zone name".to_owned()),
                default: Some("UTC".to_owned()),
                ..NativeInput::default()
            },
        )]),
    });
    let compiled = compile_native(&time).expect("the time server compiles");
    assert_eq!(
        compiled.default.as_str(),
        "npm:@modelcontextprotocol/server-time"
    );
    assert_eq!(
        body(&compiled),
        json!({"registryType":"npm","identifier":"@modelcontextprotocol/server-time","version":"1.0.0","transport":{"type":"stdio"},"packageArguments":[{"type":"positional","value":"--local-timezone={timezone}","variables":{"timezone":{"description":"IANA time zone name","default":"UTC"}}}]})
    );
    assert_eq!(compiled.registry, None);
    assert!(!compiled.required);
    compiled.validate().expect("a producer-written body");

    let search = server(NativeForm::Remote {
        url: "https://search.example.com/mcp".to_owned(),
        transport: RemoteKind::StreamableHttp,
        headers: vec![("Authorization".to_owned(), "Bearer {token}".to_owned())],
        inputs: BTreeMap::from([(
            "token".to_owned(),
            NativeInput {
                description: Some("Search API token".to_owned()),
                secret: true,
                required: true,
                ..NativeInput::default()
            },
        )]),
    });
    let compiled = compile_native(&search).expect("the search server compiles");
    assert_eq!(
        compiled.default.as_str(),
        "remote:https://search.example.com/mcp"
    );
    assert_eq!(
        body(&compiled),
        json!({"type":"streamable-http","url":"https://search.example.com/mcp","headers":[{"name":"Authorization","value":"Bearer {token}","variables":{"token":{"description":"Search API token","isSecret":true,"isRequired":true}}}]})
    );
    compiled.validate().expect("a producer-written body");

    let sse = compile_native(&server(remote(
        "https://search.example.com/mcp",
        RemoteKind::Sse,
    )))
    .expect("an sse remote");
    assert_eq!(
        sse.default.as_str(),
        "remote:https://search.example.com/mcp#sse"
    );
    assert_eq!(
        body(&sse),
        json!({"type": "sse", "url": "https://search.example.com/mcp"})
    );

    let verbose = compile_native(&server(package(
        PackageKind::Npm,
        "a",
        "1.0.0",
        &["--verbose"],
    )))
    .expect("an argument without inputs");
    assert_eq!(
        body(&verbose),
        json!({"registryType":"npm","identifier":"a","version":"1.0.0","transport":{"type":"stdio"},"packageArguments":[{"type":"positional","value":"--verbose"}]})
    );

    let digest = format!("sha256:{}", "a".repeat(64));
    let oci = compile_native(&server(package(
        PackageKind::Oci,
        "ghcr.io/x/y",
        &digest,
        &[],
    )))
    .expect("an image by digest");
    assert_eq!(oci.default.as_str(), "oci:ghcr.io/x/y");
    assert_eq!(
        body(&oci),
        json!({"registryType":"oci","identifier":format!("ghcr.io/x/y@{digest}"),"transport":{"type":"stdio"}})
    );
    oci.validate().expect("a producer-written body");
}

#[test]
fn compile_errors_rows() {
    let unused = server(NativeForm::Remote {
        url: "https://h/mcp".to_owned(),
        transport: RemoteKind::StreamableHttp,
        headers: Vec::new(),
        inputs: BTreeMap::from([("token".to_owned(), NativeInput::default())]),
    });
    assert_eq!(
        compile_native(&unused),
        Err(CompileError::UnusedInput {
            input: "token".to_owned()
        })
    );
    let runner = server(NativeForm::Package {
        kind: PackageKind::Npm,
        name: "a".to_owned(),
        version: "1.0.0".to_owned(),
        args: Vec::new(),
        env: vec![(
            "NODE_OPTIONS".parse::<EnvVarName>().expect("a name"),
            "--require ./x.js".to_owned(),
        )],
        inputs: BTreeMap::new(),
    });
    assert_eq!(
        compile_native(&runner),
        Err(CompileError::Unsupported(vec![Unsupported::RunnerEnvVar(
            "NODE_OPTIONS".to_owned()
        )]))
    );
}

#[test]
fn registry_compilation_and_method_choice() {
    let compiled = compile_github(&registry(None, &[])).expect("the GitHub entry compiles");
    assert_eq!(compiled.methods.len(), 2);
    assert_eq!(
        compiled.default.as_str(),
        "remote:https://api.githubcopilot.com/mcp/"
    );
    let reference = compiled
        .registry
        .as_ref()
        .expect("an MCP Registry reference");
    assert_eq!(reference.name, "io.github.github/github-mcp-server");
    assert_eq!(reference.version, "1.4.0");

    let described = compile_github(&registry(
        None,
        &[(
            "Authorization",
            InputAdjustment {
                description: Some("my token".to_owned()),
                default: None,
            },
        )],
    ))
    .expect("an adjusted description");
    let MethodBody::Remote(remote) = &described.methods[1].body else {
        panic!("the second method is the remote");
    };
    assert_eq!(remote["headers"][0]["description"], json!("my token"));

    let secret_default = compile_github(&registry(
        None,
        &[(
            "Authorization",
            InputAdjustment {
                description: None,
                default: Some("x".to_owned()),
            },
        )],
    ));
    assert_eq!(
        secret_default,
        Err(CompileError::SecretDefault {
            input: "Authorization".to_owned()
        })
    );
    let unknown = compile_github(&registry(None, &[("nope", InputAdjustment::default())]));
    assert_eq!(
        unknown,
        Err(CompileError::UnknownAdjustment {
            input: "nope".to_owned()
        })
    );
}

#[test]
fn choose_method_rows() {
    let two_remotes = copied(vec![
        method(json!({"type": "streamable-http", "url": "https://a/mcp"})),
        method(json!({"type": "streamable-http", "url": "https://b/mcp"})),
    ]);
    let id = |text: &str| MethodId::from(text);
    assert_eq!(
        choose_method(&two_remotes, Some("remote")),
        Err(MethodChoice::Ambiguous {
            short: "remote".to_owned(),
            matching: vec![id("remote:https://a/mcp"), id("remote:https://b/mcp")],
        })
    );
    assert_eq!(
        choose_method(&two_remotes, Some("remote:https://a/mcp")),
        Ok(id("remote:https://a/mcp"))
    );
    assert_eq!(
        choose_method(&two_remotes, None),
        Err(MethodChoice::Required {
            supported: vec![id("remote:https://a/mcp"), id("remote:https://b/mcp")],
        })
    );
    let mixed = copied(vec![
        method(
            json!({"registryType": "npm", "identifier": "@acme/x", "version": "1.0.0", "transport": {"type": "stdio"}}),
        ),
        method(json!({"type": "streamable-http", "url": "https://a/mcp"})),
    ]);
    assert_eq!(choose_method(&mixed, Some("npm")), Ok(id("npm:@acme/x")));
    assert!(
        matches!(
            choose_method(&mixed, Some("pypi")),
            Err(MethodChoice::Unknown { .. })
        ),
        "pypi with none"
    );
    let one_supported = copied(vec![
        method(json!({"type": "websocket", "url": "https://c/mcp"})),
        method(json!({"type": "streamable-http", "url": "https://a/mcp"})),
    ]);
    assert_eq!(
        choose_method(&one_supported, None),
        Ok(id("remote:https://a/mcp"))
    );
    assert!(
        matches!(
            choose_method(&one_supported, Some("remote:https://c/mcp#websocket")),
            Err(MethodChoice::Unsupported { .. })
        ),
        "an unsupported method named"
    );
    let none = copied(vec![method(
        json!({"type": "websocket", "url": "https://c/mcp"}),
    )]);
    assert!(
        matches!(choose_method(&none, None), Err(MethodChoice::NoneSupported { reasons }) if reasons.len() == 1),
        "all unsupported"
    );
}

#[test]
fn default_adjustments_reach_every_occurrence() {
    let regional = json!({"remotes": [
        {"type": "streamable-http", "url": "https://a/mcp", "headers": [{"name": "X-Region"}]},
        {"type": "sse", "url": "https://a/sse", "headers": [{"name": "X-Region"}]}
    ]});
    let mut form = registry(Some("remote:https://a/mcp"), &[]);
    if let NativeForm::Registry { adjustments, .. } = &mut form.form {
        adjustments.insert(
            "X-Region".to_owned(),
            InputAdjustment {
                description: None,
                default: Some("eu".to_owned()),
            },
        );
    }
    let adjusted = compile_registry(
        &form,
        &regional,
        "https://registry.modelcontextprotocol.io",
        "1.4.0",
        &Digest::sha256(b"entry"),
    )
    .expect("a default adjustment");
    for method in &adjusted.methods {
        let MethodBody::Remote(remote) = &method.body else {
            panic!("remotes only");
        };
        assert_eq!(
            remote["headers"][0]["default"],
            json!("eu"),
            "{}",
            method.id
        );
    }
}

#[test]
fn a_command_s_fixed_arguments_keep_literal_braces_apart_from_placeholders() {
    // A literal brace stays doubled, as a template writes it, so it never records like the
    // placeholder a value the user supplies stays; the workspace stays symbolic.
    let command = compile_command(
        "/b",
        &[
            "--tenant={{tenant}}".to_owned(),
            "--url={url}/sse".to_owned(),
            "${WORKSPACE}/data".to_owned(),
        ],
        &[("TOKEN".to_owned(), "{token}".to_owned())],
    )
    .expect("compiles");
    assert_eq!(
        command.fixed_arguments(),
        Ok(vec![
            "--tenant={{tenant}}".to_owned(),
            "--url={url}/sse".to_owned(),
            "${WORKSPACE}/data".to_owned(),
        ])
    );
}

#[test]
fn command_replacements_compile_and_expand() {
    let token = |value: InputValue| BTreeMap::from([("token".to_owned(), value)]);
    let env = vec![(
        "GITHUB_PERSONAL_ACCESS_TOKEN".to_owned(),
        "{token}".to_owned(),
    )];
    let command = compile_command(
        "/home/me/src/github-mcp/bin/server",
        &["stdio".to_owned()],
        &env,
    )
    .expect("the github-dev example compiles");
    let expanded = command
        .expand(&token(InputValue::Opaque), "/w")
        .expect("expands");
    assert_eq!(expanded.program, "/home/me/src/github-mcp/bin/server");
    assert_eq!(expanded.args, ["stdio"]);
    let env: Vec<(&str, &[Piece])> = expanded
        .env
        .iter()
        .map(|(name, value)| (name.as_str(), value.pieces()))
        .collect();
    assert_eq!(
        env,
        [(
            "GITHUB_PERSONAL_ACCESS_TOKEN",
            &[Piece::Opaque {
                input: "token".into()
            }][..]
        )]
    );

    let secret_argument = compile_command("/b", &["{token}".to_owned()], &[])
        .expect("compiles")
        .expand(&token(InputValue::Opaque), "/w");
    assert_eq!(
        secret_argument,
        Err(ExpandError::OpaqueOutsideEnvOrHeader {
            name: "token".into()
        })
    );

    assert_eq!(
        compile_command("  ", &[], &[]),
        Err(CompileError::Unsupported(vec![Unsupported::Malformed(
            "command".into()
        )]))
    );
    assert_eq!(
        compile_command("", &[], &[]),
        Err(CompileError::Unsupported(vec![Unsupported::Malformed(
            "command".into()
        )]))
    );
    assert_eq!(
        compile_command("/b", &["{".to_owned()], &[]),
        Err(CompileError::Unsupported(vec![Unsupported::Input(
            InputProblem::MalformedTemplate {
                text: "{".into(),
                error: TemplateError::Unclosed { offset: 0 },
            }
        )]))
    );

    assert_eq!(
        compile_command("/b", &[], &[("A-B".to_owned(), "x".to_owned())]),
        Err(CompileError::Unsupported(vec![Unsupported::Malformed(
            "env.A-B".into()
        )]))
    );

    // Arguments and variables share one budget: two values of 600 KiB each pass alone.
    let big = "x".repeat(600 * 1024);
    let values = BTreeMap::from([("v".to_owned(), InputValue::Text(big))]);
    let one = compile_command("/b", &["{v}".to_owned()], &[]).expect("compiles");
    assert!(one.expand(&values, "/w").is_ok(), "one value fits");
    let shared = compile_command(
        "/b",
        &["{v}".to_owned()],
        &[("V".to_owned(), "{v}".to_owned())],
    )
    .expect("compiles");
    assert!(
        matches!(
            shared.expand(&values, "/w"),
            Err(ExpandError::TooLarge { .. })
        ),
        "arguments and variables share the budget"
    );
}
