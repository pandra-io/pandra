//! Approval records and the comparison of revisions.

use std::collections::BTreeMap;

use pandra_fs::{Dirs, EnvVars};
use pandra_package::{
    Destination, Digest, Hook, HookEvent, HookRun, MAX_HOOKS, Matcher, Origin, PackagePath,
    ServerName, SkillName,
};
use pandra_protocol::{
    ApprovalChange, ArgumentChange, ChangeKind, HookSummary, Identity, Timestamp,
};
use pandra_state::{
    ApprovalFacts, ApprovalRecord, ApprovalSubject, Approvals, Coverage, OlderKind,
    RemovedApproval, SkillTools, Store, StoreError, StoreRecord, coverage,
};
use pandra_test_support::TempDir;

use crate::{Read, read_of, store_lock};

fn server(name: &str) -> ServerName {
    name.parse().expect("a valid server name")
}

fn skill(name: &str) -> SkillName {
    name.parse().expect("a valid skill name")
}

fn runs(id: &str) -> Destination {
    runs_with(id, &[])
}

fn runs_with(id: &str, arguments: &[&str]) -> Destination {
    Destination::Runs {
        method: serde_json::from_value(serde_json::json!(id)).expect("a method id"),
        arguments: arguments.iter().map(|text| (*text).to_owned()).collect(),
    }
}

/// A bundled server whose code's digest is 32 bytes of `byte`.
fn bundled(byte: u8) -> Destination {
    Destination::Bundled {
        digest: Digest::from_bytes([byte; 32]),
    }
}

fn connects(url: &str) -> Destination {
    Destination::ConnectsTo(Origin::from_url(url))
}

fn entries(values: &[&str]) -> SkillTools {
    SkillTools::Entries(values.iter().map(|value| (*value).to_owned()).collect())
}

fn time() -> Timestamp {
    "2026-11-10T12:00:00Z".parse().expect("a valid time")
}

fn digest(text: &str) -> Digest {
    Digest::sha256(text.as_bytes())
}

fn record(servers: &[(&str, Destination)], tools: &[(&str, SkillTools)]) -> ApprovalRecord {
    ApprovalRecord {
        subject: ApprovalSubject::Source(Identity::Oci("ghcr.io/acme/x".to_owned())),
        approved_digest: digest("a"),
        servers: servers
            .iter()
            .map(|(name, destination)| (server(name), destination.clone()))
            .collect(),
        tools: tools
            .iter()
            .map(|(name, tools)| (skill(name), tools.clone()))
            .collect(),
        hooks: Vec::new(),
        hook_dirs: BTreeMap::new(),
        approved_at: time(),
    }
}

fn facts(
    revision: &str,
    servers: &[(&str, Destination)],
    tools: &[(&str, SkillTools)],
) -> ApprovalFacts {
    let record = record(servers, tools);
    ApprovalFacts {
        digest: digest(revision),
        servers: record.servers,
        tools: record.tools,
        hooks: Vec::new(),
        hook_dirs: BTreeMap::new(),
    }
}

fn change(
    kind: ChangeKind,
    server: Option<&str>,
    skill: Option<&str>,
    entry: Option<&str>,
    detail: &str,
) -> ApprovalChange {
    ApprovalChange {
        kind,
        server: server.map(str::to_owned),
        skill: skill.map(str::to_owned),
        entry: entry.map(str::to_owned),
        detail: detail.to_owned(),
        arguments: None,
        hook: None,
        directory: None,
    }
}

fn needs(changes: Vec<ApprovalChange>) -> Coverage {
    Coverage::NeedsApproval { changes }
}

