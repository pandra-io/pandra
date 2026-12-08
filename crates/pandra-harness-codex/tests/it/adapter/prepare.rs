//! The home a run prepares: its `config.toml` by features, settings, and instructions, and the
//! layout of a package's files.

use super::*;

/// A package `reviewer` with instructions and the skill `review`.
fn package() -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "skills": ["review"],
    }))
    .expect("manifest");
    let files = [
        ("agent.json", manifest),
        ("instructions.md", b"Review \"the\" change.\n".to_vec()),
        (
            "skills/review/SKILL.md",
            b"---\nname: review\ndescription: d\n---\nbody\n".to_vec(),
        ),
    ];
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    Package::from_tree(tree).expect("package")
}

/// The instructions a run passes, which differ from the package's file: the adapter writes what
/// it is given.
const GIVEN: &[u8] = b"Be brief.\n\nReview \"the\" change.\n";

/// The home's `config.toml` and the preparation for `features`, `settings`, and instructions in
/// the mode `instructions`, with the text [`GIVEN`].
fn prepared(
    features: &[&str],
    settings: &BTreeMap<String, Value>,
    instructions: Option<InstructionsMode>,
) -> (String, Preparation) {
    let package = package();
    let skills = prepare_skills(&package).expect("skills");
    let features: Vec<String> = features.iter().map(|f| (*f).to_owned()).collect();
    let prepared = CODEX
        .prepare(&PrepareInput {
            harness_settings: settings,
            features: &features,
            instructions: instructions.map(|mode| Instructions {
                text: Cow::Borrowed(GIVEN),
                mode,
            }),
            ..PrepareInput::test(&package, &skills)
        })
        .expect("prepared");
    let config = prepared
        .home
        .iter()
        .find_map(|entry| match entry {
            HomeEntry::File { path, contents, .. } if path == "config.toml" => {
                Some(String::from_utf8(contents.clone()).expect("UTF-8"))
            }
            _ => None,
        })
        .expect("the home has config.toml");
    (config, prepared)
}

/// A row of `prepared_config_by_features`: its name, the features, the settings, the
/// instructions, and the `config.toml` expected.
type ConfigRow<'a> = (
    &'a str,
    &'a [&'a str],
    &'a BTreeMap<String, Value>,
    Option<InstructionsMode>,
    &'a str,
);

#[test]
fn prepared_config_by_features() {
    let none = BTreeMap::new();
    let analytics: BTreeMap<String, Value> =
        BTreeMap::from([("analytics".to_owned(), json!({ "enabled": false }))]);
    let all = ["account-connectors", "account-plugins", "login-shell"];
    let rows: [ConfigRow<'_>; 5] = [
        ("no features", &[], &none, None, NO_FEATURES),
        ("all features", &all, &none, None, ALL_FEATURES),
        ("a setting merged", &[], &analytics, None, SETTING_MERGED),
        (
            "instructions appended",
            &[],
            &none,
            Some(InstructionsMode::Append),
            APPENDED,
        ),
        (
            "instructions replaced",
            &[],
            &none,
            Some(InstructionsMode::Replace),
            REPLACED,
        ),
    ];
    for (name, features, settings, instructions, want) in rows {
        let (config, _) = prepared(features, settings, instructions);
        assert_eq!(config, want, "{name}");
    }
}

#[test]
fn each_feature_turns_on_its_own_keys() {
    let (config, _) = prepared(&["account-connectors"], &BTreeMap::new(), None);

    assert_eq!(config, ACCOUNT_CONNECTORS_ONLY);
}

#[test]
fn settings_in_pandras_tables_are_kept() {
    let settings: BTreeMap<String, Value> = BTreeMap::from([
        ("features".to_owned(), json!({ "web_search_request": true })),
        ("history".to_owned(), json!({ "max_bytes": 1000 })),
    ]);

    let (config, _) = prepared(&[], &settings, None);

    assert_eq!(config, SETTINGS_IN_PANDRAS_TABLES);
}

#[test]
fn the_home_config_is_the_users_alone() {
    let (_, prepared) = prepared(&[], &BTreeMap::new(), None);

    let mode = prepared.home.iter().find_map(|entry| match entry {
        HomeEntry::File { path, mode, .. } if path == "config.toml" => Some(*mode),
        _ => None,
    });
    assert_eq!(mode, Some(0o600));
}

