//! The first line of `quest run` in a guild with profiles, and the head of its lines.

use std::fs;

use super::lines::{new_dir, quest_dirs};
use super::{fixture, quest};
use crate::common::text;
use crate::runs::RunFixture;

/// The fixture's guild with an empty profile `cross-review`, so it has profiles.
fn profiled() -> RunFixture {
    let fixture = fixture();
    let path = fixture.sandbox.root.path().join("pandra-guild.toml");
    let guild = fs::read_to_string(&path).expect("the guild file");
    fs::write(&path, format!("{guild}\n[profiles.cross-review]\n")).expect("write the guild file");
    fixture
}

fn first_line(fixture: &RunFixture, args: &[&str], extra: &[(&str, &str)]) -> String {
    let path = fixture.sandbox.root.path().join("bin");
    let mut env = vec![("PATH", path.to_str().expect("UTF-8"))];
    env.extend_from_slice(extra);
    let out = fixture
        .sandbox
        .pandra(fixture.sandbox.root.path(), args, &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    text(&out.stderr)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn the_first_line_says_which_profile_applies() {
    let fixture = profiled();
    let say = ["quest", "run", "say"];

    let none = first_line(&fixture, &say, &[]);
    let flagged = first_line(
        &fixture,
        &[&say[..], &["--profile", "cross-review"]].concat(),
        &[],
    );
    let variable = first_line(&fixture, &say, &[("PANDRA_GUILD_PROFILE", "cross-review")]);

    assert_eq!(
        none,
        "say: 1 step, 0 checks (pandra-guild.toml, no profile)"
    );
    for line in [flagged, variable] {
        assert_eq!(
            line,
            "say: 1 step, 0 checks (pandra-guild.toml, profile cross-review)"
        );
    }
}

/// `quest logs` of a detached quest starts with the first line, which names its profile.
#[test]
fn quest_logs_start_with_the_first_line() {
    let fixture = profiled();
    let before = quest_dirs(&fixture);
    let out = quest(
        &fixture,
        &[
            "quest",
            "run",
            "say",
            "--profile",
            "cross-review",
            "--detach",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = new_dir(&fixture, &before)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a UTF-8 ID")
        .to_owned();

    let waited = quest(&fixture, &["quest", "wait", &id]);
    let logs = quest(&fixture, &["quest", "logs", &id]);

    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    let logs = text(&logs.stdout);
    assert_eq!(
        logs.lines().next(),
        Some("say: 1 step, 0 checks (pandra-guild.toml, profile cross-review)"),
        "{logs}"
    );
    assert_eq!(logs.matches("say: 1 step").count(), 1, "{logs}");
}
