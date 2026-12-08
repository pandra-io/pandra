//! Composing a definition with a base.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::Repositories;
use pandra_package::{
    Component, Dependency, Digest, FileMode, Limits, Manifest, Materialized, Package, PackagePath,
    Provenance, Tree,
};
use pandra_project::{
    BaseReport, BuildError, BuildInputs, Built, ComponentRef, Definition, ExternalContent, Fate,
    Limit, Project, SkillOrigin, SourceInput, SourceProblem, base_report, build,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::TempDir;

mod hooks;

const REVISION: &str = "1111111111111111111111111111111111111111";

fn skill(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: A skill.\n---\n{body}\n")
}

/// A package named `name` with `files`, whose manifest lists `skills` and gives the skills of
/// `namespaces` their namespace.
fn package(
    name: &str,
    skills: &[&str],
    namespaces: &[(&str, &[&str])],
    files: &[(&str, &str)],
) -> Package {
    package_with(name, skills, namespaces, files, Vec::new())
}

/// [`package`], with `dependencies` in the manifest's provenance.
fn package_with(
    name: &str,
    skills: &[&str],
    namespaces: &[(&str, &[&str])],
    files: &[(&str, &str)],
    dependencies: Vec<Dependency>,
) -> Package {
    let mut manifest: Manifest = serde_json::from_value(serde_json::json!({
        "$schema": pandra_package::SCHEMA_0_1_0,
        "name": name,
        "skills": skills,
    }))
    .expect("a manifest");
    for (namespace, names) in namespaces {
        manifest.namespaces.insert(
            namespace.parse().expect("a namespace"),
            names
                .iter()
                .map(|name| name.parse().expect("a skill name"))
                .collect(),
        );
    }
    if !dependencies.is_empty() {
        manifest.provenance = Some(Provenance {
            source: None,
            base: None,
            dependencies,
        });
    }
    let mut tree = Tree::new();
    for (path, content) in files {
        // A script is executable, as a skill's scripts are.
        let mode = if path.contains("/scripts/") {
            FileMode::Executable
        } else {
            FileMode::Regular
        };
        let path = PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, content.as_bytes().to_vec(), mode)
            .expect("a free path");
    }
    Package::assemble(&manifest, tree).expect("a package")
}

/// The files of the base of the spec's example: instructions, a prompt, four skills
/// (one under a namespace), and a license.
const REVIEWER_SKILLS: [&str; 4] = ["brainstorming", "legacy-style", "review", "triage"];

fn reviewer_files() -> Vec<(&'static str, String)> {
    vec![
        ("instructions.md", "Base rules.\n".to_owned()),
        ("prompt.md", "Base task.\n".to_owned()),
        ("skills/brainstorming/SKILL.md", skill("brainstorming", "S")),
        ("skills/legacy-style/SKILL.md", skill("legacy-style", "L")),
        ("skills/review/SKILL.md", skill("review", "Base review")),
        ("skills/triage/SKILL.md", skill("triage", "T")),
        (
            "skills/triage/scripts/run.sh",
            "#!/bin/sh\necho triage\n".to_owned(),
        ),
        ("LICENSE", "MIT\n".to_owned()),
        ("LICENSES/MIT.txt", "MIT text\n".to_owned()),
    ]
}

/// The base of the spec's example, with `dependencies` in its provenance.
fn reviewer_with(extra: &[(&str, &str)], dependencies: Vec<Dependency>) -> Package {
    let files = reviewer_files();
    let mut files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (*p, c.as_str())).collect();
    files.extend_from_slice(extra);
    package_with(
        "reviewer",
        &REVIEWER_SKILLS,
        &[("superpowers", &["brainstorming"])],
        &files,
        dependencies,
    )
}

fn reviewer() -> Package {
    reviewer_with(&[], Vec::new())
}

fn definition(tables: &str) -> Definition {
    Definition::parse(
        &format!("name = \"mine\"\n\n{tables}"),
        &ReservedEnv::pandra(),
    )
    .expect("a definition")
}

