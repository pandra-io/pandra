//! The Antigravity CLI adapter: how a package becomes `agy`'s files.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use pandra_harness::{
    Adapter, FileRole, HarnessVersion, HomeEntry, Instructions, Preparation, PrepareError,
    PrepareInput, PreparedSkills, RoleRef, VersionProblem, prepare_skills,
};
use pandra_harness_antigravity::Antigravity;
use pandra_package::{FileMode, Node, Package, PackagePath, SkillRef, Tree, to_canonical_vec};
use pandra_protocol::{InstructionsMode, InteractionMode};
use serde_json::{Value, json};

mod tui;

/// `agy --version` prints a bare version, and the adapter supports 1.5.24 and later.
#[test]
fn parses_agy_versions() {
    let agy = Antigravity::new();
    let supported = agy.parse_version(b"1.5.24\n").expect("a bare version");
    assert_eq!(supported, HarnessVersion::new(1, 5, 24));
    assert_eq!(agy.version_policy().check(&supported), Ok(()));
    assert!(
        agy.parse_version(b"Claude Code 2.1.285\n").is_err(),
        "another program's version"
    );
    let old = agy.parse_version(b"1.5.23\n").expect("a bare version");
    assert_eq!(
        agy.version_policy().check(&old),
        Err(VersionProblem::TooOld {
            lower_bound: HarnessVersion::new(1, 5, 24)
        })
    );
}

/// The front matter each rule file of a TUI run starts with.
const FRONT_MATTER: &str = "---\ntrigger: always_on\n---\n";

/// A package with the skill `review` and the skill `brainstorming` of the plugin `superpowers`.
fn package() -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "namespaces": {"superpowers": ["brainstorming"]},
        "skills": ["brainstorming", "review"],
    }))
    .expect("manifest");
    let skill_md = |name: &str| format!("---\nname: {name}\ndescription: d\n---\n").into_bytes();
    let mut tree = Tree::new();
    for (path, contents) in [
        ("agent.json", manifest),
        ("skills/brainstorming/SKILL.md", skill_md("brainstorming")),
        ("skills/review/SKILL.md", skill_md("review")),
    ] {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    Package::from_tree(tree).expect("package")
}

fn prepare(text: Option<&[u8]>, settings: &BTreeMap<String, Value>) -> Preparation {
    let package = package();
    let skills = prepare_skills(&package).expect("skills");
    Antigravity::new()
        .prepare(&PrepareInput {
            harness_settings: settings,
            instructions: text.map(|text| Instructions {
                text: Cow::Borrowed(text),
                mode: InstructionsMode::Append,
            }),
            ..PrepareInput::test(&package, &skills)
        })
        .expect("prepared")
}

/// Prepares `package`, whose skills are `skills`, with no instructions or settings.
fn without_instructions(
    package: &Package,
    skills: &PreparedSkills,
) -> Result<Preparation, PrepareError> {
    Antigravity::new().prepare(&PrepareInput::test(package, skills))
}

fn contents<'a>(prepared: &'a Preparation, path: &str) -> &'a [u8] {
    prepared
        .generation
        .file(path)
        .unwrap_or_else(|| panic!("{path} is not a file of the generation"))
        .contents()
}

/// Instructions of about 50,000 bytes in lines of different lengths, with a multi-byte character
/// in each.
fn long_instructions() -> String {
    let mut text = String::new();
    let mut n = 0;
    while text.len() < 50_000 {
        writeln!(text, "Rule {n}: keep \u{e9}tat {}", "x".repeat(n % 97))
            .expect("writing to a string");
        n += 1;
    }
    text
}

#[test]
fn instructions_split_into_rule_files_and_stay_whole_for_acp() {
    let text = long_instructions();
    let prepared = prepare(Some(text.as_bytes()), &BTreeMap::new());

    assert_eq!(contents(&prepared, "instructions.md"), text.as_bytes());
    let rules: Vec<&str> = prepared
        .generation
        .iter()
        .map(|(path, _)| path.as_str())
        .filter(|path| path.starts_with("rules/"))
        .collect();
    assert_eq!(
        rules,
        [
            "rules/pandra-1.md",
            "rules/pandra-2.md",
            "rules/pandra-3.md"
        ]
    );
    let mut joined = Vec::new();
    for rule in rules {
        let file = contents(&prepared, rule);
        assert!(file.len() <= 24_000, "{rule} holds {} bytes", file.len());
        let body = file
            .strip_prefix(FRONT_MATTER.as_bytes())
            .unwrap_or_else(|| panic!("{rule} lacks the front matter"));
        assert!(body.ends_with(b"\n"), "{rule} is not cut at a line end");
        joined.extend_from_slice(body);
    }
    assert_eq!(String::from_utf8(joined).expect("UTF-8"), text);
    assert!(matches!(
        prepared.generation.get("no-rules"),
        Some(Node::Directory)
    ));
}

