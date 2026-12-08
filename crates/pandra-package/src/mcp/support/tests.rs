use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::*;
use crate::mcp::method::{MethodBody, MethodId};

const DIGEST: &str = "sha256:c7e2a0f8b1d34e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7";

/// What a row expects of [`support`].
#[derive(Debug)]
enum Want {
    Supported,
    Unsupported(Vec<Unsupported>),
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("test body is not an object: {other}"),
    }
}

/// `base` with the top-level fields of `changes` set, or removed where `changes` has `null`.
fn with(base: &Value, changes: Value) -> Map<String, Value> {
    let mut body = object(base.clone());
    for (key, value) in object(changes) {
        if value.is_null() {
            body.remove(&key);
        } else {
            body.insert(key, value);
        }
    }
    body
}

/// The identifier of the `npm` method of [`npm`].
const NPM_SERVER: &str = "@modelcontextprotocol/server-time";

fn npm(changes: Value) -> MethodBody {
    let base = json!({
        "registryType": "npm",
        "identifier": NPM_SERVER,
        "version": "1.0.0",
        "transport": {"type": "stdio"}
    });
    MethodBody::Package(with(&base, changes))
}

fn pypi(changes: Value) -> MethodBody {
    let base = json!({
        "registryType": "pypi",
        "identifier": "mcp-server-fetch",
        "version": "2025.4.7",
        "transport": {"type": "stdio"}
    });
    MethodBody::Package(with(&base, changes))
}

fn oci(changes: Value) -> MethodBody {
    let base = json!({
        "registryType": "oci",
        "identifier": "ghcr.io/github/github-mcp-server:1.4.0",
        "transport": {"type": "stdio"}
    });
    MethodBody::Package(with(&base, changes))
}

fn remote(changes: Value) -> MethodBody {
    let base = json!({"type": "streamable-http", "url": "https://api.githubcopilot.com/mcp/"});
    MethodBody::Remote(with(&base, changes))
}

fn unpinned(identifier: &str, version: Option<&str>) -> Want {
    Want::Unsupported(vec![Unsupported::UnpinnedVersion {
        identifier: identifier.into(),
        version: version.map(Into::into),
    }])
}

/// Checks the id each row derives, when the row gives one, and what [`support`] returns.
fn check(rows: Vec<(MethodBody, Option<&str>, Want)>) {
    for (body, want_id, want) in rows {
        if let Some(want_id) = want_id {
            assert_eq!(
                MethodId::for_body(&body).unwrap().as_str(),
                want_id,
                "{body:?}"
            );
        }
        let method = Method {
            id: "test:id".into(),
            body,
        };
        let got = support(&method);
        match &want {
            Want::Supported => assert!(got.is_supported(), "{method:?}: {got:?}"),
            Want::Unsupported(reasons) => {
                assert_eq!(got.unsupported(), reasons, "{method:?}");
            }
        }
    }
}

