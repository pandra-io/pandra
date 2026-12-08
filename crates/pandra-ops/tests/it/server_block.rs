//! The block every human output shows an MCP server in: the order of its rows, the column its
//! values start at, and the columns of an `Inputs:` row's items.

use pandra_ops::{
    Columns, Destination, Row, RowLabel, SectionHeading, ServerBlock, ServerRows, section_text,
    server_lines,
};
use pandra_package::{Digest, Untrusted};
use pandra_protocol::{
    McpDestination, McpDestinationKind, McpIdentityDocument, McpIdentityKind, McpRuntime,
    RegistryClaim, RegistryNameState, ServerSummary,
};

fn remote(url: &str) -> Destination {
    Destination {
        place: McpDestination {
            kind: McpDestinationKind::Remote,
            url: Some(url.to_owned()),
            origin: None,
            command: None,
        },
        method: format!("remote:{url}"),
        supported: true,
    }
}

fn local(method: &str, command: Option<&[&str]>) -> Destination {
    Destination {
        place: McpDestination {
            kind: McpDestinationKind::Local,
            url: None,
            origin: None,
            command: command.map(|words| words.iter().map(|word| (*word).to_owned()).collect()),
        },
        method: method.to_owned(),
        supported: command.is_some(),
    }
}

fn rows(identity: &str, destination: Destination) -> ServerRows {
    ServerRows {
        lead: Vec::new(),
        identity: identity.to_owned(),
        registry: None,
        check: None,
        destination: Some(destination),
        extra: Vec::new(),
    }
}

/// The rows of a remote the package defines, with `lead` before and `extra` after.
fn defined(url: &str, lead: Vec<Row>, extra: Vec<Row>) -> ServerRows {
    ServerRows {
        lead,
        extra,
        ..rows("remote (defined by the package)", remote(url))
    }
}

