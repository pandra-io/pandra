//! `pandra.lock` is read strictly, compared with the definition, and opened with its project.

use std::fmt::Write as _;

use pandra_package::Digest;
use pandra_project::{
    BuildError, ComponentRef, Definition, Location, LockChange, LockedMcpServer, LockedPlugin,
    Lockfile, Project, ProjectError, Source, staleness,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::TempDir;

const REVISION: &str = "3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d";
const DIGEST: &str = "sha256:9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0";
const GIT: &str = "git = \"https://github.com/a/b\"";

/// The example of the lockfile specification with real pins.
fn spec_example() -> String {
    format!(
        r#"version = 1

[[skill]]
name = "test-driven-development"
git = "https://github.com/obra/superpowers"
path = "skills/test-driven-development"
tag = "v4.0.0"
revision = "{REVISION}"
digest = "{DIGEST}"

[[instructions]]
index = 1
git = "https://github.com/acme/shared-prompts"
path = "review-base.md"
tag = "v2.0.0"
revision = "{REVISION}"
digest = "{DIGEST}"

[[mcp-server]]
name = "github"
registry = "io.github.github/github-mcp-server"
version = "1.4.0"
registry-url = "https://registry.modelcontextprotocol.io"
digest = "{DIGEST}"
method = "remote:https://api.githubcopilot.com/mcp/"
"#
    )
}

/// A lockfile with one `[[skill]]` entry, whose lines 4 and 5 are its name and digest and which
/// has the `extra` lines from line 6 on.
fn skill(extra: &str) -> String {
    format!("version = 1\n\n[[skill]]\nname = \"s\"\ndigest = \"{DIGEST}\"\n{extra}\n")
}

/// A lockfile pinning the Git skill `s` of `GIT` at tag `tag`.
fn pinned_skill(tag: &str) -> String {
    skill(&format!(
        "{GIT}\npath = \"s\"\ntag = \"{tag}\"\nrevision = \"{REVISION}\""
    ))
}

/// A definition with the Git skill `s` of `GIT` at tag `v1`.
const GIT_SKILL: &str =
    "name = \"a\"\n[skills.s]\ngit = \"https://github.com/a/b\"\npath = \"s\"\ntag = \"v1\"\n";

fn definition(text: &str) -> Definition {
    Definition::parse(text, &ReservedEnv::pandra()).expect("the definition is valid")
}

fn lockfile(text: &str) -> Lockfile {
    Lockfile::parse(text).expect("the lockfile is valid")
}

/// The skill `s`, as `GIT_SKILL` names it.
fn skill_s() -> ComponentRef {
    ComponentRef::Skill {
        name: "s".parse().expect("a skill name"),
    }
}

#[test]
fn parses_the_spec_example() {
    let lockfile = lockfile(&spec_example());
    assert_eq!(lockfile.skills.len(), 1);
    assert_eq!(lockfile.skills[0].name.as_str(), "test-driven-development");
    assert_eq!(lockfile.skills[0].revision.as_deref(), Some(REVISION));
    assert_eq!(lockfile.skills[0].location.line, 3);
    assert_eq!(lockfile.instructions.len(), 1);
    assert_eq!(lockfile.instructions[0].index, 1);
    assert_eq!(lockfile.mcp_servers.len(), 1);
    assert_eq!(lockfile.mcp_servers[0].name.as_str(), "github");
    assert!(lockfile.prompt.is_none());
}

#[test]
fn reads_the_version() {
    for (version, want) in [(0, (0, Some(0))), (1, (1, None))] {
        let text = spec_example().replace("version = 1\n", &format!("version = {version}\n"));
        let lockfile = lockfile(&text);
        assert_eq!(
            (lockfile.version, lockfile.older_version()),
            want,
            "version = {version}"
        );
    }
}

#[test]
fn writes_the_current_version() {
    let text = spec_example().replace("version = 1\n", "version = 0\n");
    assert!(
        lockfile(&text).to_text().starts_with("version = 1\n"),
        "{}",
        lockfile(&text).to_text()
    );
}

/// Keys this Pandra does not know, at the top, as tables, and inside entries, are read past, and
/// the writer drops them.
#[test]
fn ignores_unknown_keys() {
    let example = spec_example();
    let with_future = format!(
        "{}\n[[later]]\na = 1\n",
        example
            .replacen("version = 1\n", "version = 1\nfuture = \"x\"\n", 1)
            .replacen("[[skill]]\n", "[[skill]]\nsize = 3\n", 1)
    );
    let with_oci = BASE_LOCK.replace(
        "name = \"tools\"\n",
        "name = \"tools\"\noci = \"ghcr.io/acme/tools:1\"\n",
    );
    let rows = [
        ("top-level keys and a skill's key", with_future, example),
        ("a plugin's key", with_oci, BASE_LOCK.to_owned()),
    ];
    for (label, text, without) in rows {
        assert_ne!(text, without, "{label}: the keys were added");
        let read = Lockfile::parse(&text).unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(read.to_text(), lockfile(&without).to_text(), "{label}");
    }
}

/// A key the reader ignores still counts against the bound on the file's keys.
#[test]
fn ignored_keys_are_charged() {
    let ignored = "k".repeat(4096);
    let mut text = String::from("version = 1\n");
    for i in 0..5000 {
        write!(
            text,
            "\n[[skill]]\nname = \"s{i}\"\n{GIT}\npath = \"s{i}\"\nrevision = \"{REVISION}\"\ndigest = \"{DIGEST}\"\n{ignored} = 1\n"
        )
        .expect("writing to a String");
    }
    let error = Lockfile::parse(&text).expect_err("the keys pass the bound");
    assert!(
        error.problems().iter().any(|problem| problem.to_string().contains(
            "takes the file's keys and problems past 16777216 bytes in all, so the file is read no further"
        )),
        "{:?}",
        error.problems().first()
    );
}

#[test]
fn rejects_malformed_lockfiles() {
    let revision = format!("revision = \"{REVISION}\"");
    // (text, line of the problem, part of its message)
    let cases = [
        ("version = 2\n".to_owned(), 1, "newer Pandra"),
        ("version = -1\n".to_owned(), 1, "must be the integer 1"),
        ("version = \"1\"\n".to_owned(), 1, "must be the integer 1"),
        (String::new(), 1, "missing key `version`"),
        (
            format!("version = 1\n\n[[skill]]\nname = \"s\"\n{GIT}\n{revision}\n"),
            3,
            "missing key `skill[0].digest`",
        ),
        (
            skill(&format!("{GIT}\n{revision}")).replace(DIGEST, "sha256:XYZ"),
            5,
            "`skill[0].digest`",
        ),
        (skill(GIT), 3, "missing key `skill[0].revision`"),
        (
            skill(&format!("{GIT}\nrevision = \"3f1c2d4e5a6b\"")),
            7,
            "`skill[0].revision`: must be a full commit hash",
        ),
        (
            skill(&format!("url = \"https://example.com/a.md\"\n{revision}")),
            7,
            "`skill[0].revision`: is allowed only with `git`",
        ),
        (
            skill("path = \"skills/s\""),
            3,
            "local sources are not locked",
        ),
        (
            skill(&format!(
                "{GIT}\ntag = \"v1\"\nbranch = \"main\"\n{revision}"
            )),
            8,
            "`skill[0].branch`: cannot be combined with `tag`",
        ),
        // A pin the source declares binds the entry.
        (
            skill(&format!("{GIT}\nrev = \"{}\"\n{revision}", "a".repeat(40))),
            8,
            "`skill[0].revision`: differs from the entry's `rev`",
        ),
        (
            format!(
                "version = 1\n\n[[instructions]]\nindex = 0\nurl = \"https://example.com/a.md\"\nsha256 = \"{}\"\ndigest = \"{DIGEST}\"\n",
                "a".repeat(64)
            ),
            7,
            "`instructions[0].digest`: differs from the entry's `sha256`",
        ),
    ];
    for (text, line, want) in cases {
        let error = Lockfile::parse(&text).expect_err(&text);
        assert!(
            error
                .problems()
                .iter()
                .any(|p| p.location.line == line && p.to_string().contains(want)),
            "want line {line} with {want:?} in:\n{text}\ngot: {:?}",
            error
                .problems()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        );
    }
}

#[test]
fn local_only_project_needs_no_lockfile() {
    let definition = definition("name = \"a\"\n[skills.s]\npath = \"skills/s\"\n");
    let result = staleness(&definition, None);
    assert!(!result.requires_lockfile);
    assert_eq!(result.changes, []);
    assert!(!result.is_stale());
}

#[test]
fn entries_without_counterpart_are_stale() {
    let definition = definition("name = \"a\"\n[skills.s]\npath = \"skills/s\"\n");
    let result = staleness(&definition, Some(&lockfile(&pinned_skill("v1"))));
    assert_eq!(
        result.changes,
        [LockChange::Unused {
            component: skill_s()
        }]
    );
}

#[test]
fn external_source_without_entry_is_stale() {
    let definition = definition(GIT_SKILL);
    let missing = LockChange::Missing {
        component: skill_s(),
    };
    for locked in [None, Some(lockfile("version = 1\n"))] {
        let result = staleness(&definition, locked.as_ref());
        assert!(result.requires_lockfile);
        assert_eq!(result.changes, std::slice::from_ref(&missing));
    }
}

#[test]
fn changed_ref_is_stale() {
    let result = staleness(&definition(GIT_SKILL), Some(&lockfile(&pinned_skill("v2"))));
    assert_eq!(
        result.changes,
        [LockChange::Changed {
            component: skill_s(),
            field: "tag",
            declared: Some("v1".to_owned()),
            locked: Some("v2".to_owned()),
        }]
    );
}

/// An older version is stale on its own; a current or missing lockfile is not, for that reason.
#[test]
fn an_older_version_is_stale() {
    let definition = definition(GIT_SKILL);
    let older = lockfile(&pinned_skill("v1").replacen("version = 1\n", "version = 0\n", 1));
    let current = lockfile(&pinned_skill("v1"));
    let rows = [
        ("an older version", Some(&older), (Some(0), 0, true)),
        ("the current version", Some(&current), (None, 0, false)),
        ("no lockfile", None, (None, 1, true)),
    ];
    for (label, lockfile, want) in rows {
        let result = staleness(&definition, lockfile);
        assert_eq!(
            (
                result.older_version,
                result.changes.len(),
                result.is_stale()
            ),
            want,
            "{label}"
        );
    }
}

/// The header names the older Pandra only when nothing else is stale, and counts only entry
/// differences.
#[test]
fn the_stale_header_names_an_older_version() {
    let older = |text: String| lockfile(&text.replacen("version = 1\n", "version = 0\n", 1));
    let two_changes =
        format!("{GIT_SKILL}[prompt]\ngit = \"https://github.com/a/b\"\npath = \"p.md\"\n");
    let rows = [
        (
            "an older version alone",
            staleness(&definition(GIT_SKILL), Some(&older(pinned_skill("v1")))),
            "pandra.lock was written by an older Pandra (version 0; this Pandra writes 1)",
        ),
        (
            "an older version and a changed tag",
            staleness(&definition(GIT_SKILL), Some(&older(pinned_skill("v2")))),
            "pandra.lock does not match pandra.toml (1 difference)",
        ),
        (
            "two changes in the current version",
            staleness(
                &definition(&two_changes),
                Some(&lockfile(&pinned_skill("v2"))),
            ),
            "pandra.lock does not match pandra.toml (2 differences)",
        ),
    ];
    for (label, stale, want) in rows {
        assert_eq!(
            BuildError::LockfileStale(stale).to_string(),
            want,
            "{label}"
        );
    }
}

/// A definition with a Git skill, an HTTPS skill, two Git instructions, a Git prompt, and
/// an MCP server.
const FULL_DEFINITION: &str = r#"name = "a"

[skills.s]
git = "https://github.com/a/b"
path = "s"
tag = "v1"

[skills.h]
url = "https://example.com/s.tar.gz"
path = "s"
sha256 = "1111111111111111111111111111111111111111111111111111111111111111"

[[instructions]]
git = "https://github.com/a/b"
path = "first.md"

[[instructions]]
git = "https://github.com/a/b"
path = "second.md"

[prompt]
git = "https://github.com/a/b"
path = "prompt.md"

[mcp-servers.github]
registry = "io.github.github/github-mcp-server"
"#;

/// An entry of a lockfile pinning a Git source at `path` on tag `v1`, under `header`.
fn git_entry(header: &str, path: &str) -> String {
    format!(
        "\n{header}\ngit = \"https://github.com/a/b\"\npath = \"{path}\"\ntag = \"v1\"\nrevision = \"{REVISION}\"\ndigest = \"{DIGEST}\"\n"
    )
}

#[test]
fn every_lockfile_table_is_compared_with_its_component() {
    let definition = definition(FULL_DEFINITION);
    // The skill matches; the HTTPS skill pins another checksum; the instructions swapped places;
    // the prompt is another file; the MCP server has another name.
    let text = format!(
        "version = 1\n{}{}{}{}\n[[skill]]\nname = \"h\"\nurl = \"https://example.com/s.tar.gz\"\npath = \"s\"\nsha256 = \"{}\"\ndigest = \"{DIGEST}\"\n\n[[mcp-server]]\nname = \"gitlab\"\nregistry = \"io.github.github/github-mcp-server\"\nversion = \"1.0.0\"\nregistry-url = \"https://registry.modelcontextprotocol.io\"\ndigest = \"{DIGEST}\"\nmethod = \"remote\"\n",
        git_entry("[[skill]]\nname = \"s\"", "s"),
        git_entry("[[instructions]]\nindex = 0", "second.md"),
        git_entry("[[instructions]]\nindex = 1", "first.md"),
        git_entry("[prompt]", "other.md"),
        "2".repeat(64),
    );
    let locked = lockfile(&text);
    assert!(locked.prompt.is_some());
    assert_eq!(locked.skills[1].revision, None);

    let name = |name: &str| name.parse().expect("a valid server name");
    assert_eq!(
        staleness(&definition, Some(&locked)).changes,
        [
            LockChange::Changed {
                component: ComponentRef::Skill {
                    name: "h".parse().expect("a skill name"),
                },
                field: "sha256",
                declared: Some("1".repeat(64)),
                locked: Some("2".repeat(64)),
            },
            LockChange::Missing {
                component: ComponentRef::Instructions { index: 0 },
            },
            LockChange::Missing {
                component: ComponentRef::Instructions { index: 1 },
            },
            LockChange::Unused {
                component: ComponentRef::Instructions { index: 0 },
            },
            LockChange::Unused {
                component: ComponentRef::Instructions { index: 1 },
            },
            LockChange::Missing {
                component: ComponentRef::Prompt,
            },
            LockChange::Unused {
                component: ComponentRef::Prompt,
            },
            LockChange::Missing {
                component: ComponentRef::McpServer {
                    name: name("github"),
                },
            },
            LockChange::Unused {
                component: ComponentRef::McpServer {
                    name: name("gitlab"),
                },
            },
        ]
    );
}

#[test]
fn open_reads_both_files() {
    let root = TempDir::new();
    let project = root.path().join("project");
    std::fs::create_dir(&project).expect("create the project");
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&project, &link).expect("link the project");

    // A directory without a definition.
    assert!(matches!(
        Project::open(&link, &ReservedEnv::pandra()),
        Err(ProjectError::NotFound { .. })
    ));

    std::fs::write(project.join("pandra.toml"), GIT_SKILL).expect("write the definition");
    // Without a lockfile the project opens, and has none.
    let unlocked = Project::open(&link, &ReservedEnv::pandra()).expect("the project is valid");
    assert!(unlocked.lockfile().is_none());

    std::fs::write(project.join("pandra.lock"), pinned_skill("v1")).expect("write the lockfile");
    let opened = Project::open(&link, &ReservedEnv::pandra()).expect("the project is valid");
    assert_eq!(
        opened.dir(),
        std::fs::canonicalize(&project).expect("canonicalize")
    );
    assert_eq!(opened.definition().name().as_str(), "a");
    assert_eq!(opened.lockfile().expect("a lockfile").skills.len(), 1);

    // A file over the limit is rejected from its metadata, before any of it is read.
    let huge = std::fs::File::create(project.join("pandra.toml")).expect("create");
    huge.set_len(5 * 1024 * 1024).expect("extend");
    assert!(matches!(
        Project::open(&project, &ReservedEnv::pandra()),
        Err(ProjectError::TooLarge { .. })
    ));
}