#[test]
fn package_ids_and_pinned_versions() {
    check(vec![
        (
            npm(json!({})),
            Some("npm:@modelcontextprotocol/server-time"),
            Want::Supported,
        ),
        (
            npm(json!({"version": "^1.0.0"})),
            None,
            unpinned(NPM_SERVER, Some("^1.0.0")),
        ),
        (
            npm(json!({"version": null})),
            None,
            unpinned(NPM_SERVER, None),
        ),
        (
            // Exact SemVer versions that npm reads as a local tarball, in any letter case.
            npm(json!({"version": "1.0.0-a.TAR.GZ"})),
            None,
            Want::Unsupported(vec![Unsupported::TarballVersion("1.0.0-a.TAR.GZ".into())]),
        ),
        (
            npm(json!({"version": "1.0.0-a.tgz"})),
            None,
            Want::Unsupported(vec![Unsupported::TarballVersion("1.0.0-a.tgz".into())]),
        ),
        (
            npm(json!({"version": "1.0.0-a.Tar"})),
            None,
            Want::Unsupported(vec![Unsupported::TarballVersion("1.0.0-a.Tar".into())]),
        ),
        (
            pypi(json!({})),
            Some("pypi:mcp-server-fetch"),
            Want::Supported,
        ),
        (
            pypi(json!({"version": ">=1"})),
            None,
            unpinned("mcp-server-fetch", Some(">=1")),
        ),
        (
            oci(json!({})),
            Some("oci:ghcr.io/github/github-mcp-server"),
            Want::Supported,
        ),
        (
            oci(json!({"identifier": format!("ghcr.io/x/y@{DIGEST}")})),
            Some("oci:ghcr.io/x/y"),
            Want::Supported,
        ),
        (
            oci(json!({"identifier": "localhost:5000/x/y", "version": "1.4.0"})),
            Some("oci:localhost:5000/x/y"),
            Want::Supported,
        ),
        (
            oci(json!({"identifier": "ghcr.io/x/y:latest"})),
            None,
            unpinned("ghcr.io/x/y:latest", None),
        ),
        (
            oci(json!({"identifier": "ghcr.io/x/y", "version": "1.0.0+build"})),
            None,
            unpinned("ghcr.io/x/y", Some("1.0.0+build")),
        ),
        (
            // 129 characters: one more than an OCI tag allows.
            oci(
                json!({"identifier": "ghcr.io/x/y", "version": format!("1.0.0-{}", "a".repeat(123))}),
            ),
            None,
            unpinned("ghcr.io/x/y", Some(&format!("1.0.0-{}", "a".repeat(123)))),
        ),
        (
            oci(json!({"identifier": "ghcr.io/x/y"})),
            Some("oci:ghcr.io/x/y"),
            unpinned("ghcr.io/x/y", None),
        ),
        (
            oci(json!({"version": "1.5.0"})),
            None,
            unpinned("ghcr.io/github/github-mcp-server:1.4.0", Some("1.5.0")),
        ),
        (
            oci(json!({"identifier": format!("ghcr.io/x/y@{DIGEST}"), "version": "1.4.0"})),
            None,
            unpinned(&format!("ghcr.io/x/y@{DIGEST}"), Some("1.4.0")),
        ),
        (
            oci(json!({"identifier": format!("ghcr.io/x/y:1.4.0@{DIGEST}")})),
            Some("oci:ghcr.io/x/y"),
            unpinned(&format!("ghcr.io/x/y:1.4.0@{DIGEST}"), None),
        ),
        (
            npm(json!({"registryType": "mcpb"})),
            Some("mcpb:@modelcontextprotocol/server-time"),
            Want::Unsupported(vec![Unsupported::RegistryType("mcpb".into())]),
        ),
    ]);
}

#[test]
fn runners_and_registries_other_than_the_defaults_are_unsupported() {
    use Unsupported::{RegistryBaseUrl, RuntimeHint};
    check(vec![
        (
            npm(json!({"runtimeHint": "bunx"})),
            None,
            Want::Unsupported(vec![RuntimeHint("bunx".into())]),
        ),
        (
            npm(json!({"runtimeHint": "npx", "registryBaseUrl": "https://registry.npmjs.org"})),
            None,
            Want::Supported,
        ),
        (
            pypi(json!({"runtimeHint": "uvx", "registryBaseUrl": "https://pypi.org"})),
            None,
            Want::Supported,
        ),
        (
            oci(json!({"runtimeHint": "docker", "registryBaseUrl": "https://docker.io"})),
            None,
            Want::Supported,
        ),
        (
            npm(json!({"registryBaseUrl": "https://npm.example.com"})),
            None,
            Want::Unsupported(vec![RegistryBaseUrl("https://npm.example.com".into())]),
        ),
        (
            // `format: uri` is an annotation, so a value that is not a URI is not malformed.
            npm(json!({"registryBaseUrl": "registry.npmjs.org"})),
            None,
            Want::Unsupported(vec![RegistryBaseUrl("registry.npmjs.org".into())]),
        ),
    ]);
}

#[test]
fn workspace_in_remote_destinations() {
    let place = |place: &str| Unsupported::WorkspaceInRemote {
        place: place.to_owned(),
    };
    check(vec![
        (
            remote(json!({"url": "https://h/${WORKSPACE}/mcp"})),
            None,
            Want::Unsupported(vec![place("url")]),
        ),
        (
            remote(json!({"headers": [{"name": "X-Dir", "value": "${WORKSPACE}"}]})),
            None,
            Want::Unsupported(vec![place("header X-Dir")]),
        ),
        (
            remote(json!({
                "url": "https://h/{dir}",
                "variables": {"dir": {"value": "${WORKSPACE}/x"}}
            })),
            None,
            Want::Unsupported(vec![place("variable dir")]),
        ),
        (
            remote(json!({"headers": [{
                "name": "X-Dir",
                "value": "{dir}",
                "variables": {"dir": {"default": "${WORKSPACE}"}}
            }]})),
            None,
            Want::Unsupported(vec![place("variable dir")]),
        ),
        (
            remote(json!({"headers": [{"name": "X-Dir", "default": "${WORKSPACE}"}]})),
            None,
            Want::Unsupported(vec![place("header X-Dir")]),
        ),
        (
            npm(json!({"packageArguments": [{"type": "positional", "value": "${WORKSPACE}"}]})),
            None,
            Want::Supported,
        ),
    ]);
    assert_eq!(
        place("url").to_string(),
        "${WORKSPACE} cannot be used in a remote URL or header"
    );
}

