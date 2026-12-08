//! `pandra add`, `remove`, `lock`, and `--lock-update` end to end, against a Git server on this
//! machine.

use crate::common;
use crate::runs;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Sandbox, assert_valid, json, printed_step, text};
use pandra_package::{Limits, read_package_file};
use pandra_test_support::{GitFixture, Scenario, TempDir, TlsServer, UploadPack, link_git};
use runs::RunFixture;

pub(crate) const SKILL: &str =
    "---\nname: tdd\ndescription: Test first.\nallowed-tools: Read\n---\nBody.\n";
const REVIEW: &str =
    "---\nname: review\ndescription: Reviews code.\nallowed-tools: Read\n---\nBody.\n";

/// A Git repository with `skills/tdd` and a tag `v1`, served over TLS.
pub(crate) struct Remote {
    _dir: TempDir,
    /// The repository the server serves at `/skills`.
    pub(crate) repo: GitFixture,
    pub(crate) server: TlsServer,
}

impl Remote {
    pub(crate) fn new() -> Self {
        Self::serving(|server| server)
    }

    /// A remote whose server serves a client that speaks Git's protocol version 0 or 1 only the
    /// commits a ref points to, as `git http-backend` does by default.
    fn refusing_unadvertised() -> Self {
        Self::serving(UploadPack::without_reachable_wants)
    }

    fn serving(server: impl FnOnce(UploadPack) -> UploadPack) -> Self {
        let dir = TempDir::new();
        let repo = GitFixture::init(&dir.path().join("skills"));
        repo.write("skills/tdd/SKILL.md", SKILL.as_bytes());
        repo.commit_all("v1");
        repo.git(&["tag", "v1"]);
        let server = TlsServer::start(server(UploadPack::new(dir.path())).smart_http());
        Self {
            _dir: dir,
            repo,
            server,
        }
    }

    /// The repository's URL.
    pub(crate) fn repository(&self) -> String {
        self.server.url("/skills")
    }

    /// The source of the `tdd` skill at `v1`.
    fn tdd(&self) -> String {
        format!("{}//skills/tdd@v1", self.repository())
    }

    /// What `pandra` needs to fetch from the server: `git` on `PATH` and the test certificate
    /// authority.
    pub(crate) fn env(&self, path: &str) -> Vec<(&'static str, String)> {
        let ca = self.server.ca_file().to_string_lossy().into_owned();
        vec![
            ("PATH", path.to_owned()),
            ("GIT_CONFIG_NOSYSTEM", "1".to_owned()),
            ("GIT_CONFIG_GLOBAL", "/dev/null".to_owned()),
            ("GIT_SSL_CAINFO", ca.clone()),
            ("SSL_CERT_FILE", ca),
        ]
    }
}

fn system_path() -> String {
    std::env::var("PATH").expect("PATH")
}

/// Runs `pandra` in `dir` with the remote's environment and `extra`.
pub(crate) fn pandra(
    sandbox: &Sandbox,
    remote: &Remote,
    dir: &Path,
    args: &[&str],
    extra: &[(&str, &str)],
) -> Output {
    let env = remote.env(&system_path());
    let mut all: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    all.extend_from_slice(extra);
    sandbox.pandra(dir, args, &all)
}