/// One `[[mcp-server]]` entry for `name`, of `io.github.acme/notes` at `version` with `method`.
fn mcp_entry(name: &str, version: &str, method: &str) -> String {
    format!(
        "\n[[mcp-server]]\nname = \"{name}\"\nregistry = \"io.github.acme/notes\"\nversion = \"{version}\"\nregistry-url = \"https://registry.modelcontextprotocol.io\"\ndigest = \"{DIGEST}\"\nmethod = \"{method}\"\n"
    )
}

#[test]
fn mcp_entries_round_trip_in_order() {
    let parsed = lockfile(&spec_example());
    assert_eq!(
        parsed.mcp_servers[0],
        LockedMcpServer {
            name: "github".parse().expect("a server name"),
            registry: "io.github.github/github-mcp-server".to_owned(),
            version: "1.4.0".to_owned(),
            registry_url: "https://registry.modelcontextprotocol.io".to_owned(),
            digest: DIGEST.parse().expect("a digest"),
            method: "remote:https://api.githubcopilot.com/mcp/".into(),
            location: parsed.mcp_servers[0].location,
        }
    );
    let two = format!(
        "version = 1\n{}{}",
        mcp_entry("zeta", "1.0.0", "remote:https://z/mcp"),
        mcp_entry("alpha", "2.0.0", "npm:@acme/notes")
    );
    let text = lockfile(&two).to_text();
    assert_eq!(
        text,
        format!(
            "version = 1\n{}{}",
            mcp_entry("alpha", "2.0.0", "npm:@acme/notes"),
            mcp_entry("zeta", "1.0.0", "remote:https://z/mcp")
        )
    );
    let without_method =
        format!("version = 1\n{}", mcp_entry("a", "1.0.0", "x")).replace("method = \"x\"\n", "");
    let errors = Lockfile::parse(&without_method).expect_err("method is required");
    assert!(
        errors.problems().iter().any(|p| p.key.ends_with("method")),
        "{errors:?}"
    );
}

