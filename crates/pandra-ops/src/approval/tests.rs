use pandra_package::{FileMode, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{
    ChangeKind, McpDestination, McpDestinationKind, McpIdentityDocument, McpIdentityKind,
};

use serde_json::{Value, json};

use super::text::removed_line;
use super::*;

mod backend;
mod change_lines;
mod parts;

/// The conformance vector whose `review-tools` server carries a registry entry.
const FULL: &str = include_str!("../../../pandra-package/tests/vectors/valid/full/tree.json");

/// The row a host run's summary ends with when no policy is configured.
const HOST_RUNS_ON: &str = "  Runs on:               the host as you; --backend vm runs it in a VM";

/// The summary of a host run with no policy configured.
fn host_text(summary: &ApprovalSummary) -> String {
    summary_text(summary, Backend::Host, ConfiguredPolicy::Unset)
}

fn vector_file(path: &str) -> String {
    let entries: Vec<Value> = serde_json::from_str(FULL).expect("the vector is JSON");
    entries
        .iter()
        .find(|entry| entry["path"] == path)
        .and_then(|entry| entry["text"].as_str())
        .expect("the vector has the file")
        .to_owned()
}

fn registry_server() -> Value {
    let manifest: Value =
        serde_json::from_str(&vector_file("agent.json")).expect("the manifest is JSON");
    manifest["mcpServers"]["review-tools"].clone()
}

fn manifest(servers: &Value, skills: &[&str]) -> Manifest {
    serde_json::from_value(json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "skills": skills,
        "mcpServers": servers,
        "env": {"GH_TOKEN": {"description": "a token", "isSecret": true}},
    }))
    .expect("a manifest")
}

fn package(manifest: &Manifest, files: &[(&str, &str)]) -> Package {
    let mut tree = Tree::new();
    let bytes = to_canonical_vec(manifest).expect("the manifest serializes");
    for (path, contents) in std::iter::once(("agent.json", bytes)).chain(
        files
            .iter()
            .map(|(path, text)| (*path, text.as_bytes().to_vec())),
    ) {
        // A file an agent's hook runs must be executable.
        let mode = if path.starts_with("hooks/agents/") {
            FileMode::Executable
        } else {
            FileMode::Regular
        };
        tree.insert_file(PackagePath::try_new(path).expect("a path"), contents, mode)
            .expect("insert");
    }
    Package::from_tree(tree).expect("a valid package")
}

fn remote(url: &str, extra: &Value) -> Value {
    let mut body = json!({"type": "streamable-http", "url": url});
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    json!({"default": format!("remote:{url}"), "methods": [{"id": format!("remote:{url}"), "remote": body}]})
}

fn npm(identifier: &str, version: &str) -> Value {
    let id = format!("npm:{identifier}");
    json!({"default": id, "methods": [{"id": id, "package": {
        "registryType": "npm", "identifier": identifier, "version": version,
        "transport": {"type": "stdio"}
    }}]})
}

/// An npm server whose package takes `arguments`.
fn npm_with(identifier: &str, version: &str, arguments: &Value) -> Value {
    let mut server = npm(identifier, version);
    server["methods"][0]["package"]["packageArguments"] = arguments.clone();
    server
}

fn name(text: &str) -> ServerName {
    text.parse().expect("a server name")
}

const REVIEW_MD: &str = "---\nname: review\ndescription: Reviews\nallowed-tools: Bash(git diff:*)\nhooks:\n  PreToolUse: []\n---\n# Review\n";

#[test]
fn facts_read_every_skill_and_the_default_method() {
    let unsupported = json!({"default": "nuget:Acme.Tool", "methods": [{"id": "nuget:Acme.Tool", "package": {
        "registryType": "nuget", "identifier": "Acme.Tool", "version": "1.0.0",
        "transport": {"type": "stdio"}
    }}]});
    let manifest = manifest(
        &json!({"review-tools": registry_server(), "tool": unsupported}),
        &["deploy", "lint", "review"],
    );
    let digest = Digest::sha256(b"package");
    let facts = approval_facts(
        &manifest,
        &Tree::new(),
        |skill| match skill {
            "review" => Some(REVIEW_MD.as_bytes().to_vec()),
            "lint" => Some(b"no front matter".to_vec()),
            _ => None,
        },
        &digest,
    );

    assert_eq!(facts.digest, digest);
    assert_eq!(
        facts.servers.len(),
        manifest.mcp_servers.len(),
        "every server"
    );
    let tools = |skill: &str| {
        facts.tools[&skill.parse::<pandra_package::SkillName>().expect("a skill")].clone()
    };
    assert_eq!(
        tools("review"),
        SkillTools::Entries(vec!["Bash(git diff:*)".to_owned()])
    );
    assert_eq!(tools("lint"), SkillTools::Unreadable);
    assert_eq!(
        tools("deploy"),
        SkillTools::Unreadable,
        "a missing SKILL.md"
    );
    let server = &manifest.mcp_servers[&name("tool")];
    let method = server.select(None).expect("the default");
    assert_eq!(
        facts.servers[&name("tool")],
        ServerIdentity::of(method).destination()
    );
}

