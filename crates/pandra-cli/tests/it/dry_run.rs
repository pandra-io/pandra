//! Black-box tests of `pandra run --dry-run`: the plan as people read it, its one JSON document,
//! and its exit codes.

use std::fs;

use pandra_test_support::Scenario;

use crate::common;
use crate::runs;

use common::{assert_valid, json, text};
use runs::{RunFixture, assert_snapshot};

/// A configured target `w`, the default, with the environment layers and a credential.
const CONFIG: &str = r#"[defaults]
target = "w"

[defaults.env]
LAYER = "d"

[harnesses.claude-code.env]
DISABLE_TELEMETRY = "1"

[targets.w]
harness = "claude-code"
model = "m"
effort = "high"
env.ANTHROPIC_API_KEY = { secret = "k" }
env.GW = "g"

[secrets.k]
command = "printf v"
"#;

#[test]
fn dry_run_layout_and_json() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let config = fixture.sandbox.root.path().join("config.toml");
    fs::write(&config, CONFIG).expect("write the configuration");
    let file = [("PANDRA_CONFIG_FILE", config.to_str().expect("UTF-8"))];

    let out = fixture.pandra_with(
        ["run", ".", "--prompt", "hi", "--model", "x", "--dry-run"],
        &file,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    assert_snapshot("dry-run.txt", &fixture.normalize(&text(&out.stdout)));
    assert!(fixture.harness.invocations().is_empty(), "nothing started");

    let out = fixture.pandra_with(
        [
            "run",
            ".",
            "--prompt",
            "hi",
            "--model",
            "x",
            "--dry-run",
            "--json",
        ],
        &file,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(text(&out.stdout).lines().count(), 1, "one document");

    let out = fixture.pandra_with(
        [
            "run",
            ".",
            "--prompt",
            "hi",
            "--target",
            "nope",
            "--dry-run",
        ],
        &file,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_snapshot(
        "dry-run-target-missing.txt",
        &fixture.normalize(&text(&out.stdout)),
    );
}

#[test]
fn the_plan_counts_prompt_appends_without_their_text() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let args = [
        "run",
        ".",
        "--prompt",
        "hi",
        "--prompt-append",
        "APPEND-MARKER-1",
        "--prompt-append",
        "APPEND-MARKER-2",
        "--dry-run",
    ];
    let out = fixture.pandra(args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let row = "Prompt      --prompt + 2 --prompt-append";
    assert!(stdout.lines().any(|line| line == row), "{stdout}");
    assert!(!stdout.contains("APPEND-MARKER"), "{stdout}");

    let out = fixture.pandra(args.into_iter().chain(["--json"]));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(document["plan"]["prompt_append"], 2, "{document}");
    assert!(!text(&out.stdout).contains("APPEND-MARKER"), "{document}");
}

/// Without `--prompt`, the plan names the package's prompt as `package`, with no origin.
#[test]
fn a_package_prompt_names_the_package() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let definition = fixture.project.join("pandra.toml");
    let mut toml = fs::read_to_string(&definition).expect("read pandra.toml");
    toml.push_str("\n[prompt]\ntext = \"Review it.\"\n");
    fs::write(&definition, toml).expect("write pandra.toml");
    let args = ["run", ".", "--dry-run", "--headless"];

    let out = fixture.pandra(args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.lines().any(|line| line == "Prompt      package"),
        "{stdout}"
    );

    let out = fixture.pandra(args.into_iter().chain(["--json"]));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(document["plan"]["prompt"], "package", "{document}");
}

/// A dry run's step that installs a pinned harness leaves the offline mode `PANDRA_OFFLINE`
/// turned on, as the run's step does; `--offline` needs no such prefix, since the step does not
/// repeat it.
/// A first prompt that `agy` may read as one of its commands is a problem of the plan, which still
/// comes as one document.
#[test]
fn a_prompt_agy_may_run_as_a_command_is_a_problem_of_the_plan() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));

    let out = fixture.pandra([
        "run",
        ".",
        "--harness",
        "antigravity",
        "--prompt",
        "/lint the change",
        "--dry-run",
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    let refused: Vec<&serde_json::Value> = document["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .filter(|problem| problem["code"] == "prompt_is_command")
        .map(|problem| &problem["details"])
        .collect();
    assert_eq!(
        refused,
        [&serde_json::json!({ "command": "lint" })],
        "{document}"
    );
}

#[test]
fn offline_install_steps_go_online() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let dir = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(
        dir.join("config.toml"),
        "[harnesses.claude-code]\nversion = \"2.1.311\"\n",
    )
    .expect("write the configuration");
    let steps = |document: &serde_json::Value| -> Vec<String> {
        document["problems"]
            .as_array()
            .expect("problems")
            .iter()
            .flat_map(|problem| problem["remediation"].as_array().expect("steps").clone())
            .filter_map(|step| step["command"].as_str().map(str::to_owned))
            .collect()
    };

    let out = fixture.pandra_with(
        ["run", ".", "--prompt", "hi", "--dry-run", "--json"],
        &[("PANDRA_OFFLINE", "1")],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        steps(&json(&out)).contains(
            &"env PANDRA_OFFLINE=0 pandra harness install claude-code@2.1.311".to_owned()
        ),
        "{}",
        text(&out.stdout)
    );

    let out = fixture.pandra([
        "--offline",
        "run",
        ".",
        "--prompt",
        "hi",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        steps(&json(&out)).contains(&"pandra harness install claude-code@2.1.311".to_owned()),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn a_resumed_replace_is_kept_from_the_session() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let config = fixture.sandbox.root.path().join("config.toml");
    let identity = fs::canonicalize(&fixture.project).expect("the project");
    fs::write(
        &config,
        format!(
            "[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
            identity.display()
        ),
    )
    .expect("write the configuration");
    let file = [("PANDRA_CONFIG_FILE", config.to_str().expect("UTF-8"))];
    let planned = fixture.pandra_with(["run", ".", "--prompt", "hi", "--dry-run"], &file);
    assert_eq!(planned.status.code(), Some(0), "{}", text(&planned.stderr));
    let stdout = text(&planned.stdout);
    let row = "Instructions  replace                                   agent settings";
    assert!(stdout.lines().any(|line| line == row), "{stdout}");
    let out = fixture.pandra_with(["run", ".", "--prompt", "hi"], &file);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = fixture.session_id();
    let inspected = fixture.pandra_with(["session", "inspect", &session], &file);
    let stdout = text(&inspected.stdout);
    assert!(
        stdout.lines().any(|line| line == "Instructions replace"),
        "{stdout}"
    );
    let unset = fixture.pandra_with(
        [
            "config",
            "unset",
            "--agent",
            identity.to_str().expect("UTF-8"),
            "instructions-mode",
        ],
        &file,
    );
    assert_eq!(unset.status.code(), Some(0), "{}", text(&unset.stderr));

    let out = fixture.pandra_with(
        ["resume", &session, "--prompt", "again", "--dry-run"],
        &file,
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line == "Instructions  replace (kept from the session)"),
        "{stdout}"
    );
    // Off a terminal, the resume is headless, and the row says why.
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("Mode        headless ")
                && line.ends_with("  not a terminal")),
        "{stdout}"
    );
}

