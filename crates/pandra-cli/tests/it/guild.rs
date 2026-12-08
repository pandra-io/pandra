//! `pandra guild`, end to end through the binary against a fake registry: the documents against
//! their schemas, the guild that is not found, and how `guild run` resolves a member.

use std::fs;
use std::net::TcpListener;
use std::process::{Output, Stdio};

use pandra_test_support::{
    FakeOciRegistry, GitFixture, PROMPT_ACK, PlainServer, Scenario, link_git, one_command_step,
    write_quest,
};
use rustix::process::Signal;

use crate::common::{assert_valid, json, ok, text};
use crate::runs::{PATIENCE, RunFixture, signal, stream};

/// The fixture's project `reviewer` pushed to a fake registry, and a guild at the sandbox's root
/// naming it as the member `reviewer` and the project itself as the `path` member `notes`.
struct GuildFixture {
    fixture: RunFixture,
    _registry: FakeOciRegistry,
    server: PlainServer,
    host: String,
}

impl GuildFixture {
    fn new() -> Self {
        Self::with(&Scenario::answer("ok"))
    }

    /// The guild, with the fake harness playing `scenario`.
    fn with(scenario: &Scenario) -> Self {
        let fixture = RunFixture::new(scenario);
        let registry = FakeOciRegistry::new();
        let server = PlainServer::start(registry.handler());
        let host = server
            .url("")
            .strip_prefix("http://")
            .expect("a plain URL")
            .to_owned();
        ok(&fixture.pandra(["push", &format!("{host}/acme/reviewer")]));
        fs::write(
            fixture.sandbox.root.path().join("pandra-guild.toml"),
            format!(
                "[members.reviewer]\noci = \"{host}/acme/reviewer:0.1.0\"\n\n[members.notes]\npath = \"reviewer\"\n"
            ),
        )
        .expect("write the guild file");
        Self {
            fixture,
            _registry: registry,
            server,
            host,
        }
    }

    /// Runs `pandra` in the guild's directory with `extra` in its environment.
    fn guild(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let path = self.fixture.sandbox.root.path().join("bin");
        let path = path.to_str().expect("UTF-8");
        let mut env = vec![("PATH", path)];
        env.extend_from_slice(extra);
        self.fixture
            .sandbox
            .pandra(self.fixture.sandbox.root.path(), args, &env)
    }

    fn requests(&self) -> usize {
        self.server.requests().len()
    }
}

