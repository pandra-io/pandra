//! The profiles of `pandra-guild.toml`: what they choose for each member, and the problems of a
//! file anyone may write.

use std::fmt::Write as _;

use pandra_package::AgentName;
use pandra_project::{GuildFile, Profile, ProfileMember, ProfileValue};
use pandra_protocol::{Effort, HarnessKind, IssueCode};

use crate::common::at;

fn parse(text: &str) -> GuildFile {
    GuildFile::parse(text).expect("a valid guild file")
}

/// The profiles example of the guild file specification, with a profile with no member table and
/// an entry written inline.
const PROFILES: &str = r#"[members.planner]
path = "agents/planner"

[members.reviewer]
path = "agents/reviewer"

[members.second-reviewer]
path = "agents/reviewer"

[profiles.cross-review.members.second-reviewer]
harness = "codex"
effort = "high"

[profiles.deep.members.planner]
harness = "claude-code"
model = "opus"

[profiles.empty]

[profiles.inline]
members.reviewer = { effort = "max" }
"#;

fn value<T>(value: T, line: u32, column: u32) -> ProfileValue<T> {
    ProfileValue {
        value,
        location: at(line, column),
    }
}

fn name(text: &str) -> AgentName {
    text.parse().expect("a valid name")
}

#[test]
fn profiles_are_read_with_their_locations() {
    let guild = parse(PROFILES);
    let entry = |member: &str| ProfileMember {
        member: name(member),
        harness: None,
        model: None,
        effort: None,
    };
    assert_eq!(
        guild.profiles,
        [
            Profile {
                name: name("cross-review"),
                members: vec![ProfileMember {
                    harness: Some(value(HarnessKind::Codex, 11, 1)),
                    effort: Some(value(Effort::High, 12, 1)),
                    ..entry("second-reviewer")
                }],
            },
            Profile {
                name: name("deep"),
                members: vec![ProfileMember {
                    harness: Some(value(HarnessKind::ClaudeCode, 15, 1)),
                    model: Some(value("opus".to_owned(), 16, 1)),
                    ..entry("planner")
                }],
            },
            Profile {
                name: name("empty"),
                members: vec![],
            },
            Profile {
                name: name("inline"),
                members: vec![ProfileMember {
                    effort: Some(value(Effort::Max, 21, 22)),
                    ..entry("reviewer")
                }],
            },
        ]
    );
    assert_eq!(
        guild.profile("deep").map(|profile| profile.name.as_str()),
        Some("deep")
    );
    assert_eq!(guild.profile("Deep"), None);
}

/// The profile rules of the guild file specification, one row each.
#[test]
fn profile_problems() {
    const HEAD: &str = "[members.a]\npath = \"a\"\n\n";
    let rows: [(&str, &str, &str, u32, IssueCode); 8] = [
        (
            "an entry naming no member",
            "[profiles.p.members.ghost]\neffort = \"high\"\n",
            "profiles.p.members.ghost",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a provider",
            "[profiles.p.members.a]\nprovider = \"x\"\n",
            "profiles.p.members.a.provider",
            5,
            IssueCode::KeyUnknown,
        ),
        (
            "a description",
            "[profiles.p]\ndescription = \"x\"\n",
            "profiles.p.description",
            5,
            IssueCode::KeyUnknown,
        ),
        (
            "an unknown harness",
            "[profiles.p.members.a]\nharness = \"vscode\"\n",
            "profiles.p.members.a.harness",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an unknown effort",
            "[profiles.p.members.a]\neffort = \"huge\"\n",
            "profiles.p.members.a.effort",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a model without its harness",
            "[profiles.p.members.a]\nmodel = \"opus\"\n",
            "profiles.p.members.a.model",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an invalid profile name",
            "[profiles.P_1.members.a]\neffort = \"high\"\n",
            "profiles.P_1",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a profile that is no table",
            "[profiles]\np = \"a\"\n",
            "profiles.p",
            5,
            IssueCode::ValueInvalid,
        ),
    ];
    for (label, text, key, line, code) in rows {
        let errors = GuildFile::parse(&format!("{HEAD}{text}")).expect_err(label);
        let [problem] = errors.problems() else {
            panic!("{label}: one problem: {errors:?}");
        };
        assert_eq!(
            (
                problem.key.as_str(),
                problem.location.line,
                problem.kind.code()
            ),
            (key, line, code),
            "{label}: {problem}"
        );
    }
}

/// `count` keys `k0 = 1` to `k<count - 1> = 1`, one per line.
fn keys(count: usize) -> String {
    (0..count).fold(String::new(), |mut text, index| {
        writeln!(text, "k{index} = 1").expect("writing to a string");
        text
    })
}

#[test]
fn an_invalid_profile_name_above_many_entries_is_reported_once() {
    let profile = format!("{}!", "x".repeat(64 * 1024));
    let entries = (0..1_000).fold(String::new(), |mut text, index| {
        writeln!(text, "m{index} = {{ effort = \"high\" }}").expect("writing to a string");
        text
    });
    let text = format!("[members.a]\npath = \"a\"\n\n[profiles.\"{profile}\".members]\n{entries}");
    let errors = GuildFile::parse(&text).expect_err("an invalid profile name");
    let [problem] = errors.problems() else {
        panic!("one problem: {} of them", errors.problems().len());
    };
    assert_eq!(
        (problem.location.line, problem.kind.code()),
        (4, IssueCode::ValueInvalid)
    );
}

#[test]
fn an_entry_for_an_invalid_member_is_not_walked() {
    let member = format!("{}!", "x".repeat(64 * 1024));
    let text = format!(
        "[members.\"{member}\"]\npath = \"a\"\n\n[profiles.p.members.\"{member}\"]\n{}",
        keys(1_000)
    );
    let errors = GuildFile::parse(&text).expect_err("an invalid member name");
    let [problem] = errors.problems() else {
        panic!("one problem: {} of them", errors.problems().len());
    };
    assert_eq!(
        (problem.location.line, problem.kind.code()),
        (1, IssueCode::ValueInvalid)
    );
}

#[test]
fn an_entry_for_a_broken_member_is_read() {
    let text = "[members.a]\npath = \"../x\"\n\n[profiles.p.members.a]\neffort = \"huge\"\n";
    let errors = GuildFile::parse(text).expect_err("two problems");
    let found: Vec<(&str, u32, IssueCode)> = errors
        .problems()
        .iter()
        .map(|problem| {
            (
                problem.key.as_str(),
                problem.location.line,
                problem.kind.code(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("members.a.path", 2, IssueCode::ValueInvalid),
            ("profiles.p.members.a.effort", 5, IssueCode::ValueInvalid),
        ]
    );
}