pub(crate) fn initialized(sandbox: &Sandbox, remote: &Remote) -> PathBuf {
    let dir = sandbox.project("agent");
    let out = pandra(sandbox, remote, &dir, &["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    dir
}

/// Over Git's protocol version 0 or 1, a server that serves only what a ref points to refuses a
/// pin its branch moved away from, and the terminal and JSON outputs both show the whole
/// explanation, however long the URL and the revision make it.
#[test]
fn a_refused_pin_shows_the_whole_explanation() {
    let sandbox = Sandbox::new();
    let remote = Remote::refusing_unadvertised();
    let dir = initialized(&sandbox, &remote);
    let main = remote.tdd().replace("@v1", "@main");
    let added = pandra(&sandbox, &remote, &dir, &["add", &main], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    let pinned = remote.repo.git(&["rev-parse", "HEAD"]);
    remote.repo.git(&["tag", "-d", "v1"]);
    remote.repo.write("skills/tdd/notes.md", b"n\n");
    remote.repo.commit_all("v2");
    let explanation = format!(
        "cannot fetch {}//skills/tdd: the server does not allow asking for pinned revision {}, which \
         refs/heads/main no longer points to, over Git's protocol version 0 or 1; Git 2.26 or \
         later asks for it over protocol version 2, its default when `protocol.version` is not \
         set, or pin the source again with `pandra lock --upgrade`",
        remote.repository(),
        pinned.trim()
    );
    for version in ["0", "1"] {
        let parameters = format!("'protocol.version={version}'");
        let extra = [("GIT_CONFIG_PARAMETERS", parameters.as_str())];
        for json_output in [false, true] {
            // Without the fetched commit, the build asks the server for it again.
            for user_dir in ["cache", "data"] {
                let path = sandbox.root.path().join(user_dir);
                fs::remove_dir_all(&path).expect("empty a user directory");
                fs::create_dir(&path).expect("empty a user directory");
            }
            let mut args = vec!["build", "-o", "a.pandra"];
            if json_output {
                args.push("--json");
            }
            let built = pandra(&sandbox, &remote, &dir, &args, &extra);
            assert_eq!(built.status.code(), Some(1), "version {version}");
            let shown = if json_output {
                let document = json(&built);
                assert_eq!(document["error"]["code"], "source_unreachable");
                document["error"]["message"]
                    .as_str()
                    .expect("a message")
                    .to_owned()
            } else {
                text(&built.stderr)
            };
            assert!(
                shown.contains(&explanation),
                "version {version}, JSON {json_output}: {shown}"
            );
        }
    }
}

/// A commit given beside a repository written as `SOURCE` is refused, not dropped for the default
/// branch, and the printed `--git` form pins that commit.
#[test]
fn a_rev_beside_source_prints_the_git_form_that_pins_it() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let v1 = remote.repo.git(&["rev-parse", "v1"]).trim().to_owned();
    remote.repo.write("skills/tdd/SKILL.md", REVIEW.as_bytes());
    remote.repo.commit_all("main moves on");
    let dir = initialized(&sandbox, &remote);
    let before = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    let source = format!("{}//skills/tdd", remote.repository());

    let refused = pandra(
        &sandbox,
        &remote,
        &dir,
        &["add", &source, "--rev", &v1],
        &[],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", text(&refused.stderr));
    assert_eq!(
        fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml"),
        before
    );
    let stderr = text(&refused.stderr);
    let step: Vec<&str> = stderr
        .lines()
        .last()
        .expect("a step line")
        .split_whitespace()
        .skip(1)
        .collect();

    let added = pandra(&sandbox, &remote, &dir, &step, &[]);
    assert_eq!(
        added.status.code(),
        Some(0),
        "{stderr}{}",
        text(&added.stderr)
    );
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(
        definition.contains(&format!(
            "[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\nrev = \"{v1}\"\n",
            remote.repository()
        )),
        "{definition}"
    );
}

/// `remove` brings `pandra.lock` up to date, and shows a component it pinned again on the way as
/// a diff, colored on standard output when asked.
#[test]
fn remove_shows_what_it_pins_again_as_a_diff() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    let added = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    fs::create_dir_all(dir.join("skills/local")).expect("a directory");
    fs::write(
        dir.join("skills/local/SKILL.md"),
        "---\nname: local\ndescription: L.\n---\nL\n",
    )
    .expect("a file");
    let local = pandra(&sandbox, &remote, &dir, &["add", "./skills/local"], &[]);
    assert_eq!(local.status.code(), Some(0), "{}", text(&local.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
    fs::write(
        dir.join("pandra.toml"),
        definition.replace("tag = \"v1\"", "branch = \"main\""),
    )
    .expect("a file");

    let removed = pandra(
        &sandbox,
        &remote,
        &dir,
        &["--color", "always", "remove", "local"],
        &[],
    );

    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed.stderr));
    let v1 = remote.repo.git(&["rev-parse", "v1^{commit}"]);
    assert_eq!(
        text(&removed.stdout),
        format!(
            "Removed `[skills.local]` from pandra.toml.\nUpdated pandra.lock\n  pinned again skill tdd\n      source  {repository}//skills/tdd\n      commit  {v1}\n\x1b[31m    - ref     tag v1\x1b[0m\n\x1b[32m    + ref     branch main\x1b[0m\n",
            repository = remote.repository(),
            v1 = &v1.trim()[..12]
        )
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one project from its first add to an add of another ref"
)]
fn add_lock_build_round_trip() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);

    let added = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    let stdout = text(&added.stdout);
    let v1 = remote.repo.git(&["rev-parse", "v1^{commit}"]);
    let v1 = &v1.trim()[..12];
    let repository = remote.repository();
    assert!(
        stdout.starts_with(&format!(
            "Added `[skills.tdd]` to pandra.toml and updated pandra.lock.\n  pinned skill tdd from {repository}//skills/tdd (commit {v1})\n"
        )),
        "{stdout}"
    );
    let built = pandra(&sandbox, &remote, &dir, &["build", "-o", "a.pandra"], &[]);
    assert_eq!(built.status.code(), Some(0), "{}", text(&built.stderr));
    let package = fs::read(dir.join("a.pandra")).expect("read the package");
    let read = read_package_file(&package, &Limits::default()).expect("a package file");
    let manifest = read.package.manifest();
    assert_eq!(
        manifest
            .skills
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["tdd"]
    );
    let dependencies = &manifest
        .provenance
        .as_ref()
        .expect("provenance")
        .dependencies;
    assert_eq!(
        dependencies[0].uri,
        format!("git+{}", remote.server.url("/skills"))
    );
    let inspected = pandra(&sandbox, &remote, &dir, &["agent", "inspect", "."], &[]);
    assert_eq!(
        inspected.status.code(),
        Some(0),
        "{}",
        text(&inspected.stderr)
    );
    let shown = text(&inspected.stdout);
    let full_v1 = remote.repo.git(&["rev-parse", "v1^{commit}"]);
    assert!(
        shown
            .lines()
            .any(|line| line == "Pre-approved tools  tdd: Read"),
        "{shown}"
    );
    assert!(
        shown.contains(&format!(
            "\nSkills\n  tdd  git+{} at {}, path skills/tdd\n",
            remote.server.url("/skills"),
            full_v1.trim()
        )),
        "{shown}"
    );

    let offline = pandra(
        &sandbox,
        &remote,
        &dir,
        &["lock", "--upgrade", "--offline", "--json"],
        &[],
    );
    assert_eq!(offline.status.code(), Some(1));
    let document = json(&offline);
    assert_eq!(document["error"]["code"], "offline_unavailable");
    assert_eq!(
        document["error"]["remediation"][0]["command"], "pandra lock --upgrade --json",
        "the step runs the command online"
    );

    let upgrade = pandra(
        &sandbox,
        &remote,
        &dir,
        &["lock", "--upgrade", "--json"],
        &[("PANDRA_OFFLINE", "1")],
    );
    assert_eq!(upgrade.status.code(), Some(1));
    let document = json(&upgrade);
    assert_eq!(document["error"]["code"], "offline_unavailable");
    assert_eq!(
        document["error"]["remediation"][0]["command"],
        "env PANDRA_OFFLINE=0 pandra lock --upgrade --json"
    );

    let by_name = pandra(&sandbox, &remote, &dir, &["lock", "--upgrade", "tdd"], &[]);
    assert_eq!(by_name.status.code(), Some(0), "{}", text(&by_name.stderr));

    let again = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(
        text(&again.stdout),
        "`[skills.tdd]` is unchanged.\npandra.lock unchanged\n"
    );
    remote
        .repo
        .write("skills/tdd/SKILL.md", format!("{SKILL}More.\n").as_bytes());
    let main_commit = remote.repo.commit_all("more");
    let main_commit = &main_commit[..12];
    let main = remote.tdd().replace("@v1", "@main");
    let moved = pandra(&sandbox, &remote, &dir, &["add", &main], &[]);
    let stdout = text(&moved.stdout);
    assert!(
        stdout.starts_with(&format!(
            "Updated `[skills.tdd]`\n    source  {repository}//skills/tdd\n  - ref     tag v1\n  - commit  {v1}\n  + ref     branch main\n  + commit  {main_commit}\nUpdated pandra.lock\n"
        )),
        "{stdout}"
    );
    assert!(!stdout.contains('\u{1b}'), "{stdout}");
    assert!(!stdout.contains("pinned again"), "{stdout}");

    let back = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(back.status.code(), Some(0), "{}", text(&back.stderr));
    let colored = pandra(
        &sandbox,
        &remote,
        &dir,
        &["--color", "always", "add", &main],
        &[],
    );
    let stdout = text(&colored.stdout);
    assert!(
        stdout.contains("\u{1b}[31m  - ref     tag v1\u{1b}[0m\n"),
        "{stdout}"
    );
}

