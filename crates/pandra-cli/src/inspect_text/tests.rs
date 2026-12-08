use std::collections::BTreeMap;

use pandra_package::Manifest;
use pandra_protocol::{
    ApprovalDetail, ApprovalState, BasePart, BasePartKind, BaseReportDocument, HookSummary,
    InheritedServer, InspectDocument, InspectedIdentity, InspectedInput, InspectedMcpServer,
    MarkedHook, McpDestination, McpDestinationKind, McpIdentityDocument, McpIdentityKind, PartFate,
    RegistryClaim, RegistryNameState, ServerSummary, SkillSummary,
};
use serde::Deserialize as _;
use serde_json::json;

use super::{BaseHeading, base_text, inspect_text, skill_lines};
use pandra_ops::{Coloring, SkillNamespaces};

const LINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FORMAT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The `Skills` lines of a package whose plugin `tools` has the skills `lint` and `format`,
/// recorded in the provenance as `dependencies` are.
fn lines(row: &str, dependencies: &serde_json::Value) -> Vec<(String, Option<String>)> {
    let manifest = Manifest::deserialize(json!({
        "$schema": pandra_package::SCHEMA_0_1_0,
        "name": "demo",
        "skills": ["lint", "format"],
        "namespaces": {"tools": ["lint", "format"]},
        "provenance": {"dependencies": dependencies},
    }))
    .unwrap_or_else(|err| panic!("{row}: a manifest: {err}"));
    let skills: Vec<SkillSummary> = ["lint", "format"]
        .into_iter()
        .map(|name| SkillSummary {
            name: name.to_owned(),
            namespace: Some("tools".to_owned()),
            allowed_tools: None,
        })
        .collect();
    let dependencies = &manifest
        .provenance
        .as_ref()
        .unwrap_or_else(|| panic!("{row}: a provenance"))
        .dependencies;
    skill_lines(
        &skills,
        dependencies,
        &SkillNamespaces::from_manifest(&manifest),
    )
    .into_iter()
    .map(|(line, source)| (line.trim_end().to_owned(), source))
    .collect()
}

/// The approval summary's view of a remote the package defines at `https://NAME.example/mcp`.
fn remote_summary(name: &str) -> ServerSummary {
    let url = format!("https://{name}.example/mcp");
    ServerSummary {
        name: name.to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Remote,
            name: None,
            registry: None,
            version: None,
            runtime: None,
            digest: None,
        },
        registry: None,
        method: format!("remote:{url}"),
        destination: McpDestination {
            kind: McpDestinationKind::Remote,
            url: Some(url),
            origin: Some(format!("https://{name}.example")),
            command: None,
        },
        supported: true,
    }
}

/// An inspect document of a package with the MCP servers `a` to `d`, whose first identity
/// recorded `checked` when it was fetched.
fn with_servers(checked: Option<BTreeMap<String, RegistryNameState>>) -> InspectDocument {
    let not_applicable = ApprovalDetail {
        state: ApprovalState::NotApplicable,
        approved_digest: None,
        approved_at: None,
        changes: Vec::new(),
    };
    let identity = |agent: &str, registry_names| InspectedIdentity {
        agent: agent.to_owned(),
        origin: None,
        path: None,
        stored_at: None,
        registry_names,
        approval: not_applicable.clone(),
    };
    let server = |name: &str| InspectedMcpServer {
        name: name.to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Registry,
            name: Some(format!("io.example/{name}")),
            registry: Some("https://registry.example".to_owned()),
            version: Some("1.0.0".to_owned()),
            runtime: None,
            digest: None,
        },
        required: false,
        methods: vec![pandra_protocol::InspectedMethod {
            id: format!("remote:https://{name}.example/mcp"),
            default: true,
            supported: true,
            reasons: Vec::new(),
        }],
        inputs: Vec::new(),
        shown: Some(remote_summary(name)),
    };
    InspectDocument {
        schema_version: "1.0".to_owned(),
        agent: pandra_protocol::InspectedAgent {
            reference: "ghcr.io/acme/demo".to_owned(),
            package_digest: pandra_package::Digest::sha256(b"demo"),
            // The second identity's map is read only when the first has none.
            identities: vec![
                identity("ghcr.io/acme/demo", checked),
                identity(
                    "ghcr.io/acme/other",
                    Some(BTreeMap::from([(
                        "d".to_owned(),
                        RegistryNameState::Verified,
                    )])),
                ),
            ],
            approval: not_applicable.clone(),
            manifest: json!({"$schema": pandra_package::SCHEMA_0_1_0, "name": "demo"}),
        },
        skills: Vec::new(),
        removed: Vec::new(),
        hooks: Vec::new(),
        hooks_off: false,
        mcp_servers: ["a", "b", "c", "d"].into_iter().map(server).collect(),
        environment: Vec::new(),
        base: None,
        warnings: Vec::new(),
        named_reference: None,
        instructions: None,
        prompt: None,
    }
}

