//! What `guild pull` fetches for every member, and what `guild list` reports.

use std::fs;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pandra_fs::{Clock, NetworkMode};
use pandra_ops::{
    GuildLockRequest, GuildOptions, OperationLimits, PullRequest, guild_list, guild_lock,
};
use pandra_package::Limits;
use pandra_protocol::{
    ApprovalState, ErrorCode, GuildMemberEntry, GuildQuestCheck, GuildQuestEntry, GuildQuestStep,
    IssueCode, MemberOutcome, Rerun,
};
use pandra_state::Store;
use pandra_test_support::{HarnessFixture, Scenario, one_step, write_quest};

use crate::common::guild::{GuildFixture, agent_manifest, member};
use crate::remote::{FixedClock, simple};

use super::{approvals_in, big_members, guild_fixture, outcomes, pull_in, stored_in, teammate};

fn blocker_codes(entry: &GuildMemberEntry) -> Vec<IssueCode> {
    entry.blockers.iter().map(|issue| issue.code).collect()
}

#[tokio::test]
async fn pull_fetches_by_pin_and_reports_every_member() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    // The tag moves after the lock: the pin, not the tag, is what a pull fetches.
    let moved = simple("Moved.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.2.0"), &moved);
    let cx = teammate(&fixture, NetworkMode::Online);

    let first = pull_in(&cx, &[]).await.expect("pulled");
    let second = pull_in(&cx, &[]).await.expect("pulled again");

    assert_eq!(
        outcomes(&first),
        vec![
            ("reviewer", MemberOutcome::Fetched),
            ("docs-writer", MemberOutcome::Fetched),
            ("release-notes", MemberOutcome::Local),
        ]
    );
    for member in &first.members[..2] {
        let summary = member
            .summary
            .as_ref()
            .expect("a fetched member has a summary");
        assert_eq!(
            summary.approval.state,
            ApprovalState::NotApproved,
            "{}",
            member.name
        );
    }
    let reviewer = first.members[0].summary.as_ref().expect("a summary");
    assert_eq!(reviewer.package_digest, fixture.reviewer.digest());
    assert!(!stored_in(&cx, &moved.digest()));
    assert_eq!(
        outcomes(&second),
        vec![
            ("reviewer", MemberOutcome::Present),
            ("docs-writer", MemberOutcome::Present),
            ("release-notes", MemberOutcome::Local),
        ]
    );
    assert!(second.members.iter().all(|member| member.summary.is_none()));
    assert_eq!(approvals_in(&cx), 0);
}

#[tokio::test]
async fn members_share_one_budget() {
    // Members of 130 KiB of data each: one fits the 256 KiB budget, two do not.
    let fixture = guild_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let big = big_members(&fixture, 130 << 10).await;
    let cx = teammate(&fixture, NetworkMode::Online);

    let error = pull_in(&cx, &[])
        .await
        .expect_err("the pull reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.to_error_object().message;
    assert!(message.contains("up to the member big-b"), "{message}");
    // The refused package is charged before it is kept: neither it nor its record is stored.
    assert!(stored_in(&cx, &big[0].digest()));
    assert!(!stored_in(&cx, &big[1].digest()));
    let records = Store::read_only(cx.dirs())
        .reference_records()
        .expect("read the records");
    let identities: Vec<String> = records
        .iter()
        .map(|record| record.identity.to_string())
        .collect();
    assert_eq!(
        identities,
        vec![format!("{}/acme/big-a", fixture.registry.host())]
    );
}

#[tokio::test]
async fn pull_of_an_unknown_name_fetches_nothing() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let requests = fixture.registry.request_count();
    let cx = teammate(&fixture, NetworkMode::Online);

    let error = pull_in(&cx, &["reviewer", "nope"])
        .await
        .expect_err("not a member");

    assert_eq!(error.code(), ErrorCode::MemberNotFound);
    assert_eq!(fixture.registry.request_count(), requests);
    assert!(!stored_in(&cx, &fixture.reviewer.digest()));
}

