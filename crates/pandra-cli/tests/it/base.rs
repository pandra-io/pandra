//! The base on the command line: adding, inspecting, removing, and upgrading it.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_test_support::{FakeOciRegistry, PlainServer};

use crate::common::{Sandbox, assert_valid, json, text};

/// Writes `contents` at `rel` under `dir`, with its parent directories.
fn write(dir: &Path, rel: &str, contents: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create directories");
    fs::write(path, contents).expect("write file");
}

/// The projects of verification scenario 1: the base `reviewer` at `base` with a prompt and the skills `triage`
/// (which pre-approves `Read`), `legacy`, and `review`, and the project `mine` at `proj` with its
/// own `review` and two instructions entries, a file and an inline text. Returns the project's
/// directory and the base's digest as the build prints it.
fn projects(sandbox: &Sandbox) -> (PathBuf, String) {
    let base = sandbox.project("base");
    write(&base, "instructions.md", "Base rules.\n");
    write(
        &base,
        "skills/triage/SKILL.md",
        "---\nname: triage\ndescription: T.\nallowed-tools: Read\n---\nT\n",
    );
    for (skill, body) in [("legacy", "L"), ("review", "B")] {
        write(
            &base,
            &format!("skills/{skill}/SKILL.md"),
            &format!("---\nname: {skill}\ndescription: {skill}.\n---\n{body}\n"),
        );
    }
    write(
        &base,
        "pandra.toml",
        "name = \"reviewer\"\n\n[[instructions]]\npath = \"instructions.md\"\n\n\
         [prompt]\ntext = \"Triage the queue.\"\n\n\
         [skills.triage]\npath = \"skills/triage\"\n\n[skills.legacy]\npath = \"skills/legacy\"\n\n\
         [skills.review]\npath = \"skills/review\"\n",
    );
    write(&base, "LICENSE", "MIT\n");
    let out = sandbox.pandra(&base, ["build", "-o", "../base.pandra", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let digest = json(&out)["package"]["package_digest"]
        .as_str()
        .expect("a digest")
        .to_owned();

    let project = sandbox.project("proj");
    write(&project, "instructions.md", "House rules.\n");
    write(
        &project,
        "skills/review/SKILL.md",
        "---\nname: review\ndescription: Mine.\n---\nM\n",
    );
    write(
        &project,
        "pandra.toml",
        "name = \"mine\"\n\n[[instructions]]\npath = \"instructions.md\"\n\n\
         [[instructions]]\ntext = \"Be brief.\"\n\n[skills.review]\npath = \"skills/review\"\n",
    );
    (project, digest)
}

/// The line of `pandra.toml` in `dir` that starts with `start`, counted from 1.
fn line_of(dir: &Path, start: &str) -> usize {
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
    definition
        .lines()
        .position(|line| line.starts_with(start))
        .expect("the line")
        + 1
}

/// `sha256:` and the first 12 hexadecimal characters of `digest`.
fn short(digest: &str) -> String {
    format!("sha256:{}", &digest["sha256:".len().."sha256:".len() + 12])
}

#[test]
fn add_base_prints_what_the_base_contributes() {
    let sandbox = Sandbox::new();
    let (project, _) = projects(&sandbox);

    let out = sandbox.pandra(&project, ["add", "--base", "../base"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let line = line_of(&project, "[skills.review]");
    assert_eq!(
        text(&out.stdout),
        format!(
            "Added `[base]` to pandra.toml.\n\
             pandra.lock is not needed: nothing in pandra.toml is pinned\n\
             \n\
             Base ../base\n\
             \x20 inherited:\n\
             \x20   instructions         followed by this project's 2 entries\n\
             \x20   prompt\n\
             \x20   skills               legacy, triage\n\
             \x20 replaced by this project:\n\
             \x20   skill review         [skills.review] (pandra.toml:{line})\n\
             \n\
             triage pre-approves: Read (new)\n"
        )
    );
}

#[test]
fn inspect_of_the_project_prints_the_base() {
    let sandbox = Sandbox::new();
    let (project, _) = projects(&sandbox);
    let out = sandbox.pandra(&project, ["add", "--base", "../base"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(project.join("pandra.toml")).expect("the definition");
    // One entry left, so the line says `1 entry`.
    fs::write(
        project.join("pandra.toml"),
        definition
            .replace(
                "path = \"../base\"\n",
                "path = \"../base\"\nexclude-skills = [\"legacy\"]\n",
            )
            .replace("[[instructions]]\ntext = \"Be brief.\"\n\n", ""),
    )
    .expect("a file");
    let exclusion = line_of(&project, "exclude-skills");

    let out = sandbox.pandra(&project, ["agent", "inspect", "."], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let inherited = "  inherited:\n    instructions         followed by this project's 1 entry\n    prompt\n    skills               triage\n";
    let left_out =
        format!("  left out:\n    skill legacy         exclude-skills (pandra.toml:{exclusion})\n");
    assert!(stdout.contains(inherited), "{stdout}");
    assert!(stdout.ends_with(&left_out), "{stdout}");

    let out = sandbox.pandra(&project, ["agent", "inspect", ".", "--json"], &[]);
    let document = json(&out);
    assert_valid("inspect.schema.json", &document);
    let review = document["base"]["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|part| part["name"] == "review")
        .expect("the part review");
    assert_eq!(
        (&review["kind"], &review["fate"], &review["cause"]),
        (
            &serde_json::json!("skill"),
            &serde_json::json!("replaced"),
            &serde_json::json!("[skills.review]")
        )
    );
    let prompt = document["base"]["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|part| part["kind"] == "prompt")
        .expect("the part prompt");
    assert_eq!(prompt["fate"], serde_json::json!("inherited"));

    let out = sandbox.pandra(&project, ["build", "-o", "out.pandra"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("Wrote "), "{stdout}");
    assert!(!stdout.contains("Base "), "{stdout}");
}

/// The steps an offline add shows stay offline, and the command a clash with the base shows adds
/// the plugin when it is run.
#[test]
fn the_steps_of_an_offline_add_run_offline() {
    let sandbox = Sandbox::new();
    let (project, _) = projects(&sandbox);
    let out = sandbox.pandra(&project, ["add", "--base", "../base"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    for skill in ["triage", "x"] {
        write(
            &project,
            &format!("demo/skills/{skill}/SKILL.md"),
            &format!("---\nname: {skill}\ndescription: P.\n---\nP\n"),
        );
    }

    let out = sandbox.pandra(
        &project,
        ["--offline", "add", "./demo", "--skill", "x"],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.ends_with("  pandra remove x --offline\n  pandra add --plugin ./demo --offline\n"),
        "{stdout}"
    );
    let out = sandbox.pandra(&project, ["remove", "x"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let before = fs::read_to_string(project.join("pandra.toml")).expect("the definition");
    let out = sandbox.pandra(
        &project,
        ["--offline", "add", "--plugin", "./demo", "--json"],
        &[],
    );
    assert_ne!(out.status.code(), Some(0));
    let after = fs::read_to_string(project.join("pandra.toml")).expect("the definition");
    assert_eq!(after, before, "a refused add writes nothing");
    let command = json(&out)["error"]["remediation"][0]["command"]
        .as_str()
        .expect("a command")
        .to_owned();
    assert_eq!(
        command,
        "pandra add --plugin ./demo --exclude-skill triage --offline"
    );
    let out = sandbox.pandra(&project, command.split(' ').skip(1), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(project.join("pandra.toml")).expect("the definition");
    assert!(
        definition.ends_with("[plugins.demo]\npath = \"demo\"\nexclude-skills = [\"triage\"]\n"),
        "{definition}"
    );
}

#[test]
fn remove_base() {
    let sandbox = Sandbox::new();
    let (project, _) = projects(&sandbox);
    let out = sandbox.pandra(&project, ["add", "--base", "../base"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(&project, ["remove", "--base"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "Removed `[base]` from pandra.toml.\npandra.lock is not needed: nothing in pandra.toml is pinned\n"
    );
    let out = sandbox.pandra(&project, ["remove", "--base", "--json"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert_eq!(json(&out)["error"]["code"], "component_not_found");
}

#[test]
fn lock_upgrade_base_needs_no_name() {
    let sandbox = Sandbox::new();
    let (project, _) = projects(&sandbox);
    let out = sandbox.pandra(&project, ["add", "--base", "../base"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(&project, ["lock", "--upgrade", "--base"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "pandra.lock is not needed: nothing in pandra.toml is pinned\n"
    );
    let out = sandbox.pandra(&project, ["lock", "--upgrade", "x", "--base"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("--upgrade takes a skill's NAME or one of"),
        "{}",
        text(&out.stderr)
    );
    let out = sandbox.pandra(&project, ["lock", "--check", "--base"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("select what --upgrade re-resolves"),
        "{}",
        text(&out.stderr)
    );
}

/// Pushes the base of [`projects`] to a new fake registry as `acme/reviewer:1.2.0` and, with one
/// more skill, as `:1.3.0`. Returns the registry's server, the repository, and the two digests.
fn base_in_registry(sandbox: &Sandbox) -> (PlainServer, String, Vec<String>) {
    let registry = FakeOciRegistry::new();
    let server = PlainServer::start(registry.handler());
    let host = server.url("").trim_start_matches("http://").to_owned();
    let repository = format!("{host}/acme/reviewer");
    let base = sandbox.root.path().join("base");
    let definition = fs::read_to_string(base.join("pandra.toml")).expect("the definition");
    let mut digests = Vec::new();
    for (version, extra) in [
        ("1.2.0", ""),
        ("1.3.0", "\n[skills.extra]\npath = \"skills/extra\"\n"),
    ] {
        write(
            &base,
            "pandra.toml",
            &format!(
                "{}{extra}",
                definition.replace(
                    "name = \"reviewer\"\n",
                    &format!("name = \"reviewer\"\nversion = \"{version}\"\n"),
                )
            ),
        );
        write(
            &base,
            "skills/extra/SKILL.md",
            "---\nname: extra\ndescription: E.\n---\nE\n",
        );
        let out = sandbox.pandra(&base, ["push", &repository, "--json"], &[]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let digest = json(&out)["pushed"]["package_digest"].clone();
        digests.push(digest.as_str().expect("a digest").to_owned());
    }
    (server, repository, digests)
}

#[test]
fn an_oci_base_is_shown_by_its_tags_and_digests() {
    let sandbox = Sandbox::new();
    let (project, _) = projects(&sandbox);
    let (_server, repository, digests) = base_in_registry(&sandbox);
    let [old, new] = digests.as_slice() else {
        panic!("two digests: {digests:?}");
    };

    let out = sandbox.pandra(
        &project,
        ["add", "--base", &format!("{repository}:1.2.0")],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "  pinned base from {repository}:1.2.0 ({})\n",
            short(old)
        )),
        "{stdout}"
    );

    let out = sandbox.pandra(
        &project,
        ["add", "--base", &format!("{repository}:1.3.0")],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with(&format!(
            "Updated `[base]`\n  - source  {repository}:1.2.0\n  - digest  {}\n  + source  {repository}:1.3.0\n  + digest  {}\nUpdated pandra.lock\n",
            short(old),
            short(new)
        )),
        "{stdout}"
    );
    assert!(!stdout.contains("pinned again"), "{stdout}");
    let heading = format!("Base {repository}:1.3.0");
    assert!(
        stdout.lines().any(|line| line == heading),
        "{heading} in {stdout}"
    );

    let out = sandbox.pandra(&project, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sandbox.pandra(&project, ["agent", "inspect", "mine"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let host = repository.trim_end_matches("/acme/reviewer");
    assert!(
        stdout.contains(&format!(
            "\nBase                oci://{host}/acme/reviewer ({new})\n"
        )),
        "{stdout}"
    );
}
