//! A quest carried out with a guild profile: the members it names run with its values, the
//! others as the configuration says, and every record names it.

use pandra_ops::{GuildOptions, QuestRequest};
use pandra_protocol::{ErrorCode, Event, HarnessKind, QuestNotice};
use pandra_state::Sessions;
use pandra_test_support::{HarnessFixture, Invocation, Reply, Scenario};
use serde_json::json;

use crate::common::guild::{GuildFixture, member, profile};

use super::{quest, quest_fixture, quest_fixture_playing, request};

/// `checker` and `second-checker`, two members of the writer's agent, and the profile
/// `cross-review`, which moves `second-checker` to Codex and a model of its own.
fn checkers() -> String {
    [
        member("checker", &[("path", "agents/writer")]),
        member("second-checker", &[("path", "agents/writer")]),
        profile(
            "cross-review",
            "second-checker",
            &[("harness", "codex"), ("model", "profile-model")],
        ),
    ]
    .join("\n")
}

/// `writer` implements; `checker` and `second-checker` check it in turn.
const CHANGE: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "first"
member = "checker"
prompt = "Review: ${{ steps.previous.output }}"

[[steps.checks]]
name = "second"
member = "second-checker"
needs = ["first"]
prompt = "Review: ${{ steps.previous.output }}"
"#;

fn with_profile(name: &str, profile: &str) -> QuestRequest {
    QuestRequest {
        guild: GuildOptions {
            profile: Some(profile.to_owned()),
        },
        ..request(name)
    }
}

/// The profile each session and each of its runs records, as names.
fn recorded_profiles(fixture: &GuildFixture) -> Vec<(Option<String>, Vec<Option<String>>)> {
    fixture
        .labels()
        .into_iter()
        .map(|(session, runs)| {
            let name = |profile: Option<pandra_package::AgentName>| profile.map(|p| p.to_string());
            (
                name(session.and_then(|label| label.guild.profile)),
                runs.into_iter()
                    .map(|run| name(run.and_then(|label| label.guild.profile)))
                    .collect(),
            )
        })
        .collect()
}

/// The profile the quest's record keeps.
fn quest_record_profile(fixture: &GuildFixture) -> Option<String> {
    let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
    let [listed] = sessions
        .list_quests()
        .expect("listed")
        .try_into()
        .expect("one quest");
    let pandra_state::ListedQuest::Record(record) = listed else {
        panic!("an unusable quest: {listed:?}");
    };
    record.profile.map(|profile| profile.to_string())
}

#[tokio::test]
async fn a_profile_moves_one_member_to_another_harness() {
    let approve = json!({ "approved": true, "findings": [], "notes": "" });
    let fixture = quest_fixture_playing(&Scenario::choosing(&[
        ("Review: ", Reply::Structured(approve.clone())),
        ("", Reply::Text("Draft.".to_owned())),
    ]))
    .await;
    let codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless(&approve.to_string()),
    );
    fixture.write_config(&format!(
        "[targets.c]\nharness = \"claude-code\"\nmodel = \"target-model\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        fixture.member_dir("writer")
    ));
    fixture.write_guild(&format!(
        "{}\n{}",
        checkers(),
        fixture.write_quest("change", CHANGE)
    ));
    fixture.lock().await;

    let ran = quest(&fixture.context(), with_profile("change", "cross-review")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let members: Vec<(String, HarnessKind, Option<String>)> = ran
        .events
        .iter()
        .find_map(|event| match event {
            Event::Quest(QuestNotice::Members(members)) => Some(
                members
                    .iter()
                    .map(|member| (member.name.clone(), member.harness, member.model.clone()))
                    .collect(),
            ),
            _ => None,
        })
        .expect("the members");
    assert_eq!(
        members,
        [
            (
                "writer".to_owned(),
                HarnessKind::ClaudeCode,
                Some("target-model".to_owned())
            ),
            // The writer's agent, whose target names the model.
            (
                "checker".to_owned(),
                HarnessKind::ClaudeCode,
                Some("target-model".to_owned())
            ),
            (
                "second-checker".to_owned(),
                HarnessKind::Codex,
                Some("profile-model".to_owned())
            ),
        ]
    );
    let sessions: Vec<(String, HarnessKind)> = ran
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Step { step, event } => match event.as_ref() {
                Event::Session {
                    started: session, ..
                } => Some((step.clone(), session.harness)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        sessions,
        [
            ("implement".to_owned(), HarnessKind::ClaudeCode),
            ("first".to_owned(), HarnessKind::ClaudeCode),
            ("second".to_owned(), HarnessKind::Codex),
        ]
    );
    let codex_runs = codex
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.argv[1..] != ["--version"])
        .count();
    assert_eq!(codex_runs, 1, "only the second check");
    let profile = Some("cross-review".to_owned());
    assert_eq!(
        recorded_profiles(&fixture),
        vec![(profile.clone(), vec![profile.clone()]); 3]
    );
    assert_eq!(quest_record_profile(&fixture), profile);
}