#[test]
fn registry_staleness_rows() {
    let locked = lockfile(&format!(
        "version = 1\n{}",
        mcp_entry("notes", "1.4.0", "remote:https://a/mcp")
    ));
    let table = |keys: &str| {
        definition(&format!(
            "name = \"a\"\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\n{keys}\n"
        ))
    };
    for (label, keys, stale) in [
        (
            "a short form of the locked kind",
            "method = \"remote\"",
            false,
        ),
        ("no method", "", false),
        ("the locked id", "method = \"remote:https://a/mcp\"", false),
        ("another short form", "method = \"npm\"", true),
        ("the locked version", "version = \"1.4.0\"", false),
        ("another version", "version = \"1.5.0\"", true),
        (
            "the default registry with a trailing slash",
            "registry-url = \"https://registry.modelcontextprotocol.io/\"",
            false,
        ),
        (
            "another registry",
            "registry-url = \"https://r.example\"",
            true,
        ),
        (
            "an input adjustment",
            "[mcp-servers.notes.inputs.token]\ndescription = \"t\"",
            false,
        ),
    ] {
        assert_eq!(
            staleness(&table(keys), Some(&locked)).is_stale(),
            stale,
            "{label}"
        );
    }
    let other =
        definition("name = \"a\"\n[mcp-servers.other]\nregistry = \"io.github.acme/notes\"\n");
    assert_eq!(
        staleness(&other, Some(&locked)).changes,
        [
            LockChange::Missing {
                component: ComponentRef::McpServer {
                    name: "other".parse().expect("a server name"),
                },
            },
            LockChange::Unused {
                component: ComponentRef::McpServer {
                    name: "notes".parse().expect("a server name"),
                },
            },
        ]
    );
}