/// The `Added` group: `no` with the path of an `AGENTS.md` no source adds, `yes` with the skills
/// a flag adds and the flag as their origin, and the removals row of a skill Pandra changes; a
/// source given twice counts once. Without any source, both rows say `no` with the files.
#[test]
fn dry_run_shows_what_pandra_adds() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let dir = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(dir.join("skills/decide")).expect("create the skill");
    fs::write(dir.join("AGENTS.md"), "Be brief.").expect("write the instructions");
    fs::write(
        dir.join("skills/decide/SKILL.md"),
        "---\nname: decide\ndescription: Decide.\nhooks:\n  PreToolUse: []\n---\nDecide.\n",
    )
    .expect("write the skill");

    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "hi",
        "--dry-run",
        "--skill-sources",
        "pandra",
        "--skill-sources",
        "pandra",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    assert_snapshot("dry-run-added.txt", &fixture.normalize(&text(&out.stdout)));

    // With no source at all, the group still lists the files the sources leave out.
    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    let stdout = fixture.normalize(&text(&out.stdout));
    let added: Vec<&str> = stdout
        .lines()
        .skip_while(|line| *line != "Added")
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(
        added,
        [
            "Added",
            "  instructions  pandra  no   <root>/config/pandra/AGENTS.md",
            "                home    no   no files found",
            "                repo    no   no files found",
            "  skills        pandra  no   decide",
            "                home    no   not supported by claude-code",
        ]
    );

    // A file of the harness's own is enough for the group to be shown.
    fs::remove_dir_all(&dir).expect("remove the Pandra-level files");
    let home = fixture.sandbox.root.path().join("home/.claude");
    fs::create_dir_all(&home).expect("create ~/.claude");
    fs::write(home.join("CLAUDE.md"), "Home.").expect("write CLAUDE.md");
    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    let stdout = fixture.normalize(&text(&out.stdout));
    let added: Vec<&str> = stdout
        .lines()
        .skip_while(|line| *line != "Added")
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(
        added,
        [
            "Added",
            "  instructions  pandra  no   AGENTS.md not found",
            "                home    no   <root>/home/.claude/CLAUDE.md",
            "                repo    no   no files found",
            "  skills        pandra  no   skills not found",
            "                home    no   not supported by claude-code",
        ]
    );
}

