//! `pandra pull`, `push`, `agent trust` and `untrust`, and `pandra auth`, end to end through the
//! binary against a fake registry and a local Git server.

use std::fs;
use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::process::{Child, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pandra_test_support::{
    FakeOciRegistry, GitFixture, PlainServer, RegistryAuth, Scenario, TempDir, TlsServer,
    UploadPack, link_git,
};

use crate::common;
use crate::runs;

use common::{Sandbox, assert_valid, json, ok, text, with_stdin};
use runs::{PATIENCE, RunFixture};
use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::{LocalModes, tcgetattr};

use crate::detach::terminal::open_terminal;

/// A fake registry on loopback HTTP and its host.
fn registry() -> (FakeOciRegistry, PlainServer, String) {
    let registry = FakeOciRegistry::new();
    let server = PlainServer::start(registry.handler());
    let host = server
        .url("")
        .strip_prefix("http://")
        .expect("a plain URL")
        .to_owned();
    (registry, server, host)
}

/// The project of `fixture` with version 1.2.0.
fn versioned(fixture: &RunFixture) {
    let definition = fixture.project.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("pandra.toml");
    fs::write(
        &definition,
        text.replace("version = \"0.1.0\"", "version = \"1.2.0\""),
    )
    .expect("pandra.toml");
}

#[test]
fn push_pull_trust_run_round_trip() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");

    let pushed = ok(&fixture.pandra(["push", &target]));
    let project = fs::canonicalize(&fixture.project).expect("the project");

    let pulled = ok(&fixture.pandra(["pull", &format!("{target}:1.2.0")]));
    let head = format!(
        "Pulled reviewer 1.2.0\n  Reference:             {target}:1.2.0\n  Digest:                sha256:"
    );
    assert!(pulled.starts_with(&head), "{pulled}");
    let digest = &pulled[head.len()..head.len() + 64];
    assert!(pulled[head.len() + 64..].starts_with('\n'), "{pulled}");
    // The pull gets the package the push sent.
    assert_eq!(
        pushed,
        format!(
            "Pushed reviewer 1.2.0\n  From:    {}\n  To:      {target}:1.2.0\n  Digest:  sha256:{digest}\n",
            project.display()
        )
    );
    assert!(
        pulled.contains("  Runs on:               the host as you; --backend vm runs it in a VM\n\nNeeds approval:\n"),
        "the state follows the summary's last row after a blank line: {pulled}"
    );
    assert!(
        pulled.contains(&format!(
            "  To approve:\n    pandra agent trust {target}@sha256:"
        )),
        "{pulled}"
    );
    // A file saved from a tag carries the tag.
    let saved = ok(&fixture.pandra([
        "agent",
        "save",
        &format!("{target}:1.2.0"),
        "-o",
        "t.agent.tar",
    ]));
    assert_eq!(
        saved,
        format!(
            "Saved reviewer 1.2.0\n  File:    t.agent.tar\n  Digest:  sha256:{digest}\n  Tag:     1.2.0\n"
        )
    );

    let trust = [
        "agent".to_owned(),
        "trust".to_owned(),
        format!("{target}:1.2.0"),
    ];
    let trusted = ok(&fixture.pandra(&trust));
    assert!(
        trusted.starts_with(&format!(
            "Approved reviewer 1.2.0\n  Source:                {target}\n  Digest:                sha256:{digest}\n  Description:"
        )),
        "{trusted}"
    );
    let step = trusted
        .strip_suffix("\n")
        .and_then(|rest| rest.rsplit_once("\n\nTo remove the approval:\n  "))
        .map_or_else(|| panic!("the removal step: {trusted}"), |(_, step)| step);
    assert_eq!(step, format!("pandra agent untrust {target}"), "{trusted}");
    // The step, run as printed, removes the approval.
    let untrusted = ok(&fixture.pandra(step.split(' ').skip(1)));
    assert_eq!(
        untrusted,
        format!("Removed the approval\n  Source:  {target}\n")
    );
    ok(&fixture.pandra(&trust));

    ok(&fixture.pandra(["run", &format!("{target}:1.2.0"), "--prompt", "hi"]));
    let listed = ok(&fixture.pandra(["agent", "list"]));
    let row = listed
        .lines()
        .find(|line| line.contains(&target))
        .unwrap_or_else(|| panic!("a row: {listed}"));
    assert!(row.contains(" yes "), "{row}");
    assert_eq!(row.split_whitespace().nth(2), Some("1.2.0"), "{row}");

    // The run's session uses the package, so its last reference goes only with --force.
    let removed = ok(&fixture.pandra(["agent", "remove", "--force", &format!("{target}:1.2.0")]));
    assert_eq!(
        removed,
        format!(
            "Removed reviewer 1.2.0\n  Reference:  {target}:1.2.0\n  Digest:     sha256:{digest}\n\n\
             Removed the approval\n  Source:  {target}\n"
        )
    );
    let listed = ok(&fixture.pandra(["agent", "list"]));
    assert!(!listed.contains(&target), "{listed}");
    // A pull by digest names the digest once, and needs approval again: the approval went with
    // the last reference.
    let by_digest = ok(&fixture.pandra(["pull", &format!("{target}@sha256:{digest}")]));
    let lines: Vec<&str> = by_digest.lines().take(3).collect();
    assert_eq!(
        lines[..2],
        [
            "Pulled reviewer 1.2.0",
            format!("  Reference:             {target}@sha256:{digest}").as_str()
        ],
        "{by_digest}"
    );
    assert!(!lines[2].starts_with("  Digest:"), "{by_digest}");
    assert!(by_digest.contains("\n\nNeeds approval:\n"), "{by_digest}");
}

