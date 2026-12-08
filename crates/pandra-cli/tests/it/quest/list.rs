//! `pandra quest list`, end to end through the binary: the table, `-q`, `--json`, the messages of
//! an empty list, warnings, the step printed without a guild file, and a quest of a linked
//! worktree listed from the main checkout.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use pandra_test_support::{GitFixture, link_git};

use super::detached::{Opens, with_quest};
use super::{fixture, quest};
use crate::common::{assert_valid, json, text};
use crate::runs::RunFixture;

/// A sandbox with the quest `slow`, whose step `wait` marks that it started, then waits until the
/// returned [`Opens`] has made its gate.
fn with_slow_quest() -> (RunFixture, Opens) {
    let fixture = with_quest("slow", "wait", |root| {
        format!(
            ": > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done",
            root.join("started").display(),
            root.join("go").display()
        )
    });
    let go = fixture.sandbox.root.path().join("go");
    (fixture, Opens(go))
}

/// Starts the quest `slow` with `--detach` in `dir` and returns its full ID once its step started:
/// the quest's `step` event comes before its script starts, so the step is listed from then on.
fn start_slow(fixture: &RunFixture, dir: &Path) -> String {
    let root = fixture.sandbox.root.path();
    let path = root.join("bin");
    let out = fixture.sandbox.pandra(
        dir,
        ["quest", "run", "slow", "--detach"],
        &[("PATH", path.to_str().expect("UTF-8"))],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !root.join("started").exists() {
        assert!(Instant::now() < deadline, "the quest's step did not start");
        thread::sleep(Duration::from_millis(20));
    }
    text(&out.stdout).trim().to_owned()
}

/// Runs `pandra` in `dir` with the sandbox's `bin` as its `PATH`.
fn pandra_in(fixture: &RunFixture, dir: &Path, args: &[&str]) -> Output {
    let path = fixture.sandbox.root.path().join("bin");
    fixture
        .sandbox
        .pandra(dir, args, &[("PATH", path.to_str().expect("UTF-8"))])
}

/// The words of each line of `out`'s stdout.
fn rows(out: &Output) -> Vec<Vec<String>> {
    text(&out.stdout)
        .lines()
        .map(|line| line.split_whitespace().map(str::to_owned).collect())
        .collect()
}

fn header() -> Vec<String> {
    ["QUEST", "NAME", "STEP", "STATUS", "STARTED", "GUILD"]
        .map(str::to_owned)
        .to_vec()
}

/// A row's ID, name, step, and status, and its last cell, the guild's directory.
fn cells(row: &[String]) -> (Vec<String>, String) {
    (row[..4].to_vec(), row.last().expect("a cell").clone())
}

fn expected(id: &str, step: &str, status: &str) -> Vec<String> {
    vec![
        id[..12].to_owned(),
        "slow".to_owned(),
        step.to_owned(),
        status.to_owned(),
    ]
}

#[test]
fn quest_list_shows_a_detached_quest_running_its_command_step() {
    let (fixture, gate) = with_slow_quest();
    let root = fixture.sandbox.root.path().to_owned();
    let id = start_slow(&fixture, &root);

    let table = quest(&fixture, &["quest", "ls"]);
    let ids = quest(&fixture, &["quest", "ls", "-q"]);
    let document = quest(&fixture, &["quest", "list", "--json"]);

    assert_eq!(table.status.code(), Some(0), "{}", text(&table.stderr));
    let table = rows(&table);
    assert_eq!(table[0], header());
    assert_eq!(table.len(), 2, "{table:?}");
    assert_eq!(
        cells(&table[1]),
        (expected(&id, "wait", "running"), ".".to_owned())
    );
    assert_eq!(text(&ids.stdout), format!("{}\n", &id[..12]));
    let document = json(&document);
    assert_valid("quest-list.schema.json", &document);
    assert_eq!(
        (
            &document["quests"][0]["step"],
            &document["quests"][0]["running"]
        ),
        (&"wait".into(), &true.into())
    );
    drop(gate);
    let waited = quest(&fixture, &["quest", "wait", &id]);
    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    let ended = rows(&quest(&fixture, &["quest", "list", "-a"]));
    assert_eq!(cells(&ended[1]).0, expected(&id, "wait", "completed"));
}

/// Runs `script` with `bash` in `dir`, with the sandbox's environment, as a user's shell would.
fn shell(fixture: &RunFixture, dir: &Path, script: &str) -> Output {
    let root = fixture.sandbox.root.path();
    let bin = root.join("bin");
    fixture
        .sandbox
        .program(
            root.join("bin/bash"),
            dir,
            ["-c", script],
            &[("PATH", bin.to_str().expect("UTF-8"))],
        )
        .output()
        .expect("run bash")
}

#[test]
fn a_worktree_s_quest_lists_from_the_main_checkout() {
    let (fixture, _gate) = with_slow_quest();
    let root = fs::canonicalize(fixture.sandbox.root.path()).expect("canonical");
    link_git(&root.join("bin"));
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pandra"), root.join("bin/pandra"))
        .expect("link pandra");
    // The sandbox's guild, its quest files, and its members, as a repository of their own.
    let main = root.join("app");
    let repo = GitFixture::init(&main);
    fs::copy(
        root.join("pandra-guild.toml"),
        main.join("pandra-guild.toml"),
    )
    .expect("the guild");
    for dir in ["reviewer", "quests"] {
        let copied = Command::new("cp")
            .arg("-R")
            .arg(root.join(dir))
            .arg(main.join(dir))
            .status()
            .expect("run cp");
        assert!(copied.success(), "copy {dir}");
    }
    repo.commit_all("the guild");
    let worktree = root.join("app-fix");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "fix",
        worktree.to_str().expect("UTF-8"),
    ]);
    let ran = pandra_in(
        &fixture,
        &worktree,
        &["guild", "run", "writer", "--prompt", "Note: x"],
    );
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let id = start_slow(&fixture, &worktree);

    let from_main = rows(&pandra_in(&fixture, &main, &["quest", "list"]));
    let sessions = pandra_in(&fixture, &main, &["guild", "ps", "-a", "-q"]);
    let from_worktree = rows(&pandra_in(&fixture, &worktree, &["quest", "list"]));

    let full = worktree.to_str().expect("UTF-8").to_owned();
    assert_eq!(from_main.len(), 2, "{from_main:?}");
    assert_eq!(
        cells(&from_main[1]),
        (expected(&id, "wait", "running"), full.clone())
    );
    assert_eq!(
        text(&sessions.stdout).lines().count(),
        1,
        "{}",
        text(&sessions.stderr)
    );
    assert_eq!(cells(&from_worktree[1]).1, ".");
    let stopped = shell(&fixture, &main, "pandra quest stop $(pandra quest ls -q)");
    assert_eq!(stopped.status.code(), Some(0), "{}", text(&stopped.stderr));
    repo.git(&["worktree", "remove", "--force", &full]);
    let after = rows(&pandra_in(&fixture, &main, &["quest", "list", "-a"]));
    assert_eq!(
        cells(&after[1]),
        (expected(&id, "wait", "interrupted"), full)
    );
    let sessions_after = pandra_in(&fixture, &main, &["guild", "ps", "-a", "-q"]);
    assert_eq!(text(&sessions_after.stdout), text(&sessions.stdout));
}