/// Each instruction source has its row, with the files it reads and the ones it leaves out, and
/// the flags that chose the sources (`dry-run-added-sources.txt`).
#[test]
fn dry_run_shows_each_source() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let root = fixture.sandbox.root.path();
    let dir = root.join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("AGENTS.md"), "Be brief.").expect("write the instructions");
    let home = root.join("home/.claude");
    fs::create_dir_all(&home).expect("create ~/.claude");
    fs::write(home.join("CLAUDE.md"), "Home.").expect("write CLAUDE.md");
    let project = root.join("reviewer");
    fs::write(project.join("AGENTS.md"), "Repo.").expect("write AGENTS.md");
    fs::write(root.join("outside.md"), "Out.").expect("write outside.md");
    fs::create_dir_all(project.join(".claude")).expect("create .claude");
    std::os::unix::fs::symlink(root.join("outside.md"), project.join(".claude/AGENTS.md"))
        .expect("link .claude/AGENTS.md");

    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "hi",
        "--dry-run",
        "--instruction-sources",
        "home",
        "--instruction-sources",
        "repo",
    ]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    assert_snapshot(
        "dry-run-added-sources.txt",
        &fixture.normalize(&text(&out.stdout)),
    );
}

/// The guide's row: `yes  built in` on Claude Code, `no  not supported by codex` on Codex, with
/// `[defaults]` as its origin either way.
#[test]
fn dry_run_shows_the_guide() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let dir = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(
        dir.join("config.toml"),
        "[defaults]\ninstruction-sources = [\"skill-guide\"]\n",
    )
    .expect("write the configuration");
    let rows = [
        (
            "claude-code",
            "  instructions  skill-guide  yes  built in              defaults",
        ),
        (
            "codex",
            "  instructions  skill-guide  no   not supported by codex  defaults",
        ),
    ];
    for (harness, guide) in rows {
        let out = fixture.pandra([
            "run",
            ".",
            "--prompt",
            "hi",
            "--dry-run",
            "--harness",
            harness,
        ]);

        let stdout = fixture.normalize(&text(&out.stdout));
        let added: Vec<&str> = stdout
            .lines()
            .skip_while(|line| *line != "Added")
            .take(3)
            .collect();
        assert_eq!(
            added,
            [
                "Added",
                guide,
                "                pandra       no   AGENTS.md not found   defaults",
            ],
            "{harness}: {stdout}"
        );
    }
}

/// The `Preload` row follows the workspace: each preloaded skill with the size of its `SKILL.md`,
/// then each entry the run does not install, with the key that chose the list; an empty list
/// shows no row.
#[test]
fn dry_run_shows_each_preload_with_its_size() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let definition = fixture.project.join("pandra.toml");
    let toml = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        format!("{toml}\n[skills.review]\npath = \"skills/review\"\n"),
    )
    .expect("write pandra.toml");
    // 4,352 bytes: 4.25 KiB.
    let skill = format!(
        "---\nname: review\ndescription: d\n---\n{}\n",
        "x".repeat(4315)
    );
    fs::create_dir_all(fixture.project.join("skills/review")).expect("create the skill");
    fs::write(fixture.project.join("skills/review/SKILL.md"), skill).expect("write SKILL.md");
    let dir = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    let rows = [
        (
            "two entries",
            "[defaults]\npreload-skills = [\"typo\", \"review\"]\n",
            vec!["Preload     review (4.2 KiB), typo (not found)          defaults"],
        ),
        ("an empty list", "[defaults]\npreload-skills = []\n", vec![]),
    ];
    for (row, config, want) in rows {
        fs::write(dir.join("config.toml"), config).expect("write the configuration");

        let out = fixture.pandra(["run", ".", "--prompt", "hi", "--dry-run"]);

        let stdout = fixture.normalize(&text(&out.stdout));
        let after_workspace: Vec<&str> = stdout
            .lines()
            .skip_while(|line| !line.starts_with("Workspace "))
            .skip(1)
            .take_while(|line| !line.is_empty())
            .collect();
        assert_eq!(after_workspace, want, "{row}: {stdout}");
    }
}

