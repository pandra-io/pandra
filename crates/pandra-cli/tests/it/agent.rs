//! Black-box tests of `pandra build` into the store, the `agent` commands, and the configuration
//! option: rendering, JSON documents, and errors.

use std::fs;
use std::path::PathBuf;

use pandra_test_support::{GitFixture, HarnessFixture, Scenario};
use serde_json::Value;

use crate::common;
use crate::runs::RunFixture;

use common::{Sandbox, assert_valid, json, text};

/// A project named `reviewer`, ready to build.
pub(crate) fn reviewer(sandbox: &Sandbox) -> PathBuf {
    let dir = sandbox.project("reviewer");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    dir
}

/// The first `sha256:` digest in `line`.
pub(crate) fn digest_in(line: &str) -> &str {
    let start = line.find("sha256:").expect("the line holds a digest");
    &line[start..start + "sha256:".len() + 64]
}

#[test]
fn inspect_shows_the_size_and_the_first_two_lines_of_the_instructions() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    // The second line is 210 characters, one of them an escape and one of two bytes.
    let instructions = format!(
        "\n# Reviewer\n\n   Review the diff \u{e9}.\u{1b}[2J{}  \nCheck the tests.\n\nRun them.\n",
        "x".repeat(188)
    );
    fs::write(dir.join("instructions.md"), &instructions).expect("write the instructions");

    let out = sandbox.pandra(&dir, ["agent", "inspect", "."], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let expected = format!(
        "\nInstructions ({} bytes)\n  # Reviewer\n  Review the diff \u{e9}.\\u{{1b}}[2J{}… 10 more characters\n  … 2 more lines\n",
        instructions.len(),
        "x".repeat(178)
    );
    assert!(stdout.contains(&expected), "{stdout}");
}

/// The step `pandra remove` gives for an argument that names a stored agent rather than a
/// component.
const AGENT_STEP: &str =
    "  To remove the agent from the store:\n    pandra agent remove reviewer\n";

