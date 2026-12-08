//! `pandra quest remove`: what it prints, how it exits, and the step it gives for a quest it keeps.

use std::fs;
use std::path::Path;

use pandra_test_support::{GitFixture, TempDir};
use serde_json::Value;

use super::{fixture, link_program, quest};
use crate::common::{assert_valid, printed_step, text};
use crate::runs::RunFixture;

/// Runs the quest `name` with `options` and `--json`, and returns its ID.
fn quest_id(fixture: &RunFixture, before: &[&str], name: &str, options: &[&str]) -> String {
    let mut args = before.to_vec();
    args.extend(["quest", "run", name, "--json"]);
    args.extend(options);
    let out = quest(fixture, &args);
    text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("an event"))
        .find(|event| event["type"] == "quest")
        .and_then(|event| event["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("{}", text(&out.stderr)))
}

#[test]
fn quest_rm_says_which_quests_it_removed() {
    let fixture = fixture();
    let shown = quest_id(&fixture, &[], "made", &["--workspace", "new"]);
    let streamed = quest_id(&fixture, &[], "made", &["--workspace", "new"]);

    let out = quest(&fixture, &["quest", "remove", &shown]);
    let json = quest(&fixture, &["quest", "remove", "--json", &streamed]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("Removed quest {shown} (made)\n"));
    assert_eq!(json.status.code(), Some(0), "{}", text(&json.stderr));
    let document: Value = serde_json::from_slice(&json.stdout).expect("JSON");
    assert_valid("quest-remove.schema.json", &document);
    assert_eq!(document["removed"][0]["quest_id"], streamed.as_str());
    assert_eq!(document["removed"][0]["workspace_removed"], true);
}

#[test]
fn a_quest_kept_for_its_work_has_a_step_that_keeps_the_configuration_file() {
    let fixture = fixture();
    let root = fixture.sandbox.root.path();
    link_program(root, "git");
    let repo = GitFixture::init(root);
    repo.git(&["add", "pandra-guild.toml", "quests"]);
    repo.git(&["commit", "-qm", "the guild"]);
    let config = root.join("config.toml");
    fs::write(&config, "").expect("the configuration");
    let config = config.to_str().expect("UTF-8");
    let id = quest_id(
        &fixture,
        &["--config-file", config],
        "committed",
        &["--worktree"],
    );

    let refused = quest(&fixture, &["--config-file", config, "quest", "remove", &id]);

    let stderr = text(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("holds work"), "{stderr}");
    let step = format!("pandra --config-file {config} quest remove --force {id}");
    assert!(stderr.lines().any(|line| line.trim() == step), "{stderr}");
    let args: Vec<&str> = step.split(' ').skip(1).collect();
    let forced = quest(&fixture, &args);
    assert_eq!(forced.status.code(), Some(0), "{}", text(&forced.stderr));
    assert!(!Path::new(&format!("{}/data/pandra/quests/{id}", root.display())).exists());
}

#[test]
fn the_step_of_a_quest_prune_keeps_parses_in_a_shell_and_removes_it() {
    let fixture = fixture();
    let root = fixture.sandbox.root.path();
    link_program(root, "git");
    let repo = GitFixture::init(root);
    repo.git(&["add", "pandra-guild.toml", "quests"]);
    repo.git(&["commit", "-qm", "the guild"]);
    // A name the shell must read inside quotes.
    let config = root.join("it's.toml");
    fs::write(&config, "").expect("the configuration");
    let config = config.to_str().expect("UTF-8");
    let id = quest_id(
        &fixture,
        &["--config-file", config],
        "committed",
        &["--worktree"],
    );

    let pruned = quest(
        &fixture,
        &["--config-file", config, "session", "prune", "--yes"],
    );

    let stderr = text(&pruned.stderr);
    let step = stderr
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("pandra ") && line.contains("quest remove --force"))
        .unwrap_or_else(|| panic!("{stderr}"));
    // The shell reads the step's arguments; `pandra` itself is the sandbox's.
    let parsed = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("printf '%s\\0' {}", &step["pandra ".len()..]))
        .output()
        .expect("run sh");
    assert!(parsed.status.success(), "{}", text(&parsed.stderr));
    let args: Vec<&str> = std::str::from_utf8(&parsed.stdout)
        .expect("UTF-8")
        .split('\0')
        .filter(|arg| !arg.is_empty())
        .collect();
    assert_eq!(args[..2], ["--config-file", config]);
    // `session prune` runs anywhere, so its step works where no guild file is found.
    let elsewhere = TempDir::new();
    let path = root.join("bin");
    let forced = fixture.sandbox.pandra(
        elsewhere.path(),
        &args,
        &[("PATH", path.to_str().expect("UTF-8"))],
    );
    assert_eq!(forced.status.code(), Some(0), "{}", text(&forced.stderr));
    assert!(
        text(&forced.stdout).contains(&id),
        "{}",
        text(&forced.stdout)
    );
}