/// The dry run of a resume shows the session's preloads with the sizes of their first text, kept
/// from the session, after the list and both skills changed.
#[test]
fn dry_run_of_resume_shows_the_kept_preloads() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    // Pandra-level skills, beside the configuration file, which a resume would read anew.
    let dir = fixture.sandbox.root.path().join("config/pandra");
    let skill = |name: &str, body: usize| {
        let text = format!(
            "---\nname: {name}\ndescription: d\n---\n{}\n",
            "x".repeat(body)
        );
        fs::create_dir_all(dir.join("skills").join(name)).expect("create the skill");
        fs::write(dir.join("skills").join(name).join("SKILL.md"), text).expect("write SKILL.md");
    };
    // 4,352 bytes, 4.25 KiB, and 2,000 bytes, 1.95 KiB.
    skill("review", 4315);
    skill("lint", 1965);
    fs::write(
        dir.join("config.toml"),
        "[defaults]\nskill-sources = [\"pandra\"]\npreload-skills = [\"review\", \"lint\"]\n",
    )
    .expect("write the configuration");
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = fixture.session_id();
    fs::write(
        dir.join("config.toml"),
        "[defaults]\nskill-sources = [\"pandra\"]\npreload-skills = []\n",
    )
    .expect("write the configuration");
    skill("review", 10);
    skill("lint", 10);

    let out = fixture.pandra(["resume", &session, "--prompt", "again", "--dry-run"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let row = "Preload     lint (1.9 KiB), review (4.2 KiB)            kept from the session";
    assert!(stdout.lines().any(|line| line == row), "{stdout}");
}

/// Sources with no files beside the configuration read `AGENTS.md not found` and `skills not found`; with
/// neither sources nor files, the group is left out (`dry-run.txt`).
#[test]
fn dry_run_shows_sources_without_files() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));

    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "hi",
        "--dry-run",
        "--instruction-sources",
        "pandra",
        "--skill-sources",
        "pandra",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    assert_snapshot(
        "dry-run-added-none.txt",
        &fixture.normalize(&text(&out.stdout)),
    );
}

/// A step the dry run prints keeps the source flags, `none` included, and the run it starts gets
/// the sources the flags chose.
#[test]
fn a_printed_step_keeps_the_source_flags() {
    let fixture = RunFixture::new(&Scenario::answer("OK").with_effort(Some("high")));
    let dir = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("AGENTS.md"), "Be brief.").expect("write the instructions");

    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "hi",
        "--dry-run",
        "--instruction-sources",
        "none",
        "--skill-sources",
        "pandra",
        "--",
        "--effort",
        "high",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let step = stdout.lines().last().expect("a step").trim();
    assert_eq!(
        step,
        "pandra run . --dry-run --instruction-sources none --skill-sources pandra --headless --prompt hi --effort LEVEL",
        "{stdout}"
    );

    // The step, run as printed with its placeholder filled in, plans a run that starts; without
    // `--dry-run`, it runs.
    let args: Vec<&str> = step
        .split_whitespace()
        .skip(1)
        .map(|word| if word == "LEVEL" { "high" } else { word })
        .collect();
    let out = fixture.pandra(&args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = fixture.pandra(args.iter().filter(|word| **word != "--dry-run"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = fixture.pandra(["session", "inspect", &fixture.session_id(), "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let added = &json(&out)["sessions"][0]["runs"][0]["added"];
    assert_eq!(
        added["instruction_sources"],
        serde_json::json!([]),
        "{added}"
    );
    assert_eq!(
        added["skill_sources"],
        serde_json::json!(["pandra"]),
        "{added}"
    );
    assert_eq!(added["instructions"], serde_json::json!([]), "{added}");
}

/// The interaction mode's row of a dry run's plan.
fn mode_row(stdout: &str) -> &str {
    stdout
        .lines()
        .find(|line| line.starts_with("Mode "))
        .unwrap_or_else(|| panic!("a mode row: {stdout}"))
}

#[test]
fn a_detached_dry_run_is_headless_by_detach_and_starts_nothing() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));

    // Standard output is a pipe, which alone would make the run headless as `not a terminal`.
    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--detach", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let row = mode_row(&stdout);
    assert!(
        row.starts_with("Mode        headless ") && row.ends_with("  --detach"),
        "{row}"
    );

    // `--dry-run` decides the output: the plan document.
    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "hi",
        "--detach",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(document["plan"]["mode"], "headless");

    assert!(fixture.harness.invocations().is_empty(), "nothing started");
    assert!(fixture.sessions().is_empty(), "no session");
}

#[test]
fn a_detached_resume_dry_run_is_headless_by_detach() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = fixture.session_id();
    let started = fixture.harness.invocations().len();

    let out = fixture.pandra([
        "resume",
        &session,
        "--prompt",
        "again",
        "--detach",
        "--dry-run",
    ]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let row = mode_row(&stdout);
    assert!(
        row.starts_with("Mode        headless ") && row.ends_with("  --detach"),
        "{row}"
    );
    assert_eq!(
        fixture.harness.invocations().len(),
        started,
        "nothing started"
    );
}

/// A VM's plan, a tag beside the VM's fields, is valid against the published schema.
#[test]
fn a_vm_plan_is_valid() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let guest = fixture.sandbox.root.path().join("guest");
    let out = fixture.pandra_with(
        [
            "run",
            ".",
            "--prompt",
            "hi",
            "--backend",
            "vm",
            "--cpus",
            "2",
            "--dry-run",
            "--json",
        ],
        &[("PANDRA_TEST_GUEST", guest.to_str().expect("UTF-8"))],
    );

    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(document["plan"]["backend"]["kind"], "vm", "{document}");
    assert_eq!(
        document["plan"]["backend"]["cpus"]["value"], 2,
        "{document}"
    );
}