#[test]
fn unsupported_package_fields() {
    use Unsupported::*;
    check(vec![
        (
            npm(json!({"runtimeArguments": [{"type": "positional", "value": "--quiet"}]})),
            None,
            Want::Unsupported(vec![RuntimeArguments]),
        ),
        (
            npm(json!({"fileSha256": "a".repeat(64)})),
            None,
            Want::Unsupported(vec![FileSha256]),
        ),
        (
            npm(
                json!({"packageArguments": [{"type": "named", "name": "--dir", "isRepeated": true}]}),
            ),
            None,
            Want::Unsupported(vec![RepeatedArgument]),
        ),
        (
            npm(
                json!({"packageArguments": [{"type": "named", "name": "--dir", "isRepeated": false}]}),
            ),
            None,
            Want::Supported,
        ),
        (
            npm(json!({"transport": {"type": "stdio", "url": "http://localhost/mcp"}})),
            None,
            Want::Unsupported(vec![UnknownField("transport.url".into())]),
        ),
        (
            oci(json!({"environmentVariables": [{"name": "TOKEN", "isSecret": true}]})),
            None,
            Want::Unsupported(vec![SecretInOciEnvVar("TOKEN".into())]),
        ),
        (
            oci(json!({"environmentVariables": [{
                "name": "AUTH",
                "value": "Bearer {token}",
                "variables": {"token": {"isSecret": true}}
            }]})),
            None,
            Want::Unsupported(vec![SecretInOciEnvVar("AUTH".into())]),
        ),
        (
            // `shared` is secret because `B` is, so `A` holds a secret too.
            oci(json!({"environmentVariables": [
                {"name": "A", "value": "{shared}", "variables": {"shared": {}}},
                {"name": "B", "isSecret": true, "value": "{shared}", "variables": {"shared": {}}}
            ]})),
            None,
            Want::Unsupported(vec![
                SecretInOciEnvVar("A".into()),
                SecretInOciEnvVar("B".into()),
            ]),
        ),
        (
            oci(json!({"environmentVariables": [{"name": "A=leak", "value": "x"}]})),
            None,
            Want::Unsupported(vec![EnvVarName("A=leak".into())]),
        ),
        (
            npm(json!({"environmentVariables": [
                {"name": "X", "value": "a{v}", "variables": {"v": {}}},
                {"name": "X", "value": "b{v}", "variables": {"v": {}}}
            ]})),
            None,
            Want::Unsupported(vec![DuplicateEnvVar("X".into())]),
        ),
        (
            npm(json!({"foo": 1})),
            None,
            Want::Unsupported(vec![UnknownField("foo".into())]),
        ),
        (
            npm(
                json!({"environmentVariables": [{"name": "TZ", "variables": {"zone": {"foo": 1}}}]}),
            ),
            None,
            Want::Unsupported(vec![UnknownField(
                "environmentVariables[0].variables.zone.foo".into(),
            )]),
        ),
    ]);
}