#[test]
fn approval_field_shows_each_state() {
    let approved_at = Some(
        serde_json::from_value(json!("2026-11-02T10:00:00Z")).expect("a valid approval timestamp"),
    );
    let change: pandra_protocol::ApprovalChange = serde_json::from_value(json!({
        "kind": "server_added",
        "server": "slack",
        "skill": null,
        "entry": null,
        "detail": "added MCP server slack",
        "arguments": null,
        "hook": null,
        "directory": null,
    }))
    .expect("a valid approval change");
    let rows = [
        (
            "covered",
            ApprovalDetail {
                state: ApprovalState::Covered,
                approved_digest: None,
                approved_at,
                changes: Vec::new(),
            },
            "Approval      covered by the approval of its source (approved 2026-11-02)",
        ),
        (
            "needs approval with change",
            ApprovalDetail {
                state: ApprovalState::NeedsApproval,
                approved_digest: None,
                approved_at: None,
                changes: vec![change],
            },
            "Approval      needs approval: server slack was added (added MCP server slack) (see below)",
        ),
        (
            "needs approval without change",
            ApprovalDetail {
                state: ApprovalState::NeedsApproval,
                approved_digest: None,
                approved_at: None,
                changes: Vec::new(),
            },
            "Approval      needs approval",
        ),
        (
            "not approved",
            ApprovalDetail {
                state: ApprovalState::NotApproved,
                approved_digest: None,
                approved_at: None,
                changes: Vec::new(),
            },
            "Approval      not approved",
        ),
    ];
    for (row, approval, expected) in rows {
        let mut document = with_servers(None);
        document.mcp_servers.clear();
        document.agent.approval = approval;
        let rendered = inspect_text(&document, Coloring::Off);
        let line = rendered
            .lines()
            .find(|line| line.starts_with("Approval"))
            .unwrap_or_else(|| panic!("{row}: missing Approval line in:\n{rendered}"));
        assert_eq!(line, expected, "{row}");
    }
}

#[test]
fn a_checked_registry_entry_is_said_under_its_server() {
    let checked = BTreeMap::from([
        ("a".to_owned(), RegistryNameState::Differs),
        ("b".to_owned(), RegistryNameState::Verified),
        (
            "c".to_owned(),
            RegistryNameState::NotVerified {
                reason: pandra_protocol::NotVerifiedReason::Unreachable,
            },
        ),
    ]);
    let digest = pandra_package::Digest::sha256(b"demo");

    assert_eq!(
        inspect_text(&with_servers(Some(checked)), Coloring::Off),
        format!(
            "Name          demo
Digest        {digest}
Identities    ghcr.io/acme/demo, ghcr.io/acme/other

MCP servers
  a
    Server:    io.example/a 1.0.0
    Registry:  MCP Registry, registry.example
               the registry did not serve this entry for its name and version (checked when fetched)
    URL:       https://a.example/mcp
    Methods:   remote:https://a.example/mcp (default)  supported
  b
    Server:    io.example/b 1.0.0
    Registry:  MCP Registry, registry.example
               the registry serves this entry (checked when fetched)
    URL:       https://b.example/mcp
    Methods:   remote:https://b.example/mcp (default)  supported
  c
    Server:    io.example/c 1.0.0
    Registry:  MCP Registry, registry.example
               not checked: the registry could not be asked when fetched
    URL:       https://c.example/mcp
    Methods:   remote:https://c.example/mcp (default)  supported
  d
    Server:    io.example/d 1.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://d.example/mcp
    Methods:   remote:https://d.example/mcp (default)  supported
"
        )
    );
    assert_eq!(
        inspect_text(&with_servers(None), Coloring::Off),
        format!(
            "Name          demo
Digest        {digest}
Identities    ghcr.io/acme/demo, ghcr.io/acme/other

MCP servers
  a
    Server:    io.example/a 1.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://a.example/mcp
    Methods:   remote:https://a.example/mcp (default)  supported
  b
    Server:    io.example/b 1.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://b.example/mcp
    Methods:   remote:https://b.example/mcp (default)  supported
  c
    Server:    io.example/c 1.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://c.example/mcp
    Methods:   remote:https://c.example/mcp (default)  supported
  d
    Server:    io.example/d 1.0.0
    Registry:  MCP Registry, registry.example
               the registry serves this entry (checked when fetched)
    URL:       https://d.example/mcp
    Methods:   remote:https://d.example/mcp (default)  supported
"
        ),
        "the first identity that has a map gives it"
    );
}