/// A registry change names the first key that differs, in the order registry, version, registry
/// URL, method, with its value in the definition and in the entry.
#[test]
fn registry_changes_name_the_key_and_both_values() {
    let locked = lockfile(&format!(
        "version = 1\n{}",
        mcp_entry("notes", "1.4.0", "remote:https://a/mcp")
    ));
    for (label, keys, field, declared, entry) in [
        (
            "another registry name",
            "registry = \"io.github.acme/other\"",
            "registry",
            "io.github.acme/other",
            "io.github.acme/notes",
        ),
        (
            "another registry name and version",
            "registry = \"io.github.acme/other\"\nversion = \"1.5.0\"",
            "registry",
            "io.github.acme/other",
            "io.github.acme/notes",
        ),
        (
            "another version and registry",
            "registry = \"io.github.acme/notes\"\nversion = \"1.5.0\"\nregistry-url = \"https://r.example\"",
            "version",
            "1.5.0",
            "1.4.0",
        ),
        (
            "another registry",
            "registry = \"io.github.acme/notes\"\nregistry-url = \"https://r.example\"\nmethod = \"npm\"",
            "registry-url",
            "https://r.example",
            "https://registry.modelcontextprotocol.io",
        ),
        (
            "another method",
            "registry = \"io.github.acme/notes\"\nmethod = \"npm\"",
            "method",
            "npm",
            "remote:https://a/mcp",
        ),
    ] {
        let declared_in = definition(&format!("name = \"a\"\n[mcp-servers.notes]\n{keys}\n"));
        assert_eq!(
            staleness(&declared_in, Some(&locked)).changes,
            [LockChange::Changed {
                component: ComponentRef::McpServer {
                    name: "notes".parse().expect("a server name"),
                },
                field,
                declared: Some(declared.to_owned()),
                locked: Some(entry.to_owned()),
            }],
            "{label}"
        );
    }
}