#[tokio::test]
async fn list_gives_blockers_of_the_guild() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let cx = teammate(&fixture, NetworkMode::Online);

    let before = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");
    pull_in(&cx, &["reviewer"]).await.expect("pulled");
    let pulled = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");
    fixture.write_guild_file(&fixture.members("1.3.0"));
    let stale = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");

    let reviewer = &before.members[0];
    assert_eq!(
        reviewer.agent,
        fixture.reviewer_repository(),
        "its identity"
    );
    assert_eq!(blocker_codes(reviewer), vec![IssueCode::AgentNotFound]);
    assert_eq!(
        reviewer.blockers[0].details,
        Some(serde_json::json!({ "step": "pandra guild pull" }))
    );
    assert_eq!(reviewer.ready, Some(false));
    assert_eq!(
        reviewer.reference,
        Some(format!(
            "{}:1.2.0@{}",
            fixture.reviewer_repository(),
            fixture.reviewer.digest()
        ))
    );
    assert_eq!(
        blocker_codes(&pulled.members[0]).first(),
        Some(&IssueCode::PackageNotApproved)
    );
    for member in &stale.members[..2] {
        assert_eq!(
            blocker_codes(member).first(),
            Some(&IssueCode::LockfileStale),
            "{}",
            member.name
        );
    }
    assert_eq!(
        stale.members[0].reference, None,
        "the edited member has no pin"
    );
    // No harness is installed, which stops the `path` member's run as it stops any other.
    assert_eq!(
        blocker_codes(&stale.members[2]),
        vec![IssueCode::HarnessNotFound]
    );
}

#[tokio::test]
async fn list_fails_on_what_it_cannot_show() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    pull_in(&fixture.context(), &[]).await.expect("pulled");
    let lockfile = fixture.lockfile().expect("the lockfile");
    let docs_digest = lockfile
        .rsplit("digest = \"")
        .next()
        .and_then(|rest| rest.split('"').next())
        .expect("the last digest")
        .to_owned();
    let path = fixture.app().join("pandra-guild.lock");

    // A pin whose commit the store holds as another package.
    fs::write(
        &path,
        lockfile.replace(&docs_digest, &fixture.reviewer.digest().to_string()),
    )
    .expect("write the lockfile");
    let mismatch = guild_list(&fixture.context(), &GuildOptions::default())
        .await
        .expect_err("a mismatch");
    fs::write(&path, "not toml").expect("write the lockfile");
    let broken = guild_list(&fixture.context(), &GuildOptions::default())
        .await
        .expect_err("a broken lockfile");

    assert_eq!(mismatch.code(), ErrorCode::DigestMismatch);
    assert_eq!(broken.code(), ErrorCode::LockfileInvalid);
}

#[tokio::test]
async fn list_of_a_path_member_builds_nothing() {
    let fixture = guild_fixture().await;
    let notes = fixture.app().join("agents/release-notes");
    fs::write(
        notes.join("pandra.toml"),
        format!(
            "{}\n[skills.style]\ngit = \"{}\"\npath = \"docs-writer\"\ntag = \"v0.3.0\"\n",
            agent_manifest("release-notes"),
            fixture.git_url()
        ),
    )
    .expect("pandra.toml");
    fixture.write_guild_file(&format!(
        "{}\n{}",
        member("release-notes", &[("path", "agents/release-notes")]),
        member("gone", &[("path", "agents/gone")])
    ));

    let requests = fixture.servers().git.requests().len();
    let document = guild_list(&fixture.context(), &GuildOptions::default())
        .await
        .expect("listed");

    assert_eq!(
        fixture.servers().git.requests().len(),
        requests,
        "nothing is fetched"
    );
    let notes_entry = &document.members[0];
    assert_eq!(notes_entry.ready, None);
    assert_eq!(notes_entry.package_digest, None);
    assert_eq!(
        blocker_codes(notes_entry),
        vec![IssueCode::LockfileMissing, IssueCode::HarnessNotFound]
    );
    let canonical = fs::canonicalize(&notes).expect("canonical");
    assert_eq!(
        notes_entry.blockers[0].details,
        Some(serde_json::json!({
            "step": "pandra lock",
            "directory": canonical.to_str().expect("UTF-8"),
        }))
    );
    assert_eq!(
        blocker_codes(&document.members[1]),
        vec![IssueCode::ProjectNotFound, IssueCode::HarnessNotFound]
    );
    assert!(!notes.join("pandra.lock").exists());
}

