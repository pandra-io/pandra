//! `guild list` with a profile: the harness each member would run on, and the profiles.

use std::fs;

use pandra_ops::{GuildOptions, guild_list};
use pandra_protocol::{
    Effort, GuildListDocument, GuildProfileEntry, GuildProfileMember, HarnessKind, IssueCode,
};
use pandra_test_support::{HarnessFixture, Scenario, TempDir};

use crate::common::guild::{GuildFixture, member, profile};
use crate::common::make_unreadable;
use crate::remote::{artifact_of, project};

use super::run::run_of;
use super::{approved, guild_fixture, pull_in, trust_in};

/// Two members of the release notes' agent, and two profiles: `cross-review` moves `notes` and
/// the remote `reviewer` to Codex, and `deep` sets the reviewer's effort alone.
fn profiles() -> String {
    [
        member("notes", &[("path", "agents/release-notes")]),
        profile(
            "cross-review",
            "notes",
            &[
                ("harness", "codex"),
                ("model", "profile-model"),
                ("effort", "high"),
            ],
        ),
        profile(
            "cross-review",
            "reviewer",
            &[("harness", "codex"), ("model", "reviewer-model")],
        ),
        profile("deep", "reviewer", &[("effort", "max")]),
    ]
    .join("\n")
}

/// The harness and the model `guild list` gives the remote `reviewer` and each `path` member, by
/// name.
fn harnesses(document: &GuildListDocument) -> Vec<(&str, Option<&str>, Option<&str>)> {
    document
        .members
        .iter()
        .filter(|member| ["reviewer", "release-notes", "notes"].contains(&member.name.as_str()))
        .map(|member| {
            (
                member.name.as_str(),
                member.harness.as_deref(),
                member.model.as_deref(),
            )
        })
        .collect()
}

#[tokio::test]
async fn guild_list_applies_the_profile_to_the_harness() {
    let fixture = guild_fixture().await;
    fixture.write_guild_file(&format!("{}\n{}", fixture.members("1.2.0"), profiles()));
    // The remote reviewer stored and approved, so its listing resolves its harness.
    approved(&fixture).await;
    let bin = fixture.root.path().join("bin");
    let _claude = HarnessFixture::install(&bin, &Scenario::answer("Done."));
    let _codex = HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("Done."));
    let cx = fixture.context();
    let config = cx.dirs().config_dir().join("config.toml");
    fs::create_dir_all(config.parent().expect("a directory")).expect("the directory");
    fs::write(
        &config,
        "[defaults]\ntarget = \"c\"\n\n[targets.c]\nharness = \"claude-code\"\nmodel = \"target-model\"\n",
    )
    .expect("the configuration");

    let profiled = guild_list(
        &cx,
        &GuildOptions {
            profile: Some("cross-review".to_owned()),
        },
    )
    .await
    .expect("listed");
    let plain = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");

    assert_eq!(
        harnesses(&profiled),
        [
            ("reviewer", Some("codex"), Some("reviewer-model")),
            ("release-notes", Some("claude-code"), Some("target-model")),
            ("notes", Some("codex"), Some("profile-model"))
        ]
    );
    assert_eq!(profiled.profile.as_deref(), Some("cross-review"));
    assert_eq!(
        profiled.profiles,
        [
            GuildProfileEntry {
                name: "cross-review".to_owned(),
                members: vec![
                    GuildProfileMember {
                        name: "notes".to_owned(),
                        harness: Some(HarnessKind::Codex),
                        model: Some("profile-model".to_owned()),
                        effort: Some(Effort::High),
                    },
                    GuildProfileMember {
                        name: "reviewer".to_owned(),
                        harness: Some(HarnessKind::Codex),
                        model: Some("reviewer-model".to_owned()),
                        effort: None,
                    },
                ],
            },
            GuildProfileEntry {
                name: "deep".to_owned(),
                members: vec![GuildProfileMember {
                    name: "reviewer".to_owned(),
                    harness: None,
                    model: None,
                    effort: Some(Effort::Max),
                }],
            },
        ]
    );
    assert_eq!(
        harnesses(&plain),
        [
            ("reviewer", Some("claude-code"), Some("target-model")),
            ("release-notes", Some("claude-code"), Some("target-model")),
            ("notes", Some("claude-code"), Some("target-model"))
        ]
    );
    assert_eq!(plain.profile, None);
    assert_eq!(plain.profiles, profiled.profiles);
}

/// A member whose harness is not installed lists no model, even one its target names, since the
/// model is requested from the harness.
#[tokio::test]
async fn guild_list_names_no_model_without_a_harness() {
    let fixture = guild_fixture().await;
    fixture.write_guild_file(&member("notes", &[("path", "agents/release-notes")]));
    let cx = fixture.context();
    let config = cx.dirs().config_dir().join("config.toml");
    fs::create_dir_all(config.parent().expect("a directory")).expect("the directory");
    fs::write(
        &config,
        "[defaults]\ntarget = \"c\"\n\n[targets.c]\nharness = \"claude-code\"\nmodel = \"target-model\"\n",
    )
    .expect("the configuration");

    let document = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");

    assert_eq!(harnesses(&document), [("notes", None, None)]);
}