#[test]
fn a_local_skill_is_added_and_removed_by_its_table() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    fs::create_dir_all(dir.join("skills/review")).expect("create the skill directory");
    fs::write(dir.join("skills/review/SKILL.md"), REVIEW).expect("write SKILL.md");

    let added = pandra(&sandbox, &remote, &dir, &["add", "./skills/review"], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    assert_eq!(
        text(&added.stdout),
        "Added `[skills.review]` to pandra.toml.\npandra.lock is not needed: nothing in pandra.toml is pinned\nreview pre-approves: Read (new)\n"
    );
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(
        definition.ends_with("\n[skills.review]\npath = \"skills/review\"\n"),
        "{definition}"
    );

    let removed = pandra(&sandbox, &remote, &dir, &["remove", "review"], &[]);
    assert_eq!(
        text(&removed.stdout),
        "Removed `[skills.review]` from pandra.toml.\npandra.lock is not needed: nothing in pandra.toml is pinned\n"
    );
}

#[test]
fn a_key_that_is_not_the_name_shows_the_table_to_write() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    fs::create_dir_all(dir.join("skills/review")).expect("create the skill directory");
    fs::write(dir.join("skills/review/SKILL.md"), REVIEW).expect("write SKILL.md");
    let mut definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    definition.push_str("\n[skills.reviewer]\npath = \"skills/review\"\n");
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");

    let built = pandra(&sandbox, &remote, &dir, &["build", "-o", "a.pandra"], &[]);
    assert_eq!(built.status.code(), Some(1));
    assert_eq!(
        text(&built.stderr),
        "error: pandra.toml: `[skills.reviewer]` names a skill whose SKILL.md says `name: review`\n\nRename the table to:\n  [skills.review]\n"
    );

    let json_out = pandra(
        &sandbox,
        &remote,
        &dir,
        &["build", "-o", "a.pandra", "--json"],
        &[],
    );
    let issue = &json(&json_out)["error"]["issues"][0];
    assert_eq!(issue["code"], "skill_name_mismatch");
    assert_eq!(issue["details"]["key"], "reviewer");
    assert_eq!(issue["details"]["name"], "review");
    assert_eq!(issue["details"]["rename_to"], "[skills.review]");
    assert!(issue["details"]["line"].is_u64(), "{issue}");
}