#[test]
fn environment_variables_the_runner_reads_are_unsupported() {
    let env = |name: &str| json!({"environmentVariables": [{"name": name, "value": "x"}]});
    let runner = |name: &str| Want::Unsupported(vec![Unsupported::RunnerEnvVar(name.into())]);
    check(vec![
        // A prefix of the type, compared ignoring ASCII case.
        (
            npm(env("npm_config_registry")),
            None,
            runner("npm_config_registry"),
        ),
        (npm(env("NODE_OPTIONS")), None, runner("NODE_OPTIONS")),
        // The one name under `NODE_` that npx does not read.
        (npm(env("NODE_ENV")), None, Want::Supported),
        (
            pypi(env("UV_DEFAULT_INDEX")),
            None,
            runner("UV_DEFAULT_INDEX"),
        ),
        (oci(env("DOCKER_HOST")), None, runner("DOCKER_HOST")),
        // A Docker-compatible CLI's own name for its service.
        (oci(env("CONTAINER_HOST")), None, runner("CONTAINER_HOST")),
        // Names every runner reads, whoever supplies the value.
        (
            pypi(json!({"environmentVariables": [{"name": "PATH"}]})),
            None,
            runner("PATH"),
        ),
        // A beginning every runner reads, and a name of the type, compared ignoring case.
        (oci(env("LD_PRELOAD")), None, runner("LD_PRELOAD")),
        (pypi(env("virtual_env")), None, runner("virtual_env")),
        // A beginning and a name that a build tool started by `uvx` or `npx` reads: under
        // `npx`, node-gyp runs the `PYTHON` interpreter.
        (
            pypi(env("GIT_SSH_COMMAND")),
            None,
            runner("GIT_SSH_COMMAND"),
        ),
        (npm(env("PYTHON")), None, runner("PYTHON")),
        // `docker run` builds nothing, so the build tools' names stay usable.
        (oci(env("CC")), None, Want::Supported),
    ]);
}

#[test]
fn package_transports_other_than_stdio_are_unsupported() {
    check(vec![
        // The id carries a transport other than `stdio`, so that the registry's entries that
        // list one package under two transports keep two ids.
        (
            npm(
                json!({"transport": {"type": "streamable-http", "url": "http://localhost:8080/mcp"}}),
            ),
            Some("npm:@modelcontextprotocol/server-time#streamable-http"),
            Want::Unsupported(vec![Unsupported::PackageTransport(
                "streamable-http".into(),
            )]),
        ),
        (
            npm(json!({"transport": {"type": "sse", "url": "http://localhost:8080/sse"}})),
            Some("npm:@modelcontextprotocol/server-time#sse"),
            Want::Unsupported(vec![Unsupported::PackageTransport("sse".into())]),
        ),
        (
            // A transport type outside the schema's enumeration is unsupported, not malformed.
            npm(json!({"transport": {"type": "websocket", "url": "wss://h/ws"}})),
            Some("npm:@modelcontextprotocol/server-time#websocket"),
            Want::Unsupported(vec![Unsupported::PackageTransport("websocket".into())]),
        ),
        // A transport type that is missing or not a string leaves a bare `#`, which no method
        // with a type derives, and the reason names the field.
        (
            npm(json!({"transport": {}})),
            Some("npm:@modelcontextprotocol/server-time#"),
            Want::Unsupported(vec![Unsupported::Malformed("transport.type".into())]),
        ),
        (
            npm(json!({"transport": {"type": 7}})),
            Some("npm:@modelcontextprotocol/server-time#"),
            Want::Unsupported(vec![Unsupported::Malformed("transport.type".into())]),
        ),
        (
            npm(json!({"transport": null})),
            Some("npm:@modelcontextprotocol/server-time#"),
            Want::Unsupported(vec![Unsupported::Malformed("transport".into())]),
        ),
    ]);
}

#[test]
fn identifiers_must_be_names_of_their_registry_type() {
    let reason = |registry_type, identifier: &str| Unsupported::Identifier {
        registry_type,
        identifier: identifier.into(),
    };
    let bad = |registry_type, identifier: &str| {
        Want::Unsupported(vec![reason(registry_type, identifier)])
    };
    let bad_and_unpinned = |identifier: &str| {
        Want::Unsupported(vec![
            reason(RegistryType::Oci, identifier),
            Unsupported::UnpinnedVersion {
                identifier: identifier.into(),
                version: None,
            },
        ])
    };
    let long = "a".repeat(215);
    let rows = [
        // `npx -y --call=...@1.0.0` would run the shell command.
        (RegistryType::Npm, "--call=printf %s $TOKEN;#", None),
        // `npm:other` is an alias of another package.
        (RegistryType::Npm, "npm:other", None),
        // 215 characters: one more than an npm package name allows.
        (RegistryType::Npm, long.as_str(), None),
        // Only the whole identifier may not start with `-`.
        (RegistryType::Npm, "@-x/y", Some(Want::Supported)),
        (RegistryType::Pypi, "--from=other", None),
        // A PEP 508 direct reference, which `uvx` would download from the URL.
        (RegistryType::Pypi, "foo @ https://h/x.whl", None),
        // `docker run -i --rm --env=INJECTED=evil:1.0.0` would set a variable.
        (RegistryType::Oci, "--env=INJECTED=evil:1.0.0", None),
        // The first component is neither a domain nor a path component.
        (RegistryType::Oci, "--env=A=b/x:1.0.0", None),
        // A tag starting with `-`, and a digest too short, which pin nothing either.
        (RegistryType::Oci, "x:-1", Some(bad_and_unpinned("x:-1"))),
        (
            RegistryType::Oci,
            "x@sha256:abc",
            Some(bad_and_unpinned("x@sha256:abc")),
        ),
    ];
    check(
        rows.into_iter()
            .map(|(registry_type, identifier, want)| {
                let body = match registry_type {
                    RegistryType::Npm => npm(json!({ "identifier": identifier })),
                    RegistryType::Pypi => pypi(json!({ "identifier": identifier })),
                    _ => oci(json!({ "identifier": identifier })),
                };
                let want = want.unwrap_or_else(|| bad(registry_type, identifier));
                (body, None, want)
            })
            .collect(),
    );
}