/// `agent list` heads its rows with the agent's name, and `--all` adds the pins, each with the
/// lockfile that holds it.
#[test]
fn agent_list_shows_names_and_holders() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");
    ok(&fixture.pandra(["push", &target]));
    ok(&fixture.pandra(["pull", &format!("{target}:1.2.0")]));
    ok(&fixture.pandra(["guild", "add", "member", &format!("{target}:1.2.0")]));
    let lockfile = fs::canonicalize(&fixture.project)
        .expect("the project")
        .join("pandra-guild.lock");

    let held = ok(&fixture.pandra(["agent", "list"]));
    let all = ok(&fixture.pandra(["agent", "list", "--all"]));

    let words =
        |line: &str| -> Vec<String> { line.split_whitespace().map(str::to_owned).collect() };
    let held: Vec<&str> = held.lines().collect();
    assert_eq!(
        words(held[0]),
        words("NAME AGENT REF DIGEST DESCRIPTION READY BLOCKERS")
    );
    assert_eq!(
        words(held[1])[..3],
        words(&format!("reviewer {target} 1.2.0"))
    );
    assert_eq!(held.len(), 2, "{held:?}");
    let all: Vec<&str> = all.lines().collect();
    assert_eq!(
        words(all[0]),
        words("NAME AGENT REF HELD BY DIGEST DESCRIPTION READY BLOCKERS")
    );
    assert_eq!(
        words(all[1])[..4],
        words(&format!("reviewer {target} 1.2.0 installed"))
    );
    assert!(
        all[2].contains(&format!(" pin {} ", lockfile.display())),
        "{all:?}"
    );
    assert_eq!(all.len(), 3, "{all:?}");
    assert_valid(
        "agent-list.schema.json",
        &json(&fixture.pandra(["agent", "list", "--all", "--json"])),
    );
}

/// The step that a write through `--agent` prints for a remote agent the store lacks pulls it as
/// printed, with a tag in place of `TAG` for a bare identity, and the write then succeeds.
#[test]
fn a_missing_agents_pull_step_runs_as_printed() {
    let publisher = RunFixture::new(&Scenario::answer("ok"));
    versioned(&publisher);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");
    ok(&publisher.pandra(["push", &target]));
    let rows = [
        (
            "a bare identity",
            target.clone(),
            "To fetch a version of the agent into the store:",
        ),
        (
            "a tagged reference",
            format!("{target}:1.2.0"),
            "To fetch the agent into the store:",
        ),
    ];
    for (row, agent, intro) in rows {
        let user = RunFixture::new(&Scenario::answer("ok"));
        let write = ["config", "set", "--agent", agent.as_str(), "env.X", "1"];
        let refused = user.pandra(write);
        assert_eq!(
            refused.status.code(),
            Some(1),
            "{row}: {}",
            text(&refused.stderr)
        );

        let step: Vec<String> = common::printed_step(&text(&refused.stderr), intro)
            .into_iter()
            .map(|arg| arg.replace(":TAG", ":1.2.0"))
            .collect();
        ok(&user.pandra(&step));

        ok(&user.pandra(write));
    }
}

