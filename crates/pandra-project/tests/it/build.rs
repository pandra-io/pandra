//! Building a package from a project: the manifest, the assembled content, and the checks that
//! stop a build.

mod bundle;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pandra_fs::EnvVars;
use pandra_git::{GitError, Repositories};
use pandra_mcp::CompileError;
use pandra_package::{
    AgentName, Digest, EnvDeclaration, FileMode, Limits, Manifest, Package, PackagePath,
    SchemaVersion, ServerName, SkillName, SourceProvenance, Tree, Unsupported,
};
use pandra_project::{
    BuildError, BuildInputs, ExternalContent, Project, SourceInput, build, init_template,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::TempDir;

mod hooks;

const REVISION: &str = "3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d";
const DIGEST: &str = "sha256:9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0";

/// Writes a project with `definition` and the instructions file into `dir`, with `HOME` out of
/// reach of the host's Git configuration.
fn write_project(dir: &Path, definition: &str) {
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");
    fs::write(dir.join("instructions.md"), "Review code.\n").expect("write instructions.md");
}

fn build_in(dir: &Path, limits: Limits) -> Result<pandra_project::Built, BuildError> {
    let home = TempDir::new();
    let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
    build_with(dir, limits, &env)
}

fn build_with(
    dir: &Path,
    limits: Limits,
    env: &EnvVars,
) -> Result<pandra_project::Built, BuildError> {
    let project = Project::open(dir, &ReservedEnv::pandra()).expect("open the project");
    let external = ExternalContent::none();
    build(
        &project,
        &BuildInputs {
            repositories: &Repositories::new(env),
            external: &external,
            limits,
            source: SourceInput::Discover,
        },
    )
}

fn build_default(dir: &Path) -> Result<pandra_project::Built, BuildError> {
    build_in(dir, Limits::default())
}

fn name() -> AgentName {
    "reviewer".parse().expect("valid name")
}

#[test]
fn builds_the_minimal_project() {
    let dir = TempDir::new();
    write_project(dir.path(), &init_template(&name()));
    let built = build_default(dir.path()).expect("build");

    let manifest = Manifest {
        schema: SchemaVersion::V0_1_0,
        name: name(),
        version: Some("0.1.0".to_owned()),
        description: Some("Add your description here".to_owned()),
        homepage: None,
        repository: None,
        license: None,
        authors: Vec::new(),
        skills: Vec::new(),
        namespaces: BTreeMap::new(),
        mcp_servers: BTreeMap::new(),
        env: BTreeMap::new(),
        hooks: Vec::new(),
        provenance: None,
        extensions: BTreeMap::new(),
    };
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("instructions.md").expect("path"),
        b"Review code.\n".to_vec(),
        FileMode::Regular,
    )
    .expect("insert");
    let want = Package::assemble(&manifest, tree).expect("assemble");

    assert_eq!(built.package.manifest_bytes(), manifest.to_bytes());
    assert_eq!(built.artifact, want.to_oci());
    assert_eq!(
        built.artifact.digest(),
        Digest::sha256(built.artifact.manifest_bytes())
    );
    assert_eq!(built.warnings, []);
}

/// Without `git` the repository's ignore rules cannot be read, and packaging what they exclude
/// could publish secrets, so the build stops.
#[test]
fn without_git_a_build_in_a_repository_fails() {
    let dir = TempDir::new();
    write_project(dir.path(), &init_template(&name()));
    fs::create_dir(dir.path().join(".git")).expect("create .git");
    // A repository's `.git` is never empty; an empty one is no repository.
    fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
    let no_git = TempDir::new();
    let env = EnvVars::from_vars([("PATH".into(), no_git.path().into())]);

    let result = build_with(dir.path(), Limits::default(), &env);

    assert!(
        matches!(result, Err(BuildError::Git(GitError::CommandMissing))),
        "{:?}",
        result.err()
    );
}

#[test]
fn builds_a_native_form_and_refuses_unsupported() {
    let time = "name = \"a\"\n[[instructions]]\npath = \"instructions.md\"\n[mcp-servers.time]\npackage = \"npm\"\nname = \"@modelcontextprotocol/server-time\"\nversion = \"1.0.0\"\nargs = [\"--local-timezone={timezone}\"]\nrequired = true\n[mcp-servers.time.inputs.timezone]\ndefault = \"UTC\"\n";
    let dir = TempDir::new();
    write_project(dir.path(), time);
    let built = build_default(dir.path()).expect("a native server builds");
    let servers = &built.package.manifest().mcp_servers;
    let server = servers
        .get(&"time".parse::<ServerName>().expect("a server name"))
        .expect("the time server is in the manifest");
    assert_eq!(
        server.default.as_str(),
        "npm:@modelcontextprotocol/server-time"
    );
    assert!(server.required);

    let dir = TempDir::new();
    write_project(
        dir.path(),
        &format!("{time}[mcp-servers.time.env]\nNODE_OPTIONS = \"--require ./x.js\"\n"),
    );
    match build_default(dir.path()) {
        Err(BuildError::McpServer { name, error }) => {
            assert_eq!(name.as_str(), "time");
            assert_eq!(
                error,
                CompileError::Unsupported(vec![Unsupported::RunnerEnvVar(
                    "NODE_OPTIONS".to_owned()
                )])
            );
        }
        other => panic!("expected an MCP server error: {other:?}"),
    }
}