/// A `path` member's harness is the one its run would use, found as `agent list` finds an
/// agent's: none while nothing is installed, the one installed, and none again while several are
/// and nothing selects one, each `null` with the run's own problem as a blocker.
#[tokio::test]
async fn list_names_the_harness_a_path_member_runs_on() {
    let fixture = guild_fixture().await;
    fixture.write_guild_file(&member(
        "release-notes",
        &[("path", "agents/release-notes")],
    ));
    let bin = fixture.root.path().join("bin");
    let listed = async || {
        let mut document = guild_list(&fixture.context(), &GuildOptions::default())
            .await
            .expect("listed");
        let entry = document.members.remove(0);
        let harness_codes: Vec<IssueCode> = blocker_codes(&entry)
            .into_iter()
            .filter(|code| *code != IssueCode::LockfileMissing)
            .collect();
        (entry.harness, harness_codes, entry.blockers)
    };

    let none = listed().await;
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let one = listed().await;
    HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("ok"));
    let several = listed().await;

    assert_eq!((none.0, none.1), (None, vec![IssueCode::HarnessNotFound]));
    assert_eq!((one.0.as_deref(), one.1), (Some("claude-code"), vec![]));
    assert_eq!(
        (several.0, several.1),
        (None, vec![IssueCode::HarnessAmbiguous])
    );
    let ambiguous = several
        .2
        .iter()
        .find(|issue| issue.code == IssueCode::HarnessAmbiguous)
        .expect("the blocker");
    assert_eq!(
        ambiguous.details,
        Some(serde_json::json!({ "candidates": ["claude-code", "codex"] }))
    );
}

/// `guild list --json` lists the quests in the guild file's order, each with its steps and their
/// checks, a command with its script and no member, a check's `needs` as the names written and
/// `[]` without it, `rerun` as written and `changes-requested` without it, and an empty list for a
/// guild without quests.
#[tokio::test]
async fn list_shows_quests() {
    let fixture = guild_fixture().await;
    let change = write_quest(
        &fixture.app(),
        "change",
        "description = \"Make a change\"\n\n[[steps]]\nname = \"implement\"\nmember = \"release-notes\"\nchecks = [{ name = \"code\", member = \"release-notes\" }, { name = \"tests\", run = \"cargo test\\n\" }, { name = \"docs\", member = \"release-notes\", needs = [\"tests\", \"code\"], rerun = \"always\" }]\n\n[[steps]]\nname = \"release-note\"\nmember = \"release-notes\"\n\n[[steps]]\nname = \"pull-request\"\nrun = \"gh pr create --fill\"\n",
    );
    let bare = write_quest(&fixture.app(), "bare", &one_step("only", "release-notes"));
    let quests = format!("{change}\n{bare}");
    let check = |name: &str| GuildQuestCheck {
        name: name.to_owned(),
        member: Some("release-notes".to_owned()),
        run: None,
        needs: Vec::new(),
        rerun: Rerun::ChangesRequested,
    };
    let step = |name: &str, checks| GuildQuestStep {
        name: name.to_owned(),
        member: Some("release-notes".to_owned()),
        run: None,
        checks,
    };
    let tests = GuildQuestCheck {
        name: "tests".to_owned(),
        member: None,
        run: Some("cargo test\n".to_owned()),
        needs: Vec::new(),
        rerun: Rerun::ChangesRequested,
    };
    let docs = GuildQuestCheck {
        needs: vec!["tests".to_owned(), "code".to_owned()],
        rerun: Rerun::Always,
        ..check("docs")
    };
    let pull_request = GuildQuestStep {
        name: "pull-request".to_owned(),
        member: None,
        run: Some("gh pr create --fill".to_owned()),
        checks: Vec::new(),
    };
    let listed = vec![
        GuildQuestEntry {
            name: "change".to_owned(),
            description: Some("Make a change".to_owned()),
            steps: vec![
                step("implement", vec![check("code"), tests, docs]),
                step("release-note", Vec::new()),
                pull_request,
            ],
        },
        GuildQuestEntry {
            name: "bare".to_owned(),
            description: None,
            steps: vec![step("only", Vec::new())],
        },
    ];
    let members = fixture.members("1.2.0");
    let rows = [
        ("with quests", format!("{members}\n{quests}"), listed),
        ("without quests", members.clone(), Vec::new()),
    ];
    for (name, guild, want) in rows {
        fixture.write_guild_file(&guild);
        let document = guild_list(&fixture.context(), &GuildOptions::default())
            .await
            .expect("listed");
        assert_eq!(document.quests, want, "{name}");
    }
}