#[test]
fn each_hook_is_a_row_under_the_first() {
    let hook = |event: &str, matcher: Option<&str>, runs: &str, plugin: Option<&str>| {
        pandra_protocol::HookSummary {
            event: event.to_owned(),
            matcher: matcher.map(str::to_owned),
            runs: runs.to_owned(),
            plugin: plugin.map(str::to_owned),
        }
    };
    let mut document = with_servers(None);
    document.mcp_servers.clear();
    document.hooks = vec![
        hook(
            "PreToolUse",
            Some("Bash"),
            "hooks/agents/demo/deny.sh",
            None,
        ),
        hook("Stop", None, "echo \"\u{1b}[31m\"", Some("ponytail")),
    ];
    let digest = pandra_package::Digest::sha256(b"demo");

    assert_eq!(
        inspect_text(&document, Coloring::Off),
        format!(
            r#"Name          demo
Digest        {digest}
Identities    ghcr.io/acme/demo, ghcr.io/acme/other
Hooks         PreToolUse Bash runs hooks/agents/demo/deny.sh
              Stop runs echo "\u{{1b}}[31m" (plugin ponytail)
"#
        )
    );
}

#[test]
fn inputs_and_environment_variables_are_columns_aligned_per_section() {
    let input = |name: &str, required, secret, description: Option<&str>| InspectedInput {
        name: name.to_owned(),
        required,
        secret,
        description: description.map(str::to_owned),
    };
    let mut document = with_servers(None);
    document.mcp_servers.truncate(2);
    document.mcp_servers[0].inputs = vec![input("token", true, true, Some("Slack bot token"))];
    // The widest name is in the second server and is widest only as shown: 13 characters
    // escaped, 9 characters raw, and 10 bytes. It is optional and secret, and has no description.
    document.mcp_servers[1].inputs = vec![
        input("tenant-id", true, false, Some("Slack workspace ID")),
        input("timezon\u{e9}\u{7}", false, true, None),
    ];
    // No variable is secret, so this section's flag column is narrower than the servers'; an
    // empty description shows as none.
    document.environment = vec![
        input(
            "GITHUB_REPOSITORY",
            true,
            false,
            Some("Repository to review, as owner/name"),
        ),
        input("SENTRY_TOKEN", false, false, Some("")),
    ];
    let digest = pandra_package::Digest::sha256(b"demo");

    assert_eq!(
        inspect_text(&document, Coloring::Off),
        format!(
            "Name          demo
Digest        {digest}
Identities    ghcr.io/acme/demo, ghcr.io/acme/other

MCP servers
  a
    Server:    io.example/a 1.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://a.example/mcp
    Methods:   remote:https://a.example/mcp (default)  supported
    Inputs:    token          required, secret  Slack bot token
  b
    Server:    io.example/b 1.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://b.example/mcp
    Methods:   remote:https://b.example/mcp (default)  supported
    Inputs:    tenant-id      required          Slack workspace ID
               timezon\u{e9}\\u{{7}}  optional, secret

Environment variables
  GITHUB_REPOSITORY  required  Repository to review, as owner/name
  SENTRY_TOKEN       optional
"
        )
    );
}