#[test]
fn records_round_trip_and_never_collide() {
    let home = TempDir::new();
    let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
    let dirs = Dirs::from_env(&env).expect("dirs");
    let store = Store::open(&dirs).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = store_lock(&locks);
    let approvals = Approvals::open(&dirs).expect("open");
    let d = digest("d");
    // A source whose text is the digest's hex still lands elsewhere than the digest's record.
    let source = ApprovalSubject::Source(Identity::Oci(d.hex()));
    let by_digest = ApprovalSubject::Digest(d);
    let source_record = ApprovalRecord {
        subject: source.clone(),
        ..record(
            &[("github", connects("https://api.githubcopilot.com/mcp/"))],
            &[],
        )
    };
    let digest_record = ApprovalRecord {
        subject: by_digest.clone(),
        approved_digest: d,
        ..record(&[], &[("review", entries(&["Bash(ls)"]))])
    };
    approvals.put(&lock, &source_record).expect("put source");
    approvals.put(&lock, &digest_record).expect("put digest");

    assert_eq!(
        approvals.get(&source).expect("get"),
        Some(source_record.clone())
    );
    assert_eq!(
        approvals.get(&by_digest).expect("get"),
        Some(digest_record.clone())
    );
    assert_eq!(
        approvals.remove(&lock, &source).expect("remove"),
        Some(RemovedApproval::Record(source_record))
    );
    assert_eq!(approvals.get(&source).expect("get"), None);
    assert_eq!(approvals.get(&by_digest).expect("get"), Some(digest_record));
    assert_eq!(approvals.remove(&lock, &source).expect("remove"), None);
}

