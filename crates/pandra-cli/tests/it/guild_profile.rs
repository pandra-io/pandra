//! Guild profiles on the command line: the member line, `guild list`'s profiles, the steps of a
//! failed `guild run`, `session inspect`, and where `--profile` is taken.

use std::fs;
use std::process::Output;

use pandra_test_support::{HarnessFixture, Scenario};

use crate::common::{json, schema, text};
use crate::runs::RunFixture;

/// Two members of the fixture's project, and two profiles: `cross-review` moves `second-notes`
/// to Codex, and `deep` sets `notes`'s effort.
const GUILD: &str = r#"[members.notes]
path = "reviewer"

[members.second-notes]
path = "reviewer"

[profiles.cross-review.members.second-notes]
harness = "codex"

[profiles.deep.members.notes]
effort = "high"
"#;

/// The fixture with [`GUILD`] at the sandbox's root.
fn guild() -> RunFixture {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    write_guild(&fixture, GUILD);
    fixture
}

fn write_guild(fixture: &RunFixture, text: &str) {
    fs::write(fixture.sandbox.root.path().join("pandra-guild.toml"), text)
        .expect("write the guild file");
}

/// Runs `pandra` in the guild's directory with `extra` in its environment.
fn pandra(fixture: &RunFixture, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let path = fixture.sandbox.root.path().join("bin");
    let mut env = vec![("PATH", path.to_str().expect("UTF-8"))];
    env.extend_from_slice(extra);
    fixture
        .sandbox
        .pandra(fixture.sandbox.root.path(), args, &env)
}

/// The arguments of `command`, a step printed as `pandra ...` with no quoted words, with the
/// placeholder `placeholder` replaced by `value`.
fn printed<'a>(command: &'a str, placeholder: &str, value: &'a str) -> Vec<&'a str> {
    let mut words = command.split_whitespace();
    assert_eq!(words.next(), Some("pandra"), "{command}");
    words
        .map(|word| if word == placeholder { value } else { word })
        .collect()
}

fn ok(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    text(&out.stdout)
}

/// The line that says what the member `notes` stands for.
fn member_line(fixture: &RunFixture, args: &[&str], extra: &[(&str, &str)]) -> String {
    let run = [&["guild", "run", "notes", "--prompt", "hi"][..], args].concat();
    let out = pandra(fixture, &run, extra);
    ok(&out);
    text(&out.stderr)
        .lines()
        .find(|line| line.starts_with("notes: "))
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn the_member_line_says_which_profile_applies() {
    let fixture = guild();

    let none = member_line(&fixture, &[], &[]);
    let flagged = member_line(&fixture, &["--profile", "cross-review"], &[]);
    let variable = member_line(&fixture, &[], &[("PANDRA_GUILD_PROFILE", "cross-review")]);
    write_guild(&fixture, "[members.notes]\npath = \"reviewer\"\n");
    let undeclared = member_line(&fixture, &[], &[]);

    assert_eq!(none, "notes: reviewer (pandra-guild.toml, no profile)");
    for line in [flagged, variable] {
        assert_eq!(
            line,
            "notes: reviewer (pandra-guild.toml, profile cross-review)"
        );
    }
    assert_eq!(undeclared, "notes: reviewer (pandra-guild.toml)");
}

/// `session inspect` shows the profile on the session and on the run the guild started.
#[test]
fn inspect_shows_the_profile() {
    let fixture = guild();
    ok(&pandra(
        &fixture,
        &[
            "guild",
            "run",
            "notes",
            "--profile",
            "cross-review",
            "--prompt",
            "hi",
        ],
        &[],
    ));
    let id = fixture.session_id();

    let shown = ok(&pandra(&fixture, &["session", "inspect", &id], &[]));
    let document = json(&pandra(
        &fixture,
        &["session", "inspect", &id, "--json"],
        &[],
    ));

    let guild_lines: Vec<&str> = shown
        .lines()
        .filter(|line| line.trim_start().starts_with("Guild "))
        .collect();
    assert_eq!(guild_lines.len(), 2, "{shown}");
    for line in guild_lines {
        assert!(
            line.ends_with(", member notes, profile cross-review"),
            "{shown}"
        );
    }
    assert_eq!(
        document["sessions"][0]["guild"]["profile"], "cross-review",
        "{document}"
    );
}

/// `guild list` lists the profiles, marks the one that applies, and names it in the dry run its
/// note gives, which plans the harness the listing showed.
#[test]
fn list_shows_the_profiles_and_checks_a_member_with_its_profile() {
    let fixture = guild();
    let _codex = HarnessFixture::install_as(
        &fixture.sandbox.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );

    let listed = ok(&pandra(
        &fixture,
        &["guild", "list", "--profile", "cross-review"],
        &[],
    ));
    let document = json(&pandra(
        &fixture,
        &["guild", "list", "--profile", "cross-review", "--json"],
        &[],
    ));

    let rows: Vec<Vec<&str>> = listed
        .lines()
        .skip_while(|line| !line.starts_with("PROFILE"))
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec!["PROFILE", "MEMBERS"],
            vec!["cross-review", "*", "second-notes"],
            vec!["deep", "notes"],
        ],
        "{listed}"
    );
    // A blank line between the members' table, with its note, and the profiles'.
    let above = listed
        .lines()
        .take_while(|line| !line.starts_with("PROFILE"))
        .last();
    assert_eq!(above, Some(""), "{listed}");
    let validator = schema("guild-list.schema.json");
    assert!(
        validator.is_valid(&document),
        "{:?}",
        validator.iter_errors(&document).collect::<Vec<_>>()
    );
    let second = document["members"]
        .as_array()
        .and_then(|members| {
            members
                .iter()
                .find(|member| member["name"] == "second-notes")
        })
        .expect("second-notes");
    assert_eq!(second["harness"], "codex", "{document}");
    let note = listed
        .lines()
        .skip_while(|line| !line.ends_with("to check it now:"))
        .nth(1)
        .unwrap_or_else(|| panic!("{listed}"))
        .trim();
    assert_eq!(
        note, "pandra guild run NAME --dry-run --profile cross-review",
        "{listed}"
    );
    // The note's command as printed, with the member for NAME; the project has a prompt,
    // so the dry run needs no `--prompt`.
    let project = fixture.project.join("pandra.toml");
    let definition = fs::read_to_string(&project).expect("the definition");
    fs::write(
        &project,
        format!("{definition}\n[prompt]\ntext = \"Review it.\"\n"),
    )
    .expect("write the definition");
    let args = printed(note, "NAME", "second-notes");
    let checked = pandra(&fixture, &args, &[]);
    let plan = ok(&checked);
    let harness = plan
        .lines()
        .find(|line| line.starts_with("Harness"))
        .unwrap_or_else(|| panic!("{plan}{}", text(&checked.stderr)));
    assert!(harness.contains("codex"), "{plan}");
}