/// A quest whose `writer` also reviews, so every run of the quest takes the profile `deep`'s values.
const SENT_BACK: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#;

/// The profile `deep`, which moves `writer` to a model and an effort on Claude Code.
fn deep() -> String {
    profile(
        "deep",
        "writer",
        &[
            ("harness", "claude-code"),
            ("model", "profile-model"),
            ("effort", "high"),
        ],
    )
}

#[tokio::test]
async fn a_sent_back_step_keeps_the_profile() {
    let refused = json!({
        "approved": false,
        "findings": [{ "priority": 1, "message": "Rename x." }],
        "notes": "",
    });
    let approved = json!({ "approved": true, "findings": [], "notes": "" });
    let fixture = quest_fixture_playing(
        &Scenario::choosing(&[
            ("Review: Draft.", Reply::Structured(refused)),
            ("Review: Fixed.", Reply::Structured(approved)),
            (
                "These checks asked for changes.",
                Reply::Text("Fixed.".to_owned()),
            ),
            ("Implement: ", Reply::Text("Draft.".to_owned())),
        ])
        .with_effort(Some("high")),
    )
    .await;
    fixture.write_guild(&format!(
        "{}\n{}",
        fixture.write_quest("change", SENT_BACK),
        deep()
    ));
    fixture.lock().await;

    let ran = quest(&fixture.context(), with_profile("change", "deep")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let has = |invocation: &Invocation, args: &[&str]| {
        invocation
            .argv
            .windows(args.len())
            .any(|window| window == args)
    };
    let resumed: Vec<Invocation> = fixture
        .claude()
        .invocations()
        .into_iter()
        .filter(|invocation| {
            invocation
                .argv
                .iter()
                .any(|arg| arg.starts_with("--resume="))
        })
        .collect();
    // The step's second turn and the check's second turn each resume their session.
    assert_eq!(resumed.len(), 2, "{resumed:?}");
    for resumed in &resumed {
        assert!(
            has(resumed, &["--model=profile-model"]),
            "{:?}",
            resumed.argv
        );
        assert!(has(resumed, &["--effort", "high"]), "{:?}", resumed.argv);
    }
    let deep = Some("deep".to_owned());
    assert_eq!(
        recorded_profiles(&fixture),
        vec![(deep.clone(), vec![deep.clone(), deep]); 2],
        "the step's session and the check's, each with two turns"
    );
}

#[tokio::test]
async fn an_unknown_profile_fails_before_the_quest_is_announced() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&format!(
        "{}\n{}",
        fixture.write_quest("change", SENT_BACK),
        deep()
    ));
    fixture.lock().await;

    let ran = quest(&fixture.context(), with_profile("change", "deeep")).await;

    assert_eq!(
        ran.error().map(|error| error.code),
        Some(ErrorCode::ProfileNotFound)
    );
    assert!(
        !ran.events
            .iter()
            .any(|event| matches!(event, Event::Quest(QuestNotice::Started { .. }))),
        "{:?}",
        ran.events
    );
    assert!(fixture.nothing_created());
    assert_eq!(fixture.sessions(), 0);
}