/// The step a run of a pulled tag prints when its stored package cannot be read pulls the tag as
/// printed, and the run then succeeds; a resume of a session of the tag also steps to a new
/// session of the tag, which runs as printed.
#[test]
fn an_unreadable_packages_pull_step_runs_as_printed() {
    let publisher = RunFixture::new(&Scenario::answer("ok"));
    versioned(&publisher);
    let (_registry, _server, host) = registry();
    let reference = format!("{host}/acme/reviewer:1.2.0");
    ok(&publisher.pandra(["push", &reference]));
    let user = RunFixture::new(&Scenario::answer("ok"));
    let pulled = json(&user.pandra(["--json", "pull", &reference]));
    let digest = pulled["pulled"]["package_digest"]
        .as_str()
        .expect("a digest")
        .to_owned();
    ok(&user.pandra(["agent", "trust", &reference]));
    let run = ["run", reference.as_str(), "--headless", "--prompt", "hi"];
    ok(&user.pandra(run));
    let session = user.session_id();
    // The tag moves, so the pull the step runs stores another package.
    fs::write(
        publisher.project.join("instructions.md"),
        "Review it twice.\n",
    )
    .expect("change the instructions");
    ok(&publisher.pandra(["push", &reference]));
    common::make_unreadable(user.sandbox.root.path(), &digest);
    let resumed = user.pandra(["resume", session.as_str(), "--headless", "--prompt", "hi"]);
    assert_eq!(resumed.status.code(), Some(1), "{}", text(&resumed.stderr));
    let new_session = common::printed_step(
        &text(&resumed.stderr),
        "To start a new session of the agent:",
    );

    let refused = user.pandra(run);

    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    let stderr = text(&refused.stderr);
    assert!(
        stderr.contains(&format!(
            "the local store's copy of {reference} ({digest}) cannot be read: "
        )),
        "{stderr}"
    );
    let json_run = user.pandra(["--json", "run", reference.as_str(), "--prompt", "hi"]);
    let error = runs::stream(&json_run.stdout)
        .into_iter()
        .find(|event| event["type"] == "error")
        .unwrap_or_else(|| panic!("no error: {}", text(&json_run.stdout)));
    let commands: Vec<&str> = error["remediation"]
        .as_array()
        .expect("the steps")
        .iter()
        .map(|step| step["command"].as_str().expect("a command"))
        .collect();
    assert_eq!(commands, [format!("pandra pull {reference}")]);

    let step = common::printed_step(&stderr, "To fetch the agent again into the store:");
    ok(&user.pandra(&step));
    ok(&user.pandra(run));
    ok(&user.pandra(&new_session));
}

#[test]
fn a_nested_pull_leaves_the_approval_to_the_user() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");
    ok(&fixture.pandra(["push", &target]));

    let pulled = ok(&fixture.pandra_with(
        ["pull", &format!("{target}:1.2.0")],
        &[("PANDRA_RUN_ID", "run-x")],
    ));

    assert!(
        pulled.contains(&format!(
            "  Ask the user to approve it:\n    pandra agent trust {target}@sha256:"
        )),
        "{pulled}"
    );
}

