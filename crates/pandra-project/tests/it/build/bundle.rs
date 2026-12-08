//! Bundled servers: the directory `pandra build` writes under `mcp/<name>/`, and what it refuses.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use pandra_git::Repositories;
use pandra_mcp::CompileError;
use pandra_package::bundle::{BundleError, EntryProblem};
use pandra_package::{Digest, FileMode, InputProblem, Limits, ServerName, Unsupported};
use pandra_project::{
    BuildError, BuildInputs, Built, ExternalContent, Limit, Project, SourceInput, SourceProblem,
    build,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::{GitFixture, TempDir, git_env};

/// The bundled server of the MCP specification's example, in the project's `servers/notes`.
const NOTES: &str = r#"
[mcp-servers.notes]
runtime = "node"
path = "servers/notes"
entry = "dist/index.js"
args = ["--root", "${WORKSPACE}"]
env.NOTES_TOKEN = "{token}"

[mcp-servers.notes.inputs.token]
description = "Notes API token"
secret = true
required = true
"#;

/// The `manifest.json` that `pandra build` writes for [`NOTES`], as the package specification's
/// writer gives it.
const NOTES_MANIFEST: &str = r#"{"author":{"name":"unknown"},"description":"MCP server bundled in an agent package","manifest_version":"0.4","name":"notes","server":{"entry_point":"dist/index.js","mcp_config":{"args":["${__dirname}/dist/index.js","--root","${WORKSPACE}"],"command":"node","env":{"NOTES_TOKEN":"${user_config.token}"}},"type":"node"},"user_config":{"token":{"description":"Notes API token","required":true,"sensitive":true,"title":"token","type":"string"}},"version":"0.0.0"}"#;

/// A project in a Git repository of its own, with `HOME` in the fixture.
struct Fixture {
    _dir: TempDir,
    /// The canonical temporary directory, which holds `project`.
    root: PathBuf,
    git: GitFixture,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let git = GitFixture::init(&root.join("project"));
        Self {
            _dir: dir,
            root,
            git,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.git.path().join(rel)
    }

    /// Writes `pandra.toml` with the agent `version` and `servers`.
    fn define(&self, version: &str, servers: &str) {
        self.git.write(
            "pandra.toml",
            format!("name = \"a\"\nversion = \"{version}\"\n{servers}").as_bytes(),
        );
    }

    fn build(&self, limits: Limits) -> Result<Built, BuildError> {
        let project = Project::open(self.git.path(), &ReservedEnv::pandra()).expect("opens");
        build(
            &project,
            &BuildInputs {
                repositories: &Repositories::new(&git_env(&self.root)),
                external: &ExternalContent::none(),
                limits,
                source: SourceInput::Discover,
            },
        )
    }

    /// The `bundle.digest` of the server `notes` in the built package.
    fn bundle_digest(built: &Built) -> Digest {
        let notes: ServerName = "notes".parse().expect("a server name");
        built.package.manifest().mcp_servers[&notes]
            .bundle
            .as_ref()
            .expect("a bundled server")
            .digest
    }
}

#[test]
fn builds_a_bundled_server() {
    let fixture = Fixture::new();
    fixture.define("1.0.0", NOTES);
    fixture
        .git
        .write("servers/notes/dist/index.js", b"main();\n");
    fixture
        .git
        .write_executable("servers/notes/bin/setup.sh", b"#!/bin/sh\n");
    fixture.git.write("servers/notes/.gitignore", b"*.log\n");
    fixture.git.write("servers/notes/notes.log", b"debug\n");

    let built = fixture.build(Limits::default()).expect("built");

    let tree = built.package.tree();
    let file = |path: &str| {
        let file = tree
            .file(path)
            .unwrap_or_else(|| panic!("{path} is packaged"));
        (file.contents().to_vec(), file.mode())
    };
    assert_eq!(
        file("mcp/notes/manifest.json"),
        (NOTES_MANIFEST.as_bytes().to_vec(), FileMode::Regular)
    );
    assert_eq!(
        file("mcp/notes/dist/index.js"),
        (b"main();\n".to_vec(), FileMode::Regular)
    );
    assert_eq!(
        file("mcp/notes/bin/setup.sh"),
        (b"#!/bin/sh\n".to_vec(), FileMode::Executable)
    );
    assert_eq!(tree.get("mcp/notes/notes.log"), None, "Git ignores it");
    assert_eq!(
        Fixture::bundle_digest(&built),
        tree.subtree("mcp/notes").digest()
    );
}

#[test]
fn the_bundle_digest_ignores_the_agent_metadata() {
    let fixture = Fixture::new();
    fixture
        .git
        .write("servers/notes/dist/index.js", b"main();\n");
    fixture.define("1.0.0", NOTES);
    let first = fixture.build(Limits::default()).expect("built");
    fixture.define("2.0.0", NOTES);
    let second = fixture.build(Limits::default()).expect("built");

    assert_eq!(
        Fixture::bundle_digest(&first),
        Fixture::bundle_digest(&second)
    );
    assert_ne!(first.artifact.digest(), second.artifact.digest());
}

/// Whether `error` is the source problem `matches` accepts, of the table `[mcp-servers.notes]`.
fn source_problem(error: &BuildError, matches: fn(&SourceProblem) -> bool) -> bool {
    matches!(error, BuildError::Source { entry, problem, .. }
        if entry == "[mcp-servers.notes]" && matches(problem))
}

/// Whether `error` is the rule of the bundle that `matches` accepts, of the server `notes`.
fn bundle_rule(error: &BuildError, matches: fn(&BundleError) -> bool) -> bool {
    matches!(error, BuildError::McpServer { name, error: CompileError::Bundle(rule) }
        if name.as_str() == "notes" && matches(rule))
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per refusal")]
fn refuses_a_broken_bundled_directory() {
    type Setup = fn(&Fixture);
    type Refused = fn(&BuildError) -> bool;
    let node = |entry: &str| {
        format!(
            "[mcp-servers.notes]\nruntime = \"node\"\npath = \"servers/notes\"\nentry = \"{entry}\"\n"
        )
    };
    let rows: [(&str, String, Setup, Refused); 10] = [
        (
            "a link",
            node("index.js"),
            |fixture| {
                fixture.git.write("servers/notes/index.js", b"main();\n");
                symlink("/etc", fixture.path("servers/notes/etc")).expect("link");
            },
            |error| source_problem(error, |problem| matches!(problem, SourceProblem::Links(_))),
        ),
        (
            "a manifest of its own, in another letter case",
            node("index.js"),
            |fixture| {
                fixture.git.write("servers/notes/index.js", b"main();\n");
                fixture.git.write("servers/notes/Manifest.JSON", b"{}\n");
            },
            |error| {
                source_problem(error, |problem| {
                    matches!(problem, SourceProblem::ManifestTaken { .. })
                })
            },
        ),
        (
            "a manifest of its own, folded as Unicode folds it",
            node("index.js"),
            |fixture| {
                fixture.git.write("servers/notes/index.js", b"main();\n");
                fixture
                    .git
                    .write("servers/notes/manife\u{17f}t.json", b"{}\n");
            },
            |error| {
                source_problem(error, |problem| {
                    matches!(problem, SourceProblem::ManifestTaken { .. })
                })
            },
        ),
        (
            "an entry Git ignores",
            node("dist/index.js"),
            |fixture| {
                fixture.git.write("servers/notes/.gitignore", b"dist/\n");
                fixture.git.write("servers/notes/dist/index.js", b"main();\n");
            },
            |error| {
                source_problem(error, |problem| {
                    matches!(problem, SourceProblem::Ignored { path } if path.ends_with("servers/notes/dist/index.js"))
                })
            },
        ),
        (
            "an entry that does not exist",
            node("dist/index.js"),
            |fixture| fixture.git.write("servers/notes/src/index.ts", b"main();\n"),
            |error| {
                source_problem(error, |problem| {
                    matches!(problem, SourceProblem::Missing { path } if path.ends_with("servers/notes/dist/index.js"))
                })
            },
        ),
        (
            "an input nothing uses",
            format!("{}[mcp-servers.notes.inputs.zone]\n", node("index.js")),
            |fixture| fixture.git.write("servers/notes/index.js", b"main();\n"),
            |error| {
                matches!(error, BuildError::McpServer { error: CompileError::UnusedInput { input }, .. }
                    if input == "zone")
            },
        ),
        (
            "a placeholder no input declares, named as written",
            format!("{}env.ZONE = \"{{zone}}\"\n", node("index.js")),
            |fixture| fixture.git.write("servers/notes/index.js", b"main();\n"),
            |error| {
                matches!(error, BuildError::McpServer { error: CompileError::Unsupported(reasons), .. }
                    if *reasons == [Unsupported::Input(InputProblem::UnknownPlaceholder { name: "zone".to_owned() })])
            },
        ),
        (
            "a placeholder no input declares, in an argument, named as written",
            format!("{}args = [\"--zone\", \"{{zone}}\"]\n", node("index.js")),
            |fixture| fixture.git.write("servers/notes/index.js", b"main();\n"),
            |error| {
                matches!(error, BuildError::McpServer { error: CompileError::Unsupported(reasons), .. }
                    if *reasons == [Unsupported::Input(InputProblem::UnknownPlaceholder { name: "zone".to_owned() })])
            },
        ),
        (
            "a binary that is not executable",
            "[mcp-servers.notes]\nruntime = \"binary\"\npath = \"servers/notes\"\nentry = \"bin/notes\"\n"
                .to_owned(),
            |fixture| fixture.git.write("servers/notes/bin/notes", b"#!/bin/sh\n"),
            |error| {
                bundle_rule(error, |rule| {
                    matches!(rule, BundleError::Entry { problem: EntryProblem::NotExecutable, .. })
                })
            },
        ),
        (
            "a uv server without uv.lock",
            "[mcp-servers.notes]\nruntime = \"uv\"\npath = \"servers/notes\"\nentry = \"main.py\"\n"
                .to_owned(),
            |fixture| {
                fixture.git.write("servers/notes/main.py", b"main()\n");
                fixture
                    .git
                    .write("servers/notes/pyproject.toml", b"[project]\nname = \"notes\"\n");
            },
            |error| {
                bundle_rule(error, |rule| {
                    matches!(rule, BundleError::UvProject { missing } if *missing == "uv.lock")
                })
            },
        ),
    ];
    for (label, servers, setup, refused) in rows {
        let fixture = Fixture::new();
        fixture.define("1.0.0", &servers);
        setup(&fixture);
        match fixture.build(Limits::default()) {
            Err(error) => assert!(refused(&error), "{label}: {error:?}"),
            Ok(_) => panic!("{label}: built"),
        }
    }
}

#[test]
fn a_bundle_shares_the_package_budget() {
    // The skill holds one entry and the server two, `dist` and its file; each holds 600 bytes.
    // Each fits each row's limits alone, and the two do not fit together.
    let rows = [
        (
            "entries",
            Limits {
                max_entries: 2,
                max_bytes: 100_000,
            },
            Limit::Entries(2),
        ),
        (
            "bytes",
            Limits {
                max_entries: 100,
                max_bytes: 1_000,
            },
            Limit::Bytes(1_000),
        ),
    ];
    for (label, limits, exceeded) in rows {
        let fixture = Fixture::new();
        let servers = format!("[skills.style]\npath = \"skills/style\"\n{NOTES}");
        fixture.define("1.0.0", &servers);
        let skill = format!(
            "---\nname: style\ndescription: A skill.\n---\n{}\n",
            "s".repeat(600)
        );
        fixture.git.write("skills/style/SKILL.md", skill.as_bytes());
        fixture
            .git
            .write("servers/notes/dist/index.js", "n".repeat(600).as_bytes());

        let result = fixture.build(limits);

        match result {
            Err(BuildError::Limits { exceeded: found }) => assert_eq!(found, exceeded, "{label}"),
            other => panic!("{label}: {:?}", other.err()),
        }
    }
}