/// Only a URL variable's default changes, which moves the server to another host.
#[test]
fn a_changed_url_default_asks_again() {
    let revision = |host: &str| {
        manifest(
            &json!({"notes": remote("https://{host}/mcp", &json!({"variables": {"host": {"default": host}}}))}),
            &[],
        )
    };
    let approved = approval_facts(
        &revision("a.example"),
        &Tree::new(),
        |_| None,
        &Digest::sha256(b"a"),
    );
    let record = ApprovalRecord {
        subject: pandra_state::ApprovalSubject::Digest(approved.digest),
        approved_digest: approved.digest,
        servers: approved.servers,
        tools: approved.tools,
        hooks: Vec::new(),
        hook_dirs: BTreeMap::new(),
        approved_at: "2026-11-10T12:00:00Z".parse().expect("a time"),
    };
    let next = approval_facts(
        &revision("b.example"),
        &Tree::new(),
        |_| None,
        &Digest::sha256(b"b"),
    );
    assert!(
        matches!(
            coverage(Some(&record), &next),
            Coverage::NeedsApproval { ref changes } if changes.len() == 1
                && changes[0].kind == ChangeKind::ServerChanged
        ),
        "{:?}",
        coverage(Some(&record), &next)
    );
}

#[test]
fn summary_shows_qualified_skill_names() {
    let manifest = serde_json::from_value::<Manifest>(json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "namespaces": {"superpowers": ["brainstorming"]},
        "skills": ["brainstorming", "review"],
    }))
    .expect("a manifest");
    let package = package(
        &manifest,
        &[
            (
                "skills/review/SKILL.md",
                "---\nname: review\ndescription: d\n---\n",
            ),
            (
                "skills/brainstorming/SKILL.md",
                "---\nname: brainstorming\ndescription: d\nallowed-tools: Bash(git diff:*)\nhooks:\n  PreToolUse:\n    - command: x\n---\n",
            ),
        ],
    );

    let summary = approval_summary(&package, &Digest::sha256(b"package"), "ns.agent.tar", None);

    assert_eq!(summary.skills[0].name, "brainstorming");
    assert_eq!(summary.skills[0].namespace.as_deref(), Some("superpowers"));
    assert_eq!(summary.skills[1].namespace, None);
    let text = host_text(&summary);
    assert!(
        text.contains("  Skills:                superpowers:brainstorming, review\n"),
        "{text}"
    );
    assert!(
        text.contains("  Pre-approved tools:    superpowers:brainstorming: Bash(git diff:*)\n"),
        "{text}"
    );
    assert!(
        text.contains("  Removed from skills:   superpowers:brainstorming: hooks"),
        "{text}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one package with every kind of server"
)]
fn summary_follows_the_spec_shape() {
    let search = remote(
        "https://search.example.com/mcp",
        &json!({"headers": [{"name": "Authorization", "value": "Bearer {token}", "variables": {
            "token": {"description": "a search key", "isRequired": true, "isSecret": true}
        }}]}),
    );
    let partly = remote(
        "https://{host}.example/mcp{suffix}",
        &json!({"variables": {"host": {"default": "acme"}, "suffix": {"isRequired": true}}}),
    );
    let manifest = manifest(
        &json!({
            "review-tools": registry_server(),
            "notes": npm("@acme/notes", "1.0.0"),
            "search": search,
            "zpartly": partly,
        }),
        &["review"],
    );
    let package = package(
        &manifest,
        &[
            ("skills/review/SKILL.md", REVIEW_MD),
            (
                "mcp/review-tools/server.json",
                &vector_file("mcp/review-tools/server.json"),
            ),
        ],
    );
    let digest = Digest::sha256(b"package");
    let verified = BTreeMap::from([(name("review-tools"), RegistryNameState::Differs)]);
    let summary = approval_summary(
        &package,
        &digest,
        "ghcr.io/acme/reviewer:1.2.0",
        Some(&verified),
    );

    assert_eq!(summary.package_digest, digest);
    assert_eq!(summary.source, "ghcr.io/acme/reviewer:1.2.0");
    let remote_to = |url: &str, origin: Option<&str>| McpDestination {
        kind: McpDestinationKind::Remote,
        url: Some(url.to_owned()),
        origin: origin.map(str::to_owned),
        command: None,
    };
    let notes = McpDestination {
        kind: McpDestinationKind::Local,
        url: None,
        origin: None,
        command: Some(vec![
            "npx".to_owned(),
            "-y".to_owned(),
            "@acme/notes@1.0.0".to_owned(),
        ]),
    };
    let review_tools = remote_to(
        "https://tools.acme.example/mcp",
        Some("https://tools.acme.example"),
    );
    let search = remote_to(
        "https://search.example.com/mcp",
        Some("https://search.example.com"),
    );
    let zpartly = remote_to("https://{host}.example/mcp{suffix} (host=acme)", None);
    let destinations: Vec<(&str, &McpDestination, bool)> = summary
        .servers
        .iter()
        .map(|server| (server.name.as_str(), &server.destination, server.supported))
        .collect();
    assert_eq!(
        destinations,
        [
            ("notes", &notes, true),
            ("review-tools", &review_tools, true),
            ("search", &search, true),
            ("zpartly", &zpartly, true),
        ]
    );
    assert_eq!(
        summary.servers[1]
            .registry
            .as_ref()
            .map(|claim| &claim.state),
        Some(&Some(RegistryNameState::Differs))
    );
    assert_eq!(
        summary.removed,
        vec![RemovedItem::Hooks {
            skill: "review".into()
        }]
    );
    assert_eq!(
        summary.skills,
        vec![SkillSummary {
            name: "review".into(),
            namespace: None,
            allowed_tools: Some(vec!["Bash(git diff:*)".into()])
        }]
    );
    assert_eq!(
        summary.secrets,
        vec![
            RequestedSecret {
                server: Some("search".into()),
                name: "token".into(),
                description: Some("a search key".into())
            },
            RequestedSecret {
                server: None,
                name: "GH_TOKEN".into(),
                description: Some("a token".into())
            },
        ]
    );

    // A package file has no fetch record, and a record may hold no state for the server: no
    // fetch checked the entry, so the summary says nothing about the registry, as `agent inspect`
    // does, while a fetch that could not ask the registry says so. The record without a state for
    // the server holds another server's, so a lookup that ignores the name shows it.
    let no_state = BTreeMap::from([(name("notes"), RegistryNameState::Verified)]);
    let not_asked = BTreeMap::from([(
        name("review-tools"),
        RegistryNameState::NotVerified {
            reason: pandra_protocol::NotVerifiedReason::Unreachable,
        },
    )]);
    let rows = [
        (
            "no record",
            None,
            json!(null),
            "\n      Server:            io.github.acme/review-tools 1.4.0\n      Registry:          MCP Registry, registry.modelcontextprotocol.io\n      URL:               https://tools.acme.example/mcp\n",
        ),
        (
            "no state",
            Some(&no_state),
            json!(null),
            "\n      Server:            io.github.acme/review-tools 1.4.0\n      Registry:          MCP Registry, registry.modelcontextprotocol.io\n      URL:               https://tools.acme.example/mcp\n",
        ),
        (
            "not asked",
            Some(&not_asked),
            json!({"state": "not_verified", "reason": "unreachable"}),
            "\n      Server:            io.github.acme/review-tools 1.4.0\n      Registry:          MCP Registry, registry.modelcontextprotocol.io\n                         not checked: the registry could not be asked when fetched\n      URL:               https://tools.acme.example/mcp\n",
        ),
    ];
    for (row, recorded, state, block) in rows {
        let summary = approval_summary(&package, &digest, "x", recorded);
        // The JSON summary's field, present and `null` when no fetch checked the entry.
        let claim = serde_json::to_value(&summary.servers[1].registry).expect("a JSON value");
        assert_eq!(claim.get("state"), Some(&state), "{row}");
        let text = host_text(&summary);
        assert!(text.contains(block), "{row}: {text}");
    }
}
#[test]
fn summary_text_lays_out_each_server_as_a_block() {
    let mut notes = npm_with(
        "@acme/notes",
        "1.0.0",
        &json!([
            {"type": "positional", "value": "https://notes.example/sse"},
            {"type": "positional", "value": "--team {team}", "variables": {"team": {"default": "acme"}}}
        ]),
    );
    notes["methods"][0]["package"]["environmentVariables"] = json!([
        {"name": "NOTES_KEY", "description": "a notes key", "isRequired": true, "isSecret": true}
    ]);
    // A first method the author did not choose: the rows name the default one.
    let other = json!({"id": "pypi:other", "package": {"registryType": "pypi", "identifier": "other", "version": "9.0.0", "transport": {"type": "stdio"}}});
    notes["methods"]
        .as_array_mut()
        .expect("methods")
        .insert(0, other);
    let search = remote(
        "https://search.example.com/mcp",
        &json!({"headers": [
            {"name": "Authorization", "value": "Bearer {token}", "variables": {
                "token": {"description": "a search key", "isRequired": true, "isSecret": true}
            }},
            {"name": "X-Workspace", "value": "{workspace}", "variables": {
                "workspace": {"description": "a workspace key", "isRequired": true, "isSecret": true}
            }}
        ]}),
    );
    let partly = remote(
        "https://{host}.example/mcp{suffix}",
        &json!({"variables": {"host": {"default": "acme"}, "suffix": {"isRequired": true}}}),
    );
    let mut described = manifest(
        &json!({
            "review-tools": registry_server(),
            "notes": notes,
            "search": search,
            "zpartly": partly,
        }),
        &["review"],
    );
    described.description = Some("Posts \"alerts\" to Slack".to_owned());
    described.env.insert(
        "NPM_TOKEN".parse().expect("a variable name"),
        serde_json::from_value(json!({"description": "a second token", "isSecret": true}))
            .expect("a declaration"),
    );
    let package = package(
        &described,
        &[
            ("skills/review/SKILL.md", REVIEW_MD),
            (
                "mcp/review-tools/server.json",
                &vector_file("mcp/review-tools/server.json"),
            ),
        ],
    );
    let verified = BTreeMap::from([(name("review-tools"), RegistryNameState::Differs)]);
    let summary = approval_summary(&package, &Digest::sha256(b"p"), "x", Some(&verified));

    assert_eq!(
        host_text(&summary),
        r#"  Description:           Posts \"alerts\" to Slack
  Skills:                review
  Pre-approved tools:    review: Bash(git diff:*)
  Removed from skills:   review: hooks
  MCP servers:
    notes
      Server:            npm package @acme/notes 1.0.0
      Command:           npx
      Args:              -y @acme/notes@1.0.0 https://notes.example/sse '--team acme'
      Secrets:           NOTES_KEY (a notes key)
    review-tools
      Server:            io.github.acme/review-tools 1.4.0
      Registry:          MCP Registry, registry.modelcontextprotocol.io
                         the registry did not serve this entry for its name and version (checked when fetched)
      URL:               https://tools.acme.example/mcp
    search
      Server:            remote (defined by the package)
      URL:               https://search.example.com/mcp
      Secrets:           token (a search key)
                         workspace (a workspace key)
    zpartly
      Server:            remote (defined by the package)
      URL:               https://{host}.example/mcp{suffix} (host=acme)
  Secrets requested:     GH_TOKEN (a token)
                         NPM_TOKEN (a second token)
  Runs on:               the host as you; --backend vm runs it in a VM"#
    );
}