pub(crate) const PLUGIN_LOCK: &str = "version = 1\n\n[[plugin]]\nname = \"superpowers\"\nversion = \"7.0.2\"\ngit = \"https://github.com/obra/superpowers\"\ntag = \"v7.0.2\"\nref = \"refs/tags/v7.0.2\"\nrevision = \"3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d\"\nskills = [\n  { name = \"brainstorming\", digest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\" },\n  { name = \"writing-plans\", digest = \"sha256:0000000000000000000000000000000000000000000000000000000000000002\" },\n]\n";

/// The first `skills` line of `PLUGIN_LOCK`.
const BRAINSTORMING: &str = "  { name = \"brainstorming\", digest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\" },\n";
/// The second `skills` line of `PLUGIN_LOCK`.
const WRITING_PLANS: &str = "  { name = \"writing-plans\", digest = \"sha256:0000000000000000000000000000000000000000000000000000000000000002\" },\n";

/// The `digest` line of a plugin with hooks, after its `version`.
const PLUGIN_DIGEST: &str =
    "digest = \"sha256:00000000000000000000000000000000000000000000000000000000000000ff\"\n";

#[test]
fn a_plugin_entry_round_trips() {
    let with_digest = PLUGIN_LOCK.replace(
        "version = \"7.0.2\"\n",
        &format!("version = \"7.0.2\"\n{PLUGIN_DIGEST}"),
    );
    let digest: Digest = "sha256:00000000000000000000000000000000000000000000000000000000000000ff"
        .parse()
        .expect("a digest");
    for (label, text, expected) in [
        ("without hooks", PLUGIN_LOCK.to_owned(), None),
        ("with hooks", with_digest, Some(digest)),
    ] {
        let lockfile = Lockfile::parse(&text).expect(label);
        assert_eq!(lockfile.plugins[0].digest, expected, "{label}");
        assert_eq!(lockfile.to_text(), text, "{label}");
    }
}

