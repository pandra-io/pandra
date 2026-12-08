//! A base in a project: obtaining, locking, building, reporting.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{Fixture, Recorder};
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, Context, LockfileMode, OpError, add};
use pandra_package::{Digest, Limits, Package, read_package_file};
use pandra_protocol::{
    AddDocument, BasePart, BasePartKind, BaseReportDocument, ComponentKind, Event, IssueCode,
    LockDocument,
};

mod add;
mod chains;
mod hooks;
mod inspect;
mod local;
mod lock;
mod moved;
mod path;
mod pins;
mod remove;

/// Writes a project named `name` at `dir` with inline instructions, the local skills `skills`,
/// and `tables` after them.
fn write_project(dir: &Path, name: &str, tables: &str, skills: &[&str]) {
    fs::create_dir_all(dir).expect("a directory");
    let mut definition =
        format!("name = \"{name}\"\n\n[[instructions]]\ntext = \"{name} rules.\"\n");
    for skill in skills {
        let skill_dir = dir.join("skills").join(skill);
        fs::create_dir_all(&skill_dir).expect("a directory");
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: S.\n---\n{name}\n"),
        )
        .expect("a file");
        write!(
            definition,
            "\n[skills.{skill}]\npath = \"skills/{skill}\"\n"
        )
        .expect("write to a string");
    }
    definition.push_str(tables);
    fs::write(dir.join("pandra.toml"), definition).expect("a file");
}

/// Builds the fixture's project from its lockfile and returns the package.
async fn built(fixture: &Fixture, network: NetworkMode) -> Result<Package, OpError> {
    fixture
        .build_in(&fixture.context(network), LockfileMode::Frozen)
        .await?;
    let bytes = fs::read(fixture.root.path().join("agent.pandra")).expect("the package file");
    Ok(read_package_file(&bytes, &Limits::default())
        .expect("a package file")
        .package)
}

/// The names of `package`'s skills.
fn skills(package: &Package) -> Vec<String> {
    package
        .manifest()
        .skills
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// The warnings `events` recorded with `code`.
fn warnings(events: &Recorder, code: IssueCode) -> Vec<String> {
    events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) if issue.code == code => Some(issue.message.clone()),
            _ => None,
        })
        .collect()
}

/// The fixture's environment with `HOME` in the new directory `name` under its root, whose store
/// and caches are empty.
fn fresh_home(fixture: &Fixture, name: &str) -> Vec<(&'static str, OsString)> {
    let home = fixture.root.path().join(name);
    fs::create_dir_all(&home).expect("a directory");
    fixture
        .env()
        .into_iter()
        .map(|(key, value)| match key {
            "HOME" => (key, home.clone().into_os_string()),
            _ => (key, value),
        })
        .collect()
}

/// Every file under `dir`, with its bytes, by path; empty when `dir` does not exist.
fn files_under(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            let bytes = fs::read(&path).expect("a file");
            files.insert(path, bytes);
        }
    }
    files
}

/// The packages and the reference records of the store in `cx`'s data directory.
fn store_files(cx: &Context) -> (BTreeMap<PathBuf, Vec<u8>>, BTreeMap<PathBuf, Vec<u8>>) {
    let store = cx.dirs().data_dir().join("store");
    (
        files_under(&store.join("packages")),
        files_under(&store.join("references")),
    )
}

/// Commits the project `reviewer` with the skills `triage` and `review` at `agents/reviewer` of
/// the fixture's repository, tagged `reviewer-v1`, and returns the commit.
fn reviewer_in_repository(fixture: &Fixture) -> String {
    write_project(
        &fixture.repo.path().join("agents/reviewer"),
        "reviewer",
        "",
        &["triage", "review"],
    );
    let commit = fixture.repo.commit_all("reviewer");
    fixture.repo.git(&["tag", "reviewer-v1"]);
    commit
}

/// The `[base]` table of the fixture's repository at `path` with the ref line `git_ref`.
fn git_base(fixture: &Fixture, path: &str, git_ref: &str) -> String {
    format!(
        "\n[base]\ngit = \"{}\"\npath = \"{path}\"\n{git_ref}\n",
        fixture.git_url()
    )
}

/// The `[base]` digest of the fixture's lockfile.
fn locked_digest(fixture: &Fixture) -> Digest {
    let lockfile = fixture.lockfile();
    let base = &lockfile[lockfile.find("[base]").expect("a [base] entry")..];
    let line = base
        .lines()
        .find_map(|line| line.strip_prefix("digest = \""))
        .expect("a digest");
    line.trim_end_matches('"').parse().expect("a digest")
}

/// The part of `document` of `kind` named `name`.
fn part<'d>(
    document: &'d BaseReportDocument,
    kind: BasePartKind,
    name: Option<&str>,
) -> &'d BasePart {
    document
        .parts
        .iter()
        .find(|part| part.kind == kind && part.name.as_deref() == name)
        .unwrap_or_else(|| panic!("no part {kind:?} {name:?} in {:?}", document.parts))
}

/// A server table that runs the npm package `package`.
fn npm_server(name: &str, package: &str) -> String {
    format!(
        "\n[mcp-servers.{name}]\npackage = \"npm\"\nname = \"{package}\"\nversion = \"1.0.0\"\n"
    )
}

/// Writes the skill `name` with `allowed-tools: Read` at `dir/skills/<name>`.
fn reading_skill(dir: &Path, name: &str) {
    let skill = dir.join("skills").join(name);
    fs::create_dir_all(&skill).expect("a directory");
    fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: R.\nallowed-tools: Read\n---\nR\n"),
    )
    .expect("a file");
}

/// The servers of `document`'s base, each with whether it is new.
fn servers(document: &LockDocument) -> Vec<(String, bool)> {
    document
        .base
        .as_ref()
        .expect("the base's report")
        .servers
        .iter()
        .map(|server| (server.server.name.clone(), server.new))
        .collect()
}

/// The skills of `document` with their tools, each tool with whether it is new.
fn tools(document: &LockDocument) -> Vec<(String, Vec<(String, bool)>)> {
    document
        .skills
        .iter()
        .map(|skill| {
            let entries = skill
                .allowed_tools
                .iter()
                .map(|entry| (entry.value.clone(), entry.new))
                .collect();
            (skill.name.clone(), entries)
        })
        .collect()
}

/// `pandra add --base TEXT` in the fixture's project.
async fn add_base(fixture: &Fixture, text: &str) -> Result<AddDocument, OpError> {
    add(
        &fixture.context(NetworkMode::Online),
        AddRequest {
            source: AddSource::Input {
                text: text.to_owned(),
                path: None,
                git_ref: None,
            },
            kind: ComponentKind::Base,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
}

/// The fixture's `pandra.toml`.
fn definition_text(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.project().join("pandra.toml")).expect("the definition")
}

/// The project `reviewer` at `<root>/reviewer` with the skill `triage`, pushed to a new fake
/// registry as `acme/reviewer:1.2.0`; returns the registry and the reference.
async fn reviewer_in_registry(fixture: &Fixture) -> (crate::remote::Registry, String) {
    let reviewer = fixture.root.path().join("reviewer");
    write_project(&reviewer, "reviewer", "", &["triage"]);
    let registry = crate::remote::Registry::new();
    let artifact = crate::remote::artifact_of(&reviewer).await;
    registry
        .registry
        .put_package("acme/reviewer", Some("1.2.0"), &artifact);
    let reference = format!("{}/acme/reviewer:1.2.0", registry.host());
    (registry, reference)
}
