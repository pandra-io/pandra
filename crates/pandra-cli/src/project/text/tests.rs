use pandra_ops::Coloring;
use pandra_protocol::{
    AddDocument, ComponentChange, ComponentKind, ComponentUpdate, LockfileChanges,
    LockfileVersions, McpAdded, McpMethodSource, McpUnsupported, SCHEMA_VERSION,
};

use super::{LockfileHeader, LockfileView, lockfile_text, mcp_text};

/// A digest of 64 copies of `byte`.
fn digest(byte: char) -> pandra_package::Digest {
    format!("sha256:{}", byte.to_string().repeat(64))
        .parse()
        .expect("a digest")
}

/// An update of the `component` named `name` from `old_source` to `source`, with nothing
/// else.
fn update(
    component: ComponentKind,
    name: Option<&str>,
    old_source: &str,
    source: &str,
) -> ComponentUpdate {
    ComponentUpdate {
        component,
        name: name.map(str::to_owned),
        index: None,
        source: source.to_owned(),
        old_source: old_source.to_owned(),
        old_ref: None,
        new_ref: None,
        old_version: None,
        new_version: None,
        old_method: None,
        new_method: None,
        old_revision: None,
        new_revision: None,
        old_digest: None,
        new_digest: None,
        hook: None,
    }
}

/// A Git skill `name` moved from commit `aaa...` to commit `bbb...`.
fn moved_skill(name: &str) -> ComponentUpdate {
    let source = format!("https://example.test/skills//skills/{name}");
    ComponentUpdate {
        old_revision: Some("a".repeat(40)),
        new_revision: Some("b".repeat(40)),
        ..update(ComponentKind::Skill, Some(name), &source, &source)
    }
}

/// The skill `name` pinned from the example repository.
fn pinned_skill(name: &str) -> ComponentChange {
    ComponentChange {
        component: ComponentKind::Skill,
        name: Some(name.to_owned()),
        index: None,
        source: format!("https://example.test/skills//skills/{name}"),
        revision: Some("c".repeat(40)),
        version: None,
        digest: Some(digest('c')),
        hook: None,
    }
}

/// A document of `pandra add` with `mcp`, `added`, `updated`, and `lockfile`.
fn add_document(
    mcp: Option<McpAdded>,
    added: Vec<ComponentChange>,
    updated: Vec<ComponentUpdate>,
    lockfile: LockfileChanges,
) -> AddDocument {
    AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added,
        updated,
        unchanged: Vec::new(),
        lockfile,
        skills: Vec::new(),
        plugins: Vec::new(),
        previous_unavailable: Vec::new(),
        base: None,
        mcp,
        plugin_command: None,
        warnings: Vec::new(),
    }
}

/// The lockfile changes of a written `pandra.lock`.
fn written(added: Vec<ComponentChange>, repinned: Vec<ComponentUpdate>) -> LockfileChanges {
    LockfileChanges {
        added,
        repinned,
        removed: Vec::new(),
        written: true,
        needed: true,
        version_rewritten: None,
    }
}

/// A minimal `McpAdded` record for `name` with optional fields unset.
fn mcp_added(name: &str) -> McpAdded {
    McpAdded {
        name: name.to_owned(),
        method: None,
        previous_method: None,
        method_source: None,
        runs: None,
        unsupported: Vec::new(),
        files: None,
        renamed_inputs: None,
    }
}

/// The text `pandra add` prints for `document`, without color.
fn add_text(document: &AddDocument) -> String {
    super::add_text(document, &[], None, Coloring::Off)
}

#[test]
fn the_method_line_names_the_host_after_user_information() {
    let mcp = McpAdded {
        method: Some("remote:https://trusted.example:x@other.example/mcp".to_owned()),
        method_source: Some(McpMethodSource::Only),
        ..mcp_added("notes")
    };
    let document = add_document(
        Some(mcp.clone()),
        Vec::new(),
        Vec::new(),
        LockfileChanges::default(),
    );

    assert_eq!(
        mcp_text(&document, &mcp, Coloring::Off).lines().next(),
        Some(
            "Method: remote, https://trusted.example:x@other.example/mcp (requests go to other.example), the only supported method"
        )
    );
}