/// The report of `tables` over `base`.
fn report(tables: &str, base: &Package) -> Result<BaseReport, BuildError> {
    let definition = definition(tables);
    let entry = definition.base().expect("the definition has a base");
    base_report(&definition, entry, base)
}

/// Writes `files` under `dir`.
fn write(dir: &Path, files: &[(&str, &str)]) {
    for (path, content) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
        fs::write(path, content).expect("write the file");
    }
}

/// Builds the project in `dir` with `external`, within `limits`.
fn build_within(
    dir: &Path,
    external: &ExternalContent,
    limits: Limits,
) -> Result<Built, BuildError> {
    let home = TempDir::new();
    let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
    let project = Project::open(dir, &ReservedEnv::pandra()).expect("open the project");
    build(
        &project,
        &BuildInputs {
            repositories: &Repositories::new(&env),
            external,
            limits,
            source: SourceInput::Discover,
        },
    )
}

fn build_in(dir: &Path, external: &ExternalContent) -> Result<Built, BuildError> {
    build_within(dir, external, Limits::default())
}

/// The package of a project with `files`, built without external content.
fn built_package(files: &[(&str, &str)]) -> Package {
    let dir = TempDir::new();
    write(dir.path(), files);
    build_in(dir.path(), &ExternalContent::none())
        .expect("the base builds")
        .package
}

/// `external` with `base` set as the package of a fetched base.
fn with_base(base: &Package) -> ExternalContent {
    let mut external = ExternalContent::none();
    external
        .set_base(base.clone(), base.to_oci().digest(), Vec::new())
        .expect("within the limits");
    external
}

/// The text of the file at `path` in `package`.
fn text(package: &Package, path: &str) -> Option<String> {
    package
        .tree()
        .file(path)
        .map(|file| String::from_utf8(file.contents().to_vec()).expect("UTF-8"))
}

/// The first definition of the spec's example, over a `path` base.
const FIRST: &str = "[base]\npath = \"../reviewer\"\nexclude-skills = [\"legacy-style\"]\n\n[[instructions]]\ntext = \"House rules.\"\n\n[skills.review]\npath = \"skills/review\"\n";

#[test]
fn base_report_rows() {
    let report = report(FIRST, &reviewer()).expect("no missing exclusion");
    assert_eq!(report.name.as_str(), "reviewer");
    assert_eq!(report.instructions, Some(Fate::Inherited));
    assert_eq!(report.own_instructions, 1);
    assert_eq!(report.prompt, Some(Fate::Inherited));
    let fates: Vec<(&str, Option<&str>, &Fate)> = report
        .skills
        .iter()
        .map(|skill| {
            (
                skill.name.as_str(),
                skill
                    .namespace
                    .as_ref()
                    .map(pandra_package::Namespace::as_str),
                &skill.fate,
            )
        })
        .collect();
    assert!(matches!(
        fates[0],
        ("brainstorming", Some("superpowers"), Fate::Inherited)
    ));
    assert!(
        matches!(fates[1], ("legacy-style", None, Fate::LeftOut { key: "exclude-skills", location }) if location.line == 5)
    );
    assert!(
        matches!(fates[2], ("review", None, Fate::Replaced { table, location }) if table == "[skills.review]" && location.line == 10)
    );
    assert!(matches!(fates[3], ("triage", None, Fate::Inherited)));
}

/// What the definition's own tables replace, and what `exclude-instructions` leaves out.
#[test]
fn own_tables_replace_the_base_parts() {
    let base = reviewer();
    let fate_of = |report: &BaseReport, name: &str| {
        report
            .skills
            .iter()
            .find(|skill| skill.name.as_str() == name)
            .map(|skill| skill.fate.clone())
            .expect("the base has the skill")
    };
    let plugin = report(
        "[base]\npath = \"b\"\n\n[plugins.superpowers]\npath = \"p\"\n",
        &base,
    )
    .expect("a report");
    assert!(
        matches!(fate_of(&plugin, "brainstorming"), Fate::Replaced { table, .. } if table == "[plugins.superpowers]")
    );
    let own = report(
        "[base]\npath = \"b\"\n\n[skills.brainstorming]\npath = \"s\"\n",
        &base,
    )
    .expect("a report");
    assert!(
        matches!(fate_of(&own, "brainstorming"), Fate::Replaced { table, .. } if table == "[skills.brainstorming]")
    );
    let prompt = report(
        "[base]\npath = \"b\"\n\n[prompt]\ntext = \"Mine.\"\n",
        &base,
    )
    .expect("a report");
    assert!(matches!(prompt.prompt, Some(Fate::Replaced { table, .. }) if table == "[prompt]"));
    let excluded =
        report("[base]\npath = \"b\"\nexclude-instructions = true\n", &base).expect("a report");
    assert!(matches!(
        excluded.instructions,
        Some(Fate::LeftOut {
            key: "exclude-instructions",
            ..
        })
    ));
}