/// A member whose package the installed reference holds is present, and still gets a pin of the
/// guild's lockfile, so a later pull of another version keeps it for the guild.
#[tokio::test]
async fn guild_pull_pins_present_members() {
    let fixture = GuildFixture::new().await;
    fixture.write_guild_file(&fixture.reviewer_member("1.2.0"));
    guild_lock(
        &teammate(&fixture, NetworkMode::Online),
        GuildLockRequest::Lock,
    )
    .await
    .expect("locked in another store");
    let cx = fixture.context();
    pandra_ops::pull(
        &cx,
        PullRequest {
            reference: format!("{}:1.2.0", fixture.reviewer_repository()),
        },
    )
    .await
    .expect("installed");

    let document = pull_in(&cx, &[]).await.expect("pulled");

    assert_eq!(
        outcomes(&document),
        vec![("reviewer", MemberOutcome::Present)]
    );
    let lockfile = fs::canonicalize(fixture.app())
        .expect("a canonical directory")
        .join("pandra-guild.lock");
    let pins: Vec<_> = Store::read_only(cx.dirs())
        .lockfile_pins()
        .expect("read the pins")
        .remove(&lockfile)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, pin)| pin.digest)
        .collect();
    assert_eq!(pins, vec![fixture.reviewer.digest()]);
}

/// A tag named like a full commit.
const HEX_TAG: &str = "1111111111111111111111111111111111111111";

/// A pull fetches by the lockfile's pins and keeps each pin under the reference the guild file
/// names, which `agent list --all` shows, rather than the digest or commit it fetched by.
#[tokio::test]
async fn a_pull_keeps_each_pin_under_the_declared_reference() {
    // (case, the Git member's ref field, the pins' keys)
    let rows = [
        (
            "a tag",
            Some(("tag", "v0.3.0")),
            ["ref:v0.3.0", "tag:1.2.0"],
        ),
        ("the default branch", None, ["default", "tag:1.2.0"]),
        (
            "a tag whose name reads as a commit",
            Some(("tag", HEX_TAG)),
            [
                "ref:refs/tags/1111111111111111111111111111111111111111",
                "tag:1.2.0",
            ],
        ),
    ];
    for (case, git_ref, expected) in rows {
        let fixture = guild_fixture().await;
        fixture.servers().repo.git(&["tag", HEX_TAG]);
        let mut fields = vec![
            ("git", fixture.git_url()),
            ("path", "docs-writer".to_owned()),
        ];
        fields.extend(git_ref.map(|(field, value)| (field, value.to_owned())));
        let fields: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        fixture.write_guild_file(&format!(
            "{}\n{}",
            fixture.reviewer_member("1.2.0"),
            member("docs-writer", &fields)
        ));
        fixture.lock().await;
        let cx = fixture.context();

        pull_in(&cx, &[]).await.expect("pulled");

        let lockfile = fs::canonicalize(fixture.app())
            .expect("a canonical directory")
            .join("pandra-guild.lock");
        let mut keys: Vec<String> = Store::read_only(cx.dirs())
            .lockfile_pins()
            .expect("read the pins")
            .remove(&lockfile)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, pin)| pin.key)
            .collect();
        keys.sort();
        assert_eq!(keys, expected, "{case}");
    }
}

/// A clock a day after the fixture's.
#[derive(Debug)]
struct DayLater;

impl Clock for DayLater {
    fn now(&self) -> SystemTime {
        FixedClock.now() + Duration::from_hours(24)
    }
}

/// A pull of pins the lockfile already holds, each under the tag the guild file names, writes no
/// reference record, though it fetches by the digest or commit: a day later, every record reads
/// as the first pull left it, its `fetched_at` included.
#[tokio::test]
async fn a_second_pull_writes_no_record() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    pull_in(&fixture.context(), &[]).await.expect("pulled");
    let records = || {
        Store::read_only(fixture.context().dirs())
            .reference_records()
            .expect("read the records")
    };
    let before = records();
    let later = fixture
        .context_builder(&fixture.app(), "home")
        .clock(Arc::new(DayLater))
        .build()
        .expect("a context");

    pull_in(&later, &[]).await.expect("pulled again");

    assert_eq!(records(), before);
}