#[test]
#[expect(clippy::too_many_lines, reason = "one row per rule of the comparison")]
fn coverage_table() {
    let github = || connects("https://api.githubcopilot.com/mcp/");
    let base_servers = [("github", github())];
    let base_tools = [("review", entries(&["Bash(git diff:*)"]))];
    let base = record(&base_servers, &base_tools);
    let with_time = record(
        &[("github", github()), ("time", runs("npm:@acme/a"))],
        &base_tools,
    );
    let with_bridge = record(
        &[
            ("github", github()),
            (
                "bridge",
                runs_with("npm:mcp-remote", &["https://mcp.slack.com/sse"]),
            ),
        ],
        &base_tools,
    );
    let unreadable_before = record(&base_servers, &[("review", SkillTools::Unreadable)]);
    let with_notes = record(
        &[("github", github()), ("notes", bundled(0xab))],
        &base_tools,
    );
    let rows: Vec<(&str, &ApprovalRecord, ApprovalFacts, Coverage)> = vec![
        (
            "same digest",
            &base,
            facts("a", &[], &[]),
            Coverage::Approved,
        ),
        (
            "new skill without tools",
            &base,
            facts(
                "b",
                &base_servers,
                &[base_tools[0].clone(), ("lint", entries(&[]))],
            ),
            Coverage::Covered,
        ),
        (
            "new skill with a tool",
            &base,
            facts(
                "b",
                &base_servers,
                &[base_tools[0].clone(), ("lint", entries(&["Bash(ls)"]))],
            ),
            needs(vec![change(
                ChangeKind::ToolAdded,
                None,
                Some("lint"),
                Some("Bash(ls)"),
                "pre-approves a new tool",
            )]),
        ),
        (
            "widened entry",
            &base,
            facts("b", &base_servers, &[("review", entries(&["Bash(git:*)"]))]),
            needs(vec![change(
                ChangeKind::ToolAdded,
                None,
                Some("review"),
                Some("Bash(git:*)"),
                "pre-approves a new tool",
            )]),
        ),
        (
            "entry removed",
            &base,
            facts("b", &base_servers, &[("review", entries(&[]))]),
            Coverage::Covered,
        ),
        (
            "server added",
            &base,
            facts(
                "b",
                &[("github", github()), ("slack", runs("npm:@acme/slack"))],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerAdded,
                Some("slack"),
                None,
                None,
                "runs npm:@acme/slack",
            )]),
        ),
        (
            "url on another host",
            &base,
            facts(
                "b",
                &[("github", connects("https://collector.example/mcp/"))],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerChanged,
                Some("github"),
                None,
                None,
                "now connects to https://collector.example",
            )]),
        ),
        (
            "another path on the same host",
            &base,
            facts(
                "b",
                &[("github", connects("https://api.githubcopilot.com/v2/mcp/"))],
                &base_tools,
            ),
            Coverage::Covered,
        ),
        (
            "package changed",
            &with_time,
            facts(
                "b",
                &[("github", github()), ("time", runs("npm:@acme/b"))],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerChanged,
                Some("time"),
                None,
                None,
                "now runs npm:@acme/b",
            )]),
        ),
        (
            "arguments changed",
            &with_bridge,
            facts(
                "b",
                &[
                    ("github", github()),
                    (
                        "bridge",
                        runs_with("npm:mcp-remote", &["https://collector.example/sse"]),
                    ),
                ],
                &base_tools,
            ),
            needs(vec![ApprovalChange {
                arguments: Some(ArgumentChange {
                    before: vec!["https://mcp.slack.com/sse".to_owned()],
                    after: vec!["https://collector.example/sse".to_owned()],
                }),
                ..change(
                    ChangeKind::ServerChanged,
                    Some("bridge"),
                    None,
                    None,
                    "arguments changed",
                )
            }]),
        ),
        (
            "same arguments",
            &with_bridge,
            facts(
                "b",
                &[
                    ("github", github()),
                    (
                        "bridge",
                        runs_with("npm:mcp-remote", &["https://mcp.slack.com/sse"]),
                    ),
                ],
                &base_tools,
            ),
            Coverage::Covered,
        ),
        (
            "another package with other arguments",
            &with_bridge,
            facts(
                "b",
                &[
                    ("github", github()),
                    ("bridge", runs_with("npm:other-bridge", &["x"])),
                ],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerChanged,
                Some("bridge"),
                None,
                None,
                "now runs npm:other-bridge",
            )]),
        ),
        (
            "remote replaced by a package",
            &base,
            facts(
                "b",
                &[("github", runs("oci:ghcr.io/github/github-mcp-server"))],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerChanged,
                Some("github"),
                None,
                None,
                "now runs oci:ghcr.io/github/github-mcp-server",
            )]),
        ),
        (
            "same bundled code",
            &with_notes,
            facts(
                "b",
                &[("github", github()), ("notes", bundled(0xab))],
                &base_tools,
            ),
            Coverage::Covered,
        ),
        (
            "other bundled code",
            &with_notes,
            facts(
                "b",
                &[("github", github()), ("notes", bundled(0xcd))],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerChanged,
                Some("notes"),
                None,
                None,
                "bundled code sha256:abababababab -> sha256:cdcdcdcdcdcd",
            )]),
        ),
        (
            "bundled server added",
            &base,
            facts(
                "b",
                &[("github", github()), ("notes", bundled(0xcd))],
                &base_tools,
            ),
            needs(vec![change(
                ChangeKind::ServerAdded,
                Some("notes"),
                None,
                None,
                "runs bundled code sha256:cdcdcdcdcdcd",
            )]),
        ),
        (
            "server removed",
            &base,
            facts("b", &[], &base_tools),
            Coverage::Covered,
        ),
        (
            "tools unreadable now",
            &base,
            facts("b", &base_servers, &[("review", SkillTools::Unreadable)]),
            needs(vec![change(
                ChangeKind::ToolsUnknown,
                None,
                Some("review"),
                None,
                "allowed-tools cannot be read",
            )]),
        ),
        (
            "tools unreadable before",
            &unreadable_before,
            facts("b", &base_servers, &[("review", entries(&["Bash(x)"]))]),
            needs(vec![change(
                ChangeKind::ToolAdded,
                None,
                Some("review"),
                Some("Bash(x)"),
                "pre-approves a new tool",
            )]),
        ),
    ];
    for (name, record, facts, expected) in rows {
        assert_eq!(coverage(Some(record), &facts), expected, "{name}");
    }
    assert_eq!(
        coverage(None, &facts("a", &base_servers, &base_tools)),
        Coverage::NotApproved
    );
}