#[test]
fn a_line_over_the_limit_is_cut_at_a_character_boundary() {
    // 30,000 bytes of two-byte characters with no line end: the cut falls inside one unless it
    // backs off.
    let text = "\u{e9}".repeat(15_000);
    let prepared = prepare(Some(text.as_bytes()), &BTreeMap::new());

    let mut joined = String::new();
    for rule in ["rules/pandra-1.md", "rules/pandra-2.md"] {
        let file = contents(&prepared, rule);
        assert!(file.len() <= 24_000, "{rule} holds {} bytes", file.len());
        let body = std::str::from_utf8(&file[FRONT_MATTER.len()..]).expect("UTF-8");
        joined.push_str(body);
    }
    assert_eq!(joined, text);
    assert!(prepared.generation.get("rules/pandra-3.md").is_none());
}

#[test]
fn ten_rule_files_keep_their_order_in_byte_order() {
    // Ten files: `pandra-10.md` would sort before `pandra-2.md`.
    let line = format!("{}\n", "y".repeat(999));
    let text = line.repeat(230);
    let prepared = prepare(Some(text.as_bytes()), &BTreeMap::new());

    let rules: Vec<&str> = prepared
        .generation
        .iter()
        .map(|(path, _)| path.as_str())
        .filter(|path| path.starts_with("rules/"))
        .collect();
    assert_eq!(rules.len(), 10, "{rules:?}");
    assert_eq!(rules.first(), Some(&"rules/pandra-01.md"));
    assert_eq!(rules.last(), Some(&"rules/pandra-10.md"));
}

#[test]
fn a_plugin_folder_gains_antigravity_s_manifest() {
    let prepared = prepare(None, &BTreeMap::new());

    assert_eq!(
        contents(
            &prepared,
            "plugins/superpowers/.antigravity-plugin/plugin.json"
        ),
        br#"{"name":"superpowers"}"#
    );
    assert_eq!(
        contents(&prepared, "plugins/superpowers/.claude-plugin/plugin.json"),
        br#"{"name":"superpowers"}"#
    );
    assert!(prepared.generation.get("rules").is_none());
    assert!(prepared.generation.get("instructions.md").is_none());
}

/// The skills without a namespace are in Pandra's own plugin folder, which `agy` lists as
/// `pandra:<skill>`, so no workspace skill shares a name with them.
#[test]
fn the_run_s_skills_are_in_pandra_s_plugin() {
    let prepared = prepare(None, &BTreeMap::new());

    assert_eq!(
        contents(&prepared, "plugins/pandra/.antigravity-plugin/plugin.json"),
        br#"{"name":"pandra"}"#
    );
    assert_eq!(
        contents(&prepared, "plugins/pandra/skills/review/SKILL.md"),
        b"---\nname: review\ndescription: d\n---\n"
    );
    assert!(matches!(
        prepared.generation.get("skills"),
        Some(Node::Directory)
    ));
    assert_eq!(prepared.generation.subtree("skills"), Tree::new());
    assert!(
        prepared
            .generation
            .get("plugins/superpowers/skills/review")
            .is_none()
    );
}