#[test]
fn a_server_block_shows_required_methods_and_destination() {
    let host = "a".repeat(250);
    let method = |id: &str, default, reasons: &[&str]| pandra_protocol::InspectedMethod {
        id: id.to_owned(),
        default,
        supported: reasons.is_empty(),
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
    };
    let server = |name: &str, methods, shown| InspectedMcpServer {
        name: name.to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Npm,
            name: Some(format!("@acme/{name}")),
            registry: None,
            version: Some("1.0.0".to_owned()),
            runtime: None,
            digest: None,
        },
        required: false,
        methods,
        inputs: Vec::new(),
        shown,
    };
    let notes = ServerSummary {
        method: "npm:@acme/notes".to_owned(),
        destination: McpDestination {
            kind: McpDestinationKind::Local,
            url: None,
            origin: None,
            command: Some(vec![
                "npx".to_owned(),
                "-y".to_owned(),
                "@acme/notes@1.0.0".to_owned(),
            ]),
        },
        ..remote_summary("local")
    };
    let mut document = with_servers(None);
    document.mcp_servers = vec![
        InspectedMcpServer {
            required: true,
            identity: McpIdentityDocument {
                kind: McpIdentityKind::Registry,
                name: Some("io.example/needed".to_owned()),
                registry: Some("https://registry.example".to_owned()),
                version: Some("2.0.0".to_owned()),
                runtime: None,
                digest: None,
            },
            ..server(
                "needed",
                vec![method("remote:https://needed.example/mcp", true, &[])],
                Some(remote_summary("needed")),
            )
        },
        server(
            "local",
            vec![
                method("npm:@acme/notes", true, &[]),
                method(
                    // A control character is escaped, and the long host is never cut.
                    &format!("remote:https://{host}.example/m\u{1b}[2Jcp#sse"),
                    false,
                    &["an SSE transport", "a second reason"],
                ),
            ],
            Some(notes),
        ),
        server(
            "unshown",
            vec![method("npm:@acme/other", true, &["not on this machine"])],
            None,
        ),
    ];
    let digest = pandra_package::Digest::sha256(b"demo");

    assert_eq!(
            inspect_text(&document, Coloring::Off),
            format!(
                "Name          demo
Digest        {digest}
Identities    ghcr.io/acme/demo, ghcr.io/acme/other

MCP servers
  needed
    Server:    io.example/needed 2.0.0
    Registry:  MCP Registry, registry.example
    URL:       https://needed.example/mcp
    Required:  yes
    Methods:   remote:https://needed.example/mcp (default)  supported
  local
    Server:    npm package @acme/local 1.0.0
    Command:   npx
    Args:      -y @acme/notes@1.0.0
    Methods:   npm:@acme/notes (default)  supported
               remote:https://{host}.example/m\\u{{1b}}[2Jcp#sse  not supported: an SSE transport; a second reason
  unshown
    Server:    npm package @acme/unshown 1.0.0
    Methods:   npm:@acme/other (default)  not supported: not on this machine
"
            )
        );
}

#[test]
fn plugin_skill_sources_show_once_when_shared_and_per_skill_otherwise() {
    let commit = "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
    let git_skill = |name: &str, digest: &str| {
        json!({"component": "skill", "name": name, "uri": "git+https://example.com/tools",
                "revision": commit, "path": "plugins/tools", "digest": format!("sha256:{digest}")})
    };
    let http_skill = |name: &str, digest: &str| {
        json!({"component": "skill", "name": name, "uri": "https://example.com/tools.tar",
                "digest": format!("sha256:{digest}")})
    };
    let shared = format!("git+https://example.com/tools at {commit}, path plugins/tools");
    let http_source = |digest: &str| format!("https://example.com/tools.tar (sha256:{digest})");
    for (row, dependencies, expected) in [
        (
            "shared Git plugin source",
            json!([git_skill("format", FORMAT), git_skill("lint", LINT)]),
            [
                ("  tools:".to_owned(), Some(shared)),
                ("    tools:lint".to_owned(), None),
                ("    tools:format".to_owned(), None),
            ],
        ),
        (
            "distinct HTTP plugin skill digests",
            json!([http_skill("format", FORMAT), http_skill("lint", LINT)]),
            [
                ("  tools:".to_owned(), None),
                ("    tools:lint".to_owned(), Some(http_source(LINT))),
                ("    tools:format".to_owned(), Some(http_source(FORMAT))),
            ],
        ),
    ] {
        assert_eq!(lines(row, &dependencies), expected, "{row}");
    }
}