#[test]
fn the_method_line_says_what_selected_the_method() {
    let rows = [
        (
            "the only supported method",
            McpMethodSource::Only,
            "Method: npm, @acme/notes (runs npx -y @acme/notes@1.0.0), the only supported method",
        ),
        (
            "--method",
            McpMethodSource::Flag,
            "Method: npm, @acme/notes (runs npx -y @acme/notes@1.0.0), given with --method",
        ),
        (
            "a pick on a terminal",
            McpMethodSource::Terminal,
            "Method: npm, @acme/notes (runs npx -y @acme/notes@1.0.0), chosen",
        ),
        (
            "kept by a re-add",
            McpMethodSource::Project,
            "Method: npm, @acme/notes (runs npx -y @acme/notes@1.0.0), already selected",
        ),
    ];
    for (label, source, expected) in rows {
        let mcp = McpAdded {
            method: Some("npm:@acme/notes".to_owned()),
            method_source: Some(source),
            runs: Some("npx -y @acme/notes@1.0.0".to_owned()),
            ..mcp_added("notes")
        };
        let document = add_document(
            Some(mcp.clone()),
            Vec::new(),
            Vec::new(),
            LockfileChanges::default(),
        );
        assert_eq!(
            mcp_text(&document, &mcp, Coloring::Off).lines().next(),
            Some(expected),
            "{label}"
        );
    }
}

#[test]
fn unsupported_lines_follow_only_a_method_pandra_chose() {
    let unsupported =
        "  Unsupported: mcpb https://example.test/notes.mcpb (registry type `mcpb` has no runner)";
    let rows = [
        (
            "the only supported method",
            McpMethodSource::Only,
            Some(unsupported),
        ),
        ("--method", McpMethodSource::Flag, None),
        ("a pick on a terminal", McpMethodSource::Terminal, None),
        ("kept by a re-add", McpMethodSource::Project, None),
    ];
    for (label, source, expected) in rows {
        let mcp = McpAdded {
            method: Some("npm:@acme/notes".to_owned()),
            method_source: Some(source),
            runs: Some("npx -y @acme/notes@1.0.0".to_owned()),
            unsupported: vec![McpUnsupported {
                method: "mcpb:https://example.test/notes.mcpb".to_owned(),
                reasons: vec!["registry type `mcpb` has no runner".to_owned()],
            }],
            ..mcp_added("notes")
        };
        let document = add_document(
            Some(mcp.clone()),
            Vec::new(),
            Vec::new(),
            LockfileChanges::default(),
        );
        let text = mcp_text(&document, &mcp, Coloring::Off);
        assert_eq!(
            text.lines().find(|line| line.contains("Unsupported:")),
            expected,
            "{label}"
        );
    }
}

