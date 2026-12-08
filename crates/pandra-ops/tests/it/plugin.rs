//! Plugins in a project: adding, locking, upgrading, removing.

use std::fs;
use std::path::Path;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, OpError, add};
use pandra_package::{Digest, FileMode, PackagePath, Tree};
use pandra_project::{GitRef, Lockfile};
use pandra_protocol::{AddDocument, ComponentKind, MarkedEntry};

mod add;
mod budget;
mod build;
mod choose;
mod hooks;
mod skills;
mod upgrade;

const SKILL_A: &str = "---\nname: a\ndescription: A.\nallowed-tools: Bash(git:*)\n---\nA\n";
const SKILL_A2: &str = "---\nname: a\ndescription: A.\nallowed-tools: Bash(git:*)\n---\nA2\n";
const SKILL_B: &str = "---\nname: b\ndescription: B.\n---\nB\n";
const MCP: &str = r#"{"mcpServers":{"local":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/server.js"]},"playwright":{"command":"npx","args":["-y","@playwright/mcp@latest"]}}}"#;

/// Commits a Claude Code plugin named `demo` at `plugins/demo`, tags it `plugin-v1`, and
/// returns the commit.
fn commit_plugin(fixture: &Fixture) -> String {
    let repo = &fixture.repo;
    repo.write(
        "plugins/demo/.claude-plugin/plugin.json",
        br#"{"name":"demo","version":"1.0.0"}"#,
    );
    repo.write("plugins/demo/skills/a/SKILL.md", SKILL_A.as_bytes());
    repo.write("plugins/demo/skills/b/SKILL.md", SKILL_B.as_bytes());
    repo.write("plugins/demo/commands/x.md", b"x");
    repo.write("plugins/demo/.mcp.json", MCP.as_bytes());
    let commit = repo.commit_all("plugin v1");
    repo.git(&["tag", "plugin-v1"]);
    commit
}

/// `pandra add --plugin --git <url> --path plugins/demo <git_ref> [--exclude-skill <name>]...`
fn plugin_request(fixture: &Fixture, git_ref: GitRef, exclude: &[&str]) -> AddRequest {
    AddRequest {
        source: AddSource::Git {
            url: fixture.git_url(),
            path: Some("plugins/demo".to_owned()),
            git_ref: Some(git_ref),
        },
        kind: ComponentKind::Plugin,
        skills: Vec::new(),
        exclude_skills: exclude.iter().map(|name| (*name).to_owned()).collect(),
        no_hooks: false,
    }
}

fn tag(name: &str) -> GitRef {
    GitRef::Tag(name.to_owned())
}

fn main_branch() -> GitRef {
    GitRef::Branch("main".to_owned())
}

async fn add_plugin(fixture: &Fixture, request: AddRequest) -> Result<AddDocument, OpError> {
    add(&fixture.context(NetworkMode::Online), request).await
}

fn definition(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.project().join("pandra.toml")).expect("read pandra.toml")
}

fn lockfile(fixture: &Fixture) -> Lockfile {
    Lockfile::parse(&fixture.lockfile()).expect("a valid lockfile")
}

/// The names of the skills the lockfile's first plugin pins.
fn locked_skills(fixture: &Fixture) -> Vec<String> {
    lockfile(fixture).plugins[0]
        .skills
        .iter()
        .map(|skill| skill.name.to_string())
        .collect()
}

/// A tree of `files`, each holding `contents`.
fn tree_of(files: &[&str], contents: &str) -> Tree {
    let mut tree = Tree::new();
    for path in files {
        let path = PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, contents.as_bytes().to_vec(), FileMode::Regular)
            .expect("a free path");
    }
    tree
}

/// Writes each of `files` under `root`, with its parent directories.
fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create directories");
        fs::write(path, contents).expect("write a file");
    }
}

/// Writes the path base `core` beside the project, with `files` and `tables`, and defines the
/// project on it, with `[base]` at line 3.
fn define_on_base(fixture: &Fixture, files: &[(&str, &str)], tables: &str) {
    let base = fixture.root.path().join("base");
    write_files(&base, files);
    fs::write(
        base.join("pandra.toml"),
        format!("name = \"core\"\n{tables}"),
    )
    .expect("write the base's pandra.toml");
    fixture.define("\n[base]\npath = \"../base\"\n");
}

/// The marked `allowed-tools` of the skill `name` in `skills`.
fn allowed_tools(skills: &[pandra_protocol::SkillTools], name: &str) -> Vec<MarkedEntry> {
    skills
        .iter()
        .find(|skill| skill.name == name)
        .unwrap_or_else(|| panic!("the tools of {name}"))
        .allowed_tools
        .clone()
}

fn remove_sources(fixture: &Fixture) {
    fs::remove_dir_all(fixture.dirs().data_dir().join("sources")).expect("remove the store");
}

/// The table of the fixture's plugin at `git_ref` (`tag = "plugin-v1"` or `branch = "main"`),
/// with `extra` lines.
fn plugin_table(fixture: &Fixture, git_ref: &str, extra: &str) -> String {
    format!(
        "\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\n{git_ref}\n{extra}",
        fixture.git_url()
    )
}

/// A Claude Code plugin `tools` with one skill `a`, as an archive.
pub(crate) fn tools_archive() -> Vec<u8> {
    plugin_archive("tools", "a", 0, 0)
}

pub(crate) fn tools_table(fixture: &Fixture, archive: &[u8]) -> String {
    format!(
        "\n[plugins.tools]\nurl = \"{}\"\nsha256 = \"{}\"\n",
        fixture.file_url("tools.tar"),
        Digest::sha256(archive).hex()
    )
}

/// A Claude Code plugin `name` as an archive, with a skill `skill` that holds `extra` more
/// one-byte files, and a skill `bulk` of `bulk` more files.
fn plugin_archive(name: &str, skill: &str, extra: usize, bulk: usize) -> Vec<u8> {
    let mut files: Vec<(String, String)> = vec![
        (
            ".claude-plugin/plugin.json".to_owned(),
            format!(r#"{{"name":"{name}"}}"#),
        ),
        (
            format!("skills/{skill}/SKILL.md"),
            format!("---\nname: {skill}\ndescription: S.\n---\nS\n"),
        ),
    ];
    files.extend((0..extra).map(|i| (format!("skills/{skill}/f{i:04}"), "x".to_owned())));
    if bulk > 0 {
        files.push((
            "skills/bulk/SKILL.md".to_owned(),
            "---\nname: bulk\ndescription: Bulk.\n---\nBulk\n".to_owned(),
        ));
        files.extend((0..bulk).map(|i| (format!("skills/bulk/f{i:04}"), "x".to_owned())));
    }
    let mut tree = Tree::new();
    for (path, contents) in files {
        let path = PackagePath::try_new(&path).expect("a package path");
        tree.insert_file(path, contents.into_bytes(), FileMode::Regular)
            .expect("a free path");
    }
    tree.to_archive()
}