#[test]
fn pull_git_is_wired() {
    let root = TempDir::new();
    let repo = GitFixture::init(&root.path().join("remote/acme/agents.git"));
    repo.write(
        "reviewer/pandra.toml",
        b"name = \"git-reviewer\"\nversion = \"1.2.0\"\n\n[[instructions]]\npath = \"instructions.md\"\n",
    );
    repo.write("reviewer/instructions.md", b"Review.\n");
    // A license file the package format does not allow, so that the build warns.
    repo.write("reviewer/license.md", b"MIT\n");
    repo.commit_all("v1");
    repo.git(&["tag", "v1"]);
    let gitconfig = root.path().join("gitconfig");
    fs::write(&gitconfig, "").expect("global Git configuration");
    let server = TlsServer::start(UploadPack::new(&root.path().join("remote")).smart_http());
    let sandbox = Sandbox::new();
    let reference = format!("{}//reviewer@v1", server.url("/acme/agents.git"));
    let path = std::env::var("PATH").expect("PATH");
    let ca = server.ca_file();
    let env = [
        ("PATH", path.as_str()),
        ("GIT_SSL_CAINFO", ca.to_str().expect("UTF-8")),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", gitconfig.to_str().expect("UTF-8")),
    ];

    // With `--json`, the build's warnings are in the document, by their path in the project,
    // and nothing is on stderr.
    let json_sandbox = Sandbox::new();
    let out = json_sandbox.pandra(
        json_sandbox.root.path(),
        ["--json", "pull", &reference],
        &env,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    let document = json(&out);
    assert_valid("pull.schema.json", &document);
    let warnings = document["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["code"], "license_file_skipped");
    assert_eq!(
        warnings[0]["details"],
        serde_json::json!({"path": "license.md", "reason": "case_mismatch"})
    );

    let out = sandbox.pandra(sandbox.root.path(), ["pull", &reference], &env);

    assert!(
        text(&out.stderr).contains(
            "warning: left out the license file license.md: its name must start with LICENSE, LICENCE, COPYING, or NOTICE in capital letters"
        ),
        "{}",
        text(&out.stderr)
    );
    let pulled = ok(&out);
    assert!(
        pulled.starts_with(&format!(
            "Pulled git-reviewer 1.2.0\n  Reference:             {reference}\n  Digest:                sha256:"
        )),
        "{pulled}"
    );

    // `agent inspect` shows where it came from: the repository, the commit, and the path.
    let inspected = ok(&sandbox.pandra(
        sandbox.root.path(),
        ["agent", "inspect", &reference],
        &[("PATH", path.as_str())],
    ));
    let source = inspected
        .lines()
        .find(|line| line.starts_with("Source"))
        .unwrap_or_else(|| panic!("a Source line: {inspected}"));
    assert!(source.contains(", path reviewer"), "{source}");
    assert!(source.contains("acme/agents.git at "), "{source}");
    // The ref REF named, which a digest would not say.
    assert!(
        inspected
            .lines()
            .any(|line| line == format!("Reference     {reference}")),
        "{inspected}"
    );
}

/// How often a wait for a terminal or a process to change looks again.
const POLL: Duration = Duration::from_millis(10);

/// A password prompt ended by the end of input or by SIGINT puts back the terminal modes it
/// changed to hide the password.
#[test]
fn a_cancelled_password_prompt_restores_the_terminal() {
    let end_of_input: fn(&OwnedFd, &Child) = |emulator, _| {
        rustix::io::write(emulator, b"\x04").expect("type Ctrl-D");
    };
    let interrupt: fn(&OwnedFd, &Child) = |_, pandra| {
        let pid = Pid::from_child(pandra);
        kill_process(pid, Signal::INT).expect("signal pandra");
    };
    let sandbox = Sandbox::new();
    for (row, cancel) in [("end of input", end_of_input), ("SIGINT", interrupt)] {
        let (emulator, terminal, _) = open_terminal();
        let before = tcgetattr(&terminal)
            .expect("the terminal's modes")
            .local_modes;
        let mut pandra = sandbox
            .command(
                sandbox.root.path(),
                ["auth", "login", "registry.example", "-u", "me"],
                &[],
            )
            .stdin(terminal.try_clone().expect("a copy of the terminal"))
            .stderr(terminal.try_clone().expect("a copy of the terminal"))
            .stdout(Stdio::null())
            .spawn()
            .expect("start pandra");
        let deadline = Instant::now() + PATIENCE;
        // The prompt turns echo off once it has written its message.
        while tcgetattr(&terminal)
            .expect("the terminal's modes")
            .local_modes
            .contains(LocalModes::ECHO)
        {
            assert!(
                Instant::now() < deadline,
                "{row}: the prompt never hid its input"
            );
            thread::sleep(POLL);
        }
        cancel(&emulator, &pandra);
        while pandra.try_wait().expect("wait for pandra").is_none() {
            if Instant::now() >= deadline {
                let _ = pandra.kill();
                panic!("{row}: pandra did not end");
            }
            thread::sleep(POLL);
        }
        let after = tcgetattr(&terminal)
            .expect("the terminal's modes")
            .local_modes;
        // `PENDIN` is the terminal driver's own state, which macOS's driver sets and a program's
        // settings do not clear.
        assert_eq!(
            after - LocalModes::PENDIN,
            before - LocalModes::PENDIN,
            "{row}"
        );
    }
}

#[test]
fn auth_commands() {
    let (registry, _server, host) = registry();
    registry.set_auth(RegistryAuth::Basic {
        username: "me".to_owned(),
        password: "tok".to_owned(),
    });
    let sandbox = Sandbox::new();

    let login = ok(&with_stdin(
        &sandbox,
        &["auth", "login", &host, "-u", "me", "--password-stdin"],
        &[],
        b"tok\n",
    ));
    assert_eq!(login, format!("Logged in to {host} as me\n"));
    let status = ok(&sandbox.pandra(sandbox.root.path(), ["auth", "status"], &[]));
    assert_eq!(status, format!("{host}   Pandra's file (user me)\n"));
    let logout = ok(&sandbox.pandra(sandbox.root.path(), ["auth", "logout", &host], &[]));
    assert_eq!(logout, format!("Removed the login for {host}\n"));

    let git = sandbox.pandra(sandbox.root.path(), ["auth", "login", "github.com"], &[]);
    assert_eq!(git.status.code(), Some(2), "{}", text(&git.stderr));
    assert!(
        text(&git.stderr).contains("Git credentials come from your Git and SSH setup"),
        "{}",
        text(&git.stderr)
    );
}

#[test]
fn json_documents_match_their_schemas() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let (registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");
    let reference = format!("{target}:1.2.0");
    let check = |name: &str, out: &Output| {
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
        let document = json(out);
        assert_valid(name, &document);
    };

    check(
        "push.schema.json",
        &fixture.pandra(["--json", "push", &target]),
    );
    // A second version, installed first, so that the checked pull replaces it.
    let definition = fixture.project.join("pandra.toml");
    let first = fs::read_to_string(&definition).expect("pandra.toml");
    fs::write(
        &definition,
        first.replace("version = \"1.2.0\"", "version = \"1.3.0\""),
    )
    .expect("pandra.toml");
    ok(&fixture.pandra(["push", &target]));
    fs::write(&definition, first).expect("pandra.toml");
    ok(&fixture.pandra(["pull", &format!("{target}:1.3.0")]));
    let pulled = fixture.pandra(["--json", "pull", &reference]);
    check("pull.schema.json", &pulled);
    let replaced = &json(&pulled)["pulled"]["replaced"];
    assert_eq!(replaced["reference"], format!("{target}:1.3.0"));
    assert_eq!(replaced["version"], "1.3.0");
    assert_eq!(replaced["package_deleted"], true);
    check(
        "inspect.schema.json",
        &fixture.pandra(["--json", "agent", "inspect", &reference]),
    );
    check(
        "trust.schema.json",
        &fixture.pandra(["--json", "agent", "trust", &reference]),
    );
    check(
        "untrust.schema.json",
        &fixture.pandra(["--json", "agent", "untrust", &target]),
    );

    registry.set_auth(RegistryAuth::Basic {
        username: "me".to_owned(),
        password: "tok".to_owned(),
    });
    let sandbox = &fixture.sandbox;
    check(
        "auth-login.schema.json",
        &with_stdin(
            sandbox,
            &[
                "--json",
                "auth",
                "login",
                &host,
                "-u",
                "me",
                "--password-stdin",
            ],
            &[],
            b"tok",
        ),
    );
    check(
        "auth-status.schema.json",
        &sandbox.pandra(sandbox.root.path(), ["--json", "auth", "status"], &[]),
    );
    check(
        "auth-logout.schema.json",
        &sandbox.pandra(
            sandbox.root.path(),
            ["--json", "auth", "logout", &host],
            &[],
        ),
    );
}

#[test]
fn password_stdin_limits() {
    let (registry, server, host) = registry();
    registry.set_auth(RegistryAuth::Basic {
        username: "me".to_owned(),
        password: "tok".to_owned(),
    });
    let sandbox = Sandbox::new();
    let login = [
        "auth",
        "login",
        host.as_str(),
        "-u",
        "me",
        "--password-stdin",
    ];

    // One byte past the bound, and bytes that are not UTF-8: refused before any request.
    for (stdin, says) in [
        (vec![b'a'; 65_537], "longer than 65536 bytes"),
        (vec![0xff, 0xfe], "not UTF-8"),
    ] {
        let out = with_stdin(&sandbox, &login, &[], &stdin);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains(says), "{}", text(&out.stderr));
    }
    // The read itself stops past the bound: a megabyte on the pipe is never read to its end.
    let mut child = sandbox
        .command(sandbox.root.path(), login, &[])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let mut stdin = child.stdin.take().expect("standard input");
    let writer = std::thread::spawn(move || stdin.write_all(&vec![b'a'; 1 << 20]));
    let out = child.wait_with_output().expect("pandra ends");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("longer than 65536 bytes"),
        "{}",
        text(&out.stderr)
    );
    let written = writer.join().expect("the writer ends");
    assert_eq!(
        written.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::BrokenPipe),
        "pandra stopped reading"
    );
    assert!(server.requests().is_empty(), "no request");
    assert!(
        !sandbox
            .root
            .path()
            .join("data/pandra/registry-credentials.json")
            .exists()
    );

    // Exactly at the bound the password is read and sent; the registry refuses it.
    let out = with_stdin(&sandbox, &login, &[], &vec![b'a'; 65_536]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(!text(&out.stderr).contains("longer than"));
}