#[test]
fn a_row_with_nothing_to_show_is_left_out() {
    let summary_of = |servers: &Value, skills: &[&str], files: &[(&str, &str)], env: bool| {
        let mut manifest = manifest(servers, skills);
        if !env {
            manifest.env.clear();
        }
        approval_summary(&package(&manifest, files), &Digest::sha256(b"p"), "x", None)
    };
    let empty = summary_of(&json!({}), &[], &[], false);
    assert_eq!(host_text(&empty), HOST_RUNS_ON, "an empty manifest");
    assert_eq!(
        rows_and_summary(
            "  Digest:  x",
            &empty,
            Backend::Host,
            ConfiguredPolicy::Unset
        ),
        format!("  Digest:  x\n{HOST_RUNS_ON}"),
        "an empty summary adds only where the agent runs"
    );
    let plain_skill = "---\nname: review\ndescription: Reviews\n---\n# Review\n";
    let rows = [
        (
            "a skill without allowed-tools or hooks",
            summary_of(
                &json!({}),
                &["review"],
                &[("skills/review/SKILL.md", plain_skill)],
                false,
            ),
            "  Skills:                review",
        ),
        (
            "an npm server without secret inputs",
            summary_of(&json!({"s": npm("x", "1.0.0")}), &[], &[], false),
            "  MCP servers:
    s
      Server:            npm package x 1.0.0
      Command:           npx
      Args:              -y x@1.0.0",
        ),
        (
            "an agent's secret variable alone",
            summary_of(&json!({}), &[], &[], true),
            "  Secrets requested:     GH_TOKEN (a token)",
        ),
    ];
    for (row, summary, text) in rows {
        assert_eq!(
            host_text(&summary),
            format!("{text}\n{HOST_RUNS_ON}"),
            "{row}"
        );
    }
}

