//! Black-box tests of a run with MCP servers: what a server that did not connect shows on
//! standard error, and the step to another harness of a value the harness cannot be given.

use std::fmt::Write as _;
use std::fs;

use pandra_test_support::{FakeOciRegistry, HarnessFixture, PlainServer, Scenario};
use serde_json::{Value, json};

use crate::common;
use crate::runs;

use common::text;
use runs::{RunFixture, assert_snapshot};

/// A server that did not connect warns with its block: a remote's URL, a local server's command
/// and its clause about the baseline of variables.
#[test]
fn run_warns_for_a_server_that_did_not_connect() {
    for (table, snapshot) in [
        (
            "\n[mcp-servers.notes]\nurl = \"https://notes.example/mcp\"\n",
            "run-mcp-warning.txt",
        ),
        (
            "\n[mcp-servers.notes]\npackage = \"npm\"\nname = \"@acme/notes\"\nversion = \"1.0.0\"\n",
            "run-mcp-warning-local.txt",
        ),
    ] {
        let scenario = Scenario::answer("OK")
            .with_mcp_status(vec![vec![json!({"name": "notes", "status": "failed"})]]);
        let fixture = RunFixture::new(&scenario);
        let npx = fixture.sandbox.root.path().join("bin/npx");
        fs::write(&npx, "#!/bin/sh\n").expect("write npx");
        fs::set_permissions(&npx, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("make npx executable");
        let definition = fixture.project.join("pandra.toml");
        let mut tables = fs::read_to_string(&definition).expect("read pandra.toml");
        tables.push_str(table);
        fs::write(&definition, tables).expect("write pandra.toml");

        let out = fixture.pandra(["run", ".", "--prompt", "hi", "--no-progress"]);

        assert_eq!(
            out.status.code(),
            Some(0),
            "{snapshot}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stdout), "OK\n", "{snapshot}: the answer");
        let stderr = text(&out.stderr);
        let mut lines = stderr
            .lines()
            .skip_while(|line| !line.starts_with("warning:"));
        let mut warning = String::new();
        if let Some(first) = lines.next() {
            let _ = writeln!(warning, "{first}");
        }
        for line in lines.take_while(|line| line.starts_with("  ")) {
            let _ = writeln!(warning, "{line}");
        }
        assert_snapshot(snapshot, &fixture.normalize(&warning));
    }
}

#[test]
fn run_fails_for_a_required_server_that_did_not_connect() {
    let scenario = Scenario::answer("OK")
        .with_mcp_status(vec![vec![json!({"name": "notes", "status": "failed"})]]);
    let fixture = RunFixture::new(&scenario);
    let definition = fixture.project.join("pandra.toml");
    let mut tables = fs::read_to_string(&definition).expect("read pandra.toml");
    tables
        .push_str("\n[mcp-servers.notes]\nurl = \"https://notes.example/mcp\"\nrequired = true\n");
    fs::write(&definition, tables).expect("write pandra.toml");

    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--no-progress"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "", "no answer: the prompt was not sent");
    let stderr = text(&out.stderr);
    let error: String = stderr
        .lines()
        .skip_while(|line| !line.starts_with("error:"))
        .fold(String::new(), |mut lines, line| {
            let _ = writeln!(lines, "{line}");
            lines
        });
    assert_snapshot("run-mcp-required.txt", &fixture.normalize(&error));
}

/// Installs the fake Codex beside the fixture's Claude Code, and gives the agent a remote server
/// whose `Authorization` header takes the secret `s`, read from `S`.
fn with_a_secret_header(fixture: &RunFixture) -> HarnessFixture {
    let bin = fixture.sandbox.root.path().join("bin");
    let codex = HarnessFixture::install_as(
        &bin,
        "codex",
        &Scenario::codex_with_servers("OK", &["search"]),
    );
    let definition = fixture.project.join("pandra.toml");
    let mut tables = fs::read_to_string(&definition).expect("read pandra.toml");
    tables.push_str("\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\nheaders.Authorization = \"{token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n");
    fs::write(&definition, tables).expect("write pandra.toml");
    let assign = [
        "config",
        "mcp",
        "set",
        "search-work",
        "--agent",
        ".",
        "--server",
        "search",
        "--secret",
        "token=s",
    ];
    for args in [&["config", "secret", "set", "s", "--env", "S"][..], &assign] {
        let out = fixture.pandra(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    codex
}

/// Every start of `harness` but a version probe.
fn starts(harness: &HarnessFixture) -> usize {
    harness
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.argv[1..] != ["--version"])
        .count()
}

/// The IDs of the sessions of `fixture`.
fn ids(fixture: &RunFixture) -> Vec<String> {
    fixture
        .sessions()
        .iter()
        .map(|session| session["session_id"].as_str().expect("an ID").to_owned())
        .collect()
}

/// The mode the first run of the session `id` recorded.
fn recorded(fixture: &RunFixture, id: &str) -> Value {
    let out = fixture.pandra(["session", "inspect", id, "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    document["sessions"][0]["runs"][0]["effective"]["permission_mode"].clone()
}

/// Runs each of `commands` and expects it to succeed.
fn succeed(fixture: &RunFixture, commands: &[&[&str]]) {
    for args in commands {
        let out = fixture.pandra(*args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}

/// Runs `args` on Codex with a value for `S` that Codex can be given, and returns the session
/// the run made.
fn codex_session(fixture: &RunFixture, args: &[&str]) -> String {
    let before = ids(fixture);
    let out = fixture.pandra_with(args, &[("S", "token-1")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}: {}",
        text(&out.stderr)
    );
    ids(fixture)
        .into_iter()
        .find(|id| !before.contains(id))
        .unwrap_or_else(|| panic!("{args:?} made a session"))
}

/// The package digest of the session `id`.
fn digest_of(fixture: &RunFixture, id: &str) -> String {
    let session = fixture
        .sessions()
        .into_iter()
        .find(|session| session["session_id"] == id)
        .unwrap_or_else(|| panic!("no session {id}"));
    session["package_digest"]
        .as_str()
        .expect("a digest")
        .to_owned()
}

/// A session of the project pushed to a fake registry as `<registry>/acme/reviewer:1.2.0` and
/// run from there on Codex, with the configuration `with_a_secret_header` made given to its
/// server; the registry and its server stay up while they are held. Returns the repository too.
fn pushed_session(fixture: &RunFixture) -> (FakeOciRegistry, PlainServer, String, String) {
    let registry = FakeOciRegistry::new();
    let server = PlainServer::start(registry.handler());
    let host = server.url("");
    let target = format!(
        "{}/acme/reviewer",
        host.strip_prefix("http://").expect("plain")
    );
    // Another version than the project's first run built, so no identity holds that run's digest.
    let definition = fixture.project.join("pandra.toml");
    let tables = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        tables.replace("version = \"0.1.0\"", "version = \"1.2.0\""),
    )
    .expect("write pandra.toml");
    let tagged = format!("{target}:1.2.0");
    let mcp = [
        "config",
        "mcp",
        "use",
        "search-work",
        "--server",
        "search",
        "--agent",
    ];
    succeed(
        fixture,
        &[
            &["push", &target],
            &["pull", &tagged],
            &["agent", "trust", &tagged],
            &[&mcp[..], &[target.as_str()]].concat(),
        ],
    );
    let session = codex_session(
        fixture,
        &["run", &tagged, "--harness", "codex", "--prompt", "hi"],
    );
    (registry, server, target, session)
}

/// Runs `refused` with a blank value for `S`, which Codex refuses, then its step to another
/// harness as printed with only the harness and the prompt filled in. Expects the step to start
/// Claude Code once, no Codex, and one session that runs in `read-only`, and returns the step.
fn replay(fixture: &RunFixture, codex: &HarnessFixture, refused: &[&str]) -> Vec<String> {
    // Codex leaves out a blank header.
    let blank = [("S", "  ")];
    let out = fixture.pandra_with(refused, &blank);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{refused:?}: {}",
        text(&out.stderr)
    );
    let intro = "so it reads its value under a name of its own:";
    let mut step = common::printed_step(&text(&out.stderr), intro);
    let harness = step
        .iter()
        .position(|word| word == "HARNESS")
        .unwrap_or_else(|| panic!("{refused:?}: no HARNESS in {step:?}"));
    "claude-code".clone_into(&mut step[harness]);
    assert_eq!(step.last().map(String::as_str), Some("..."), "{step:?}");
    "again".clone_into(step.last_mut().expect("a prompt"));
    let before = ids(fixture);
    let (claude, on_codex) = (starts(&fixture.harness), starts(codex));

    let out = fixture.pandra_with(&step, &blank);

    assert_eq!(
        out.status.code(),
        Some(0),
        "{step:?}: {}",
        text(&out.stderr)
    );
    assert_eq!(text(&out.stdout), "OK\n", "{step:?}");
    assert_eq!(
        starts(&fixture.harness),
        claude + 1,
        "{step:?} started Claude Code"
    );
    assert_eq!(starts(codex), on_codex, "{step:?} started no Codex");
    let made: Vec<String> = ids(fixture)
        .into_iter()
        .filter(|id| !before.contains(id))
        .collect();
    let [made] = &made[..] else {
        panic!("{step:?} made one session: {made:?}");
    };
    assert_eq!(recorded(fixture, made), "read-only", "{step:?}");
    step
}

/// `resume SESSION` with `options` and a prompt.
fn resume<'a>(session: &'a str, options: &[&'a str]) -> Vec<&'a str> {
    [&["resume", session][..], options, &["--prompt", "again"]].concat()
}

/// A session of the package `target:1.2.0` saved to a package file and run from it on Codex, in
/// `auto` over the configured `bypass`. The package is then loaded as `copy`, the reference
/// `target:1.2.0` is removed, and so is the file, so only the local name holds the digest.
fn saved_session(fixture: &RunFixture, target: &str) -> String {
    let file = fixture.sandbox.root.path().join("reviewer.agent.tar");
    let file = file.to_str().expect("UTF-8");
    let tagged = format!("{target}:1.2.0");
    succeed(
        fixture,
        &[
            &["agent", "save", &tagged, "-o", file],
            &["agent", "trust", file],
        ],
    );
    // `config mcp use` takes no package file: its tables, under its canonical path.
    let config = fixture
        .sandbox
        .root
        .path()
        .join("config/pandra/config.toml");
    let mut tables = fs::read_to_string(&config).expect("read config.toml");
    let canonical = fs::canonicalize(file).expect("the package file");
    let canonical = canonical.display();
    write!(
        tables,
        "\n[agents.\"{canonical}\".mcp]\nsearch = \"search-work\"\n\n[allowed-servers.\"{canonical}\".search]\nurl = \"https://search.example.com/mcp\"\ninputs = {{ token = {{ secret = \"s\" }} }}\n"
    )
    .expect("a String takes text");
    fs::write(&config, tables).expect("write config.toml");
    let run = [
        "run",
        file,
        "--harness",
        "codex",
        "--permission-mode",
        "auto",
        "--prompt",
        "hi",
    ];
    let session = codex_session(fixture, &run);
    let mcp = [
        "config",
        "mcp",
        "use",
        "search-work",
        "--server",
        "search",
        "--agent",
        "copy",
    ];
    succeed(
        fixture,
        &[
            &["agent", "load", file, "--name", "copy"],
            &["agent", "trust", "copy"],
            &mcp,
            &["agent", "remove", &tagged],
        ],
    );
    fs::remove_file(file).expect("remove the package file");
    session
}

/// The step to another harness of a header Codex would drop, run as printed with only the harness
/// and the prompt filled in, starts the agent on that harness in the mode the run or the resume
/// asked for, over the configured `bypass`. A resume's step runs the session's own package: under
/// the identity that holds it, or the project's path when only sessions keep its digest.
#[test]
fn the_step_to_another_harness_runs_as_printed() {
    let scenario = Scenario::answer("OK")
        .with_mcp_status(vec![vec![json!({"name": "search", "status": "connected"})]]);
    let fixture = RunFixture::new(&scenario);
    let codex = with_a_secret_header(&fixture);
    let project = codex_session(
        &fixture,
        &["run", ".", "--harness", "codex", "--prompt", "hi"],
    );
    let (_registry, _server, target, pushed) = pushed_session(&fixture);
    // After the first runs, whose fake Codex runs in `auto`: the steps must not take this `bypass`.
    succeed(
        &fixture,
        &[&["config", "set", "defaults.permission-mode", "bypass"]],
    );
    let read_only = ["--permission-mode", "read-only"];

    let run = [
        &["run", ".", "--harness", "codex"][..],
        &read_only,
        &["--prompt", "hi"],
    ]
    .concat();
    replay(&fixture, &codex, &run);
    let path = fs::canonicalize(&fixture.project).expect("the project");
    let step = replay(&fixture, &codex, &resume(&project, &read_only));
    assert_eq!(step[1], path.to_str().expect("UTF-8"), "{step:?}");
    let step = replay(&fixture, &codex, &resume(&pushed, &read_only));
    let digest = digest_of(&fixture, &pushed);
    assert_eq!(step[1], format!("{target}@{digest}"), "{step:?}");
    // A package file's session, whose digest a local name still holds once the file is gone.
    let saved = saved_session(&fixture, &target);
    let step = replay(&fixture, &codex, &resume(&saved, &read_only));
    assert_eq!(
        step[1],
        format!("copy@{}", digest_of(&fixture, &saved)),
        "{step:?}"
    );
}

/// A resume of a project without MCP servers reads no reference record, so one that cannot be
/// read, of another package, does not stop it.
#[test]
fn a_resume_without_servers_reads_no_reference_record() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let first = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let session = fixture.session_id();
    let references = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/store/references");
    fs::create_dir_all(&references).expect("create the references directory");
    fs::write(
        references.join(format!("{}.json", "0".repeat(64))),
        "not a record",
    )
    .expect("write a record");

    let out = fixture.pandra(["resume", &session, "--prompt", "again"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "OK\n");
}