/// Makes the record of the quest `id` one of an older form: its `definition`, which
/// `quest resume` added, removed.
fn make_older_form(fixture: &RunFixture, id: &str) {
    let path = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/quests")
        .join(id)
        .join("quest.json");
    let mut fields: Value =
        serde_json::from_slice(&fs::read(&path).expect("the record")).expect("JSON");
    fields
        .as_object_mut()
        .expect("an object")
        .remove("definition");
    fs::write(&path, fields.to_string()).expect("the record");
}

#[test]
fn the_steps_for_a_quest_of_an_older_form_remove_it() {
    let fixture = fixture();
    // A name the shell must read inside quotes, so each step keeps the file it names.
    let config = fixture.sandbox.root.path().join("it's a config.toml");
    fs::write(&config, "").expect("the configuration");
    let config = config.to_str().expect("UTF-8");
    let configured = |args: &[&str]| {
        let mut all = vec!["--config-file", config];
        all.extend(args);
        quest(&fixture, &all)
    };
    let older = || {
        let id = quest_id(
            &fixture,
            &["--config-file", config],
            "made",
            &["--workspace", "new"],
        );
        make_older_form(&fixture, &id);
        id
    };
    // The step printed after `intro` in `stderr`, run as the shell reads it.
    let run_printed = |stderr: &str, intro: &str| {
        let args = printed_step(stderr, intro);
        assert_eq!(args[..2], ["--config-file", config], "{stderr}");
        fixture.pandra(&args)
    };

    // The warning's step.
    let id = older();
    let out = configured(&["quest", "list", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = run_printed(
        &text(&out.stderr),
        "To remove the quest once no process runs it any more:",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("Removed quest {id}\n"));

    // The refusal's step.
    let id = older();
    let out = configured(&["quest", "remove", &id]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let out = run_printed(&text(&out.stderr), "remove the quests anyway:");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // The step of another quest command.
    let id = older();
    let out = configured(&["quest", "wait", &id]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let out = run_printed(&text(&out.stderr), "To remove the quest:");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let id = older();
    let out = configured(&["quest", "remove", "--force", "--json", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_valid("quest-remove.schema.json", &document);
    assert_eq!(document["removed"][0]["quest_id"], id.as_str());
    assert_eq!(document["removed"][0]["name"], Value::Null);

    let out = configured(&["quest", "list", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "No quests.\n", "no warning");
}

/// A session record of an older form keeps every quest, and the step `quest remove` gives for it,
/// run as printed, removes that session, after which the quest goes.
#[test]
fn the_step_for_a_session_record_of_an_older_form_lets_the_quest_go() {
    let fixture = fixture();
    let id = quest_id(
        &fixture,
        &[],
        "change",
        &["--prompt", "x", "--workspace", "new"],
    );
    let listed = quest(&fixture, &["ps", "-a", "--json"]);
    let sessions: Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    let session = sessions["sessions"][0]["session_id"]
        .as_str()
        .expect("a session of the quest")
        .to_owned();
    let path = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/sessions")
        .join(&session)
        .join("session.json");
    let mut fields: Value =
        serde_json::from_slice(&fs::read(&path).expect("the record")).expect("JSON");
    fields
        .as_object_mut()
        .expect("an object")
        .remove("added_instructions")
        .expect("the field");
    fs::write(&path, fields.to_string()).expect("the record");

    let refused = quest(&fixture, &["quest", "remove", &id]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    let removed = fixture.pandra(printed_step(
        &text(&refused.stderr),
        "To remove the session whose record is damaged or of an older form:",
    ));
    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed.stderr));
    let out = quest(&fixture, &["quest", "remove", &id]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn a_file_in_a_quest_s_place_is_removed_by_its_step() {
    let fixture = fixture();
    let id = quest_id(&fixture, &[], "made", &["--workspace", "new"]);
    let data = fixture.sandbox.root.path().join("data/pandra");
    let dir = data.join("quests").join(&id);
    let lock = data.join(format!("locks/quest-{id}.lock"));
    fs::remove_dir_all(&dir).expect("remove the directory");
    fs::write(&dir, "planted").expect("a file in its place");
    fs::remove_file(&lock).expect("remove the lock file");

    let refused = quest(&fixture, &["quest", "remove", &id]);

    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    assert!(!lock.exists(), "a refusal creates no lock file");
    let args = printed_step(&text(&refused.stderr), "remove the quests anyway:");
    assert_eq!(args, ["quest", "remove", "--force", id.as_str()]);
    let out = fixture.pandra(&args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(fs::symlink_metadata(&dir).is_err());
    assert!(!lock.exists());
}