#[test]
fn lock_check_exits_1_when_stale() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    let added = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read");
    fs::write(
        dir.join("pandra.toml"),
        definition.replace("tag = \"v1\"", "branch = \"main\""),
    )
    .expect("edit by hand");

    let check = pandra(&sandbox, &remote, &dir, &["lock", "--check", "--json"], &[]);

    assert_eq!(check.status.code(), Some(1));
    assert_eq!(json(&check)["error"]["code"], "lockfile_stale");
}

/// A stale lockfile stops `build` with one step, `pandra lock`: a second step with
/// `--lock-update` would read as a step to take after it, not as a choice.
#[test]
fn a_stale_build_suggests_only_pandra_lock() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    let added = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read");
    fs::write(
        dir.join("pandra.toml"),
        definition.replace("tag = \"v1\"", "branch = \"main\""),
    )
    .expect("edit by hand");

    let build = pandra(&sandbox, &remote, &dir, &["build", "--json"], &[]);

    assert_eq!(build.status.code(), Some(1));
    let error = &json(&build)["error"];
    assert_eq!(error["code"], "lockfile_stale");
    let commands: Vec<&str> = error["remediation"]
        .as_array()
        .expect("remediation")
        .iter()
        .filter_map(|step| step["command"].as_str())
        .collect();
    assert_eq!(commands, ["pandra lock"]);
    assert_eq!(
        error["remediation"][0]["description"],
        "bring pandra.lock up to date with pandra.toml"
    );
}