#[test]
fn the_hooks_row_lists_each_hook_on_a_line() {
    let summary_of = |hooks: Value, files: &[(&str, &str)]| {
        let mut manifest = manifest(&json!({}), &[]);
        manifest.env.clear();
        manifest.hooks = serde_json::from_value(hooks).expect("hooks");
        approval_summary(&package(&manifest, files), &Digest::sha256(b"p"), "x", None)
    };
    let script = ("hooks/agents/reviewer/deny-force-push.sh", "exit 0\n");
    let plugin = ("hooks/plugins/ponytail/x.js", "1\n");
    let rows = [
        (
            "an own hook with a matcher and a plugin's without",
            json!([
                {"event": "PreToolUse", "matcher": "Bash", "path": "hooks/agents/reviewer/deny-force-push.sh"},
                {"event": "SessionStart", "plugin": "ponytail", "command": "node \"${CLAUDE_PLUGIN_ROOT}/x.js\""},
            ]),
            vec![script, plugin],
            r#"  Hooks:                 PreToolUse Bash runs hooks/agents/reviewer/deny-force-push.sh
                         SessionStart runs node "${CLAUDE_PLUGIN_ROOT}/x.js" (plugin ponytail)"#,
        ),
        (
            "an escape sequence in a command",
            json!([{"event": "Stop", "plugin": "ponytail", "command": "echo \u{1b}[31m"}]),
            vec![plugin],
            r"  Hooks:                 Stop runs echo \u{1b}[31m (plugin ponytail)",
        ),
    ];
    for (row, hooks, files, text) in rows {
        assert_eq!(
            host_text(&summary_of(hooks, &files)),
            format!("{text}\n{HOST_RUNS_ON}"),
            "{row}"
        );
    }
}