/// A host run's dry run with a configured policy says, after its `Backend` line, that the host
/// does not enforce it.
#[test]
fn a_host_dry_run_says_the_policy_is_not_enforced() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let config = fixture.sandbox.root.path().join("config.toml");
    fs::write(&config, "[policy]\nnetwork-preset = \"balanced\"\n")
        .expect("write the configuration");

    let out = fixture.pandra_with(
        ["run", ".", "--prompt", "hi", "--dry-run"],
        &[("PANDRA_CONFIG_FILE", config.to_str().expect("UTF-8"))],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    let backend = lines
        .iter()
        .position(|line| *line == "Backend     host")
        .expect("a Backend line");
    assert_eq!(
        lines.get(backend + 1).copied(),
        Some("Policy      not enforced on the host backend; --backend vm enforces it"),
        "{stdout}"
    );
}

/// A VM dry run's `Network` section: the preset, each destination with its source (the host's
/// login's first), a configured one with its key, file, and line, and each published port; and
/// its JSON against the schema.
#[test]
fn a_vm_dry_run_shows_its_network() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let guest = fixture.sandbox.root.path().join("guest");
    let config = fixture.sandbox.root.path().join("config.toml");
    let identity = fs::canonicalize(&fixture.project).expect("the project");
    let identity = identity.to_str().expect("UTF-8");
    fs::write(
        &config,
        format!(
            "[policy]\nallow-hosts = [\"a.test\"]\n\n[vm]\nports = [\"3000\"]\n\n\
             [agents.\"{identity}\".policy]\nallow-hosts = [\"c.test\"]\n"
        ),
    )
    .expect("write the configuration");
    let env = [
        ("PANDRA_TEST_GUEST", guest.to_str().expect("UTF-8")),
        ("PANDRA_CONFIG_FILE", config.to_str().expect("UTF-8")),
    ];
    let args = [
        "run",
        ".",
        "--prompt",
        "hi",
        "--backend",
        "vm",
        "--network-preset",
        "strict",
        "--allow-host",
        "b.test:8443",
        "-p",
        "8080:3001",
        "--dry-run",
    ];

    let out = fixture.pandra_with(args, &env);

    let stdout = text(&out.stdout);
    let section: Vec<&str> = stdout
        .lines()
        .skip_while(|line| !line.starts_with("Network"))
        .take_while(|line| !line.is_empty())
        .collect();
    let agent_row = format!(
        "  c.test:443              agents.\"{identity}\".policy.allow-hosts (config.toml:8)"
    );
    assert_eq!(
        section,
        [
            "Network     strict",
            "  api.anthropic.com:443   login",
            "  a.test:443              policy.allow-hosts (config.toml:2)",
            agent_row.as_str(),
            "  b.test:8443             --allow-host",
            "  127.0.0.1:3000 -> 3000  published",
            "  127.0.0.1:8080 -> 3001  published",
        ],
        "{stdout}"
    );
    let out = fixture.pandra_with(args.iter().copied().chain(["--json"]), &env);
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(
        document["plan"]["network"]["publish"],
        serde_json::json!(["3000:3000", "8080:3001"])
    );
}
