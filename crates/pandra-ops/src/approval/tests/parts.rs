//! The approval's parts, which the message prints and a frontend reads one by one.

use pandra_package::{Digest, Manifest};
use pandra_protocol::{ApprovalChange, ApprovalSummary, Backend, ChangeKind, Identity};
use pandra_state::ApprovalSubject;
use serde_json::json;

use super::{REVIEW_MD, npm, package, remote};
use crate::approval::question::{approval_message, approval_view};
use crate::approval::text::{SummaryPart, summary_parts};
use crate::approval::{ConfiguredPolicy, approval_summary};

/// What the message says of each marked field and of each change.
const MARKERS: [&str; 8] = [
    "description-marker",
    "lint, review",
    "lint: Read; review: Bash(git diff:*)",
    "review: hooks",
    "search-key-marker",
    "own-secret-marker",
    "server search was added (https://search.example.com/mcp)",
    "this update lets skill lint run Read without asking",
];

/// A change of `kind` whose words are `detail`.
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

/// A summary whose every shown field holds a marker of its own: a description, two skills, two
/// pre-approved tools, a removed item, two servers, a server's secret, and the agent's own.
fn marked_summary() -> (ApprovalSummary, Digest) {
    let search = remote(
        "https://search.example.com/mcp",
        &json!({"headers": [{"name": "Authorization", "value": "{token}", "variables": {
            "token": {"description": "search-key-marker", "isRequired": true, "isSecret": true}
        }}]}),
    );
    let manifest: Manifest = serde_json::from_value(json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "description": "description-marker",
        "skills": ["lint", "review"],
        "mcpServers": {"notes": npm("@acme/notes", "1.0.0"), "search": search},
        "env": {"GH_TOKEN": {"description": "own-secret-marker", "isSecret": true}},
    }))
    .expect("a manifest");
    let lint = "---\nname: lint\ndescription: Lints\nallowed-tools: Read\n---\n# Lint\n";
    let package = package(
        &manifest,
        &[
            ("skills/review/SKILL.md", REVIEW_MD),
            ("skills/lint/SKILL.md", lint),
        ],
    );
    let digest = Digest::sha256(b"package");
    let summary = approval_summary(&package, &digest, "ghcr.io/acme/reviewer:1.2.0", None);
    (summary, digest)
}

/// Every item `parts` shows: each row's items, and each server's name and its rows' items.
fn shown_items(parts: &[SummaryPart]) -> Vec<String> {
    parts
        .iter()
        .flat_map(|part| match part {
            SummaryPart::Row { items, .. } => items.clone(),
            SummaryPart::Servers(blocks) => blocks
                .iter()
                .flat_map(|block| {
                    std::iter::once(block.name.clone())
                        .chain(block.rows.shown().into_iter().flat_map(|row| row.items))
                })
                .collect(),
        })
        .collect()
}

/// The items of each row of `parts` whose label is among `labels`.
fn items_of<'p>(parts: &'p [SummaryPart], labels: &[&str]) -> Vec<&'p [String]> {
    parts
        .iter()
        .filter_map(|part| match part {
            SummaryPart::Row { label, items, .. } if labels.contains(label) => {
                Some(items.as_slice())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn every_part_reaches_the_message() {
    let (summary, digest) = marked_summary();
    let changes = vec![
        change(
            ChangeKind::ServerAdded,
            Some("search"),
            None,
            None,
            "https://search.example.com/mcp",
        ),
        change(
            ChangeKind::ToolAdded,
            None,
            Some("lint"),
            Some("Read"),
            "Read",
        ),
    ];
    let source = ApprovalSubject::Source(Identity::Oci("ghcr.io/acme/reviewer".to_owned()));
    let file = ApprovalSubject::Digest(digest);
    let labels = |policy: &[&'static str]| {
        let mut labels = vec![
            "Description:",
            "Skills:",
            "Pre-approved tools:",
            "Removed from skills:",
            "MCP servers:",
            "Secrets requested:",
            "Runs on:",
        ];
        labels.extend(policy);
        labels
    };
    // (row, subject, backend, the source shown, whether later revisions are covered, labels)
    let rows = [
        (
            "a source on the host",
            &source,
            Backend::Host,
            "ghcr.io/acme/reviewer",
            true,
            labels(&["Policy:"]),
        ),
        (
            "a package file in a VM",
            &file,
            Backend::Vm,
            "./reviewer.agent.tar",
            false,
            labels(&[]),
        ),
    ];
    for (row, subject, backend, shown, later, expected) in rows {
        let view = approval_view(
            changes.clone(),
            (subject, "./reviewer.agent.tar"),
            &digest,
            summary.clone(),
            (backend, ConfiguredPolicy::Set),
        );
        let message = approval_message(&view);
        let parts = summary_parts(&view.summary, view.backend, view.policy);

        assert_eq!(
            (view.source.as_str(), view.later_revisions),
            (shown, later),
            "{row}"
        );
        let found: Vec<&str> = parts
            .iter()
            .map(|part| match part {
                SummaryPart::Row { label, .. } => *label,
                SummaryPart::Servers(_) => "MCP servers:",
            })
            .collect();
        assert_eq!(found, expected, "{row}");
        let entries = items_of(&parts, &["Skills:", "Pre-approved tools:"]);
        assert_eq!(
            entries,
            [
                ["lint", "review"].map(str::to_owned).as_slice(),
                ["lint: Read", "review: Bash(git diff:*)"]
                    .map(str::to_owned)
                    .as_slice(),
            ],
            "{row}: each entry an item of its own"
        );
        let items = shown_items(&parts);
        for item in &items {
            assert!(
                message.contains(item.as_str()),
                "{row}: {item} in {message}"
            );
        }
        for marker in MARKERS {
            assert!(message.contains(marker), "{row}: {marker} in {message}");
        }
    }
}