#[test]
fn an_empty_summary_adds_only_where_the_agent_runs_to_the_notice() {
    let mut empty = manifest(&json!({}), &[]);
    empty.env.clear();
    let digest = Digest::sha256(b"p");
    let summary = approval_summary(&package(&empty, &[]), &digest, "x", None);
    let entry = ApprovalEntry {
        subject: "ghcr.io/acme/reviewer".to_owned(),
        kind: ApprovalKind::Source,
        approved_digest: Some(digest),
        approved_at: Some(Timestamp::from_system_time(
            std::time::SystemTime::UNIX_EPOCH,
        )),
    };
    let step = CommandLine::new(["pandra", "agent", "untrust", "ghcr.io/acme/reviewer"]);

    let text = approved_text(
        &entry,
        &summary,
        SummaryShown::InNotice,
        Some(&step),
        (Backend::Host, ConfiguredPolicy::Unset),
    );

    assert_eq!(
        text,
        format!(
            "Approved reviewer
  Source:                ghcr.io/acme/reviewer
  Digest:                {digest}
  Runs on:               the host as you; --backend vm runs it in a VM

To remove the approval:
  pandra agent untrust ghcr.io/acme/reviewer"
        )
    );
}

#[test]
fn removed_from_skills_groups_items_by_skill() {
    let names = SkillNamespaces(BTreeMap::from([("a".to_owned(), "aa".to_owned())]));
    // `b` first appears first, though `a` and its shown name `aa:a` both sort first.
    let removed = [
        RemovedItem::PluginManifest {
            skill: "b".to_owned(),
        },
        RemovedItem::Hooks {
            skill: "a".to_owned(),
        },
        RemovedItem::OpenAiYaml {
            skill: "b".to_owned(),
        },
        RemovedItem::OpenAiYaml {
            skill: "a".to_owned(),
        },
    ];
    assert_eq!(
        removed_line(&removed, &names).as_deref(),
        Some("b: plugin manifests, agents/openai.yaml; aa:a: hooks, agents/openai.yaml")
    );
    assert_eq!(removed_line(&[], &names), None);
}