#[test]
fn a_plugin_entry_reads_its_pin() {
    let lockfile = Lockfile::parse(PLUGIN_LOCK).expect("a valid lockfile");
    let [plugin] = lockfile.plugins.as_slice() else {
        panic!("one plugin")
    };
    assert_eq!(plugin.name.as_str(), "superpowers");
    assert_eq!(plugin.version.as_deref(), Some("7.0.2"));
    assert_eq!(plugin.git_ref.as_deref(), Some("refs/tags/v7.0.2"));
    assert_eq!(
        plugin.revision.as_deref(),
        Some("3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d")
    );
    let names: Vec<&str> = plugin
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(names, ["brainstorming", "writing-plans"]);
}

/// A `[[plugin]]` entry's skills are in name order, each once, and the entry has its pin.
#[test]
fn plugin_entry_problems() {
    let both = format!("{BRAINSTORMING}{WRITING_PLANS}");
    let rows: [(&str, String, &str, &str); 8] = [
        (
            "skills out of order",
            PLUGIN_LOCK.replace(&both, &format!("{WRITING_PLANS}{BRAINSTORMING}")),
            "plugin[0].skills[1]",
            "must follow the entries before it in name order",
        ),
        (
            "a skill twice",
            PLUGIN_LOCK.replace(&both, &format!("{BRAINSTORMING}{BRAINSTORMING}")),
            "plugin[0].skills[1]",
            "must follow the entries before it in name order",
        ),
        (
            "no revision",
            PLUGIN_LOCK.replace(
                "revision = \"3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d\"\n",
                "",
            ),
            "plugin[0].revision",
            "missing",
        ),
        (
            "a digest that is not one",
            PLUGIN_LOCK.replace("revision = ", "digest = \"sha256:12\"\nrevision = "),
            "plugin[0].digest",
            "64 hex digits",
        ),
        (
            "a short ref",
            PLUGIN_LOCK.replace("refs/tags/v7.0.2", "v7.0.2"),
            "plugin[0].ref",
            "full name of a tag or a branch",
        ),
        (
            "a ref without a name",
            PLUGIN_LOCK.replace("refs/tags/v7.0.2", "refs/heads/"),
            "plugin[0].ref",
            "full name of a tag or a branch",
        ),
        (
            "no skills",
            PLUGIN_LOCK.replace(&format!("skills = [\n{both}]\n"), ""),
            "plugin[0].skills",
            "missing",
        ),
        (
            "a skill without a digest",
            PLUGIN_LOCK.replace(
                &format!("skills = [\n{both}]\n"),
                "skills = [ { name = \"a\" } ]\n",
            ),
            "plugin[0].skills[0].digest",
            "missing",
        ),
    ];
    for (label, text, key, reason) in rows {
        assert_ne!(text, PLUGIN_LOCK, "{label}: the change applies");
        let error = Lockfile::parse(&text).expect_err(label);
        let [problem] = error.problems() else {
            panic!("{label}: one problem: {:?}", error.problems());
        };
        assert_eq!(problem.key, key, "{label}: {problem}");
        assert!(problem.to_string().contains(reason), "{label}: {problem}");
    }
    let empty = PLUGIN_LOCK.replace(&format!("skills = [\n{both}]\n"), "skills = []\n");
    let lockfile = Lockfile::parse(&empty).expect("a plugin without skills");
    assert_eq!(lockfile.plugins[0].skills, []);
}