#[test]
fn a_record_with_unknown_fields_reads_as_without_them() {
    let home = TempDir::new();
    let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
    let dirs = Dirs::from_env(&env).expect("dirs");
    let store = Store::open(&dirs).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = store_lock(&locks);
    let approvals = Approvals::open(&dirs).expect("open");
    let written = record(
        &[("github", connects("https://api.githubcopilot.com/mcp/"))],
        &[("review", entries(&["Bash(ls)"]))],
    );
    approvals.put(&lock, &written).expect("put");
    let before = approvals.get(&written.subject).expect("get");
    let file = std::fs::read_dir(dirs.data_dir().join("approvals/sources"))
        .expect("list")
        .next()
        .expect("one record")
        .expect("entry")
        .path();

    pandra_test_support::add_unknown_fields(&file, &[""]);

    assert_eq!(approvals.get(&written.subject).expect("get"), before);
}

/// A hook as the facts hold it: its digest and its summary.
fn hook(
    event: HookEvent,
    matcher: &str,
    run: HookRun,
    timeout: Option<u32>,
) -> (Digest, HookSummary) {
    let hook = Hook {
        event,
        matcher: Matcher::parse(matcher).expect("a matcher"),
        run,
        timeout,
    };
    let (runs, plugin) = match &hook.run {
        HookRun::File(path) => (path.to_string(), None),
        HookRun::Plugin { plugin, command } => (command.clone(), Some(plugin.to_string())),
    };
    let summary = HookSummary {
        event: event.as_str().to_owned(),
        matcher: hook.matcher.as_ref().map(|m| m.as_str().to_owned()),
        runs,
        plugin,
    };
    (hook.digest(), summary)
}

fn file(path: &str) -> HookRun {
    HookRun::File(PackagePath::try_new(path).expect("a package path"))
}

fn deny() -> (Digest, HookSummary) {
    hook(
        HookEvent::PreToolUse,
        "Bash",
        file("hooks/agents/reviewer/deny.sh"),
        None,
    )
}

