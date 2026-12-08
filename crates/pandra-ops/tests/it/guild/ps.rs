//! `pandra guild ps`: the sessions that runs of the guild found from the current directory
//! created, read from local state only.

use std::fs;

use pandra_ops::session::{ListRequest, ListScope};
use pandra_ops::{Context, guild_ps};
use pandra_protocol::testing::run_guild_label;
use pandra_protocol::{
    ErrorCode, GuildLabel, GuildPsDocument, IssueCode, QuestLabel, RunGuildLabel, SessionId,
};
use pandra_state::{LockAttempt, Sessions};
use serde_json::{Value, json};

use crate::common::guild_label;
use crate::common::runs::{RunFixture, request};

/// A guild of a path member and a remote one, with a lockfile that does not parse: `guild ps`
/// reads neither the lockfile nor the members' sources.
const GUILD: &str = "[members.coder]\npath = \".\"\n\n[members.reviewer]\noci = \"registry.invalid/acme/reviewer:1.0.0\"\n";

/// A headless run of the fixture's project carrying `label`; returns its session.
async fn run_with(f: &RunFixture, cx: &Context, label: Option<RunGuildLabel>) -> SessionId {
    let mut request = request();
    request.options.guild = label;
    let outcome = f.run_in(cx, request).await;
    assert_eq!(
        outcome.exit_code(),
        0,
        "{:?}\n{}",
        outcome.result,
        f.events()
    );
    outcome.result.session_id.expect("a session")
}

/// Rewrites the session record of `id` with `change`, as another process could leave it.
fn edit(cx: &Context, id: &SessionId, change: impl FnOnce(&mut Value)) {
    let file = cx
        .dirs()
        .data_dir()
        .join("sessions")
        .join(id.to_string())
        .join("session.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&file).expect("read")).expect("JSON");
    change(&mut record);
    fs::write(&file, serde_json::to_vec(&record).expect("JSON")).expect("write");
}

/// The IDs `scope` lists from `cx`'s directory, with each one's member and quest.
fn listed(
    cx: &Context,
    scope: ListScope,
) -> (
    GuildPsDocument,
    Vec<(SessionId, String, Option<QuestLabel>)>,
) {
    let document = guild_ps(cx, ListRequest { all: scope }).expect("listed");
    let rows = document
        .sessions
        .iter()
        .map(|entry| {
            (
                entry.session.session_id,
                entry.member.to_string(),
                entry.quest.clone(),
            )
        })
        .collect();
    (document, rows)
}

#[tokio::test]
async fn lists_the_sessions_of_the_guild() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let file = f.project().join("pandra-guild.toml");
    let file = file.to_str().expect("UTF-8").to_owned();
    let member = run_guild_label(&file, "coder");
    let step = RunGuildLabel {
        quest: guild_label().quest,
        ..run_guild_label(&file, "coder")
    };
    let elsewhere = RunGuildLabel {
        quest: guild_label().quest,
        ..run_guild_label("/home/me/other/pandra-guild.toml", "coder")
    };
    let of_member = run_with(&f, &cx, Some(member)).await;
    let of_step = run_with(&f, &cx, Some(step.clone())).await;
    run_with(&f, &cx, Some(elsewhere)).await;
    let unlabeled = run_with(&f, &cx, None).await;
    // The member's session is the newest; the step's, still active, the older.
    edit(&cx, &of_member, |record| {
        record["updated_at"] = json!("2026-11-17T10:00:00Z");
    });
    edit(&cx, &of_step, |record| {
        record["updated_at"] = json!("2026-11-17T09:00:00Z");
        record["state"] = json!("active");
        record["owner"] = record["runs"][0]["run_id"].clone();
    });
    // A run that still holds it keeps it active.
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let LockAttempt::Acquired(_held) = sessions.try_lock_session(&of_step).expect("tried") else {
        panic!("the session's lock is free");
    };
    fs::write(&file, GUILD).expect("write the guild file");
    fs::write(f.project().join("pandra-guild.lock"), "not toml").expect("write the lockfile");
    // The search walks up to the repository's root.
    fs::create_dir(f.project().join(".git")).expect("mark the project a repository");
    fs::write(f.project().join(".git/HEAD"), "ref: refs/heads/main\n").expect("write its HEAD");
    let subdirectory = f.project().join("docs");
    fs::create_dir(&subdirectory).expect("create a subdirectory");
    let quest = GuildLabel::from(&step).quest;

    for (place, cx) in [
        ("the guild's directory", f.context(&[])),
        ("a subdirectory", f.context_in(subdirectory, &[])),
    ] {
        let (document, all) = listed(&cx, ListScope::All);
        assert_eq!(document.guild, file, "{place}");
        assert!(
            document.warnings.is_empty(),
            "{place}: {:?}",
            document.warnings
        );
        assert_eq!(
            all,
            [
                (of_member, "coder".to_owned(), None),
                (of_step, "coder".to_owned(), quest.clone()),
            ],
            "{place}: every session of the guild, newest first"
        );
        let (_, active) = listed(&cx, ListScope::Active);
        assert_eq!(
            active,
            [(of_step, "coder".to_owned(), quest.clone())],
            "{place}: the active ones"
        );
    }

    // A record whose label does not parse is a warning, as in `pandra ps`.
    edit(&cx, &unlabeled, |record| {
        record["guild"] = json!({"file": file, "member": "cod\u{1b}er", "quest": null});
    });
    let (document, all) = listed(&cx, ListScope::All);
    assert_eq!(all.len(), 2, "{all:?}");
    let codes: Vec<IssueCode> = document.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::RecordInvalid]);

    fs::write(&file, "[members.coder]\npath = 7\n").expect("break the guild file");
    let error = guild_ps(
        &cx,
        ListRequest {
            all: ListScope::All,
        },
    )
    .expect_err("an invalid guild");
    assert_eq!(error.code(), ErrorCode::GuildInvalid);
}

#[tokio::test]
async fn lists_the_sessions_of_every_worktree_of_the_repository() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let file = f.project().join("pandra-guild.toml");
    let file = file.to_str().expect("UTF-8").to_owned();
    fs::write(&file, GUILD).expect("write the guild file");
    let mut of_worktree = run_guild_label("/w/wt/pandra-guild.toml", "coder");
    of_worktree.guild.identity = file.clone();
    let mut of_another_repository = run_guild_label(&file, "coder");
    of_another_repository.guild.identity = "/elsewhere/pandra-guild.toml".to_owned();
    let listed_one = run_with(&f, &cx, Some(of_worktree)).await;
    run_with(&f, &cx, Some(of_another_repository)).await;

    let (_, all) = listed(&cx, ListScope::All);

    assert_eq!(all, [(listed_one, "coder".to_owned(), None)]);
}