/// `exclude-skills` takes a skill's name with its namespace too, and the qualified name leaves
/// out only the skill of that name under that namespace.
#[test]
fn a_qualified_exclusion_matches_the_skill_under_its_namespace() {
    let qualified = report(
        "[base]\npath = \"b\"\nexclude-skills = [\"superpowers:brainstorming\"]\n",
        &reviewer(),
    )
    .expect("the base has the skill");
    let left_out: Vec<&str> = qualified
        .skills
        .iter()
        .filter(|skill| matches!(skill.fate, Fate::LeftOut { .. }))
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(left_out, ["brainstorming"]);
    for (label, name) in [
        ("another namespace", "other:brainstorming"),
        ("a skill without a namespace", "superpowers:review"),
    ] {
        match report(
            &format!("[base]\npath = \"b\"\nexclude-skills = [\"{name}\"]\n"),
            &reviewer(),
        ) {
            Err(BuildError::ExcludedMissing {
                key, name: shown, ..
            }) => assert_eq!((key, shown.as_str()), ("exclude-skills", name), "{label}"),
            other => panic!("{label}: ExcludedMissing: {other:?}"),
        }
    }
}

/// An exclusion of something the base does not have fails, naming what it has.
#[test]
fn missing_exclusions_fail() {
    match report(
        "[base]\npath = \"b\"\nexclude-skills = [\"nope\"]\n",
        &reviewer(),
    ) {
        Err(BuildError::ExcludedMissing {
            table,
            key,
            name,
            location,
            available,
        }) => {
            assert_eq!(
                (table.as_str(), key, name.as_str()),
                ("[base]", "exclude-skills", "nope")
            );
            assert_eq!(location.line, 5);
            assert_eq!(
                available,
                [
                    "superpowers:brainstorming",
                    "legacy-style",
                    "review",
                    "triage"
                ]
            );
        }
        other => panic!("ExcludedMissing for a skill: {other:?}"),
    }
    let without = package(
        "bare",
        &["triage"],
        &[],
        &[("skills/triage/SKILL.md", &skill("triage", "T"))],
    );
    match report(
        "[base]\npath = \"b\"\nexclude-instructions = true\n",
        &without,
    ) {
        Err(BuildError::ExcludedMissing {
            table,
            key,
            name,
            available,
            ..
        }) => {
            assert_eq!(
                (table.as_str(), key, name.as_str()),
                ("[base]", "exclude-instructions", "instructions")
            );
            assert_eq!(available, Vec::<String>::new());
        }
        other => panic!("ExcludedMissing for the instructions: {other:?}"),
    }
}