#[test]
fn a_plugin_without_a_version_or_skills_is_written() {
    let lockfile = Lockfile {
        version: 1,
        skills: Vec::new(),
        instructions: Vec::new(),
        prompt: None,
        mcp_servers: Vec::new(),
        plugins: vec![LockedPlugin {
            name: "tools".parse().expect("a namespace"),
            version: None,
            source: Source::Https {
                url: "https://example.com/tools.tar.gz".to_owned(),
                path: None,
                sha256: None,
            },
            revision: None,
            git_ref: None,
            skills: Vec::new(),
            digest: None,
            location: Location { line: 1, column: 1 },
        }],
        base: None,
    };
    assert_eq!(
        lockfile.to_text(),
        "version = 1\n\n[[plugin]]\nname = \"tools\"\nurl = \"https://example.com/tools.tar.gz\"\nskills = []\n"
    );
}

/// A lockfile with a `[base]` entry before a plugin entry, as the canonical writer writes it.
pub(crate) const BASE_LOCK: &str = "version = 1\n\n[base]\ngit = \"https://github.com/acme/agents\"\npath = \"reviewer\"\ntag = \"v1.2.0\"\nrevision = \"1111111111111111111111111111111111111111\"\ndigest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\n\n[[plugin]]\nname = \"tools\"\ngit = \"https://github.com/acme/tools\"\nrevision = \"1111111111111111111111111111111111111111\"\nskills = [\n  { name = \"search\", digest = \"sha256:0000000000000000000000000000000000000000000000000000000000000002\" },\n]\n";