/// `build` and `agent inspect` build the same package as `push` but say nothing about the source
/// it leaves out; `push`, which publishes the package for others, names every file that keeps it out.
#[test]
fn only_push_says_why_the_package_records_no_source() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    link_git(&fixture.sandbox.root.path().join("bin"));
    let repo = GitFixture::init(&fixture.project);
    repo.set_config("remote.origin.url", "https://github.com/acme/reviewer");
    repo.commit_all("the agent");
    let instructions = fixture.project.join("instructions.md");
    fs::write(&instructions, "Changed.\n").expect("instructions.md");
    let definition = fixture.project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("pandra.toml");
    definition_text.push_str("# changed\n");
    fs::write(&definition, definition_text).expect("pandra.toml");
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");

    for args in [
        &["build", "-o", "out.pandra"][..],
        &["--json", "build", "-o", "out.pandra"],
        &["agent", "inspect", "."],
        &["--json", "agent", "inspect", "."],
    ] {
        let out = fixture.pandra(args);
        let stdout = ok(&out);
        let stderr = text(&out.stderr);
        for output in [&stdout, &stderr] {
            assert!(!output.contains("source repository"), "{args:?}: {output}");
            assert!(!output.contains("provenance_omitted"), "{args:?}: {output}");
        }
    }

    // The files as the build names them, by their absolute paths.
    let project = fs::canonicalize(&fixture.project).expect("the project");
    let named = format!(
        "warning: the package records no source repository: {} is modified and {} is modified",
        project.join("instructions.md").display(),
        project.join("pandra.toml").display(),
    );
    let out = fixture.pandra(["push", &target]);
    ok(&out);
    let stderr = text(&out.stderr);
    assert!(stderr.contains(&named), "{stderr}");

    let out = fixture.pandra(["--json", "push", &target]);
    let document = json(&out);
    let warnings: Vec<&serde_json::Value> = document["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .filter(|warning| warning["code"] == "provenance_omitted")
        .collect();
    assert_eq!(warnings.len(), 1, "{document}");
    assert_eq!(
        warnings[0]["details"],
        serde_json::json!({"reason": "files", "files": [
            {"path": project.join("instructions.md").to_str().expect("UTF-8"), "problem": "modified"},
            {"path": project.join("pandra.toml").to_str().expect("UTF-8"), "problem": "modified"},
        ]})
    );
}