/// The base's MCP servers and environment declarations, inherited, replaced, or left out.
#[test]
fn servers_and_env_rows() {
    let base = built_package(&[(
        "pandra.toml",
        "name = \"reviewer\"\n[mcp-servers.github]\npackage = \"npm\"\nname = \"@acme/github\"\nversion = \"1.0.0\"\n[mcp-servers.jira]\npackage = \"npm\"\nname = \"@acme/jira\"\nversion = \"1.0.0\"\n[env.GITHUB_REPOSITORY]\nrequired = true\n[env.TOKEN]\nrequired = true\n",
    )]);
    let own = "[mcp-servers.github]\npackage = \"npm\"\nname = \"@mine/github\"\nversion = \"1.0.0\"\n\n[env.TOKEN]\ndescription = \"mine\"\n";
    let composed = report(
        &format!("[base]\npath = \"b\"\nexclude-mcp-servers = [\"jira\"]\n\n{own}"),
        &base,
    )
    .expect("a report");
    let servers: Vec<(&str, &Fate)> = composed
        .mcp_servers
        .iter()
        .map(|(name, fate)| (name.as_str(), fate))
        .collect();
    assert!(
        matches!(servers.as_slice(), [("github", Fate::Replaced { table, .. }), ("jira", Fate::LeftOut { key: "exclude-mcp-servers", .. })] if table == "[mcp-servers.github]"),
        "{servers:?}"
    );
    let env: Vec<(&str, &Fate)> = composed
        .env
        .iter()
        .map(|(name, fate)| (name.as_str(), fate))
        .collect();
    assert!(
        matches!(env.as_slice(), [("GITHUB_REPOSITORY", Fate::Inherited), ("TOKEN", Fate::Replaced { table, .. })] if table == "[env.TOKEN]"),
        "{env:?}"
    );
    assert!(matches!(
        report(
            "[base]\npath = \"b\"\nexclude-mcp-servers = [\"nope\"]\n",
            &base
        ),
        Err(BuildError::ExcludedMissing {
            key: "exclude-mcp-servers",
            ..
        })
    ));
}