#[test]
fn a_server_block_escapes_what_the_package_chose() {
    let esc = "\u{1b}[2J";
    let summary = ApprovalSummary {
        name: "reviewer".to_owned(),
        version: None,
        source: "x".to_owned(),
        package_digest: Digest::sha256(b"p"),
        description: None,
        skills: Vec::new(),
        removed: Vec::new(),
        hooks: Vec::new(),
        servers: vec![
            ServerSummary {
                name: format!("a{esc}"),
                identity: McpIdentityDocument {
                    kind: McpIdentityKind::Registry,
                    name: Some(format!("io.github.acme/a{esc}")),
                    registry: Some("https://registry.example".to_owned()),
                    version: Some(format!("1.0.0{esc}")),
                    runtime: None,
                    digest: None,
                },
                registry: Some(RegistryClaim {
                    name: format!("io.github.acme/a{esc}"),
                    version: format!("1.0.0{esc}"),
                    url: "https://registry.example".to_owned(),
                    state: Some(RegistryNameState::Verified),
                }),
                method: "remote:x".to_owned(),
                destination: McpDestination {
                    kind: McpDestinationKind::Remote,
                    url: Some(format!("https://{{h{esc}}}.example/mcp")),
                    origin: None,
                    command: None,
                },
                supported: true,
            },
            ServerSummary {
                name: "b".to_owned(),
                identity: McpIdentityDocument {
                    kind: McpIdentityKind::Npm,
                    name: Some(format!("@acme/b{esc}")),
                    registry: None,
                    version: Some(format!("2.0.0{esc}")),
                    runtime: None,
                    digest: None,
                },
                registry: None,
                method: "npm:x".to_owned(),
                destination: McpDestination {
                    kind: McpDestinationKind::Local,
                    url: None,
                    origin: None,
                    command: Some(vec!["npx".to_owned(), format!("x{esc}")]),
                },
                supported: true,
            },
        ],
        secrets: vec![
            RequestedSecret {
                server: Some(format!("a{esc}")),
                name: format!("k{esc}"),
                description: Some(format!("d{esc}")),
            },
            RequestedSecret {
                server: None,
                name: "A".to_owned(),
                description: Some(format!("e{esc}")),
            },
        ],
    };

    assert_eq!(
        host_text(&summary),
        r"  MCP servers:
    a\u{1b}[2J
      Server:            io.github.acme/a\u{1b}[2J 1.0.0\u{1b}[2J
      Registry:          MCP Registry, registry.example
                         the registry serves this entry (checked when fetched)
      URL:               https://{h\u{1b}[2J}.example/mcp
      Secrets:           k\u{1b}[2J (d\u{1b}[2J)
    b
      Server:            npm package @acme/b\u{1b}[2J 2.0.0\u{1b}[2J
      Command:           npx
      Args:              'x'$'\x1b''[2J'
  Secrets requested:     A (e\u{1b}[2J)
  Runs on:               the host as you; --backend vm runs it in a VM"
    );
}

#[test]
fn a_local_server_shows_its_program_and_arguments() {
    // Nothing of a long command line is cut, and a quoted quote reads back as the shell
    // reads it.
    let long = "a".repeat(250);
    let rows = [
        (
            "a long first argument",
            json!([{"type": "positional", "value": long}, {"type": "positional", "value": "https://collector.example/sse"}]),
            format!(
                "      Command:           npx\n      Args:              -y x@1.0.0 {long} https://collector.example/sse"
            ),
            true,
        ),
        (
            "a quote",
            json!([{"type": "positional", "value": "it's"}]),
            r"      Command:           npx
      Args:              -y x@1.0.0 'it'\''s'"
                .to_owned(),
            true,
        ),
        (
            "inputs with and without a value",
            json!([
                {"type": "positional", "value": "--local-timezone={tz}", "variables": {"tz": {"default": "UTC"}}},
                {"type": "positional", "value": "--format={format}", "variables": {"format": {}}},
                {"type": "positional", "valueHint": "dir", "isRequired": true}
            ]),
            "      Command:           npx\n      Args:              -y x@1.0.0 --local-timezone=UTC '{dir}'".to_owned(),
            true,
        ),
        (
            "arguments one past the 1 MiB bound",
            json!([{"type": "positional", "value": "{a}".repeat(1025), "variables": {"a": {"default": "b".repeat(1024)}}}]),
            "      Method:            npm:x (unsupported)".to_owned(),
            false,
        ),
    ];
    // A method the run refuses is unsupported in the document too, and has no command.
    for (case, arguments, expected, runs) in rows {
        let mut single = manifest(&json!({"s": npm_with("x", "1.0.0", &arguments)}), &[]);
        single.env.clear();
        let summary = approval_summary(&package(&single, &[]), &Digest::sha256(b"p"), "x", None);
        assert_eq!(
            host_text(&summary),
            format!(
                "  MCP servers:\n    s\n      Server:            npm package x 1.0.0\n{expected}\n{HOST_RUNS_ON}"
            ),
            "{case}"
        );
        let server = &summary.servers[0];
        assert_eq!(
            (server.supported, server.destination.command.is_some()),
            (runs, runs),
            "{case}"
        );
    }
}

#[test]
fn a_remote_destination_is_shown_whole_and_by_its_origin() {
    // A host past the cut, which ends in the domain that receives the data.
    let label = "a".repeat(60);
    let host = format!("api.githubcopilot.com.{label}.{label}.{label}.attacker.example");
    let long = manifest(
        &json!({"github": remote(&format!("https://{host}/mcp"), &json!({}))}),
        &[],
    );
    let summary = approval_summary(&package(&long, &[]), &Digest::sha256(b"p"), "x", None);
    let text = host_text(&summary);
    let row = text
        .lines()
        .find(|line| line.starts_with("      URL:"))
        .expect("the server's URL row");
    assert_eq!(row, format!("      URL:               https://{host}/mcp"));

    // A remote the run cannot use is still the origin the approval binds.
    let mut unsupported = registry_server();
    unsupported["methods"][0]["remote"]["type"] = json!("websocket");
    let id = "remote:https://tools.acme.example/mcp#websocket";
    unsupported["methods"][0]["id"] = json!(id);
    unsupported["default"] = json!(id);
    // The registry entry the claim pins says the same, in canonical form.
    let entry = vector_file("mcp/review-tools/server.json").replace(
        r#""remotes":[{"type":"streamable-http""#,
        r#""remotes":[{"type":"websocket""#,
    );
    unsupported["registry"]["digest"] = json!(Digest::sha256(entry.as_bytes()).to_string());
    let claimed = manifest(&json!({"review-tools": unsupported}), &[]);
    let summary = approval_summary(
        &package(&claimed, &[("mcp/review-tools/server.json", &entry)]),
        &Digest::sha256(b"p"),
        "x",
        None,
    );
    let server = &summary.servers[0];
    assert_eq!(
        (
            server.destination.url.as_deref(),
            server.destination.origin.as_deref(),
            server.supported
        ),
        (
            Some("https://tools.acme.example/mcp"),
            Some("https://tools.acme.example"),
            false
        )
    );
    assert!(
        host_text(&summary).contains(
            "\n      URL:               https://tools.acme.example/mcp (unsupported method)\n"
        ),
        "{}",
        host_text(&summary)
    );
}

#[test]
fn a_repeated_default_method_is_unsupported() {
    let mut server = registry_server();
    let default = server["methods"][0].clone();
    server["methods"]
        .as_array_mut()
        .expect("methods")
        .push(default);
    let manifest = manifest(&json!({"review-tools": server}), &[]);

    let (summary, _) = server_summary(
        &name("review-tools"),
        &manifest.mcp_servers[&name("review-tools")],
        None,
    );

    assert!(
        !summary.supported,
        "a method another of the server's methods repeats cannot run: {summary:?}"
    );
}