/// Under the user's `instructions-mode = "replace"`, a stored member whose package has no
/// instructions is ready once its `preload-skills` give the run text, as `guild run` runs it.
#[tokio::test]
async fn guild_list_counts_a_members_preloads_for_replace() {
    let fixture = guild_fixture().await;
    let dir = TempDir::new();
    let bare = project(dir.path(), Some("1.0.0"), "Bash(ls)", "", "");
    fs::write(
        bare.join("pandra.toml"),
        "name = \"reviewer\"\nversion = \"1.0.0\"\n\n[skills.review]\npath = \"skills/review\"\n",
    )
    .expect("pandra.toml");
    let artifact = artifact_of(&bare).await;
    let guild = |preload: &str| format!("{}{preload}", fixture.publish("bare", &artifact));
    fixture.write_guild_file(&guild(""));
    fixture.lock_by_hand(&[("bare", &artifact)]);
    pull_in(&fixture.context(), &[]).await.expect("pulled");
    trust_in(&fixture.yes(), &[]).await.expect("approved");
    let bin = fixture.root.path().join("bin");
    let _claude = HarnessFixture::install(&bin, &Scenario::answer("Done."));
    let cx = fixture.context();
    let agent = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed")
        .members[0]
        .agent
        .clone();
    let config = cx.dirs().config_dir().join("config.toml");
    fs::create_dir_all(config.parent().expect("a directory")).expect("the directory");
    fs::write(
        &config,
        format!("[agents.\"{agent}\"]\ninstructions-mode = \"replace\"\n"),
    )
    .expect("the configuration");
    let missing = |document: &GuildListDocument| -> Vec<IssueCode> {
        document.members[0]
            .blockers
            .iter()
            .map(|issue| issue.code)
            .filter(|code| *code == IssueCode::InstructionsMissing)
            .collect()
    };

    let without = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");
    fixture.write_guild_file(&guild("preload-skills = [\"review\"]\n"));
    let with = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");

    assert_eq!(missing(&without), [IssueCode::InstructionsMissing]);
    assert_eq!(missing(&with), []);
}

#[tokio::test]
async fn an_unreadable_member_is_listed_as_blocked() {
    let fixture = GuildFixture::new().await;
    fixture.write_guild_file(&fixture.reviewer_member("1.2.0"));
    fixture.lock().await;
    make_unreadable(&fixture.context(), &fixture.reviewer.digest());

    let document = guild_list(&fixture.context(), &GuildOptions::default())
        .await
        .expect("listed");

    let [reviewer] = document.members.as_slice() else {
        panic!("one member: {:?}", document.members);
    };
    assert_eq!(reviewer.ready, Some(false));
    let blocker = reviewer.blockers.first().expect("a blocker");
    assert_eq!(
        blocker.code,
        IssueCode::StoreCorrupt,
        "{:?}",
        reviewer.blockers
    );
    // The message a run of the member gives, naming its pinned reference.
    let run = pandra_ops::member_run(&fixture.context(), &run_of("reviewer"))
        .await
        .expect_err("the pin cannot be read");
    assert_eq!(blocker.message, run.to_error_object().message);
    let digest = fixture.reviewer.digest();
    let start = format!(
        "the local store's copy of {}:1.2.0@{digest} ({digest}) cannot be read: ",
        fixture.reviewer_repository()
    );
    assert!(blocker.message.starts_with(&start), "{}", blocker.message);
}

/// A remote member whose identity's record is of an older form is blocked with the step that
/// removes the record, and the other members are listed.
#[tokio::test]
async fn a_member_whose_record_cannot_be_used_is_blocked() {
    let fixture = GuildFixture::new().await;
    let notes = member("release-notes", &[("path", "agents/release-notes")]);
    fixture.write_guild_file(&format!("{}\n{notes}", fixture.reviewer_member("1.2.0")));
    fixture.lock().await;
    let references = fixture.context().dirs().data_dir().join("store/references");
    let [record]: [std::path::PathBuf; 1] = fs::read_dir(&references)
        .expect("the records")
        .map(|entry| entry.expect("an entry").path())
        .collect::<Vec<_>>()
        .try_into()
        .expect("one record");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&record).expect("read")).expect("JSON");
    value["pins"] = serde_json::json!("x");
    fs::write(&record, serde_json::to_vec(&value).expect("JSON")).expect("write");

    let document = guild_list(&fixture.context(), &GuildOptions::default())
        .await
        .expect("listed");

    let blockers: Vec<(&str, Vec<IssueCode>)> = document
        .members
        .iter()
        .map(|member| {
            let codes = member.blockers.iter().map(|issue| issue.code).collect();
            (member.name.as_str(), codes)
        })
        .collect();
    let [reviewer, notes] = blockers.as_slice() else {
        panic!("two members: {blockers:?}");
    };
    assert_eq!(
        (reviewer.0, &reviewer.1, notes.0),
        ("reviewer", &vec![IssueCode::RecordInvalid], "release-notes")
    );
    assert!(!notes.1.contains(&IssueCode::RecordInvalid), "{blockers:?}");
    let details = document.members[0].blockers[0]
        .details
        .as_ref()
        .map(|details| (details["record"].as_str(), details["step"].as_str()));
    let expected = format!(
        "pandra agent remove --force {}",
        fixture.reviewer_repository()
    );
    assert_eq!(details, Some((record.to_str(), Some(expected.as_str()))));
}