#[test]
fn a_base_round_trips() {
    let lockfile = lockfile(BASE_LOCK);
    let base = lockfile.base.as_ref().expect("a base entry");
    let Source::Git { url, path, .. } = &base.source else {
        panic!("a Git base")
    };
    assert_eq!(
        (url.as_written(), path.as_deref()),
        ("https://github.com/acme/agents", Some("reviewer"))
    );
    assert_eq!(
        base.revision.as_deref(),
        Some("1111111111111111111111111111111111111111")
    );
    assert_eq!(
        base.digest.to_string(),
        "sha256:0000000000000000000000000000000000000000000000000000000000000001"
    );
    assert_eq!(base.location.line, 3);
    assert_eq!(lockfile.to_text(), BASE_LOCK);
}

#[test]
fn an_oci_base_round_trips() {
    let text = "version = 1\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\ndigest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\n";
    let lockfile = lockfile(text);
    let base = lockfile.base.as_ref().expect("a base entry");
    assert!(
        matches!(&base.source, Source::Oci { written, .. } if written == "ghcr.io/acme/reviewer:1.2.0")
    );
    assert_eq!(base.revision, None);
    assert_eq!(lockfile.to_text(), text);
}

/// `[base]` is pinned by its digest, and by its commit for a Git project; a local base and a
/// revision of a package are refused.
#[test]
fn base_entry_problems() {
    let entry = "git = \"https://github.com/acme/agents\"\npath = \"reviewer\"\ntag = \"v1.2.0\"\nrevision = \"1111111111111111111111111111111111111111\"\ndigest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\n";
    let rows: [(&str, String, &str, &str); 5] = [
        (
            "a digest other than the one the reference names",
            BASE_LOCK.replace(
                entry,
                "oci = \"ghcr.io/acme/reviewer@sha256:1111111111111111111111111111111111111111111111111111111111111111\"\ndigest = \"sha256:2222222222222222222222222222222222222222222222222222222222222222\"\n",
            ),
            "base.digest",
            "differs from the digest `oci` names",
        ),
        (
            "no digest",
            BASE_LOCK.replace(
                "digest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\n",
                "",
            ),
            "base.digest",
            "missing",
        ),
        (
            "no revision",
            BASE_LOCK.replace(
                "tag = \"v1.2.0\"\nrevision = \"1111111111111111111111111111111111111111\"\n",
                "tag = \"v1.2.0\"\n",
            ),
            "base.revision",
            "missing",
        ),
        (
            "a local base",
            BASE_LOCK.replace(
                entry,
                "path = \"../base\"\ndigest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\n",
            ),
            "base",
            "a lockfile entry needs `git` or `oci`; local sources are not locked",
        ),
        (
            "a package with a revision",
            BASE_LOCK.replace(
                entry,
                "oci = \"ghcr.io/acme/reviewer:1\"\nrevision = \"1111111111111111111111111111111111111111\"\ndigest = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\n",
            ),
            "base.revision",
            "is allowed only with `git`",
        ),
    ];
    for (label, text, key, reason) in rows {
        assert_ne!(text, BASE_LOCK, "{label}: the change applies");
        let error = Lockfile::parse(&text).expect_err(label);
        let [problem] = error.problems() else {
            panic!("{label}: one problem: {:?}", error.problems());
        };
        assert_eq!(problem.key, key, "{label}: {problem}");
        assert!(problem.to_string().contains(reason), "{label}: {problem}");
    }
}