#[test]
fn a_base_is_composed() {
    let dir = TempDir::new();
    write(
        dir.path(),
        &[
            ("pandra.toml", &format!("name = \"mine\"\n\n{FIRST}")),
            ("skills/review/SKILL.md", &skill("review", "Mine")),
            ("LICENSE", "Mine\n"),
        ],
    );
    let base = reviewer();
    let mut external = ExternalContent::none();
    let elsewhere = PathBuf::from("/elsewhere/base/pandra.toml");
    external
        .set_base(
            base.clone(),
            base.to_oci().digest(),
            vec![elsewhere.clone()],
        )
        .expect("within the limits");
    let built = build_in(dir.path(), &external).expect("the composed project builds");

    let canonical = fs::canonicalize(dir.path()).expect("canonical");
    for path in [
        elsewhere,
        canonical.join("pandra.toml"),
        canonical.join("skills/review/SKILL.md"),
    ] {
        assert!(
            built.packaged.contains(&path),
            "{path:?} in {:?}",
            built.packaged
        );
    }
    let package = &built.package;
    let manifest = package.manifest();
    let skills: Vec<&str> = manifest
        .skills
        .iter()
        .map(pandra_package::SkillName::as_str)
        .collect();
    assert_eq!(skills, ["brainstorming", "review", "triage"]);
    let namespaces: Vec<(&str, Vec<&str>)> = manifest
        .namespaces
        .iter()
        .map(|(n, s)| {
            (
                n.as_str(),
                s.iter().map(pandra_package::SkillName::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(namespaces, [("superpowers", vec!["brainstorming"])]);
    assert_eq!(
        text(package, "instructions.md").as_deref(),
        Some("Base rules.\n\nHouse rules.\n")
    );
    assert_eq!(text(package, "prompt.md").as_deref(), Some("Base task.\n"));
    assert!(text(package, "skills/review/SKILL.md").is_some_and(|text| text.contains("Mine")));
    for (path, node) in package.tree().iter() {
        if let pandra_package::Node::File(file) = node {
            let contents = String::from_utf8_lossy(file.contents());
            assert!(
                !contents.contains("Base review"),
                "{path} holds the replaced skill"
            );
        }
    }
    assert!(text(package, "skills/legacy-style/SKILL.md").is_none());
    let script = package
        .tree()
        .file("skills/triage/scripts/run.sh")
        .expect("a kept skill brings every file");
    assert_eq!(
        (script.contents(), script.mode()),
        (&b"#!/bin/sh\necho triage\n"[..], FileMode::Executable)
    );
    assert_eq!(text(package, "LICENSE").as_deref(), Some("Mine\n"));
    assert_eq!(text(package, "LICENSE.reviewer").as_deref(), Some("MIT\n"));
    assert_eq!(
        text(package, "LICENSES/MIT.txt").as_deref(),
        Some("MIT text\n")
    );
    assert_eq!(
        built.base,
        Some(report(FIRST, &reviewer()).expect("a report"))
    );
    assert!(
        manifest
            .provenance
            .as_ref()
            .is_none_or(|p| p.base.is_none()),
        "a path base is not recorded"
    );
}

/// The rows of the spec's table that `servers_and_env_rows` checks in the report, in the package.
#[test]
fn a_base_composes_servers_env_and_prompt() {
    let notes = br#"{"name":"io.github.acme/notes","remotes":[{"type":"streamable-http","url":"https://notes.example/mcp"}],"version":"1.0.0"}"#;
    let base_dir = TempDir::new();
    write(
        base_dir.path(),
        &[
            (
                "pandra.toml",
                "name = \"reviewer\"\n[prompt]\ntext = \"Base task.\"\n[mcp-servers.github]\npackage = \"npm\"\nname = \"@acme/github\"\nversion = \"1.0.0\"\n[mcp-servers.jira]\npackage = \"npm\"\nname = \"@acme/jira\"\nversion = \"1.0.0\"\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"https://registry.modelcontextprotocol.io\"\n[env.GITHUB_REPOSITORY]\nrequired = true\n[env.TOKEN]\nrequired = true\nsecret = true\n",
            ),
            (
                "pandra.lock",
                "version = 1\n\n[[mcp-server]]\nname = \"notes\"\nregistry = \"io.github.acme/notes\"\nversion = \"1.0.0\"\nregistry-url = \"https://registry.modelcontextprotocol.io\"\ndigest = \"sha256:240737e2c2086a9b261e5166fb25e9f4b5a775eaaa7e894b2514472cb98d73a8\"\nmethod = \"remote:https://notes.example/mcp\"\n",
            ),
        ],
    );
    let mut fetched = ExternalContent::none();
    fetched
        .insert(
            ComponentRef::McpServer {
                name: "notes".parse().expect("a server name"),
            },
            Materialized::File(notes.to_vec()),
        )
        .expect("within the limits");
    let base = build_in(base_dir.path(), &fetched)
        .expect("the base builds")
        .package;

    let dir = TempDir::new();
    write(
        dir.path(),
        &[(
            "pandra.toml",
            "name = \"mine\"\n[base]\npath = \"../base\"\nexclude-mcp-servers = [\"jira\"]\n[mcp-servers.github]\npackage = \"npm\"\nname = \"@mine/github\"\nversion = \"1.0.0\"\n[env.TOKEN]\ndescription = \"mine\"\n",
        )],
    );
    let package = build_in(dir.path(), &with_base(&base))
        .expect("builds")
        .package;
    let manifest = package.manifest();
    let servers: Vec<&str> = manifest
        .mcp_servers
        .keys()
        .map(pandra_package::ServerName::as_str)
        .collect();
    assert_eq!(servers, ["github", "notes"]);
    let github = &manifest.mcp_servers[&"github".parse().expect("a server name")];
    assert_eq!(github.default.as_str(), "npm:@mine/github");
    assert!(
        package
            .tree()
            .iter()
            .all(|(path, _)| !path.as_str().contains("jira")),
        "nothing of the excluded server"
    );
    assert_eq!(
        package
            .tree()
            .file("mcp/notes/server.json")
            .map(|f| f.contents().to_vec()),
        Some(notes.to_vec())
    );
    let repository = &manifest.env[&"GITHUB_REPOSITORY".parse().expect("a name")];
    assert!(repository.is_required);
    let token = &manifest.env[&"TOKEN".parse().expect("a name")];
    assert_eq!(token.description.as_deref(), Some("mine"));
    assert!(
        !token.is_secret && !token.is_required,
        "the project's declaration only"
    );
    assert_eq!(text(&package, "prompt.md"), text(&base, "prompt.md"));
}

/// The base's instructions that `exclude-instructions` leaves out, and its prompt that
/// the definition's own replaces, are not in the package's texts.
#[test]
fn excluded_and_replaced_texts_leave_nothing() {
    let build_over = |tables: &str| {
        let dir = TempDir::new();
        write(
            dir.path(),
            &[(
                "pandra.toml",
                &format!("name = \"mine\"\n[base]\npath = \"../base\"\n{tables}"),
            )],
        );
        build_in(dir.path(), &with_base(&reviewer()))
            .expect("builds")
            .package
    };
    let package =
        build_over("exclude-instructions = true\n[[instructions]]\ntext = \"House rules.\"\n");
    assert_eq!(
        text(&package, "instructions.md").as_deref(),
        Some("House rules.\n")
    );
    let package = build_over("[prompt]\ntext = \"Mine.\"\n");
    assert_eq!(text(&package, "prompt.md").as_deref(), Some("Mine.\n"));
}

#[test]
fn license_files() {
    let build_over = |base: &Package, own: &[(&str, &str)]| {
        let dir = TempDir::new();
        let mut files = vec![(
            "pandra.toml",
            "name = \"mine\"\n[base]\npath = \"../base\"\n",
        )];
        files.extend_from_slice(own);
        write(dir.path(), &files);
        build_in(dir.path(), &with_base(base))
    };
    let chained = reviewer_with(&[("LICENSE.core", "Apache\n")], Vec::new());
    let built = build_over(&chained, &[]).expect("builds");
    assert_eq!(
        text(&built.package, "LICENSE.core.reviewer").as_deref(),
        Some("Apache\n")
    );
    build_over(&reviewer(), &[("LICENSES/MIT.txt", "MIT text\n")])
        .expect("the same file under the same name");
    for (own, path) in [
        (("LICENSES/MIT.txt", "Other\n"), "LICENSES/MIT.txt"),
        (("LICENSE.reviewer", "Other\n"), "LICENSE.reviewer"),
    ] {
        match build_over(&reviewer(), &[own]) {
            Err(BuildError::BaseFileCollision { path: found }) => assert_eq!(found, path),
            other => panic!("{path}: a collision: {other:?}"),
        }
    }
}

/// A dependency of the base's skill `name`, or of its instructions.
fn dependency(component: Component, name: Option<&str>, index: Option<u32>) -> Dependency {
    Dependency {
        component,
        name: name.map(|name| name.parse().expect("a skill name")),
        index,
        plugin: None,
        uri: "git+https://github.com/acme/skills".to_owned(),
        revision: Some(REVISION.to_owned()),
        path: name.map(|name| format!("skills/{name}")),
        digest: "sha256:0000000000000000000000000000000000000000000000000000000000000003"
            .parse()
            .expect("a digest"),
    }
}

#[test]
fn provenance_of_a_base() {
    let base = reviewer_with(
        &[],
        vec![
            dependency(Component::Instructions, None, Some(0)),
            dependency(Component::Skill, Some("legacy-style"), None),
            dependency(Component::Skill, Some("triage"), None),
        ],
    );
    let digest = base.to_oci().digest();
    let build_with = |source: &str, locked: &str| {
        let dir = TempDir::new();
        write(
            dir.path(),
            &[
                (
                    "pandra.toml",
                    &format!(
                        "name = \"mine\"\n[base]\n{source}exclude-skills = [\"legacy-style\"]\n"
                    ),
                ),
                (
                    "pandra.lock",
                    &format!("version = 1\n\n[base]\n{locked}digest = \"{digest}\"\n"),
                ),
            ],
        );
        let package = build_in(dir.path(), &with_base(&base))
            .expect("builds")
            .package;
        package.manifest().provenance.clone().expect("a provenance")
    };
    let git = "git = \"https://github.com/acme/agents\"\npath = \"reviewer\"\ntag = \"v1\"\n";
    let provenance = build_with(git, &format!("{git}revision = \"{REVISION}\"\n"));
    let recorded = provenance.base.expect("a recorded base");
    assert_eq!(recorded.uri, "git+https://github.com/acme/agents");
    assert_eq!(recorded.revision.as_deref(), Some(REVISION));
    assert_eq!(recorded.path.as_deref(), Some("reviewer"));
    assert_eq!(recorded.digest, digest);
    assert_eq!(
        provenance.dependencies,
        [dependency(Component::Skill, Some("triage"), None)]
    );

    let oci = "oci = \"ghcr.io/acme/reviewer:1.2.0\"\n";
    let recorded = build_with(oci, oci).base.expect("a recorded base");
    assert_eq!(recorded.uri, "oci://ghcr.io/acme/reviewer");
    assert_eq!((recorded.revision, recorded.path), (None, None));
    assert_eq!(recorded.digest, digest);
}

#[test]
fn inherited_content_counts_against_the_limits() {
    let own = [
        ("skills/review/SKILL.md", skill("review", "Mine")),
        ("LICENSE", "Mine\n".to_owned()),
    ];
    // Every file of the base's tree, the manifest the package format adds included.
    let base_bytes: usize = reviewer()
        .tree()
        .iter()
        .map(|(_, node)| match node {
            pandra_package::Node::File(file) => file.contents().len(),
            pandra_package::Node::Directory => 0,
        })
        .sum();
    let own_bytes: usize = own.iter().map(|(_, content)| content.len()).sum();
    let dir = TempDir::new();
    let mut files: Vec<(&str, &str)> = own.iter().map(|(p, c)| (*p, c.as_str())).collect();
    let definition = format!("name = \"mine\"\n\n{FIRST}");
    files.push(("pandra.toml", &definition));
    write(dir.path(), &files);
    let max_bytes = u64::try_from(base_bytes + own_bytes - 1).expect("a small size");
    assert!(max_bytes > u64::try_from(base_bytes.max(own_bytes)).expect("a small size"));
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let mut external = ExternalContent::none();
    external
        .set_base(reviewer(), reviewer().to_oci().digest(), Vec::new())
        .expect("the base alone fits");
    match build_within(dir.path(), &external, limits) {
        Err(BuildError::Limits {
            exceeded: Limit::Bytes(_),
        }) => {}
        other => panic!("the limit on bytes: {other:?}"),
    }
}

#[test]
fn a_missing_base_fails() {
    let dir = TempDir::new();
    let oci = "oci = \"ghcr.io/acme/reviewer:1.2.0\"\n";
    let digest: Digest = reviewer().to_oci().digest();
    write(
        dir.path(),
        &[
            ("pandra.toml", &format!("name = \"mine\"\n[base]\n{oci}")),
            (
                "pandra.lock",
                &format!("version = 1\n\n[base]\n{oci}digest = \"{digest}\"\n"),
            ),
        ],
    );
    match build_in(dir.path(), &ExternalContent::none()) {
        Err(BuildError::Source {
            entry,
            problem: SourceProblem::Missing { .. },
            ..
        }) => assert_eq!(entry, "[base]"),
        other => panic!("the base is missing: {other:?}"),
    }
}

/// A skill the agent inherits from the base beside a plugin's skill of one name is refused by the
/// build's names check, before anything is put in the package, with the base as the first origin.
#[test]
fn an_inherited_base_skill_beside_a_plugin_skill_is_refused() {
    let dir = TempDir::new();
    write(
        dir.path(),
        &[
            (
                "pandra.toml",
                "name = \"mine\"\n[base]\npath = \"../base\"\n[plugins.helpers]\npath = \"helpers\"\n",
            ),
            (
                "helpers/.claude-plugin/plugin.json",
                "{\"name\": \"helpers\"}",
            ),
            (
                "helpers/skills/triage/SKILL.md",
                &skill("triage", "Plugin's"),
            ),
        ],
    );
    match build_in(dir.path(), &with_base(&reviewer())) {
        Err(BuildError::SkillDuplicate {
            name,
            first,
            second,
            fix,
        }) => {
            assert_eq!(name.as_str(), "triage");
            assert!(matches!(first, SkillOrigin::Base { .. }), "{first:?}");
            assert!(matches!(second, SkillOrigin::Plugin { .. }), "{second:?}");
            assert_eq!(fix.map(|fix| fix.owner), Some("helpers".to_owned()));
        }
        other => panic!("a duplicate skill: {other:?}"),
    }
}