#[test]
fn preparation_layout_with_namespaces() {
    // `plugin-x` is a skill and `x` a namespace: their home paths differ in `-` and `_`.
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "namespaces": {"superpowers": ["brainstorming"], "x": ["commit"]},
        "skills": ["brainstorming", "commit", "plugin-x", "review"],
    }))
    .expect("manifest");
    let skill_md = |name: &str| format!("---\nname: {name}\ndescription: d\n---\n").into_bytes();
    let files = [
        ("agent.json", manifest),
        ("skills/brainstorming/SKILL.md", skill_md("brainstorming")),
        ("skills/commit/SKILL.md", skill_md("commit")),
        ("skills/plugin-x/SKILL.md", skill_md("plugin-x")),
        ("skills/review/SKILL.md", skill_md("review")),
    ];
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    let package = Package::from_tree(tree).expect("package");
    let mut skills = prepare_skills(&package).expect("skills");
    // A run adds Pandra's own skill; it is in no manifest.
    skills
        .add(
            "pandra".parse().expect("a skill name"),
            &[("SKILL.md", &skill_md("pandra"))],
        )
        .expect("added");

    let prepared = CODEX
        .prepare(&PrepareInput::test(&package, &skills))
        .expect("prepared");

    let link = |path: &str, target: &str| HomeEntry::Link {
        path: path.to_owned(),
        target: RoleRef {
            role: FileRole::Generation,
            path: target.to_owned(),
        },
    };
    // A plugin folder is linked whole: Codex finds a plugin's manifest only above a skill's
    // resolved path, so a link to one skill inside the folder would lose the namespace.
    let skill_links: Vec<&HomeEntry> = prepared
        .home
        .iter()
        .filter(
            |entry| matches!(entry, HomeEntry::Link { path, .. } if path.starts_with("skills/")),
        )
        .collect();
    assert_eq!(
        skill_links,
        [
            &link("skills/plugin-x", "skills/plugin-x"),
            &link("skills/review", "skills/review"),
            &link("skills/pandra", "skills/pandra"),
            &link("skills/plugin_superpowers", "plugins/superpowers"),
            &link("skills/plugin_x", "plugins/x"),
        ]
    );
}

#[test]
fn replaced_instructions_are_linked_from_the_generation() {
    let (_, prepared) = prepared(&[], &BTreeMap::new(), Some(InstructionsMode::Replace));

    let links: Vec<(&str, &str)> = prepared
        .home
        .iter()
        .filter_map(|entry| match entry {
            HomeEntry::Link { path, target } => Some((path.as_str(), target.path.as_str())),
            HomeEntry::File { .. } => None,
        })
        .collect();
    assert_eq!(
        links,
        [
            ("instructions.md", "instructions.md"),
            ("skills/review", "skills/review")
        ]
    );
    let instructions = prepared
        .generation
        .file("instructions.md")
        .expect("in the generation");
    assert_eq!(instructions.contents(), GIVEN);
    assert_eq!(
        prepared.settings.get("instructions_mode"),
        Some(&json!("replace")),
        "the two modes are two environments"
    );
}

/// The home's `config.toml` without features, settings, or instructions.
const NO_FEATURES: &str = r#"project_doc_max_bytes = 0
allow_login_shell = false
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"

[history]
persistence = "none"

[features]
apps = false
tool_suggest = false
remote_plugin = false
plugins = false
plugin_discovery_prefetch = false
skill_mcp_dependency_install = false
memories = false
"#;

/// With every feature.
const ALL_FEATURES: &str = r#"project_doc_max_bytes = 0
allow_login_shell = true
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"

[history]
persistence = "none"

[features]
apps = true
tool_suggest = true
remote_plugin = true
plugins = true
plugin_discovery_prefetch = true
skill_mcp_dependency_install = false
memories = false
"#;

/// With the user's `analytics.enabled = false`, which comes first, as an inline table.
const SETTING_MERGED: &str = r#"analytics = { enabled = false }
project_doc_max_bytes = 0
allow_login_shell = false
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"

[history]
persistence = "none"

[features]
apps = false
tool_suggest = false
remote_plugin = false
plugins = false
plugin_discovery_prefetch = false
skill_mcp_dependency_install = false
memories = false
"#;