#[test]
fn remote_ids_and_transports() {
    check(vec![
        (
            remote(json!({})),
            Some("remote:https://api.githubcopilot.com/mcp/"),
            Want::Supported,
        ),
        (
            remote(json!({"type": "sse"})),
            Some("remote:https://api.githubcopilot.com/mcp/#sse"),
            Want::Supported,
        ),
        (
            remote(json!({"type": "websocket"})),
            Some("remote:https://api.githubcopilot.com/mcp/#websocket"),
            Want::Unsupported(vec![Unsupported::RemoteTransport("websocket".into())]),
        ),
        (
            remote(json!({"type": 7})),
            Some("remote:https://api.githubcopilot.com/mcp/#"),
            Want::Unsupported(vec![Unsupported::Malformed("type".into())]),
        ),
        (
            remote(json!({"headers": [{"name": "X\r\nInjected: 1", "value": "x"}]})),
            None,
            Want::Unsupported(vec![Unsupported::HeaderName("X\r\nInjected: 1".into())]),
        ),
        (
            remote(json!({"headers": [
                {"name": "authorization", "value": "Bearer {t}", "variables": {"t": {}}},
                {"name": "Authorization", "value": "Token {t}", "variables": {"t": {}}}
            ]})),
            None,
            Want::Unsupported(vec![Unsupported::DuplicateHeader("Authorization".into())]),
        ),
    ]);
}

#[test]
fn client_owned_headers_are_unsupported() {
    let header = |header: Value| remote(json!({ "headers": [header] }));
    // Every header section 4.1 names, as it spells them: a fixed `Host` could send the
    // request, and its secrets, to another virtual host, `Transfer-Encoding` could smuggle a
    // second request, and `Mcp-Session-Id` could take over the client's session.
    let client = [
        "Host",
        "Connection",
        "Content-Length",
        "Keep-Alive",
        "Proxy-Connection",
        "TE",
        "Trailer",
        "Transfer-Encoding",
        "Upgrade",
        "Mcp-Session-Id",
        "MCP-Protocol-Version",
        "Last-Event-ID",
    ];
    let mut rows: Vec<_> = client
        .into_iter()
        .map(|name| {
            let reason = Unsupported::ClientHeader(name.into());
            let body = header(json!({"name": name, "value": "x"}));
            (body, None, Want::Unsupported(vec![reason]))
        })
        .collect();
    // Expansion refuses to build this value; the method itself can be selected.
    let value = header(json!({"name": "X-A", "value": "x\r\nX-Injected: 1"}));
    rows.push((value, None, Want::Supported));
    check(rows);
}

#[test]
fn thousands_of_distinct_problems_are_each_reported_once() {
    // Each placeholder refers to nothing, and the last one repeats the first. Looking for each
    // repeat among the earlier problems takes time quadratic in their number, about 30 seconds
    // for 50,000 in a debug build; a set takes a fraction of a second.
    const PLACEHOLDERS: usize = 50_000;
    /// Far above the set's time and far below the scans'.
    const LIMIT: Duration = Duration::from_secs(5);
    let names: Vec<String> = (0..PLACEHOLDERS).map(|i| format!("p{i}")).collect();
    let mut url = "https://h/".to_owned();
    for name in names.iter().chain([&names[0]]) {
        url.push('{');
        url.push_str(name);
        url.push('}');
    }
    let method = Method {
        id: "test:id".into(),
        body: remote(json!({ "url": url })),
    };
    let want: Vec<Unsupported> = names
        .into_iter()
        .map(|name| Unsupported::Input(InputProblem::UnknownPlaceholder { name }))
        .collect();
    let started = Instant::now();
    let got = support(&method).unsupported().to_vec();
    let elapsed = started.elapsed();
    assert_eq!(got, want);
    assert!(elapsed < LIMIT, "{PLACEHOLDERS} problems took {elapsed:?}");
}