#[test]
fn an_update_shown_by_add_is_left_out_of_the_lockfile_lines() {
    let document = add_document(
        None,
        Vec::new(),
        vec![moved_skill("tdd")],
        written(Vec::new(), vec![moved_skill("tdd"), moved_skill("lint")]),
    );

    assert_eq!(
        add_text(&document),
        "Updated `[skills.tdd]`\n    source  https://example.test/skills//skills/tdd\n  - commit  aaaaaaaaaaaa\n  + commit  bbbbbbbbbbbb\nUpdated pandra.lock\n  pinned again skill lint\n      source  https://example.test/skills//skills/lint\n    - commit  aaaaaaaaaaaa\n    + commit  bbbbbbbbbbbb\n"
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one document per kind of stale pin")]
fn a_pin_the_table_s_block_does_not_show_is_listed() {
    let stale_base = add_document(
        None,
        Vec::new(),
        vec![update(ComponentKind::Base, None, "../base", "../other")],
        LockfileChanges {
            removed: vec![ComponentChange {
                component: ComponentKind::Base,
                name: None,
                index: None,
                source: "r.test/a:1.2.0".to_owned(),
                revision: None,
                version: None,
                digest: Some(digest('1')),
                hook: None,
            }],
            ..written(Vec::new(), Vec::new())
        },
    );
    let one_line = ComponentUpdate {
        old_version: Some("1.4.0".to_owned()),
        new_version: Some("1.4.0".to_owned()),
        new_digest: Some(digest('2')),
        ..update(
            ComponentKind::McpServer,
            Some("x"),
            "io.github/x",
            "io.github/x",
        )
    };
    let first_pin = ComponentChange {
        component: ComponentKind::McpServer,
        name: Some("x".to_owned()),
        index: None,
        source: "io.github/x".to_owned(),
        revision: None,
        version: Some("1.4.0".to_owned()),
        digest: Some(digest('2')),
        hook: None,
    };
    let one_line = add_document(
        Some(mcp_added("x")),
        Vec::new(),
        vec![one_line],
        written(vec![first_pin], Vec::new()),
    );
    let moved_base = ComponentUpdate {
        new_digest: Some(digest('3')),
        ..update(
            ComponentKind::Base,
            None,
            "r.test/b:1.0.0",
            "r.test/c:1.0.0",
        )
    };
    let stale_repin = add_document(
        None,
        Vec::new(),
        vec![moved_base],
        written(
            Vec::new(),
            vec![ComponentUpdate {
                old_digest: Some(digest('1')),
                new_digest: Some(digest('3')),
                ..update(
                    ComponentKind::Base,
                    None,
                    "r.test/a:1.2.0",
                    "r.test/c:1.0.0",
                )
            }],
        ),
    );
    let skill = |old_ref: &str, new_ref: &str| ComponentUpdate {
        old_ref: Some(old_ref.to_owned()),
        new_ref: Some(new_ref.to_owned()),
        new_revision: Some("a".repeat(40)),
        ..moved_skill("tdd")
    };
    let stale_ref = add_document(
        None,
        Vec::new(),
        vec![skill("refs/heads/main", "refs/tags/v2")],
        written(Vec::new(), vec![skill("refs/tags/v1", "refs/tags/v2")]),
    );
    let rows = [
        (
            "a stale ref pinned again at the same commit",
            stale_ref,
            "Updated `[skills.tdd]`\n    source  https://example.test/skills//skills/tdd\n    commit  aaaaaaaaaaaa\n  - ref     branch main\n  + ref     tag v2\nUpdated pandra.lock\n  pinned again skill tdd\n      source  https://example.test/skills//skills/tdd\n      commit  aaaaaaaaaaaa\n    - ref     tag v1\n    + ref     tag v2\n",
        ),
        (
            "a stale pin pinned again",
            stale_repin,
            "Updated `[base]`\n  - source  r.test/b:1.0.0\n  + source  r.test/c:1.0.0\n  + digest  sha256:333333333333\nUpdated pandra.lock\n  pinned again base\n    - source  r.test/a:1.2.0\n    - digest  sha256:111111111111\n    + source  r.test/c:1.0.0\n    + digest  sha256:333333333333\n",
        ),
        (
            "a stale pin of another source",
            stale_base,
            "Updated `[base]`\n  - source  ../base\n  + source  ../other\nUpdated pandra.lock\n  removed base from r.test/a:1.2.0 (sha256:111111111111)\n",
        ),
        (
            "a first pin beside a one-line update",
            one_line,
            "Updated `[mcp-servers.x]`.\nUpdated pandra.lock\n  pinned MCP server x from io.github/x 1.4.0\n",
        ),
    ];
    for (name, document, expected) in rows {
        assert_eq!(add_text(&document), expected, "{name}");
    }
}

#[test]
fn a_table_whose_source_changed_is_a_diff_not_a_key_change() {
    let base = ComponentUpdate {
        old_digest: Some(digest('1')),
        new_digest: Some(digest('2')),
        ..update(
            ComponentKind::Base,
            None,
            "r.test/a:1.2.0",
            "r.test/b:1.2.0",
        )
    };
    let document = add_document(
        None,
        Vec::new(),
        vec![base],
        written(Vec::new(), Vec::new()),
    );

    assert_eq!(
        add_text(&document),
        "Updated `[base]`\n  - source  r.test/a:1.2.0\n  - digest  sha256:111111111111\n  + source  r.test/b:1.2.0\n  + digest  sha256:222222222222\nUpdated pandra.lock\n"
    );
}

#[test]
fn a_table_that_changed_other_keys_is_one_line() {
    let plugin = moved_skill("tools");
    let plugin = ComponentUpdate {
        component: ComponentKind::Plugin,
        new_revision: plugin.old_revision.clone(),
        ..plugin
    };
    let document = add_document(
        None,
        Vec::new(),
        vec![plugin],
        written(Vec::new(), Vec::new()),
    );

    assert_eq!(
        add_text(&document),
        "Updated `[plugins.tools]`.\nUpdated pandra.lock\n"
    );
}

#[test]
fn a_changed_method_is_a_field_of_the_diff() {
    let server = ComponentUpdate {
        old_version: Some("1.3.0".to_owned()),
        new_version: Some("1.4.0".to_owned()),
        old_method: Some("remote:https://a.example/mcp".to_owned()),
        new_method: Some("remote:https://b.example/mcp".to_owned()),
        ..update(
            ComponentKind::McpServer,
            Some("notes"),
            "io.github.acme/notes",
            "io.github.acme/notes",
        )
    };
    let document = add_document(
        Some(mcp_added("notes")),
        Vec::new(),
        vec![server],
        written(Vec::new(), Vec::new()),
    );

    assert_eq!(
        add_text(&document),
        "Updated `[mcp-servers.notes]`\n    source   io.github.acme/notes\n  - version  1.3.0\n  - method   remote:https://a.example/mcp\n  + version  1.4.0\n  + method   remote:https://b.example/mcp\nUpdated pandra.lock\n"
    );
}

#[test]
fn a_skill_added_beside_one_updated_names_the_lockfile_once() {
    let document = add_document(
        None,
        vec![pinned_skill("a")],
        vec![moved_skill("b")],
        written(vec![pinned_skill("a"), pinned_skill("c")], Vec::new()),
    );

    assert_eq!(
        add_text(&document),
        "Added `[skills.a]` to pandra.toml.\nUpdated `[skills.b]`\n    source  https://example.test/skills//skills/b\n  - commit  aaaaaaaaaaaa\n  + commit  bbbbbbbbbbbb\nUpdated pandra.lock\n  pinned skill a from https://example.test/skills//skills/a (commit cccccccccccc)\n  pinned skill c from https://example.test/skills//skills/c (commit cccccccccccc)\n"
    );
}

#[test]
fn the_rewrite_line_follows_the_entries() {
    let rewritten = Some(LockfileVersions {
        found: 0,
        current: 1,
    });
    let rows = [
        (
            "the rewrite alone",
            LockfileChanges {
                version_rewritten: rewritten.clone(),
                ..written(Vec::new(), Vec::new())
            },
            LockfileHeader::Shown,
            "Rewrote pandra.lock at version 1, keeping every pin\n",
        ),
        (
            "the rewrite and an added skill",
            LockfileChanges {
                version_rewritten: rewritten.clone(),
                ..written(vec![pinned_skill("tdd")], Vec::new())
            },
            LockfileHeader::Shown,
            "Updated pandra.lock\n  pinned skill tdd from https://example.test/skills//skills/tdd (commit cccccccccccc)\nRewrote pandra.lock at version 1, keeping every pin\n",
        ),
        (
            "the rewrite and a removed skill, the header already said",
            LockfileChanges {
                removed: vec![pinned_skill("lint")],
                version_rewritten: rewritten,
                ..written(Vec::new(), Vec::new())
            },
            LockfileHeader::AlreadySaid,
            "  removed skill lint from https://example.test/skills//skills/lint (commit cccccccccccc)\nRewrote pandra.lock at version 1, keeping every pin\n",
        ),
        (
            "no rewrite",
            written(vec![pinned_skill("tdd")], Vec::new()),
            LockfileHeader::Shown,
            "Updated pandra.lock\n  pinned skill tdd from https://example.test/skills//skills/tdd (commit cccccccccccc)\n",
        ),
    ];
    for (label, changes, header, expected) in rows {
        let view = LockfileView {
            header,
            shown: &[],
            coloring: Coloring::Off,
        };
        assert_eq!(lockfile_text(&changes, &view), expected, "{label}");
    }
}
