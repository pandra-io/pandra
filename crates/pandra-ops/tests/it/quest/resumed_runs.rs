//! What a resumed attempt's runs get, as the first attempt's did: the guild profile the quest
//! started with, whatever the environment names now, and its scripts' context.

use std::fs;

use pandra_ops::{ContextOptions, GuildOptions, QuestRequest};
use pandra_protocol::{ErrorCode, Event, ProfileInUse, QuestNotice};
use serde_json::Value;

use super::resume::{deep_profile, files, fixture, interrupted_at, quests, refused, resumed};
use super::steps::answer;
use crate::common::guild::GuildFixture;

use super::request;

/// The `--model` arguments of each start of the fake Claude Code that was given a message.
fn models(fixture: &GuildFixture) -> Vec<Vec<String>> {
    fixture
        .claude()
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.stdin.is_empty())
        .map(|invocation| {
            invocation
                .argv
                .into_iter()
                .filter(|arg| arg.starts_with("--model"))
                .collect()
        })
        .collect()
}

/// The quest `name` carried out with the profile `profile`.
fn with_profile(name: &str, profile: &str) -> QuestRequest {
    QuestRequest {
        guild: GuildOptions {
            profile: Some(profile.to_owned()),
        },
        ..request(name)
    }
}

#[tokio::test]
async fn a_resume_applies_the_quest_s_profile() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, with_profile("profiled", "deep"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");
    let elsewhere = [("PANDRA_GUILD_PROFILE", "other")];

    let ran = resumed(
        &fixture.context_with(ContextOptions::default(), &elsewhere),
        id,
    )
    .await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let shown = ran.events.iter().find_map(|event| match event {
        Event::Quest(QuestNotice::Started { profile, .. }) => Some(profile.clone()),
        _ => None,
    });
    assert_eq!(shown, Some(ProfileInUse::Named("deep".to_owned())));
    assert_eq!(models(&fixture), [["--model=deep-model"]]);
    let labels = fixture.labels();
    let [(Some(session), _)] = labels.as_slice() else {
        panic!("the note's session: {labels:?}");
    };
    assert_eq!(
        session
            .guild
            .profile
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("deep")
    );
}

#[tokio::test]
async fn a_quest_without_a_profile_resumes_without_one() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("profiled"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");
    let elsewhere = [("PANDRA_GUILD_PROFILE", "other")];

    let ran = resumed(
        &fixture.context_with(ContextOptions::default(), &elsewhere),
        id,
    )
    .await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let shown = ran.events.iter().find_map(|event| match event {
        Event::Quest(QuestNotice::Started { profile, .. }) => Some(profile.clone()),
        _ => None,
    });
    assert_eq!(shown, Some(ProfileInUse::NoProfile));
    assert_eq!(
        models(&fixture),
        [Vec::<String>::new()],
        "no profile's model"
    );
}

#[tokio::test]
async fn a_resume_whose_profile_is_gone_is_refused() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, with_profile("profiled", "deep"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");
    fixture.write_guild(&quests(&fixture).replace(&deep_profile(), ""));
    let before = files(&fixture, id);

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(refused(&ran, id), ErrorCode::QuestChanged);
    let message = &ran.error().expect("the refusal").message;
    assert!(message.contains("profile deep"), "{message}");
    assert_eq!(files(&fixture, id), before, "a refusal changes nothing");
}

#[tokio::test]
async fn a_resumed_script_gets_the_quest_s_context() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("copied"), "copy").await;

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        answer(&ran).and_then(|answer| answer.text.clone()),
        Some(format!("{id} copy 2"))
    );
    let copied: Value =
        serde_json::from_str(&fs::read_to_string(workspace.join("copy.json")).expect("the copy"))
            .expect("JSON");
    assert_eq!(
        copied,
        serde_json::json!({
            "quest": { "prompt": "Add a flag." },
            "steps": {
                "previous": { "output": "wait-out" },
                "first": { "output": "first-out" },
                "wait": { "output": "wait-out" },
            },
        }),
        "the outputs of the first attempt"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("copy.name")).expect("the file's name"),
        "input-2-copy.json",
        "a name of the attempt's own"
    );
}