/// A minimal `BaseReportDocument` for `../base` (`reviewer`), ready to override fields.
fn base_report() -> BaseReportDocument {
    BaseReportDocument {
        source: "../base".to_owned(),
        name: "reviewer".to_owned(),
        digest: pandra_package::Digest::from_bytes([0; 32]),
        revision: None,
        previous_digest: None,
        parts: Vec::new(),
        own_instructions: 0,
        servers: Vec::new(),
        hooks: Vec::new(),
        hook_files_changed: Vec::new(),
    }
}

#[test]
fn base_text_names_skills_under_their_namespace() {
    let part = |name: &str, fate, cause: Option<&str>, line: Option<u32>| BasePart {
        kind: BasePartKind::Skill,
        name: Some(name.to_owned()),
        namespace: Some("superpowers".to_owned()),
        hook: None,
        fate,
        cause: cause.map(str::to_owned),
        line,
    };
    let base = BaseReportDocument {
        parts: vec![
            part("brainstorming", PartFate::Inherited, None, None),
            part(
                "review",
                PartFate::Replaced,
                Some("[plugins.superpowers]"),
                Some(9),
            ),
            part("legacy", PartFate::LeftOut, Some("exclude-skills"), Some(7)),
        ],
        ..base_report()
    };

    let text = base_text(&base, BaseHeading::WithDigest);

    assert_eq!(
        text.lines().find(|line| !line.is_empty()),
        Some("Base ../base (sha256:000000000000)")
    );
    for line in [
        "    skills               superpowers:brainstorming",
        "    skill superpowers:review   [plugins.superpowers] (pandra.toml:9)",
        "    skill superpowers:legacy   exclude-skills (pandra.toml:7)",
    ] {
        assert!(
            text.lines().any(|shown| shown == line),
            "{line:?} in:\n{text}"
        );
    }
}

/// Each hook of a base is on a line of its own, in the group of its fate; after `add` and `lock`,
/// the marked list shows the kept ones instead.
#[test]
fn base_text_lists_hooks_by_fate() {
    let hook = |event: &str, runs: &str, plugin: Option<&str>| HookSummary {
        event: event.to_owned(),
        matcher: None,
        runs: runs.to_owned(),
        plugin: plugin.map(str::to_owned),
    };
    let part = |hook, fate, cause: Option<&str>, line: Option<u32>| BasePart {
        kind: BasePartKind::Hook,
        name: None,
        namespace: None,
        hook: Some(hook),
        fate,
        cause: cause.map(str::to_owned),
        line,
    };
    let own = hook("Stop", "hooks/agents/reviewer/deny.sh", None);
    let mut base = BaseReportDocument {
        parts: vec![
            part(own.clone(), PartFate::Inherited, None, None),
            part(
                hook("Stop", "x\u{1b}[2J", None),
                PartFate::Inherited,
                None,
                None,
            ),
            part(
                hook("Stop", "node a.js", Some("p")),
                PartFate::Replaced,
                Some("[plugins.p]"),
                Some(9),
            ),
        ],
        ..base_report()
    };

    assert_eq!(
        base_text(&base, BaseHeading::WithDigest),
        "\nBase ../base (sha256:000000000000)\n  inherited:\n    hooks                Stop runs hooks/agents/reviewer/deny.sh\n                         Stop runs x\\u{1b}[2J\n  replaced by this project:\n    hook Stop runs node a.js (plugin p)   [plugins.p] (pandra.toml:9)\n"
    );

    base.hooks = vec![MarkedHook {
        hook: own,
        new: false,
    }];
    let text = base_text(&base, BaseHeading::SourceOnly);
    assert!(!text.contains("  inherited:"), "{text}");
}