#[test]
fn a_stale_build_of_a_path_locks_in_its_directory() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    let added = pandra(&sandbox, &remote, &dir, &["add", &remote.tdd()], &[]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    fs::remove_file(dir.join("pandra.lock")).expect("remove pandra.lock");
    let above = sandbox.root.path();

    let build = pandra(&sandbox, &remote, above, &["build", "./agent"], &[]);
    assert_eq!(build.status.code(), Some(1));
    let stderr = text(&build.stderr);
    assert!(
        stderr.starts_with("error: pandra.lock is missing"),
        "{stderr}"
    );
    let canonical = fs::canonicalize(&dir).expect("canonical agent");
    let intro = format!(
        "To bring pandra.lock up to date with pandra.toml, run in {}:",
        canonical.display()
    );
    let step = printed_step(&stderr, &intro);
    assert_eq!(step, ["lock"]);

    // The step's command, run in the directory its description names.
    let lock = pandra(&sandbox, &remote, &canonical, &["lock"], &[]);
    assert_eq!(lock.status.code(), Some(0), "{}", text(&lock.stderr));
    let build = pandra(&sandbox, &remote, above, &["build", "./agent"], &[]);
    assert_eq!(build.status.code(), Some(0), "{}", text(&build.stderr));
}

#[test]
fn json_documents_match_their_schemas() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    let dir = initialized(&sandbox, &remote);
    let tdd = remote.tdd();
    for (args, schema_name) in [
        (&["add", tdd.as_str(), "--json"][..], "add.schema.json"),
        (&["lock", "--json"][..], "lock.schema.json"),
        (
            &["remove", "tdd", "--json"][..],
            "remove-components.schema.json",
        ),
    ] {
        let out = pandra(&sandbox, &remote, &dir, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        let document = json(&out);
        assert_valid(schema_name, &document);
    }
}

#[test]
fn run_lock_update() {
    let remote = Remote::new();
    let fixture = RunFixture::new(&Scenario::answer("Done."));
    let definition = fs::read_to_string(fixture.project.join("pandra.toml")).expect("read");
    fs::write(
        fixture.project.join("pandra.toml"),
        format!(
            "{definition}\n[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
            remote.server.url("/skills")
        ),
    )
    .expect("add a skill by hand");
    // The fake harness and the host's `git` only: the host's directories may hold real
    // harnesses.
    let harness_bin = sandbox_bin(&fixture);
    link_git(Path::new(&harness_bin));
    let path = harness_bin;
    let env = remote.env(&path);
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();

    let stale = fixture.pandra_with(["run", ".", "--prompt", "x", "--json"], &env);
    assert_eq!(stale.status.code(), Some(1));
    let error = runs::stream(&stale.stdout)
        .into_iter()
        .find(|event| event["type"] == "error")
        .expect("an error event");
    // The project had no lockfile yet, so it is missing rather than stale.
    assert_eq!(error["code"], "lockfile_missing");
    let updated = fixture.pandra_with(["run", ".", "--prompt", "x", "--lock-update"], &env);

    assert_eq!(updated.status.code(), Some(0), "{}", text(&updated.stderr));
    assert!(fixture.project.join("pandra.lock").is_file());
}

/// The directory that holds the fake harness of `fixture`.
pub(crate) fn sandbox_bin(fixture: &RunFixture) -> String {
    fixture
        .sandbox
        .root
        .path()
        .join("bin")
        .to_string_lossy()
        .into_owned()
}