/// A package whose namespace is `pandra`, in any case, shares Pandra's plugin folder: the
/// namespace's skills and the run's sit side by side, under one plugin named `pandra`.
#[test]
fn a_namespace_named_pandra_shares_pandra_s_plugin() {
    for namespace in ["pandra", "Pandra"] {
        let manifest = to_canonical_vec(&json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {namespace: ["lint"]},
            "skills": ["lint", "review"],
        }))
        .expect("manifest");
        let mut tree = Tree::new();
        for (path, contents) in [
            ("agent.json", manifest),
            (
                "skills/lint/SKILL.md",
                b"---\nname: lint\ndescription: d\n---\n".to_vec(),
            ),
            (
                "skills/review/SKILL.md",
                b"---\nname: review\ndescription: d\n---\n".to_vec(),
            ),
        ] {
            tree.insert_file(
                PackagePath::try_new(path).expect("path"),
                contents,
                FileMode::Regular,
            )
            .expect("insert");
        }
        let package = Package::from_tree(tree).expect("package");
        let skills = prepare_skills(&package).expect("skills");
        let prepared = without_instructions(&package, &skills).expect(namespace);

        let mut plugin_skills: Vec<&str> = (prepared.generation.iter())
            .map(|(path, _)| path.as_str())
            .filter(|path| path.ends_with("/SKILL.md"))
            .collect();
        plugin_skills.sort_unstable();
        assert_eq!(
            plugin_skills,
            [
                "plugins/pandra/skills/lint/SKILL.md",
                "plugins/pandra/skills/review/SKILL.md"
            ],
            "{namespace}"
        );
        assert_eq!(
            contents(&prepared, "plugins/pandra/.antigravity-plugin/plugin.json"),
            br#"{"name":"pandra"}"#,
            "{namespace}"
        );
        let plugin_links: Vec<&str> = (prepared.home.iter())
            .filter_map(|entry| match entry {
                HomeEntry::Link { path, .. } if path.starts_with(".gemini/config/plugins/") => {
                    Some(path.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            plugin_links,
            [".gemini/config/plugins/pandra"],
            "{namespace}"
        );
        let lint = SkillRef {
            namespace: Some(namespace.parse().expect("a namespace")),
            name: "lint".parse().expect("a skill name"),
        };
        assert_eq!(
            Antigravity::new().shown_skill(&lint),
            "pandra:lint",
            "{namespace}"
        );
    }
}

/// A skill's path that fits below `skills/` but not below Pandra's plugin folder fails the
/// preparation, naming the skill.
#[test]
fn a_skill_path_too_long_for_pandra_s_plugin_fails() {
    // Segments of 250 bytes below `skills/review/`, and a last one that brings the path to 4,096.
    let mut path = "skills/review".to_owned();
    while path.len() < 4096 - 251 {
        path.push('/');
        path.push_str(&"d".repeat(250));
    }
    path.push('/');
    path.push_str(&"f".repeat(4096 - path.len()));
    assert_eq!(path.len(), 4096);
    let mut tree = Tree::new();
    for (path, contents) in [
        (
            "agent.json".to_owned(),
            to_canonical_vec(&json!({
                "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
                "name": "reviewer",
                "skills": ["review"],
            }))
            .expect("manifest"),
        ),
        (
            "skills/review/SKILL.md".to_owned(),
            b"---\nname: review\ndescription: d\n---\n".to_vec(),
        ),
        (path, b"x".to_vec()),
    ] {
        tree.insert_file(
            PackagePath::try_new(&path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    let package = Package::from_tree(tree).expect("package");
    let skills = prepare_skills(&package).expect("skills");
    let error = without_instructions(&package, &skills).expect_err("too long");

    assert!(
        matches!(&error, PrepareError::Path { skill, .. } if skill.as_str() == "review"),
        "{error:?}"
    );
}

#[test]
fn the_home_links_the_plugins_and_holds_the_settings() {
    let settings: BTreeMap<String, Value> = [
        ("modelProvider".to_owned(), json!("vertex")),
        ("useG1Credits".to_owned(), json!(true)),
    ]
    .into();
    let prepared = prepare(None, &settings);

    let link = |path: &str, target: &str| HomeEntry::Link {
        path: path.to_owned(),
        target: RoleRef::new(FileRole::Generation, target),
    };
    assert_eq!(
        prepared.home,
        [
            HomeEntry::File {
                path: ".gemini/antigravity-cli/settings.json".to_owned(),
                contents: br#"{"modelProvider":"vertex","useG1Credits":true}"#.to_vec(),
                mode: 0o600,
            },
            link(".gemini/antigravity-cli/skills", "skills"),
            link(".gemini/config/plugins/pandra", "plugins/pandra"),
            link(".gemini/config/plugins/superpowers", "plugins/superpowers"),
        ]
    );
}

#[test]
fn without_settings_the_home_has_no_settings_file() {
    let prepared = prepare(None, &BTreeMap::new());

    assert!(!prepared.home.iter().any(|entry| matches!(
        entry,
        HomeEntry::File { path, .. } if path.ends_with("settings.json")
    )));
}

#[test]
fn the_include_form_is_undeliverable_only_in_a_tui_run() {
    let adapter = Antigravity::new();
    let rows: [(&str, &[u8], InteractionMode, bool); 6] = [
        ("tui", b"see @[a](b) here", InteractionMode::Tui, true),
        (
            "headless",
            b"see @[a](b) here",
            InteractionMode::Headless,
            false,
        ),
        ("acp", b"see @[a](b) here", InteractionMode::Acp, false),
        ("label alone", b"see @[a] here", InteractionMode::Tui, false),
        (
            "target alone",
            b"see ](b) here",
            InteractionMode::Tui,
            false,
        ),
        (
            "target before label",
            b"](b) then @[a]",
            InteractionMode::Tui,
            false,
        ),
    ];
    for (label, text, interaction, refused) in rows {
        assert_eq!(
            adapter
                .undeliverable_instructions(text, interaction)
                .is_some(),
            refused,
            "{label}"
        );
    }
}

/// The transcript of a conversation `agy` named is in its folder below the home's `.gemini`, for
/// an ID of `agy`'s form only, so a reported ID is one path segment.
#[test]
fn a_named_conversation_s_transcript_is_in_its_folder() {
    let transcript = |id: &str| {
        Some(RoleRef::new(
            FileRole::Home,
            &format!(
                ".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript_full.jsonl"
            ),
        ))
    };
    let rows = [
        (
            "0f8e7c3a-1111-4222-8333-444455556666",
            transcript("0f8e7c3a-1111-4222-8333-444455556666"),
        ),
        ("0f8e7c3a-1111-4222-8333-44445555666", None),
        ("0f8e7c3a-1111-4222-8333-4444555566667", None),
        ("../../../../../../../../../../../x/y", None),
        ("0f8e7c3a/1111-4222-8333-444455556666", None),
    ];
    for (native, want) in rows {
        assert_eq!(
            Antigravity::new().named_conversation_file(native),
            want,
            "{native:?}"
        );
    }
}