fn row(label: RowLabel, items: &[&str]) -> Row {
    Row {
        label,
        items: items.iter().map(|item| (*item).to_owned()).collect(),
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn server_rows_follow_the_one_layout() {
    let notes = "npm package @acme/notes 1.0.0";
    let cases: [(&str, ServerRows, usize, &[&str]); 7] = [
        (
            "a checked remote whose method cannot run",
            ServerRows {
                registry: Some("MCP Registry, registry.example".to_owned()),
                check: Some(RegistryNameState::Verified),
                ..rows(
                    "acme/search 1.0.0",
                    Destination {
                        supported: false,
                        ..remote("https://search.example/mcp")
                    },
                )
            },
            0,
            &[
                "Server:    acme/search 1.0.0",
                "Registry:  MCP Registry, registry.example",
                "           the registry serves this entry (checked when fetched)",
                "URL:       https://search.example/mcp (unsupported method)",
            ],
        ),
        (
            "a local server with arguments",
            rows(
                notes,
                local(
                    "npm:@acme/notes",
                    Some(&["npx", "-y", "@acme/notes@1.0.0", "--team {team}"]),
                ),
            ),
            2,
            &[
                "  Server:   npm package @acme/notes 1.0.0",
                "  Command:  npx",
                "  Args:     -y @acme/notes@1.0.0 '--team {team}'",
            ],
        ),
        (
            "a local server without arguments",
            rows(
                "command notes-server",
                local("command", Some(&["notes-server"])),
            ),
            0,
            &["Server:   command notes-server", "Command:  notes-server"],
        ),
        (
            "a local method Pandra cannot run",
            rows(notes, local("npm:@acme/notes", None)),
            0,
            &[
                "Server:  npm package @acme/notes 1.0.0",
                "Method:  npm:@acme/notes (unsupported)",
            ],
        ),
        (
            "a row before the server",
            defined(
                "https://mcp.slack.com/mcp",
                vec![row(RowLabel::Withheld, &["token <- secret slack-token"])],
                Vec::new(),
            ),
            0,
            &[
                "Withheld:  token <- secret slack-token",
                "Server:    remote (defined by the package)",
                "URL:       https://mcp.slack.com/mcp",
            ],
        ),
        (
            "a row after the destination with two items",
            defined(
                "https://a.example/mcp",
                Vec::new(),
                vec![row(
                    RowLabel::Inputs,
                    &[
                        "tenant-id  <- \"T0123\"",
                        "token      <- secret slack-token",
                    ],
                )],
            ),
            0,
            &[
                "Server:  remote (defined by the package)",
                "URL:     https://a.example/mcp",
                "Inputs:  tenant-id  <- \"T0123\"",
                "         token      <- secret slack-token",
            ],
        ),
        (
            "a row with no items",
            defined(
                "https://a.example/mcp",
                Vec::new(),
                vec![row(RowLabel::Configuration, &[])],
            ),
            0,
            &[
                "Server:  remote (defined by the package)",
                "URL:     https://a.example/mcp",
            ],
        ),
    ];
    for (case, rows, indent, want) in cases {
        assert_eq!(server_lines(&rows, indent), want, "{case}");
    }
}

fn identity(kind: McpIdentityKind, name: &str, version: &str) -> McpIdentityDocument {
    McpIdentityDocument {
        kind,
        name: Some(name.to_owned()),
        registry: (kind == McpIdentityKind::Registry)
            .then(|| "https://registry.modelcontextprotocol.io".to_owned()),
        version: Some(version.to_owned()),
        runtime: None,
        digest: None,
    }
}

#[test]
fn a_registry_entry_has_a_row_of_its_own() {
    let notes = identity(McpIdentityKind::Registry, "io.github.acme/notes", "1.4.0");
    let summary = ServerSummary {
        name: "notes".to_owned(),
        identity: notes.clone(),
        registry: Some(RegistryClaim {
            name: "io.github.acme/notes".to_owned(),
            version: "1.4.0".to_owned(),
            url: "https://registry.modelcontextprotocol.io".to_owned(),
            state: Some(RegistryNameState::Verified),
        }),
        method: "remote:https://notes.example/mcp".to_owned(),
        destination: remote("https://notes.example/mcp").place,
        supported: true,
    };
    let npm = ServerSummary {
        identity: identity(McpIdentityKind::Npm, "@acme/notes", "1.0.0"),
        registry: None,
        method: "npm:@acme/notes".to_owned(),
        destination: local("npm:@acme/notes", Some(&["npx", "-y", "@acme/notes@1.0.0"])).place,
        ..summary.clone()
    };
    let cases: [(&str, ServerRows, &[&str]); 3] = [
        (
            "a registry summary",
            ServerRows::of_summary(&summary),
            &[
                "  Server:    io.github.acme/notes 1.4.0",
                "  Registry:  MCP Registry, registry.modelcontextprotocol.io",
                "             the registry serves this entry (checked when fetched)",
                "  URL:       https://notes.example/mcp",
            ],
        ),
        (
            "a package without a registry entry",
            ServerRows::of_summary(&npm),
            &[
                "  Server:   npm package @acme/notes 1.0.0",
                "  Command:  npx",
                "  Args:     -y @acme/notes@1.0.0",
            ],
        ),
        (
            "a registry server whose method cannot run",
            ServerRows {
                destination: None,
                ..ServerRows::of_identity(&notes)
            },
            &[
                "  Server:    io.github.acme/notes 1.4.0",
                "  Registry:  MCP Registry, registry.modelcontextprotocol.io",
            ],
        ),
    ];
    for (case, rows, want) in cases {
        assert_eq!(server_lines(&rows, 2), want, "{case}");
    }
}

/// A bundled server names its runtime and the start of its code's digest, and its command line
/// keeps its directory as `${SERVER_ROOT}`.
#[test]
fn a_bundled_server_shows_its_runtime_and_code() {
    let digest: Digest = "sha256:9f2c3a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f6071829304a5b6c7"
        .parse()
        .expect("a digest");
    let entry = "${SERVER_ROOT}/main.py";
    let cases: [(McpRuntime, &[&str], &[&str]); 3] = [
        (
            McpRuntime::Node,
            &["/usr/bin/node", entry, "--root", "${SERVER_ROOT}"],
            &[
                "Server:   bundled node server (sha256:9f2c3a1b2c3d)",
                "Command:  /usr/bin/node",
                "Args:     '${SERVER_ROOT}/main.py' --root '${SERVER_ROOT}'",
            ],
        ),
        (
            McpRuntime::Uv,
            &[
                "uv",
                "run",
                "--project",
                "${SERVER_ROOT}",
                "--locked",
                entry,
            ],
            &[
                "Server:   bundled uv server (sha256:9f2c3a1b2c3d)",
                "Command:  uv",
                "Args:     run --project '${SERVER_ROOT}' --locked '${SERVER_ROOT}/main.py'",
            ],
        ),
        (
            McpRuntime::Binary,
            &[entry],
            &[
                "Server:   bundled binary server (sha256:9f2c3a1b2c3d)",
                "Command:  '${SERVER_ROOT}/main.py'",
            ],
        ),
    ];
    for (runtime, command, want) in cases {
        let identity = McpIdentityDocument {
            kind: McpIdentityKind::Bundle,
            name: None,
            registry: None,
            version: None,
            runtime: Some(runtime),
            digest: Some(digest),
        };
        let rows = ServerRows {
            destination: Some(local("bundle", Some(command))),
            ..ServerRows::of_identity(&identity)
        };
        assert_eq!(server_lines(&rows, 0), want, "{runtime:?}");
    }
}

#[test]
fn a_sections_values_start_after_its_longest_label() {
    let block = |name: &str, extra: Vec<Row>| ServerBlock {
        name: name.to_owned(),
        note: None,
        rows: defined(&format!("https://{name}.example/mcp"), Vec::new(), extra),
    };
    let blocks = [
        block("a", Vec::new()),
        block("b", vec![row(RowLabel::Configuration, &["work"])]),
    ];

    assert_eq!(
        section_text(SectionHeading::McpServers, &blocks),
        "
MCP servers
  a
    Server:         remote (defined by the package)
    URL:            https://a.example/mcp
  b
    Server:         remote (defined by the package)
    URL:            https://b.example/mcp
    Configuration:  work
"
    );
    assert_eq!(section_text(SectionHeading::McpServers, &[]), "");
}

#[test]
fn columns_align_by_shown_width_and_skip_long_names() {
    let cases = [
        (
            "at the limit",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_AB",
            [
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_AB  required  a",
                "SHORT                                     optional  b",
            ],
        ),
        (
            "at the limit in characters, past it in bytes",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_A\u{e9}",
            [
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_A\u{e9}  required  a",
                "SHORT                                     optional  b",
            ],
        ),
        (
            "past the limit",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_ABC",
            [
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_ABC  required  a",
                "SHORT  optional  b",
            ],
        ),
        (
            "a control character, wider escaped than in bytes",
            "SHORT\u{7}",
            ["SHORT\\u{7}  required  a", "SHORT       optional  b"],
        ),
    ];
    for (case, long, want) in cases {
        let rows = [
            vec![
                Untrusted(long).to_string(),
                "required".to_owned(),
                "a".to_owned(),
            ],
            vec!["SHORT".to_owned(), "optional".to_owned(), "b".to_owned()],
        ];

        let columns = Columns::over(rows.iter().map(Vec::as_slice));

        let lines: Vec<String> = rows.iter().map(|cells| columns.line(cells)).collect();
        assert_eq!(lines, want, "{case}");
    }
}

#[test]
fn a_servers_brief_names_what_it_is_and_where_it_runs() {
    let slack = ServerRows {
        registry: Some("MCP Registry, registry.modelcontextprotocol.io".to_owned()),
        ..rows(
            "com.slack/slack-mcp 2.0.0",
            remote("https://mcp.slack.com/mcp"),
        )
    };
    let cases: [(&str, ServerRows, &[&str]); 6] = [
        (
            "a registry entry",
            slack,
            &["com.slack/slack-mcp 2.0.0", "https://mcp.slack.com/mcp"],
        ),
        (
            "a remote the package defines",
            defined("https://notes.example/mcp", Vec::new(), Vec::new()),
            &["remote", "https://notes.example/mcp"],
        ),
        (
            "a replacement's remote",
            rows(
                "remote (an MCP configuration replaces the package's server)",
                remote("https://slack.corp.example/mcp"),
            ),
            &["remote", "https://slack.corp.example/mcp"],
        ),
        (
            "a local program",
            rows(
                "io.github.example/time 1.0.0",
                local("pypi:mcp-server-time", Some(&["uvx", "mcp-server-time"])),
            ),
            &["io.github.example/time 1.0.0", "uvx"],
        ),
        (
            "an unsupported method",
            rows("oci package acme/notes 1.0.0", local("docker", None)),
            &["oci package acme/notes 1.0.0", "docker (unsupported)"],
        ),
        (
            "no destination",
            ServerRows {
                destination: None,
                ..rows("npm package @acme/notes 1.0.0", remote("https://x.example"))
            },
            &[],
        ),
    ];
    for (case, rows, want) in cases {
        assert_eq!(rows.brief(), want, "{case}");
    }
}