#[test]
fn quest_list_names_the_guild_s_directory() {
    let fixture = with_quest("quick", "done", |_| ": done".to_owned());
    let root = fixture.sandbox.root.path().to_owned();
    let done = quest(&fixture, &["quest", "run", "quick"]);
    assert_eq!(done.status.code(), Some(0), "{}", text(&done.stderr));
    let parent = root.parent().expect("a parent");

    let listed = rows(&pandra_in(
        &fixture,
        parent,
        &["quest", "list", "-a", "--all-guilds"],
    ));

    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a name");
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(cells(&listed[1]).1, name);
}

#[test]
fn quest_list_says_when_it_lists_nothing() {
    let fixture = fixture();

    for (args, message) in [
        (
            &["quest", "list"][..],
            "No running quests; `pandra quest list -a` lists every quest.\n",
        ),
        (
            &["quest", "list", "--all-guilds"],
            "No running quests; `pandra quest list -a --all-guilds` lists every quest.\n",
        ),
        (&["quest", "list", "-a"], "No quests.\n"),
    ] {
        let out = quest(&fixture, args);

        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!(
            (text(&out.stdout), text(&out.stderr)),
            (String::new(), message.to_owned())
        );
    }
}

#[test]
fn quest_list_shows_its_warnings() {
    let (fixture, _gate) = with_slow_quest();
    let root = fixture.sandbox.root.path().to_owned();
    let id = start_slow(&fixture, &root);
    let broken: PathBuf = root.join(format!("data/pandra/quests/{}", "0".repeat(32)));
    fs::create_dir(&broken).expect("a quest's directory");
    fs::write(broken.join("quest.json"), "{").expect("a record that does not parse");

    let out = quest(&fixture, &["quest", "list"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&broken.join("quest.json").display().to_string()),
        "{stderr}"
    );
    assert_eq!(cells(&rows(&out)[1]).0, expected(&id, "wait", "running"));
}

#[test]
fn quest_list_step_repeats_the_options_given() {
    let (fixture, _gate) = with_slow_quest();
    let root = fixture.sandbox.root.path().to_owned();
    let id = start_slow(&fixture, &root);
    let nowhere = root.join("home");

    let quiet = pandra_in(&fixture, &nowhere, &["quest", "list", "-q"]);
    let document = pandra_in(&fixture, &nowhere, &["quest", "list", "-a", "--json"]);

    let stderr = text(&quiet.stderr);
    let step = stderr
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("pandra "))
        .unwrap_or_else(|| panic!("a step: {stderr}"));
    let words: Vec<&str> = step.split_whitespace().skip(1).collect();
    let ids = pandra_in(&fixture, &nowhere, &words);
    assert_eq!(text(&ids.stdout), format!("{}\n", &id[..12]), "{step}");
    let step = json(&document)["error"]["remediation"][0]["command"]
        .as_str()
        .expect("a step")
        .to_owned();
    let words: Vec<&str> = step.split_whitespace().skip(1).collect();
    let listed = pandra_in(&fixture, &nowhere, &words);
    assert_eq!(
        json(&listed)["quests"][0]["quest_id"],
        id.as_str(),
        "{step}"
    );
}