#[test]
fn base_servers_are_blocks_with_escaped_text() {
    let host = "a".repeat(250);
    let bridge = ServerSummary {
        name: "bridge".to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Npm,
            name: Some("mcp-remote".to_owned()),
            registry: None,
            version: Some("0.1.29".to_owned()),
            runtime: None,
            digest: None,
        },
        registry: None,
        method: "npm:mcp-remote".to_owned(),
        destination: McpDestination {
            kind: McpDestinationKind::Local,
            url: None,
            origin: None,
            command: Some(vec![
                "npx".to_owned(),
                "-y".to_owned(),
                "mcp-remote@0.1.29".to_owned(),
                "https://a.example/x\"y\u{1b}[2J".to_owned(),
            ]),
        },
        supported: true,
    };
    let notes = ServerSummary {
        name: "notes".to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Registry,
            name: Some("io.example/notes".to_owned()),
            registry: Some("https://registry.example".to_owned()),
            version: Some("1.0.0".to_owned()),
            runtime: None,
            digest: None,
        },
        registry: Some(RegistryClaim {
            name: "io.example/notes".to_owned(),
            version: "1.0.0".to_owned(),
            url: "https://registry.example".to_owned(),
            state: Some(RegistryNameState::Verified),
        }),
        method: format!("remote:https://{host}.example/mcp"),
        destination: McpDestination {
            kind: McpDestinationKind::Remote,
            url: Some(format!("https://{host}.example/mcp")),
            origin: Some(format!("https://{host}.example")),
            command: None,
        },
        supported: true,
    };
    let base = BaseReportDocument {
        servers: vec![
            InheritedServer {
                server: bridge,
                new: true,
            },
            InheritedServer {
                server: notes,
                new: false,
            },
        ],
        ..base_report()
    };

    let text = base_text(&base, BaseHeading::WithDigest);

    let (_, section) = text
        .split_once("\nMCP servers the base brings:\n")
        .unwrap_or_else(|| panic!("a section of the base's servers in:\n{text}"));
    assert_eq!(
        section,
        format!(
            r#"  bridge (new)
    Server:    npm package mcp-remote 0.1.29
    Command:   npx
    Args:      -y mcp-remote@0.1.29 'https://a.example/x"y'$'\x1b''[2J'
  notes
    Server:    io.example/notes 1.0.0
    Registry:  MCP Registry, registry.example
               the registry serves this entry (checked when fetched)
    URL:       https://{host}.example/mcp
"#
        )
    );
}

#[test]
fn a_base_heading_after_add_names_its_source_alone() {
    let base = BaseReportDocument {
        previous_digest: Some(pandra_package::Digest::from_bytes([1; 32])),
        ..base_report()
    };

    let text = base_text(&base, BaseHeading::SourceOnly);

    assert_eq!(
        text.lines().find(|line| !line.is_empty()),
        Some("Base ../base")
    );
}

#[test]
fn a_base_s_hooks_are_listed_with_their_changed_files() {
    let hook = |event: &str, runs: &str, new| MarkedHook {
        hook: HookSummary {
            event: event.to_owned(),
            matcher: None,
            runs: runs.to_owned(),
            plugin: None,
        },
        new,
    };
    let base = BaseReportDocument {
        previous_digest: Some(pandra_package::Digest::from_bytes([1; 32])),
        hooks: vec![
            hook("Stop", "hooks/agents/reviewer/a.sh", false),
            hook("SessionStart", "hooks/agents/reviewer/b'\u{1b}.sh", true),
        ],
        hook_files_changed: vec!["hooks/agents/reviewer".to_owned()],
        ..base_report()
    };

    let text = base_text(&base, BaseHeading::SourceOnly);

    assert_eq!(
        text,
        "\nBase ../base\n  hooks (2):\n    Stop runs hooks/agents/reviewer/a.sh\n    SessionStart runs hooks/agents/reviewer/b'\\u{1b}.sh  (new)\n  hooks: the files of hooks/agents/reviewer changed since the previous pin\n"
    );
}