/// The text of the lockfile's entry whose header is `header`, up to the next table.
fn lock_entry<'l>(lockfile: &'l str, header: &str) -> &'l str {
    let start = lockfile.find(header).expect("the entry");
    let rest = &lockfile[start + header.len()..];
    &rest[..rest.find("\n[").unwrap_or(rest.len())]
}

/// `--prompt` selects the prompt on `add`, `lock --upgrade`, and `remove`: the upgrade moves the
/// prompt's pin and not the instructions' pin from the same branch, the step of `prompt_exists`
/// runs as printed, and `--initial-prompt` is an unknown option.
#[test]
fn the_prompt_component_takes_prompt_on_add_remove_and_lock() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    remote.repo.write("prompts/start.md", b"Start.\n");
    remote.repo.write("prompts/rules.md", b"Rules.\n");
    let first = remote.repo.commit_all("prompts");
    let dir = initialized(&sandbox, &remote);
    let url = remote.repository();
    let add = |flag: &str, path: &str| {
        let args = [
            "--json", "add", flag, "--git", &url, "--path", path, "--branch", "main",
        ];
        pandra(&sandbox, &remote, &dir, &args, &[])
    };
    // Each kind's JSON names its own component, so a kind reported as another fails.
    let components = |document: &serde_json::Value| -> Vec<String> {
        document
            .as_array()
            .expect("changes")
            .iter()
            .map(|change| change["component"].as_str().expect("a kind").to_owned())
            .collect()
    };
    for (flag, path, kind) in [
        ("--prompt", "prompts/start.md", "prompt"),
        ("--instructions", "prompts/rules.md", "instructions"),
    ] {
        let added = add(flag, path);
        assert_eq!(
            added.status.code(),
            Some(0),
            "{flag}: {}",
            text(&added.stderr)
        );
        assert_eq!(components(&json(&added)["added"]), [kind], "{flag}");
    }
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
    assert!(definition.contains("\n[prompt]\n"), "{definition}");

    remote.repo.write("prompts/start.md", b"Start again.\n");
    remote.repo.write("prompts/rules.md", b"Rules again.\n");
    let second = remote.repo.commit_all("again");
    let upgraded = pandra(
        &sandbox,
        &remote,
        &dir,
        &["--json", "lock", "--upgrade", "--prompt"],
        &[],
    );
    assert_eq!(
        upgraded.status.code(),
        Some(0),
        "{}",
        text(&upgraded.stderr)
    );
    assert_eq!(
        components(&json(&upgraded)["lockfile"]["repinned"]),
        ["prompt"]
    );
    let lockfile = fs::read_to_string(dir.join("pandra.lock")).expect("the lockfile");
    let revision = |commit: &str| format!("revision = \"{}\"", commit.trim());
    assert!(
        lock_entry(&lockfile, "[prompt]\n").contains(&revision(&second)),
        "{lockfile}"
    );
    assert!(
        lock_entry(&lockfile, "[[instructions]]\n").contains(&revision(&first)),
        "{lockfile}"
    );

    let again = add("--prompt", "prompts/start.md");
    assert_eq!(again.status.code(), Some(1), "{}", text(&again.stderr));
    let error = json(&again);
    assert_eq!(error["error"]["code"], "prompt_exists", "{error}");
    let step = error["error"]["remediation"][0]["command"]
        .as_str()
        .expect("a step");
    assert_eq!(step, "pandra remove --prompt");
    // The step as printed, with `--json` before it for the document.
    let args: Vec<&str> = ["--json"]
        .into_iter()
        .chain(step.split(' ').skip(1))
        .collect();
    let removed = pandra(&sandbox, &remote, &dir, &args, &[]);
    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed.stderr));
    assert_eq!(components(&json(&removed)["removed"]), ["prompt"]);
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
    assert!(!definition.contains("[prompt]"), "{definition}");
    let lockfile = fs::read_to_string(dir.join("pandra.lock")).expect("the lockfile");
    assert!(!lockfile.contains("[prompt]"), "{lockfile}");

    let old = add("--initial-prompt", "prompts/start.md");
    assert_eq!(old.status.code(), Some(2), "{}", text(&old.stderr));
    let unchanged = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
    assert_eq!(unchanged, definition);
}