/// A file the index marks assume-unchanged, which `git status` shows clean, keeps the source
/// out; `push` names the mark and the command that clears it, after which the source is recorded.
#[test]
fn push_names_the_index_mark_and_its_step_clears_it() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let bin = fixture.sandbox.root.path().join("bin");
    link_git(&bin);
    let repo = GitFixture::init(&fixture.project);
    repo.set_config("remote.origin.url", "https://github.com/acme/reviewer");
    repo.commit_all("the agent");
    repo.git(&["update-index", "--assume-unchanged", "instructions.md"]);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");

    let out = fixture.pandra(["push", &target]);
    ok(&out);
    let stderr = text(&out.stderr);
    let project = fs::canonicalize(&fixture.project).expect("the project");
    let instructions = project.join("instructions.md");
    let warning = format!(
        "warning: the package records no source repository: {} is marked assume-unchanged in Git's index\n  To clear the assume-unchanged mark:\n",
        instructions.display()
    );
    assert!(stderr.contains(&warning), "{stderr}");
    let step = stderr
        .lines()
        .skip_while(|line| !line.contains("To clear the assume-unchanged mark:"))
        .nth(1)
        .expect("the step's command")
        .trim();

    // As printed, from a directory outside the repository.
    let path = bin.to_str().expect("UTF-8");
    let cleared = fixture
        .sandbox
        .program(
            "/bin/sh",
            fixture.sandbox.root.path(),
            ["-c", step],
            &[("PATH", path)],
        )
        .output()
        .expect("run the step");
    assert_eq!(
        cleared.status.code(),
        Some(0),
        "{step}: {}",
        text(&cleared.stderr)
    );

    let out = fixture.pandra(["push", &target]);
    ok(&out);
    let stderr = text(&out.stderr);
    assert!(!stderr.contains("source repository"), "{stderr}");
}