#[test]
fn guild_documents_validate() {
    let guild = GuildFixture::new();
    let rows: [(&[&str], &str); 5] = [
        (&["guild", "lock", "--json"], "guild-outcome"),
        (&["guild", "list", "--json"], "guild-list"),
        (&["guild", "pull", "--json"], "guild-outcome"),
        (&["guild", "trust", "--yes", "--json"], "guild-outcome"),
        (
            &["guild", "sync", "--harness", "claude-code", "--json"],
            "guild-outcome",
        ),
    ];
    for (args, name) in rows {
        let out = guild.guild(args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        let document = json(&out);
        assert_valid(&format!("{name}.schema.json"), &document);
    }
    // `guild add` that creates the guild file, then `guild remove`: each prints one document.
    let root = guild.fixture.sandbox.root.path();
    for file in ["pandra-guild.toml", "pandra-guild.lock"] {
        fs::remove_file(root.join(file)).expect("remove the guild's files");
    }
    let edits: [&[&str]; 2] = [
        &["guild", "add", "notes", "./reviewer", "--json"],
        &["guild", "remove", "notes", "--json"],
    ];
    for args in edits {
        let out = guild.guild(args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_valid("guild-outcome.schema.json", &json(&out));
    }
}

#[test]
fn an_edit_prints_its_line_before_the_pins() {
    let guild = GuildFixture::new();
    let root = guild.fixture.sandbox.root.path();
    fs::create_dir_all(root.join("other")).expect("a second project");
    fs::write(root.join("other/pandra.toml"), "name = \"other\"\n").expect("pandra.toml");
    let notes = "[members.notes]\npath = \"reviewer\"\n";
    let two = "[members.notes]\npath = \"reviewer\"\n\n[members.other]\npath = \"other\"\n";
    // Each row: a label, the guild file to start from, the command, and the lines it starts with.
    let rows: [(&str, Option<&str>, &[&str], &str); 5] = [
        (
            "added",
            Some(notes),
            &["guild", "add", "other", "./other"],
            "Added other to pandra-guild.toml\n\n",
        ),
        (
            "updated",
            Some(notes),
            &["guild", "add", "notes", "./other"],
            "Updated notes in pandra-guild.toml\n\n",
        ),
        (
            "unchanged",
            Some(notes),
            &["guild", "add", "notes", "./reviewer"],
            "notes is already in pandra-guild.toml\n\n",
        ),
        (
            "removed",
            Some(two),
            &["guild", "remove", "other"],
            "Removed other from pandra-guild.toml\n\n",
        ),
        (
            "created",
            None,
            &["guild", "add", "notes", "./reviewer"],
            "Created pandra-guild.toml\nAdded notes to pandra-guild.toml\n\n",
        ),
    ];
    for (label, start, args, first) in rows {
        let _ = fs::remove_file(root.join("pandra-guild.lock"));
        match start {
            Some(text) => fs::write(root.join("pandra-guild.toml"), text).expect("the guild file"),
            None => fs::remove_file(root.join("pandra-guild.toml")).expect("no guild file"),
        }

        let out = guild.guild(args, &[]);

        assert_eq!(out.status.code(), Some(0), "{label}: {}", text(&out.stderr));
        let stdout = text(&out.stdout);
        assert!(
            stdout.starts_with(first) && stdout.contains("is a local project"),
            "{label}: {stdout}"
        );
    }
}

/// The summary's rows, which `pull`'s tests own, so a comparison of a whole block skips them.
const SUMMARY_ROWS: [&str; 7] = [
    "  Description:",
    "  Skills:",
    "  Pre-approved tools:",
    "  Removed from skills:",
    "  MCP servers:",
    "  Secrets requested:",
    "  Runs on:",
];

fn without_summary(stdout: &str) -> String {
    let mut kept = String::new();
    for line in stdout
        .lines()
        .filter(|line| !SUMMARY_ROWS.iter().any(|row| line.starts_with(row)))
    {
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

#[test]
fn lock_prints_a_block_per_member() {
    let guild = GuildFixture::new();
    let root = guild.fixture.sandbox.root.path();

    let first = ok(&guild.guild(&["guild", "lock"], &[]));

    let lock = fs::read_to_string(root.join("pandra-guild.lock")).expect("the lockfile");
    let digest = lock
        .split("digest = \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the pinned digest");
    let host = &guild.host;
    let pinned = format!("{host}/acme/reviewer:0.1.0@{digest}");
    let notes = format!(
        "notes is a local project\n  Path:  {}\n",
        fs::canonicalize(root.join("reviewer"))
            .expect("canonical")
            .display()
    );
    assert_eq!(
        without_summary(&first),
        format!(
            "Pinned reviewer\n  Reference:             {pinned}\n\nNeeds approval:\n  To approve:\n    pandra agent trust {host}/acme/reviewer@{digest}\n\n{notes}"
        ),
        "{first}"
    );
    assert!(first.contains("  Description:"), "the summary: {first}");

    let again = ok(&guild.guild(&["guild", "lock"], &[]));
    assert_eq!(
        again,
        format!("Pinned reviewer (unchanged)\n  Reference:  {pinned}\n\n{notes}")
    );

    fs::write(
        root.join("pandra-guild.toml"),
        "[members.notes]\npath = \"reviewer\"\n",
    )
    .expect("write the guild file");
    let dropped = ok(&guild.guild(&["guild", "lock"], &[]));
    assert_eq!(dropped, format!("{notes}\nRemoved the pin of reviewer\n"));
}

#[test]
fn no_guild_is_guild_not_found() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let empty = fixture.sandbox.project("empty");

    let out = fixture.sandbox.pandra(&empty, ["guild", "list"], &[]);

    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    let searched = fs::canonicalize(&empty).expect("canonical");
    assert!(
        stderr.contains("no pandra-guild.toml found in "),
        "{stderr}"
    );
    assert!(
        stderr.contains(searched.to_str().expect("UTF-8")),
        "{stderr}"
    );
}

#[test]
fn run_prints_what_the_name_stands_for() {
    let guild = GuildFixture::new();
    ok(&guild.guild(&["guild", "lock"], &[]));
    ok(&guild.guild(&["guild", "trust", "--yes"], &[]));

    let out = guild.guild(&["guild", "run", "reviewer", "--prompt", "hi"], &[]);

    assert_eq!(ok(&out), "ok\n");
    let stderr = text(&out.stderr);
    let lock = fs::read_to_string(guild.fixture.sandbox.root.path().join("pandra-guild.lock"))
        .expect("the lockfile");
    let digest = lock
        .split("digest = \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the pinned digest");
    let line = format!(
        "reviewer: {}/acme/reviewer:0.1.0@{digest} (pandra-guild.toml)\n",
        guild.host,
    );
    let named = stderr.find(&line).unwrap_or_else(|| panic!("{stderr}"));
    let session = stderr
        .find("Session:  ")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(named < session, "{stderr}");
}

/// A member's session is listed by `guild ps` with its member, and a `pandra run` of the same
/// package is not.
#[test]
fn ps_lists_a_member_s_session() {
    let guild = GuildFixture::new();
    ok(&guild.guild(&["guild", "lock"], &[]));
    ok(&guild.guild(&["guild", "trust", "--yes"], &[]));
    ok(&guild.guild(&["guild", "run", "reviewer", "--prompt", "hi"], &[]));
    let document = json(&guild.guild(&["guild", "ps", "-a", "--json"], &[]));
    let reference = format!("{}/acme/reviewer:0.1.0", guild.host);
    ok(&guild.guild(&["run", &reference, "--prompt", "hi"], &[]));

    assert_valid("guild-ps.schema.json", &document);
    let sessions = document["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{document}");
    assert_eq!(sessions[0]["member"], "reviewer", "{document}");
    assert_eq!(sessions[0]["quest"], serde_json::Value::Null, "{document}");
    let id = sessions[0]["session_id"].as_str().expect("an ID");
    let short = &id[..12];
    assert_eq!(
        ok(&guild.guild(&["guild", "ps", "-a", "-q"], &[])),
        format!("{short}\n"),
        "the pandra run's session is not the guild's"
    );
    assert_eq!(
        ok(&guild.guild(&["ps", "-a", "-q"], &[])).lines().count(),
        2,
        "pandra ps lists both"
    );
    let table = ok(&guild.guild(&["guild", "ps", "-a"], &[]));
    let rows: Vec<Vec<&str>> = table
        .lines()
        .map(|line| line.split_whitespace().take(7).collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec![
                "SESSION", "NAME", "MEMBER", "QUEST", "STEP", "STATUS", "LAST"
            ],
            vec![short, "-", "reviewer", "-", "-", "idle", "completed"],
        ],
        "{table}"
    );
}

#[test]
fn a_refused_member_run_steps_through_the_member() {
    let guild = GuildFixture::new();
    let args = [
        "guild",
        "run",
        "notes",
        "--dry-run",
        "--prompt",
        "Review it.",
        "--",
        "--effort",
        "high",
    ];

    let out = guild.guild(&args, &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let step = stdout.lines().last().expect("a step").trim();
    assert_eq!(
        step, "pandra guild run notes --dry-run --headless --prompt 'Review it.' --effort LEVEL",
        "{stdout}"
    );
    // The step, with its placeholder filled, is a command that runs.
    let step = [
        "guild",
        "run",
        "notes",
        "--dry-run",
        "--headless",
        "--prompt",
        "Review it.",
        "--effort",
        "high",
    ];
    ok(&guild.guild(&step, &[]));
}

#[test]
fn run_shows_paths_relative_inside_the_current_directory_only() {
    let guild = GuildFixture::new();
    let root = guild.fixture.sandbox.root.path();
    // The guild is found up to the repository's root, and the build of its member reads the
    // repository with `git`.
    GitFixture::init(root);
    link_git(&root.join("bin"));
    let below = root.join("src");
    fs::create_dir(&below).expect("create a directory below the guild's");
    let path = root.join("bin");
    let path = path.to_str().expect("UTF-8");
    let args = ["guild", "run", "notes", "--prompt", "hi", "--dry-run"];

    let inside = guild.guild(&args, &[]);
    let outside = guild
        .fixture
        .sandbox
        .pandra(&below, args, &[("PATH", path)]);
    let within = guild
        .fixture
        .sandbox
        .pandra(&root.join("reviewer"), args, &[("PATH", path)]);

    ok(&inside);
    let stderr = guild.fixture.normalize(&text(&inside.stderr));
    assert!(
        stderr.contains("notes: reviewer (pandra-guild.toml)\n"),
        "{stderr}"
    );
    ok(&outside);
    let stderr = guild.fixture.normalize(&text(&outside.stderr));
    assert!(
        stderr.contains("notes: <root>/reviewer (<root>/pandra-guild.toml)\n"),
        "{stderr}"
    );
    // The member's directory is the current directory itself.
    ok(&within);
    let stderr = guild.fixture.normalize(&text(&within.stderr));
    assert!(
        stderr.contains("notes: . (<root>/pandra-guild.toml)\n"),
        "{stderr}"
    );
}

#[test]
fn invalid_options_fetch_nothing() {
    let guild = GuildFixture::new();
    ok(&guild.guild(&["guild", "lock"], &[]));
    let data = guild.fixture.sandbox.root.path().join("teammate-data");
    let data = data.to_str().expect("UTF-8");
    let requests = guild.requests();

    let out = guild.guild(
        &[
            "guild", "run", "reviewer", "--events", "activity", "--prompt", "hi",
        ],
        &[("XDG_DATA_HOME", data)],
    );

    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(guild.requests(), requests);
}

#[test]
fn an_offline_dry_run_of_a_member_steps_online() {
    let guild = GuildFixture::new();
    ok(&guild.guild(&["guild", "lock"], &[]));
    let data = guild.fixture.sandbox.root.path().join("teammate-data");
    let env = [("XDG_DATA_HOME", data.to_str().expect("UTF-8"))];

    let out = guild.guild(
        &[
            "guild",
            "run",
            "reviewer",
            "--dry-run",
            "--offline",
            "--json",
        ],
        &env,
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let error = &json(&out)["error"];
    assert_eq!(error["code"], "offline_unavailable");
    let step = error["remediation"][0]["command"].clone();
    assert_eq!(step, "pandra guild run reviewer --dry-run --json");
    let online = guild.guild(&["guild", "run", "reviewer", "--dry-run", "--json"], &env);
    let document = json(&online);
    assert!(document["plan"].is_object(), "{document}");
}

#[test]
fn a_member_that_cannot_be_resolved_ends_the_run_stream() {
    let guild = GuildFixture::new();

    let out = guild.guild(
        &["guild", "run", "reviewer", "--json", "--prompt", "hi"],
        &[],
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let events = stream(&out.stdout);
    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().expect("a type"))
        .collect();
    assert_eq!(types, ["version", "error", "result"]);
    assert_eq!(events[1]["code"], "lockfile_missing");
}

#[test]
fn a_detached_member_that_cannot_be_resolved_is_one_error_document() {
    let guild = GuildFixture::new();

    let out = guild.guild(
        &[
            "guild", "run", "reviewer", "--json", "--prompt", "hi", "--detach",
        ],
        &[],
    );

    // With `--detach`, the command prints documents only, never an event stream.
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("error.schema.json", &document);
    assert_eq!(document["error"]["code"], "lockfile_missing");
}

#[test]
fn a_member_run_is_interrupted_as_a_run_is() {
    let guild = GuildFixture::with(&Scenario::slow_until_interrupt());
    let path = guild.fixture.sandbox.root.path().join("bin");
    let child = guild
        .fixture
        .sandbox
        .command(
            guild.fixture.sandbox.root.path(),
            ["guild", "run", "notes", "--prompt", "x"],
            &[("PATH", path.to_str().expect("UTF-8"))],
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    guild.fixture.harness.wait_for(PROMPT_ACK, PATIENCE);

    signal(&child, Signal::INT);
    let out = child.wait_with_output().expect("wait for pandra");

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("\ninterrupted, session "), "{stderr}");
}

#[test]
fn a_member_fetch_is_interrupted() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    // A registry that takes the connection and never answers.
    let stalled = TcpListener::bind("127.0.0.1:0").expect("bind");
    let host = stalled.local_addr().expect("an address").to_string();
    let root = fixture.sandbox.root.path();
    let digest = format!("sha256:{}", "a".repeat(64));
    fs::write(
        root.join("pandra-guild.toml"),
        format!("[members.slow]\noci = \"{host}/acme/slow:1.0.0\"\n"),
    )
    .expect("write the guild file");
    fs::write(
        root.join("pandra-guild.lock"),
        format!(
            "version = 1\n\n[[member]]\nname = \"slow\"\noci = \"{host}/acme/slow:1.0.0\"\ndigest = \"{digest}\"\n"
        ),
    )
    .expect("write the lockfile");
    let path = root.join("bin");
    let child = fixture
        .sandbox
        .command(
            root,
            ["guild", "run", "slow", "--prompt", "x"],
            &[("PATH", path.to_str().expect("UTF-8"))],
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let (_connection, _) = stalled.accept().expect("the fetch connects");

    signal(&child, Signal::INT);
    let out = child.wait_with_output().expect("wait for pandra");

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
}

#[test]
fn run_never_reads_the_guild() {
    let guild = GuildFixture::new();
    // The store also has the local name `reviewer`, which `pandra run reviewer` runs.
    ok(&guild.fixture.pandra(["build"]));

    let out = guild.guild(&["run", "reviewer", "--prompt", "hi"], &[]);

    assert_eq!(ok(&out), "ok\n");
    let stderr = text(&out.stderr);
    assert!(!stderr.contains("acme/reviewer"), "{stderr}");
    assert_eq!(guild.fixture.sessions()[0]["agent"], "reviewer");
}

/// A guild's quest file `change` with two steps, the first with a check.
const CHANGE: &str = "description = \"Make a change\"\n\n[[steps]]\nname = \"implement\"\nmember = \"notes\"\nchecks = [{ name = \"code\", member = \"reviewer\" }]\n\n[[steps]]\nname = \"release-note\"\nmember = \"notes\"\n";

/// The human output has a table of the quests after the members', and nothing more without
/// quests.
#[test]
fn list_shows_quests_after_the_members() {
    let guild = GuildFixture::new();
    let path = guild.fixture.sandbox.root.path().join("pandra-guild.toml");
    let members = fs::read_to_string(&path).expect("read the guild file");
    let quests = write_quest(guild.fixture.sandbox.root.path(), "change", CHANGE);
    let table = vec![
        String::new(),
        format!("{:6}  {:23}  DESCRIPTION", "QUEST", "STEPS"),
        format!(
            "{:6}  {:23}  Make a change",
            "change", "implement, release-note"
        ),
    ];
    let rows = [
        ("with quests", format!("{members}\n{quests}"), table),
        ("without quests", members, Vec::new()),
    ];
    for (name, text, want) in rows {
        fs::write(&path, text).expect("write the guild file");
        let stdout = ok(&guild.guild(&["guild", "list"], &[]));
        // The members' table is a heading, a line per member, and the two lines of the note on
        // `notes`' readiness.
        let after: Vec<&str> = stdout.lines().skip(5).collect();
        assert_eq!(after, want, "{name}: {stdout}");
    }
}

/// A `path` member's `?` is explained under the table, with the dry run that checks it in the
/// same configuration, and the table says nothing more without one.
#[test]
fn list_explains_an_unknown_readiness() {
    let guild = GuildFixture::new();
    let path = guild.fixture.sandbox.root.path().join("pandra-guild.toml");
    let note = |command: &str| {
        format!("?: a local project is built only when it runs; to check it now:\n  {command}\n")
    };
    let config = guild.fixture.sandbox.root.path().join("other.toml");
    fs::write(&config, "").expect("write the configuration");
    let config = config.to_str().expect("UTF-8");

    let with_path = ok(&guild.guild(&["guild", "list"], &[]));
    let configured = ok(&guild.guild(&["--config-file", config, "guild", "list"], &[]));
    fs::write(
        &path,
        format!(
            "[members.reviewer]\noci = \"{}/acme/reviewer:0.1.0\"\n",
            guild.host
        ),
    )
    .expect("write the guild file");
    let remote_only = ok(&guild.guild(&["guild", "list"], &[]));

    assert!(
        with_path.ends_with(&note("pandra guild run NAME --dry-run")),
        "{with_path}"
    );
    assert!(
        configured.ends_with(&note(&format!(
            "pandra --config-file {config} guild run NAME --dry-run"
        ))),
        "{configured}"
    );
    assert!(!remote_only.contains("?:"), "{remote_only}");
}

/// A guild whose quests only run commands has no members: its quests are still listed.
#[test]
fn list_shows_quests_without_members() {
    let guild = GuildFixture::new();
    let path = guild.fixture.sandbox.root.path().join("pandra-guild.toml");
    let quest = write_quest(
        guild.fixture.sandbox.root.path(),
        "ci",
        &one_command_step("test", "make test"),
    );
    fs::write(&path, quest).expect("write the guild file");

    let out = guild.guild(&["guild", "list"], &[]);

    let stdout = ok(&out);
    let want = format!(
        "{:5}  {:5}  DESCRIPTION\n{:5}  {:5}  -\n",
        "QUEST", "STEPS", "ci", "test"
    );
    assert_eq!(stdout, want);
    assert!(text(&out.stderr).contains("The guild has no members."));
}

/// `-q` prints the members' names alone, which `guild run` takes, also when the guild has quests.
#[test]
fn quiet_list_prints_member_names_only() {
    let guild = GuildFixture::new();
    let path = guild.fixture.sandbox.root.path().join("pandra-guild.toml");
    let mut text = fs::read_to_string(&path).expect("read the guild file");
    text.push('\n');
    text.push_str(&write_quest(
        guild.fixture.sandbox.root.path(),
        "change",
        CHANGE,
    ));
    fs::write(&path, text).expect("write the guild file");
    assert_eq!(
        ok(&guild.guild(&["guild", "list", "-q"], &[])),
        "reviewer\nnotes\n"
    );
}

/// With no session to list, `guild ps` says so on stderr, as `pandra ps` does.
#[test]
fn ps_without_sessions_says_so() {
    let guild = GuildFixture::new();
    for (args, message) in [
        (
            &["guild", "ps"][..],
            "No active sessions; `pandra guild ps -a` lists every session.\n",
        ),
        (&["guild", "ps", "-a"], "No sessions.\n"),
    ] {
        let out = guild.guild(args, &[]);
        assert_eq!(ok(&out), "", "{args:?}");
        assert_eq!(text(&out.stderr), message, "{args:?}");
    }
}