/// With the package's instructions appended to Codex's.
const APPENDED: &str = r#"project_doc_max_bytes = 0
allow_login_shell = false
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"
developer_instructions = """
Be brief.

Review "the" change.
"""

[history]
persistence = "none"

[features]
apps = false
tool_suggest = false
remote_plugin = false
plugins = false
plugin_discovery_prefetch = false
skill_mcp_dependency_install = false
memories = false
"#;

/// With the package's instructions in place of Codex's.
const REPLACED: &str = r#"project_doc_max_bytes = 0
allow_login_shell = false
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"
model_instructions_file = "instructions.md"

[history]
persistence = "none"

[features]
apps = false
tool_suggest = false
remote_plugin = false
plugins = false
plugin_discovery_prefetch = false
skill_mcp_dependency_install = false
memories = false
"#;

/// With `account-connectors` alone: its two keys, nothing else.
const ACCOUNT_CONNECTORS_ONLY: &str = r#"project_doc_max_bytes = 0
allow_login_shell = false
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"

[history]
persistence = "none"

[features]
apps = true
tool_suggest = true
remote_plugin = false
plugins = false
plugin_discovery_prefetch = false
skill_mcp_dependency_install = false
memories = false
"#;

/// With the user's `features.web_search_request` and `history.max_bytes`, which stay beside
/// Pandra's keys.
const SETTINGS_IN_PANDRAS_TABLES: &str = r#"project_doc_max_bytes = 0
allow_login_shell = false
check_for_update_on_startup = false
mcp_oauth_credentials_store = "file"
cli_auth_credentials_store = "file"

[features]
web_search_request = true
apps = false
tool_suggest = false
remote_plugin = false
plugins = false
plugin_discovery_prefetch = false
skill_mcp_dependency_install = false
memories = false

[history]
max_bytes = 1000
persistence = "none"
"#;

/// The `hooks` table of the home's `config.toml` and its `hooks.json`, for `hooks`.
fn prepared_hooks(hooks: &[Hook]) -> (Option<Value>, Value) {
    let package = package();
    let skills = prepare_skills(&package).expect("skills");
    let prepared = CODEX
        .prepare(&PrepareInput {
            hooks,
            ..PrepareInput::test(&package, &skills)
        })
        .expect("prepared");
    let file = |name: &str| {
        prepared
            .home
            .iter()
            .find_map(|entry| match entry {
                HomeEntry::File { path, contents, .. } if path == name => {
                    Some(String::from_utf8(contents.clone()).expect("UTF-8"))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("the home has {name}"))
    };
    let config: Value = toml_edit::de::from_str(&file("config.toml")).expect("TOML");
    let hooks_json: Value = serde_json::from_str(&file("hooks.json")).expect("JSON");
    (config.get("hooks").cloned(), hooks_json)
}

#[test]
fn the_home_config_holds_the_hooks() {
    let hooks = package_hooks(json!([
        {"event": "PreToolUse", "matcher": "Edit|Write", "path": "hooks/agents/reviewer/guard.sh"},
        {"event": "PreToolUse", "matcher": "^a\"b\\\\c", "plugin": "p", "command": "x", "timeout": 5},
        {"event": "Stop", "path": "hooks/agents/reviewer/stop.sh"},
    ]));
    let handler = |run: u32, timeout: u32| {
        json!([{
            "type": "command",
            "command": format!("\"$CODEX_HOME/pandra-hooks/run/{run}\""),
            "timeout": timeout,
        }])
    };
    let rows: [(&str, &[Hook], Option<Value>); 2] = [
        (
            "hooks",
            &hooks,
            Some(json!({
                "PreToolUse": [
                    {"matcher": "Edit|Write", "hooks": handler(1, 600)},
                    {"matcher": "^a\"b\\\\c", "hooks": handler(2, 5)},
                ],
                "Stop": [{"hooks": handler(3, 600)}],
            })),
        ),
        ("no hooks", &[], None),
    ];
    for (name, hooks, want) in rows {
        let (table, hooks_json) = prepared_hooks(hooks);
        assert_eq!(table, want, "{name}");
        assert_eq!(hooks_json, json!({"hooks": {}}), "{name}");
    }
}