/// A pull of another version prints the installed reference it replaced, and a run that
/// replaces one shows the same line on stderr beside its JSON stream.
#[test]
fn pull_prints_the_replaced_reference() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");
    ok(&fixture.pandra(["push", &target]));
    let definition = fixture.project.join("pandra.toml");
    let text_of = fs::read_to_string(&definition).expect("pandra.toml");
    fs::write(
        &definition,
        text_of.replace("version = \"1.2.0\"", "version = \"1.3.0\""),
    )
    .expect("pandra.toml");
    ok(&fixture.pandra(["push", &target]));
    ok(&fixture.pandra(["pull", &format!("{target}:1.2.0")]));

    let pulled = ok(&fixture.pandra(["pull", &format!("{target}:1.3.0")]));

    let row = pulled
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("Replaced:"))
        .unwrap_or_else(|| panic!("a Replaced row: {pulled}"));
    assert_eq!(
        row.trim_start(),
        format!("{target}:1.2.0 1.2.0"),
        "{pulled}"
    );

    let run = fixture.pandra([
        "run",
        &format!("{target}:1.2.0"),
        "--json",
        "--prompt",
        "hi",
    ]);
    let stderr = text(&run.stderr);
    assert!(
        stderr.contains(&format!("Replaced: {target}:1.3.0 1.3.0\n")),
        "{stderr}"
    );
    assert!(
        !text(&run.stdout).contains("Replaced"),
        "{}",
        text(&run.stdout)
    );
}

/// The step of a `config show --agent` that names a tag not installed repeats `--no-config`,
/// so it runs where the default configuration file cannot be read, as the failed command did.
#[test]
fn a_show_agent_step_without_a_configuration_runs_as_printed() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    versioned(&fixture);
    let (_registry, _server, host) = registry();
    let target = format!("{host}/acme/reviewer");
    ok(&fixture.pandra(["push", &target]));
    let definition = fixture.project.join("pandra.toml");
    let first = fs::read_to_string(&definition).expect("pandra.toml");
    fs::write(
        &definition,
        first.replace("version = \"1.2.0\"", "version = \"1.3.0\""),
    )
    .expect("pandra.toml");
    ok(&fixture.pandra(["push", &target]));
    ok(&fixture.pandra(["pull", &format!("{target}:1.3.0")]));
    let config = fixture.sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&config).expect("the configuration directory");
    fs::write(config.join("config.toml"), "not [ toml").expect("an unreadable configuration");

    let out = fixture.pandra([
        "--no-config",
        "--json",
        "config",
        "show",
        "--agent",
        &format!("{target}:1.2.0"),
    ]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out.stdout));
    let step = json(&out)["error"]["remediation"][0]["command"]
        .as_str()
        .expect("a step")
        .to_owned();
    assert_eq!(
        step,
        format!("pandra --no-config config show --agent {target}:1.3.0")
    );
    let args = step.strip_prefix("pandra ").expect("a pandra command");
    let out = fixture.pandra(args.split(' '));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains(&format!("Configuration of {target}")),
        "{}",
        text(&out.stdout)
    );
}