#[test]
fn one_unknown_field_is_reported_per_object() {
    // Each unknown key of a variable with a long name would copy the name into its path, about
    // 128 MiB of text, three times over, from a body of about 120 KiB, taking seconds.
    const KEYS: usize = 8192;
    /// Far above the time of one report and far below that of a report per key.
    const LIMIT: Duration = Duration::from_secs(5);
    let name = "v".repeat(16 * 1024);
    let variable: Map<String, Value> = (0..KEYS).map(|i| (format!("k{i:05}"), json!(1))).collect();
    let method = Method {
        id: "test:id".into(),
        body: remote(json!({
            "url": format!("https://h/{{{name}}}"),
            "variables": {name.clone(): variable}
        })),
    };
    let started = Instant::now();
    let got = support(&method);
    let elapsed = started.elapsed();
    // The first unknown key in key order.
    assert_eq!(
        got.unsupported(),
        [Unsupported::UnknownField(format!(
            "variables.{name}.k00000"
        ))]
    );
    assert!(elapsed < LIMIT, "{KEYS} unknown keys took {elapsed:?}");
}

#[test]
fn a_body_that_breaks_the_schema_is_read_no_further() {
    let method = Method {
        id: "npm:x".into(),
        body: npm(json!({
            "packageArguments": 42,
            "environmentVariables": [{"name": "TOKEN", "isSecret": true}]
        })),
    };
    let support = support(&method);
    assert_eq!(
        support.unsupported(),
        [Unsupported::Malformed("packageArguments".into())]
    );
    assert!(support.inputs().is_empty(), "{support:?}");
    assert_eq!(
        support.unsupported()[0].to_string(),
        "field `packageArguments` is missing, has the wrong type, or has a value the schema does not allow"
    );
}

#[test]
fn typed_view_carries_every_input_field() {
    let method = Method {
        id: "npm:x".into(),
        body: MethodBody::Package(object(json!({
            "registryType": "npm",
            "identifier": "x",
            "version": "1.0.0",
            "transport": {"type": "stdio"},
            "packageArguments": [
                {"type": "positional", "valueHint": "dir", "isRequired": true, "format": "filepath"},
                {"type": "named", "name": "--port", "default": "8080", "choices": ["8080", "9090"]}
            ],
            "environmentVariables": [{
                "name": "AUTH",
                "description": "credentials",
                "placeholder": "Bearer ...",
                "value": "Bearer {token}",
                "variables": {"token": {"isSecret": true}}
            }]
        }))),
    };
    let token = InputFields {
        is_secret: true,
        ..InputFields::default()
    };
    let want = Execution::Package(PackageExecution {
        registry_type: RegistryType::Npm,
        identifier: "x".into(),
        version: Some("1.0.0".into()),
        package_arguments: vec![
            Argument::Positional {
                value_hint: Some("dir".into()),
                fields: InputFields {
                    is_required: true,
                    format: Some(InputFormat::Filepath),
                    ..InputFields::default()
                },
            },
            Argument::Named {
                name: "--port".into(),
                fields: InputFields {
                    default: Some("8080".into()),
                    choices: vec!["8080".into(), "9090".into()],
                    ..InputFields::default()
                },
            },
        ],
        environment_variables: vec![KeyValue {
            name: "AUTH".into(),
            fields: InputFields {
                description: Some("credentials".into()),
                value: Some("Bearer {token}".into()),
                variables: BTreeMap::from([("token".into(), token)]),
                ..InputFields::default()
            },
        }],
    });
    let support = support(&method);
    assert_eq!(
        support.execution(),
        Some(&want),
        "{:?}",
        support.unsupported()
    );
}

#[test]
fn only_a_supported_method_has_a_typed_view_to_expand() {
    for (body, supported) in [
        (npm(json!({})), true),
        // A type without a runner, whose command line would be empty.
        (npm(json!({"registryType": "mcpb"})), false),
    ] {
        let method = Method {
            id: "test:id".into(),
            body,
        };
        let support = support(&method);
        assert_eq!(support.execution().is_some(), supported, "{method:?}");
    }
}