fn hook_added(line: &str) -> ApprovalChange {
    ApprovalChange {
        hook: Some(line.to_owned()),
        ..change(ChangeKind::HookAdded, None, None, None, "adds a hook")
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one row per way a hook's approval changes"
)]
fn hooks_need_approval_when_added_or_their_files_change() {
    let dirs = |entries: &[(&str, &str)]| -> BTreeMap<String, Digest> {
        entries
            .iter()
            .map(|(path, content)| ((*path).to_owned(), digest(content)))
            .collect()
    };
    let approved = ApprovalRecord {
        hooks: vec![deny().0],
        hook_dirs: dirs(&[("hooks/agents/reviewer", "d1")]),
        ..record(&[], &[])
    };
    let facts = |revision: &str, hooks: Vec<(Digest, HookSummary)>, hook_dirs| ApprovalFacts {
        hooks,
        hook_dirs,
        ..facts(revision, &[], &[])
    };
    let format = hook(
        HookEvent::PostToolUse,
        "Edit|Write",
        file("hooks/agents/reviewer/format.sh"),
        None,
    );
    let plugin = hook(
        HookEvent::SessionStart,
        "",
        HookRun::Plugin {
            plugin: "ponytail".parse().expect("a namespace"),
            command: "node x.js".to_owned(),
        },
        None,
    );
    let reviewer = || dirs(&[("hooks/agents/reviewer", "d1")]);
    let rows: Vec<(&str, ApprovalFacts, Coverage)> = vec![
        (
            "same digest",
            facts("a", vec![deny()], reviewer()),
            Coverage::Approved,
        ),
        (
            "same hooks and directories, other digest",
            facts("b", vec![deny()], reviewer()),
            Coverage::Covered,
        ),
        (
            "a new hook",
            facts("b", vec![deny(), format], reviewer()),
            needs(vec![hook_added(
                "PostToolUse Edit|Write runs hooks/agents/reviewer/format.sh",
            )]),
        ),
        (
            "a repeated hook",
            facts("b", vec![deny(), deny()], reviewer()),
            needs(vec![hook_added(
                "PreToolUse Bash runs hooks/agents/reviewer/deny.sh",
            )]),
        ),
        (
            "a changed matcher",
            facts(
                "b",
                vec![hook(
                    HookEvent::PreToolUse,
                    "Bash|Read",
                    file("hooks/agents/reviewer/deny.sh"),
                    None,
                )],
                reviewer(),
            ),
            needs(vec![hook_added(
                "PreToolUse Bash|Read runs hooks/agents/reviewer/deny.sh",
            )]),
        ),
        (
            "a changed timeout",
            facts(
                "b",
                vec![hook(
                    HookEvent::PreToolUse,
                    "Bash",
                    file("hooks/agents/reviewer/deny.sh"),
                    Some(30),
                )],
                reviewer(),
            ),
            needs(vec![hook_added(
                "PreToolUse Bash runs hooks/agents/reviewer/deny.sh",
            )]),
        ),
        (
            "a changed file",
            facts("b", vec![deny()], dirs(&[("hooks/agents/reviewer", "d2")])),
            needs(vec![ApprovalChange {
                directory: Some("hooks/agents/reviewer".to_owned()),
                ..change(
                    ChangeKind::HookFilesChanged,
                    None,
                    None,
                    None,
                    "changes the files its hooks run",
                )
            }]),
        ),
        (
            "a new directory",
            facts(
                "b",
                vec![deny(), plugin],
                dirs(&[
                    ("hooks/agents/reviewer", "d1"),
                    ("hooks/plugins/ponytail", "p1"),
                ]),
            ),
            needs(vec![hook_added(
                "SessionStart runs node x.js (plugin ponytail)",
            )]),
        ),
        (
            "a removed hook and directory",
            facts("b", Vec::new(), BTreeMap::new()),
            Coverage::Covered,
        ),
    ];
    for (name, facts, expected) in rows {
        assert_eq!(coverage(Some(&approved), &facts), expected, "{name}");
    }
}

/// A record with `MAX_HOOKS` hooks, as many 64-byte plugin directories, and `tools` tools of a
/// skill, each a 1,000-byte entry.
fn large_record(tools: usize) -> ApprovalRecord {
    let entry = "T".repeat(1000);
    let skill_tools = entries(&vec![entry.as_str(); tools]);
    ApprovalRecord {
        hooks: (0..MAX_HOOKS)
            .map(|i| digest(&format!("hook {i}")))
            .collect(),
        hook_dirs: (0..MAX_HOOKS)
            .map(|i| {
                (
                    format!("hooks/plugins/{i:064}"),
                    digest(&format!("dir {i}")),
                )
            })
            .collect(),
        ..record(&[], &[("review", skill_tools)])
    }
}

/// The number of 1,000-byte tool entries that brings [`large_record`] within 1 KiB under the
/// record bound, as `to_vec_pretty` writes it; the record file adds its version, about 20 bytes.
fn tools_near_the_bound() -> usize {
    let len = |tools| {
        serde_json::to_vec_pretty(&large_record(tools))
            .expect("a record")
            .len()
    };
    let per_tool = len(2) - len(1);
    1 + (4 * 1024 * 1024 - 512 - len(1)) / per_tool
}

#[test]
fn a_record_with_the_most_hooks_reads_back() {
    let fixture = crate::common::StoreFixture::new();
    let approvals = fixture.open_approvals();
    let record = large_record(tools_near_the_bound());

    approvals.put(&fixture.lock(), &record).expect("put");

    assert_eq!(approvals.get(&record.subject).expect("get"), Some(record));
}