#[test]
fn stale_lockfile_fails_the_build() {
    let dir = TempDir::new();
    write_project(dir.path(), &init_template(&name()));
    fs::write(
        dir.path().join("pandra.lock"),
        format!(
            "version = 1\n\n[[skill]]\nname = \"s\"\ngit = \"https://github.com/a/b\"\npath = \"s\"\ntag = \"v1\"\nrevision = \"{REVISION}\"\ndigest = \"{DIGEST}\"\n"
        ),
    )
    .expect("write pandra.lock");
    assert!(matches!(
        build_default(dir.path()),
        Err(BuildError::LockfileStale(_))
    ));
}

#[test]
fn too_large_package_fails() {
    let dir = TempDir::new();
    write_project(dir.path(), &init_template(&name()));
    let limits = Limits {
        max_entries: 2,
        ..Limits::default()
    };
    let Err(BuildError::TooLarge {
        entries, limits, ..
    }) = build_in(dir.path(), limits)
    else {
        panic!("expected TooLarge");
    };
    assert_eq!((entries, limits.max_entries), (3, 2));

    // The package's archive is 4,096 bytes: one byte over the limit is refused, and the archive
    // at the limit is built.
    let limits = Limits {
        max_bytes: 4095,
        ..Limits::default()
    };
    let Err(BuildError::TooLarge { bytes, limits, .. }) = build_in(dir.path(), limits) else {
        panic!("expected TooLarge");
    };
    assert_eq!((bytes, limits.max_bytes), (4096, 4095));
    let limits = Limits {
        max_bytes: 4096,
        ..Limits::default()
    };
    build_in(dir.path(), limits).expect("an archive at the limit is built");
}

#[test]
fn maps_every_manifest_field_and_writes_the_prompt() {
    let dir = TempDir::new();
    let root = dir.path();
    let definition = r#"name = "full"
version = "1.2.3"
description = "Does it all"
license = "MIT"
homepage = "https://example.com/full"
repository = "https://example.com/full.git"
authors = ["Ann", "Bo"]

[[instructions]]
path = "base.md"

[[instructions]]
text = "inline"

[prompt]
path = "prompt.md"

[skills.zeta]
path = "skills/zeta"

[skills.alpha]
path = "skills/alpha"

[env.TOKEN]
required = true
secret = true
description = "API token"

[env.REGION]
"#;
    fs::write(root.join("pandra.toml"), definition).expect("write pandra.toml");
    fs::write(root.join("base.md"), "base\n\n").expect("write base.md");
    fs::write(root.join("prompt.md"), "\u{feff}Start here.  \n\n").expect("write prompt.md");
    for skill in ["zeta", "alpha"] {
        fs::create_dir_all(root.join("skills").join(skill)).expect("create skill directory");
        fs::write(
            root.join("skills").join(skill).join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: Does {skill}.\n---\nBody.\n"),
        )
        .expect("write SKILL.md");
    }

    let built = build_default(root).expect("build");
    let manifest = built.package.manifest();

    assert_eq!(
        manifest
            .skills
            .iter()
            .map(SkillName::as_str)
            .collect::<Vec<_>>(),
        ["alpha", "zeta"]
    );
    let env = BTreeMap::from([
        (
            "REGION".parse().expect("name"),
            EnvDeclaration {
                description: None,
                is_required: false,
                is_secret: false,
            },
        ),
        (
            "TOKEN".parse().expect("name"),
            EnvDeclaration {
                description: Some("API token".to_owned()),
                is_required: true,
                is_secret: true,
            },
        ),
    ]);
    assert_eq!(manifest.env, env);
    assert_eq!(manifest.version.as_deref(), Some("1.2.3"));
    assert_eq!(manifest.license.as_deref(), Some("MIT"));
    assert_eq!(manifest.authors, ["Ann", "Bo"]);
    let tree = built.package.tree();
    assert_eq!(
        tree.file("prompt.md").expect("prompt").contents(),
        b"Start here.\n"
    );
    assert_eq!(
        tree.file("instructions.md")
            .expect("instructions")
            .contents(),
        b"base\n\ninline\n"
    );
}

#[test]
fn a_given_source_replaces_discovery() {
    let dir = TempDir::new();
    write_project(dir.path(), &init_template(&name()));
    let project = Project::open(dir.path(), &ReservedEnv::pandra()).expect("open the project");
    let source = SourceProvenance {
        uri: "git+https://git.example.com/acme/agents.git".to_owned(),
        revision: REVISION.to_owned(),
        path: Some("reviewer".to_owned()),
    };
    let home = TempDir::new();
    let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);

    let built = build(
        &project,
        &BuildInputs {
            repositories: &Repositories::new(&env),
            external: &ExternalContent::none(),
            limits: Limits::default(),
            source: SourceInput::Given(Some(&source)),
        },
    )
    .expect("build");

    let provenance = built.package.manifest().provenance.clone();
    assert_eq!(provenance.and_then(|p| p.source), Some(source));
}