/// A step of a failed `guild run` repeats the profile, and runs as printed.
#[test]
fn a_failed_member_run_s_step_repeats_the_profile() {
    let fixture = guild();
    let args = [
        "guild",
        "run",
        "notes",
        "--profile",
        "deep",
        "--dry-run",
        "--prompt",
        "hi",
        "--",
        "--effort",
        "high",
    ];

    let out = pandra(&fixture, &args, &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let step = stdout.lines().last().expect("a step").trim();
    assert_eq!(
        step,
        "pandra guild run notes --profile deep --dry-run --headless --prompt hi --effort LEVEL",
        "{stdout}"
    );
    ok(&pandra(&fixture, &printed(step, "LEVEL", "high"), &[]));
}

/// `--profile` is an option of the guild commands that choose a harness, and not of `pandra run`.
#[test]
fn profile_is_taken_where_the_spec_puts_it() {
    let fixture = guild();

    let run = pandra(&fixture, &["run", "reviewer", "--profile", "deep"], &[]);
    let sync = pandra(&fixture, &["guild", "sync", "--profile", "nope"], &[]);

    assert_eq!(run.status.code(), Some(2), "{}", text(&run.stderr));
    assert_eq!(sync.status.code(), Some(1), "{}", text(&sync.stderr));
    assert!(
        text(&sync.stderr).contains("--profile nope names no profile of "),
        "{}",
        text(&sync.stderr)
    );
}

/// A `--harness` on `guild run` chooses where the run goes, so the profile's model for the member
/// is set aside and its effort applies; without the flag, both apply.
#[test]
fn an_explicit_harness_keeps_only_the_profile_s_effort() {
    let fixture = guild();
    write_guild(
        &fixture,
        &format!(
            "{GUILD}\n[profiles.pinned.members.notes]\nharness = \"claude-code\"\nmodel = \"profile-model\"\neffort = \"high\"\n"
        ),
    );
    let plan = |more: &[&str]| {
        let args = [
            &[
                "guild",
                "run",
                "notes",
                "--profile",
                "pinned",
                "--dry-run",
                "--json",
                "--prompt",
                "hi",
            ][..],
            more,
        ]
        .concat();
        json(&pandra(&fixture, &args, &[]))["plan"].clone()
    };

    let flagged = plan(&["--harness", "claude-code"]);
    let profiled = plan(&[]);

    assert_eq!(flagged["model"], serde_json::Value::Null, "{flagged}");
    assert_eq!(flagged["effort"]["value"], "high", "{flagged}");
    assert_eq!(flagged["effort"]["origin"]["kind"], "profile", "{flagged}");
    assert_eq!(profiled["model"]["value"], "profile-model", "{profiled}");
}