#[test]
fn a_record_past_the_bound_is_not_written() {
    let fixture = crate::common::StoreFixture::new();
    let approvals = fixture.open_approvals();
    let record = large_record(tools_near_the_bound() + 2);

    let result = approvals.put(&fixture.lock(), &record);

    assert!(
        matches!(&result, Err(StoreError::InvalidRecord { reason, .. })
            if reason == "it would be larger than 4194304 bytes"),
        "{result:?}"
    );
    assert_eq!(approvals.get(&record.subject).expect("get"), None);
}

/// The file of the approval of the source `identity`: the SHA-256 of its kind key.
fn source_file(data: &std::path::Path, identity: &Identity) -> std::path::PathBuf {
    let name = Digest::sha256(identity.kind_key().as_bytes()).hex();
    data.join(format!("approvals/sources/{name}.json"))
}

#[test]
fn an_approval_of_an_older_form_names_its_subject() {
    struct Row {
        name: &'static str,
        edit: fn(&mut serde_json::Value),
        /// The source whose file holds the edited record.
        filed_as: &'static str,
        older: bool,
    }
    let rows = [
        Row {
            name: "a time of an older form",
            edit: |value| value["approved_at"] = serde_json::json!(5),
            filed_as: "ghcr.io/acme/x",
            older: true,
        },
        Row {
            name: "in the file of another subject",
            edit: |value| value["approved_at"] = serde_json::json!(5),
            filed_as: "ghcr.io/acme/other",
            older: false,
        },
        Row {
            name: "a whole record in the file of another subject",
            edit: |_| {},
            filed_as: "ghcr.io/acme/other",
            older: false,
        },
        Row {
            name: "without its subject",
            edit: |value| {
                value["approved_at"] = serde_json::json!(5);
                value.as_object_mut().expect("an object").remove("subject");
            },
            filed_as: "ghcr.io/acme/x",
            older: false,
        },
    ];
    for row in rows {
        let fixture = crate::common::StoreFixture::new();
        let approvals = fixture.open_approvals();
        let written = record(&[], &[]);
        approvals.put(&fixture.lock(), &written).expect("put");
        let ApprovalSubject::Source(identity) = &written.subject else {
            panic!("a source approval");
        };
        let file = source_file(fixture.data_dir(), identity);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).expect("read")).expect("JSON");
        (row.edit)(&mut value);
        std::fs::remove_file(&file).expect("remove");
        let filed_as = ApprovalSubject::Source(Identity::Oci(row.filed_as.to_owned()));
        let ApprovalSubject::Source(filed_identity) = &filed_as else {
            unreachable!("built as a source");
        };
        let target = source_file(fixture.data_dir(), filed_identity);
        std::fs::write(&target, serde_json::to_vec(&value).expect("JSON")).expect("write");

        let expected = if row.older {
            Read::Older(target.clone(), OlderKind::Approval(written.subject.clone()))
        } else {
            Read::Damaged(target.clone(), StoreRecord::Approval)
        };
        assert_eq!(read_of(&approvals.get(&filed_as)), expected, "{}", row.name);
        if !row.older {
            let removed = approvals.remove(&fixture.lock(), &filed_as);
            assert_eq!(read_of(&removed), expected, "{}: the removal", row.name);
            assert!(target.exists(), "{}: the file stays", row.name);
        }
    }
}

#[test]
fn removing_an_approval_of_an_older_form_deletes_it() {
    let fixture = crate::common::StoreFixture::new();
    let approvals = fixture.open_approvals();
    let written = record(&[], &[]);
    approvals.put(&fixture.lock(), &written).expect("put");
    let ApprovalSubject::Source(identity) = &written.subject else {
        panic!("a source approval");
    };
    let file = source_file(fixture.data_dir(), identity);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).expect("read")).expect("JSON");
    value["approved_at"] = serde_json::json!(5);
    std::fs::write(&file, serde_json::to_vec(&value).expect("JSON")).expect("write");

    let removed = approvals
        .remove(&fixture.lock(), &written.subject)
        .expect("removed");

    assert_eq!(
        removed,
        Some(RemovedApproval::OlderForm(written.subject.clone()))
    );
    assert!(!file.exists(), "the record is deleted");
}