#[test]
fn remove_of_a_stored_agent_gives_the_agent_remove_step() {
    let sandbox = Sandbox::new();
    let project = reviewer(&sandbox);
    let out = sandbox.pandra(&project, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let elsewhere = sandbox.project("elsewhere");

    // Each error of `pandra remove` gives the step: in a project that has no such component,
    // and outside a project.
    let rows = [
        (
            "in a project",
            &project,
            "error: nothing matches `reviewer`",
        ),
        ("outside a project", &elsewhere, "error: no pandra.toml in "),
    ];
    for (row, dir, error) in rows {
        let out = sandbox.pandra(dir, ["remove", "reviewer"], &[]);
        assert_eq!(out.status.code(), Some(1), "{row}");
        let stderr = text(&out.stderr);
        assert!(
            stderr.starts_with(error) && stderr.ends_with(AGENT_STEP),
            "{row}: {stderr}"
        );
    }

    // The step runs as printed.
    let step = AGENT_STEP.lines().nth(1).expect("the command").trim();
    let words: Vec<&str> = step.split(' ').collect();
    assert_eq!(words[0], "pandra");
    let out = sandbox.pandra(&elsewhere, &words[1..], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // A name the store no longer holds gets no such step.
    for (row, dir, _) in rows {
        let out = sandbox.pandra(dir, ["remove", "reviewer"], &[]);
        let stderr = text(&out.stderr);
        assert!(!stderr.contains("agent remove"), "{row}: {stderr}");
    }
}

/// The lookup for the step only reads the store, so a refused removal on a fresh data directory
/// leaves no store behind.
#[test]
fn remove_outside_a_project_creates_no_store() {
    let sandbox = Sandbox::new();
    let elsewhere = sandbox.project("elsewhere");

    let out = sandbox.pandra(&elsewhere, ["remove", "reviewer"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let store = sandbox.root.path().join("data/pandra/store");
    assert!(
        store.symlink_metadata().is_err(),
        "{} exists",
        store.display()
    );
}

#[test]
fn inspect_names_the_rows_as_the_approval_summary_does() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    fs::create_dir_all(dir.join("skills/check")).expect("create the skill");
    fs::write(
        dir.join("skills/check/SKILL.md"),
        "---\nname: check\ndescription: Checks.\nallowed-tools: Read\nhooks:\n  PreToolUse: []\n---\nCheck.\n",
    )
    .expect("write SKILL.md");
    let mut definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    definition.push_str("\n[skills.check]\npath = \"skills/check\"\n");
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");

    let out = sandbox.pandra(&dir, ["agent", "inspect", "."], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines.contains(&"Pre-approved tools   check: Read"),
        "{stdout}"
    );
    assert!(
        lines.contains(&"Removed from skills  check: hooks"),
        "{stdout}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with(&format!("Digest{}sha256:", " ".repeat(15)))),
        "{stdout}"
    );
}

#[test]
fn build_then_ls_inspect_save_rm() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);

    let out = sandbox.pandra(&dir, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let digest = digest_in(&stdout).to_owned();
    assert_eq!(
        stdout,
        format!("Built reviewer 0.1.0\n  Digest:  {digest}\n")
    );

    // An agent is ready once the harness it runs on is installed.
    let out = sandbox.pandra(&dir, ["agent", "list"], &[]);
    let stdout = text(&out.stdout);
    let words: Vec<&str> = stdout
        .lines()
        .nth(1)
        .expect("a row")
        .split_whitespace()
        .collect();
    assert_eq!(
        words[words.len() - 2..],
        ["no", "harness_not_found"],
        "{stdout}"
    );
    let bin = dir.join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(
        &bin,
        &Scenario {
            version: "2.1.285 (Claude Code)".to_owned(),
            steps: Vec::new(),
        },
    );
    let path = bin.to_str().expect("UTF-8");
    let out = sandbox.pandra(&dir, ["agent", "list"], &[("PATH", path)]);
    let stdout = text(&out.stdout);
    let rows: Vec<&str> = stdout.lines().collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert_eq!(
        rows[0].split_whitespace().collect::<Vec<_>>(),
        [
            "NAME",
            "AGENT",
            "REF",
            "DIGEST",
            "DESCRIPTION",
            "READY",
            "BLOCKERS"
        ],
        "{stdout}"
    );
    assert_eq!(
        rows[1].split_whitespace().nth(2),
        Some("-"),
        "a local name's REF: {stdout}"
    );
    assert!(
        rows[1].starts_with("reviewer")
            && rows[1].contains(&digest["sha256:".len()..][..12])
            && rows[1].split_whitespace().rev().take(2).eq(["-", "yes"]),
        "{stdout}"
    );

    let out = sandbox.pandra(&dir, ["agent", "list", "-q"], &[]);
    assert_eq!(text(&out.stdout), format!("reviewer@{digest}\n"));

    let out = sandbox.pandra(&dir, ["agent", "inspect", "reviewer"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains(&digest) && stdout.contains("Identities    reviewer (built from "),
        "{stdout}"
    );
    // A local name is no tag or branch, so no reference row repeats it.
    assert!(
        !stdout.lines().any(|line| line.starts_with("Reference")),
        "{stdout}"
    );

    let out = sandbox.pandra(
        &dir,
        ["agent", "save", "reviewer", "-o", "r.agent.tar"],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Saved reviewer 0.1.0\n  File:    r.agent.tar\n  Digest:  {digest}\n")
    );
    assert!(dir.join("r.agent.tar").is_file());

    let out = sandbox.pandra(&dir, ["agent", "remove", "reviewer"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "Removed reviewer 0.1.0\n  Reference:  reviewer\n  Digest:     {digest} (package deleted)\n"
        )
    );

    let out = sandbox.pandra(&dir, ["agent", "list", "-q"], &[]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
}

#[test]
fn rebuild_reports_the_move() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    let out = sandbox.pandra(&dir, ["build"], &[]);
    let old = digest_in(&text(&out.stdout)).to_owned();

    let out = sandbox.pandra(&dir, ["build"], &[]);
    assert_eq!(
        text(&out.stdout),
        format!("Built reviewer 0.1.0 (unchanged)\n  Digest:  {old}\n")
    );

    fs::write(dir.join("instructions.md"), "Be thorough.\n").expect("edit the instructions");
    let out = sandbox.pandra(&dir, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let new = digest_in(&stdout);
    assert_ne!(new, old);
    assert_eq!(
        stdout,
        format!("Built reviewer 0.1.0\n  Digest:    {new}\n  Previous:  {old} (package deleted)\n")
    );

    // Another name renames the agent.
    let out = sandbox.pandra(&dir, ["build", "--name", "other"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Built other 0.1.0\n  Digest:   {new}\n  Renamed:  reviewer -> other\n")
    );
}

#[test]
fn load_reads_a_package_file_under_a_name() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    let out = sandbox.pandra(&dir, ["build", "-o", "r.agent.tar"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let digest = digest_in(&text(&out.stdout)).to_owned();
    let config = sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&config).expect("the configuration directory");
    fs::write(
        config.join("config.toml"),
        "[secrets.tok]\nkeychain = { service = \"pandra\", account = \"tok\" }\n\n\
         [agents.\"copy\"]\nenv.TOKEN = { secret = \"tok\" }\n",
    )
    .expect("the configuration");

    let out = sandbox.pandra(
        &dir,
        ["agent", "load", "r.agent.tar", "--name", "copy"],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "Loaded copy 0.1.0\n  Digest:    {digest}\n  Settings:  env.TOKEN.secret\n  Secrets:   tok\n"
        )
    );

    // A local name is removed as its package's manifest names it, one block per name; the
    // approval of the digest follows the block of its last loaded name.
    let out = sandbox.pandra(&dir, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sandbox.pandra(&dir, ["agent", "trust", "copy"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sandbox.pandra(&dir, ["agent", "remove", "copy", "reviewer"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "Removed reviewer 0.1.0\n  Reference:  copy\n  Digest:     {digest}\n\n\
             Removed the approval\n  Digest:  {digest}\n\n\
             Removed reviewer 0.1.0\n  Reference:  reviewer\n  Digest:     {digest} (package deleted)\n\n\
             Its settings stay in config.toml.\nTo remove them:\n  pandra config unset agents.copy\n"
        )
    );
}

/// A blocker code shows once in a row, though the JSON keeps every issue.
#[test]
fn blockers_show_each_code_once() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("pandra.toml");
    fs::write(
        dir.join("pandra.toml"),
        format!(
            "{definition}\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\n\
             headers.Authorization = \"Bearer {{token}}\"\nheaders.X-Tenant = \"{{tenant}}\"\n\n\
             [mcp-servers.search.inputs.token]\nrequired = true\n\n\
             [mcp-servers.search.inputs.tenant]\nrequired = true\n"
        ),
    )
    .expect("pandra.toml");
    let out = sandbox.pandra(&dir, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(&dir, ["agent", "list"], &[]);
    let stdout = text(&out.stdout);
    let row = stdout
        .lines()
        .find(|line| line.starts_with("reviewer"))
        .unwrap_or_else(|| panic!("a row: {stdout}"));
    let blockers = row.split_whitespace().last().expect("BLOCKERS");
    let missing = blockers
        .split(',')
        .filter(|code| *code == "input_missing")
        .count();
    assert_eq!(missing, 1, "{row}");

    let out = sandbox.pandra(&dir, ["agent", "list", "--json"], &[]);
    let document = json(&out);
    let issues = document["agents"][0]["blockers"]
        .as_array()
        .expect("blockers")
        .iter()
        .filter(|issue| issue["code"] == "input_missing")
        .count();
    assert_eq!(issues, 2, "{document}");
}

#[test]
fn json_documents_match_their_schemas() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    sandbox.pandra(&dir, ["build", "-o", "r.agent.tar"], &[]);
    // The file holds another package than the build, so loading it renames nothing.
    fs::write(dir.join("instructions.md"), "Be thorough.\n").expect("edit the instructions");

    for (args, schema_name) in [
        (&["build", "--json"][..], "build.schema.json"),
        (&["agent", "list", "--json"], "agent-list.schema.json"),
        (
            &["agent", "inspect", "reviewer", "--json"],
            "inspect.schema.json",
        ),
        (&["agent", "inspect", ".", "--json"], "inspect.schema.json"),
        (
            &["agent", "save", "reviewer", "-o", "s.tar", "--json"],
            "save.schema.json",
        ),
        (
            &["agent", "load", "r.agent.tar", "--name", "copy", "--json"],
            "load.schema.json",
        ),
    ] {
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{args:?}: {}", text(&out.stderr));
        let document = json(&out);
        assert_valid(schema_name, &document);
    }

    let out = sandbox.pandra(&dir, ["agent", "trust", "copy"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sandbox.pandra(&dir, ["agent", "remove", "copy", "reviewer", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("agent-remove.schema.json", &document);
    assert_eq!(
        document["removed"][0]["approval_removed"]["kind"],
        Value::from("digest")
    );

    // A build and a load that rename their agent give the name they replaced.
    for (setup, args, schema_name, previous) in [
        (
            &["build"][..],
            &["build", "--name", "renamed", "--json"][..],
            "build.schema.json",
            "reviewer",
        ),
        (
            &["agent", "load", "r.agent.tar", "--name", "first"],
            &["agent", "load", "r.agent.tar", "--name", "second", "--json"],
            "load.schema.json",
            "first",
        ),
    ] {
        let out = sandbox.pandra(&dir, setup, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{setup:?}: {}",
            text(&out.stderr)
        );
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        let document = json(&out);
        assert_valid(schema_name, &document);
        assert_eq!(document["package"]["previous_name"], previous, "{args:?}");
    }
}

#[test]
fn config_file_option_selects_the_file() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    let config = dir.join("pandra-config.toml");
    fs::write(&config, "[agents.\"reviewer\"]\ntarget = \"claude\"\n").expect("write the config");

    let out = sandbox.pandra(
        &dir,
        ["--config-file", "pandra-config.toml", "build", "--json"],
        &[],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "name_in_use");

    let out = sandbox.pandra(
        &dir,
        ["build", "--json"],
        &[("PANDRA_CONFIG_FILE", "pandra-config.toml")],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "name_in_use");
}

#[test]
fn a_piped_listing_shows_whole_escaped_descriptions() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    // A project refuses control characters in a description, so the text holds the characters
    // `Untrusted` escapes that it allows: 5 characters with a backslash and a quote, then
    // multi-byte characters, 250 in all and past the 200 a message shows, with a tail of its own.
    let exact = format!("a\\b\"c{}TAIL", "\u{e9}".repeat(241));
    let definition = format!(
        "name = \"reviewer\"\nversion = \"0.1.0\"\ndescription = \"{}\"\n\n[[instructions]]\npath = \"instructions.md\"\n",
        exact.replace('\\', "\\\\").replace('"', "\\\"")
    );
    fs::write(dir.join("pandra.toml"), definition).expect("write the definition");
    let out = sandbox.pandra(&dir, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(&dir, ["agent", "list"], &[]);
    let stdout = text(&out.stdout);
    // Standard output is a pipe here, so the description is whole, only escaped.
    let shown = format!("a\\\\b\\\"c{}TAIL  ", "\u{e9}".repeat(241));
    assert!(stdout.contains(&shown), "{stdout:?}");

    let out = sandbox.pandra(&dir, ["agent", "list", "--json"], &[]);
    assert_eq!(json(&out)["agents"][0]["description"], Value::from(exact));
}

#[test]
fn inspect_in_a_linked_worktree_shows_the_directory_it_was_built_from() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    let repo = GitFixture::init(&dir);
    repo.commit_all("first");
    let worktree = sandbox.root.path().join("reviewer-fix");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "fix",
        worktree.to_str().expect("UTF-8"),
    ]);
    let main = fs::canonicalize(&dir).expect("canonical");
    let worktree = fs::canonicalize(worktree).expect("canonical");
    // A build in a repository reads its provenance with Git.
    let path = format!(
        "{}:/usr/bin:/bin",
        sandbox.root.path().join("bin").display()
    );

    for (place, shown) in [
        (&main, main.display().to_string()),
        (
            &worktree,
            format!("{} (built from {})", main.display(), worktree.display()),
        ),
    ] {
        let out = sandbox.pandra(place, ["agent", "inspect", "."], &[("PATH", &path)]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let stdout = text(&out.stdout);
        let row = stdout
            .lines()
            .find_map(|line| line.strip_prefix("Identities    "))
            .unwrap_or_else(|| panic!("an Identities row: {stdout}"));
        assert_eq!(row, shown, "in {}", place.display());
    }
}

/// Builds the fixture's project into the store as `reviewer`: the package's digest.
fn build_named(fixture: &RunFixture) -> String {
    let built = json(&fixture.pandra(["--json", "build", "--name", "reviewer"]));
    built["package"]["package_digest"]
        .as_str()
        .unwrap_or_else(|| panic!("no digest: {built}"))
        .to_owned()
}

/// Builds `reviewer` and makes it unreadable, then changes the project, so building it again
/// stores another package.
fn unreadable_build(fixture: &RunFixture) {
    let digest = build_named(fixture);
    common::make_unreadable(fixture.sandbox.root.path(), &digest);
    fs::write(
        fixture.project.join("instructions.md"),
        "Review it twice.\n",
    )
    .expect("change the instructions");
}

/// Loads a package file of the project as `reviewer`, approves it, and makes it unreadable, then
/// writes another build of the project over the file, so loading it again stores another package.
fn unreadable_load(fixture: &RunFixture) {
    common::ok(&fixture.pandra(["build", "-o", "reviewer.agent.tar"]));
    let loaded = json(&fixture.pandra([
        "--json",
        "agent",
        "load",
        "reviewer.agent.tar",
        "--name",
        "reviewer",
    ]));
    let digest = loaded["package"]["package_digest"]
        .as_str()
        .unwrap_or_else(|| panic!("no digest: {loaded}"))
        .to_owned();
    common::ok(&fixture.pandra(["agent", "trust", "reviewer"]));
    common::make_unreadable(fixture.sandbox.root.path(), &digest);
    fs::write(
        fixture.project.join("instructions.md"),
        "Review it twice.\n",
    )
    .expect("change the instructions");
    common::ok(&fixture.pandra(["build", "-o", "reviewer.agent.tar"]));
}

/// Builds `reviewer` unreadable as [`unreadable_build`] does, with a configuration file that
/// cannot be read, which only `--no-config` gets past.
fn unreadable_build_without_a_configuration(fixture: &RunFixture) {
    unreadable_build(fixture);
    let dir = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("config.toml"), "not toml\n").expect("write the configuration");
}

/// A row of [`an_unreadable_names_step_runs_as_printed`].
struct NameRow {
    label: &'static str,
    /// Stores `reviewer` and makes it unreadable.
    setup: fn(&RunFixture),
    /// The global options the run is given, which its step repeats.
    global: &'static [&'static str],
    /// The line before the step.
    intro: &'static str,
    /// The commands run after the step, before the run again.
    after: &'static [&'static [&'static str]],
}

/// The step a run of a local name prints when its stored package cannot be read builds or loads
/// the package again as printed, with the run's `--no-config`, and the run then succeeds, once a
/// loaded package, whose content changed, is approved again.
#[test]
fn an_unreadable_names_step_runs_as_printed() {
    const TRUST: &[&str] = &["agent", "trust", "reviewer"];
    let rows = [
        NameRow {
            label: "a built name",
            setup: unreadable_build,
            global: &[],
            intro: "To build the project again under its local name:",
            after: &[],
        },
        NameRow {
            label: "a loaded name",
            setup: unreadable_load,
            global: &[],
            intro: "To load the package file again under its local name:",
            after: &[TRUST],
        },
        NameRow {
            label: "without a configuration",
            setup: unreadable_build_without_a_configuration,
            global: &["--no-config"],
            intro: "To build the project again under its local name:",
            after: &[],
        },
    ];
    for NameRow {
        label,
        setup,
        global,
        intro,
        after,
    } in rows
    {
        let fixture = RunFixture::new(&Scenario::answer("ok"));
        setup(&fixture);
        let run: Vec<&str> = global
            .iter()
            .copied()
            .chain(["run", "reviewer", "--headless", "--prompt", "hi"])
            .collect();

        let refused = fixture.pandra(&run);

        assert_eq!(
            refused.status.code(),
            Some(1),
            "{label}: {}",
            text(&refused.stderr)
        );
        let step = common::printed_step(&text(&refused.stderr), intro);
        assert_eq!(step[..global.len()], *global, "{label}: {step:?}");
        let rebuilt = fixture.pandra(&step);
        assert_eq!(
            rebuilt.status.code(),
            Some(0),
            "{label}: {}",
            text(&rebuilt.stderr)
        );
        for command in after {
            common::ok(&fixture.pandra(*command));
        }
        let ran = fixture.pandra(&run);
        assert_eq!(ran.status.code(), Some(0), "{label}: {}", text(&ran.stderr));
    }
}

/// A damaged local names' record: `pandra build` refuses it with the step that deletes its file,
/// which runs as printed, deletes a link and never what the link points to, and lets the build go
/// on.
#[test]
fn a_damaged_store_record_s_step_deletes_it() {
    struct Row {
        label: &'static str,
        /// Damages the record at the first path, given the sandbox's root as the second.
        damage: fn(&std::path::Path, &std::path::Path),
    }
    let rows = [
        Row {
            label: "not JSON",
            damage: |names, _| fs::write(names, "not json").expect("damage the record"),
        },
        Row {
            label: "a link to a file outside the data directory",
            damage: |names, root| {
                let outside = root.join("outside.json");
                fs::rename(names, &outside).expect("move the record");
                std::os::unix::fs::symlink(&outside, names).expect("link");
            },
        },
    ];
    for row in rows {
        let fixture = RunFixture::new(&Scenario::answer("ok"));
        common::ok(&fixture.pandra(["build"]));
        let root = fixture.sandbox.root.path();
        let names = root.join("data/pandra/store/names.json");
        (row.damage)(&names, root);
        let outside = fs::read(root.join("outside.json")).ok();

        let refused = fixture.pandra(["--json", "build"]);
        assert_eq!(refused.status.code(), Some(1), "{}", row.label);
        let error = &json(&refused)["error"];
        let step = format!("rm -- {}", names.display());
        assert_eq!(
            (&error["code"], &error["remediation"][0]["command"]),
            (&Value::from("record_invalid"), &Value::from(step.as_str())),
            "{}",
            row.label
        );
        let printed = text(&fixture.pandra(["build"]).stderr);
        let line = printed
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("rm -- "))
            .unwrap_or_else(|| panic!("{}: no step in {printed}", row.label));

        let deleted = fixture
            .sandbox
            .program(
                "/bin/sh",
                &fixture.project,
                ["-c", line],
                &[("PATH", "/usr/bin:/bin")],
            )
            .output()
            .expect("run the step");

        assert_eq!(
            deleted.status.code(),
            Some(0),
            "{}: {}",
            row.label,
            text(&deleted.stderr)
        );
        assert!(fs::symlink_metadata(&names).is_err(), "{}", row.label);
        assert_eq!(
            fs::read(root.join("outside.json")).ok(),
            outside,
            "{}: the link's target",
            row.label
        );
        common::ok(&fixture.pandra(["build"]));
    }
}

/// A local name of an older form: `pandra build` refuses it with the step that removes it, which
/// runs as printed and reports no digest, since it does not read the entry.
#[test]
fn a_store_record_s_step_removes_it() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let names = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/store/names.json");
    let make_older = || {
        let mut record: Value =
            serde_json::from_slice(&fs::read(&names).expect("read the names")).expect("JSON");
        record["names"]["reviewer"]["bound_at"] = Value::from(5);
        fs::write(&names, serde_json::to_vec(&record).expect("JSON")).expect("write the names");
    };
    common::ok(&fixture.pandra(["build"]));
    make_older();
    let refused = fixture.pandra(["build"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    let printed = text(&refused.stderr);
    let step = printed
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("pandra agent remove"))
        .unwrap_or_else(|| panic!("no step in {printed}"));
    let args: Vec<&str> = step
        .strip_prefix("pandra ")
        .expect("a pandra command")
        .split(' ')
        .collect();

    let removed = fixture.pandra(&args);

    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed.stderr));
    assert_eq!(
        text(&removed.stdout),
        "Removed reviewer\n  Reference:  reviewer\n"
    );
    common::ok(&fixture.pandra(["build"]));
    make_older();
    let removed = fixture.pandra(["--json"].into_iter().chain(args));
    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed.stderr));
    assert_eq!(
        json(&removed)["removed"][0].get("package_digest"),
        Some(&Value::Null)
    );
}

/// A loaded copy of the project approved by its digest: the fixture and the digest.
fn approved_copy() -> (RunFixture, String) {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let out = fixture.pandra(["build", "-o", "r.agent.tar"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let digest = digest_in(&text(&out.stdout)).to_owned();
    common::ok(&fixture.pandra(["agent", "load", "r.agent.tar", "--name", "copy"]));
    common::ok(&fixture.pandra(["agent", "trust", "copy"]));
    (fixture, digest)
}

/// Makes the digest approval of `digest` one of an older form.
fn make_approval_older(fixture: &RunFixture, digest: &str) {
    let file = fixture.sandbox.root.path().join(format!(
        "data/pandra/approvals/digests/{}.json",
        &digest["sha256:".len()..]
    ));
    let mut record: Value =
        serde_json::from_slice(&fs::read(&file).expect("read the approval")).expect("JSON");
    record["approved_at"] = Value::from(5);
    fs::write(&file, serde_json::to_vec(&record).expect("JSON")).expect("write the approval");
}

/// `agent untrust` shows the approved digest only when it read the approval, and the step a run
/// gives for an approval of an older form removes it.
#[test]
fn untrust_shows_a_digest_only_when_it_read_one() {
    struct Row {
        label: &'static str,
        edit: fn(&RunFixture, &str),
        /// The digest row after `Removed the approval`, with `DIGEST` for the digest.
        rows: &'static str,
    }
    let rows = [
        Row {
            label: "an approval that reads",
            edit: |_, _| {},
            rows: "  Digest:  DIGEST\n",
        },
        Row {
            label: "an approval of an older form",
            edit: make_approval_older,
            rows: "",
        },
    ];
    for row in rows {
        let (fixture, digest) = approved_copy();
        (row.edit)(&fixture, &digest);

        let out = fixture.pandra(["agent", "untrust", &digest]);

        assert_eq!(
            out.status.code(),
            Some(0),
            "{}: {}",
            row.label,
            text(&out.stderr)
        );
        assert_eq!(
            text(&out.stdout),
            format!(
                "Removed the approval\n{}",
                row.rows.replace("DIGEST", &digest)
            ),
            "{}",
            row.label
        );
    }

    let (fixture, digest) = approved_copy();
    make_approval_older(&fixture, &digest);
    let refused = fixture.pandra(["run", "copy", "--headless", "--prompt", "hi"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    let printed = text(&refused.stderr);
    let step = printed
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("pandra agent untrust"))
        .unwrap_or_else(|| panic!("no step in {printed}"));
    assert_eq!(step, format!("pandra agent untrust {digest}"));
    let args = step.strip_prefix("pandra ").expect("a pandra command");
    common::ok(&fixture.pandra(args.split(' ')));

    let (fixture, digest) = approved_copy();
    make_approval_older(&fixture, &digest);
    let out = fixture.pandra(["--json", "agent", "untrust", &digest]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let removed = &json(&out)["removed"];
    assert_eq!(
        (removed.get("approved_digest"), removed.get("approved_at")),
        (Some(&Value::Null), Some(&Value::Null))
    );
}
