//! What `guild lock` pins, keeps, and removes, under one budget, and what it refuses.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::NetworkMode;
use pandra_ops::{
    Context, ContextOptions, GuildAddRequest, GuildLockRequest, OperationLimits, guild_add,
    guild_lock, member_run, resolve_agent,
};
use pandra_package::{Digest, Limits};
use pandra_protocol::{ApprovalState, ErrorCode, MemberOutcome};
use pandra_state::Store;
use pandra_test_support::{GitFixture, HttpResponse, TempDir};
use serde_json::json;

use crate::common::guild::{GuildFixture, member, network};
use crate::remote::simple;

use super::run::run_of;
use super::{approvals_in, big_package, guild_fixture, outcomes, stored_in};

#[tokio::test]
async fn lock_pins_oci_and_git_members() {
    let fixture = guild_fixture().await;

    let document = fixture.lock().await;

    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::Pinned),
            ("docs-writer", MemberOutcome::Pinned),
            ("release-notes", MemberOutcome::Local),
        ]
    );
    let lockfile = fixture.lockfile().expect("the lockfile is written");
    let docs_digest = document.members[1].package_digest.expect("a digest");
    assert_eq!(
        lockfile,
        format!(
            "version = 1\n\n[[member]]\nname = \"reviewer\"\noci = \"{}:1.2.0\"\ndigest = \"{}\"\n\n[[member]]\nname = \"docs-writer\"\ngit = \"{}\"\npath = \"docs-writer\"\ntag = \"v0.3.0\"\nrevision = \"{}\"\ndigest = \"{docs_digest}\"\n",
            fixture.reviewer_repository(),
            fixture.reviewer.digest(),
            fixture.git_url(),
            fixture.head(),
        )
    );
    for member in &document.members[..2] {
        let summary = member
            .summary
            .as_ref()
            .expect("a pinned member has a summary");
        assert_eq!(
            summary.approval.state,
            ApprovalState::NotApproved,
            "{}",
            member.name
        );
        assert!(
            stored_in(&fixture.context(), &summary.package_digest),
            "{}",
            member.name
        );
    }
    assert!(document.members[2].summary.is_none());
    assert_eq!(approvals_in(&fixture.context()), 0);
}

#[tokio::test]
async fn lock_keeps_pins_and_removes_entries() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let moved = simple("Moved.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.2.0"), &moved);
    let requests = fixture.registry.request_count();
    fixture.write_guild_file(&fixture.reviewer_member("1.2.0"));

    let document = fixture.lock().await;

    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::Unchanged),
            ("docs-writer", MemberOutcome::Removed),
        ]
    );
    assert_eq!(fixture.registry.request_count(), requests);
    assert_eq!(
        fixture.lockfile().expect("the lockfile"),
        format!(
            "version = 1\n\n[[member]]\nname = \"reviewer\"\noci = \"{}:1.2.0\"\ndigest = \"{}\"\n",
            fixture.reviewer_repository(),
            fixture.reviewer.digest(),
        )
    );
}

#[tokio::test]
async fn upgrade_moves_only_the_named_pin() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let moved = simple("Moved.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.2.0"), &moved);
    fixture
        .servers()
        .repo
        .write("docs-writer/instructions.md", b"Write better docs.\n");
    fixture.servers().repo.commit_all("v0.3.0, again");
    fixture.servers().repo.git(&["tag", "-f", "v0.3.0"]);

    let document = guild_lock(
        &fixture.context(),
        GuildLockRequest::Upgrade(Some("reviewer".to_owned())),
    )
    .await
    .expect("upgraded");
    let all = guild_lock(&fixture.context(), GuildLockRequest::Upgrade(None))
        .await
        .expect("upgraded");

    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::Pinned),
            ("docs-writer", MemberOutcome::Unchanged),
            ("release-notes", MemberOutcome::Local),
        ]
    );
    assert_eq!(document.members[0].package_digest, Some(moved.digest()));
    assert!(document.members[0].summary.is_some());
    assert!(document.members[1].summary.is_none());
    assert_eq!(
        outcomes(&all),
        vec![
            ("reviewer", MemberOutcome::Unchanged),
            ("docs-writer", MemberOutcome::Pinned),
            ("release-notes", MemberOutcome::Local),
        ]
    );
}

#[tokio::test]
async fn lock_charges_one_budget() {
    // Members of 130 KiB of data each: one fits the 256 KiB budget, two do not.
    let fixture = guild_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let big = big_package("Big.\n", 130 << 10).await;
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.publish("big-a", &big),
        fixture.publish("big-b", &big)
    ));

    let error = guild_lock(&fixture.context(), GuildLockRequest::Lock)
        .await
        .expect_err("the lock reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.to_error_object().message;
    assert!(message.contains("up to the member big-b"), "{message}");
    assert_eq!(fixture.lockfile(), None);
}

#[tokio::test]
async fn a_path_member_out_of_the_guild_refuses_before_fetching() {
    let fixture = guild_fixture().await;
    let outside = TempDir::new();
    std::os::unix::fs::symlink(outside.path(), fixture.app().join("out")).expect("a link");
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.members("1.2.0"),
        member("escape", &[("path", "out")])
    ));

    let error = guild_lock(&fixture.context(), GuildLockRequest::Lock)
        .await
        .expect_err("the member leads out");

    assert_eq!(error.code(), ErrorCode::GuildInvalid);
    assert_eq!(fixture.registry.request_count(), 0);
    assert!(!stored_in(&fixture.context(), &fixture.reviewer.digest()));
}

#[tokio::test]
async fn check_reports_without_writing() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let before = fixture.lockfile();
    fixture.write_guild_file(&fixture.members("1.3.0"));
    let requests = fixture.registry.request_count();

    let error = guild_lock(&fixture.context(), GuildLockRequest::Check)
        .await
        .expect_err("the lockfile is stale");

    assert_eq!(error.code(), ErrorCode::LockfileStale);
    assert_eq!(error.exit_code(), 1);
    assert_eq!(fixture.lockfile(), before);
    assert_eq!(fixture.registry.request_count(), requests);
}

#[tokio::test]
async fn check_of_a_fresh_lockfile_in_another_order_writes_nothing() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let lockfile = fixture.app().join("pandra-guild.lock");
    let before = fs::read_to_string(&lockfile).expect("the lockfile");
    let inode = fs::metadata(&lockfile)
        .expect("the lockfile's metadata")
        .ino();
    // The entries are matched by name, so the lockfile stays fresh, but a new one would list
    // `docs-writer` first.
    let docs_writer = member(
        "docs-writer",
        &[
            ("git", &fixture.git_url()),
            ("path", "docs-writer"),
            ("tag", "v0.3.0"),
        ],
    );
    fixture.write_guild_file(&format!(
        "{docs_writer}\n{}\n{}",
        fixture.reviewer_member("1.2.0"),
        member("release-notes", &[("path", "agents/release-notes")])
    ));

    guild_lock(&fixture.context(), GuildLockRequest::Check)
        .await
        .expect("the lockfile is fresh");

    assert_eq!(fs::read_to_string(&lockfile).expect("the lockfile"), before);
    assert_eq!(
        fs::metadata(&lockfile)
            .expect("the lockfile's metadata")
            .ino(),
        inode
    );
}

#[tokio::test]
async fn offline_fails_only_for_members_to_resolve() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let before = fixture.lockfile();
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);

    guild_lock(&offline, GuildLockRequest::Lock)
        .await
        .expect("every pin is kept offline");
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.members("1.2.0"),
        member(
            "linter",
            &[(
                "oci",
                &format!("{}/acme/linter:1.0.0", fixture.registry.host())
            )]
        )
    ));
    let error = guild_lock(&offline, GuildLockRequest::Lock)
        .await
        .expect_err("a new member needs the network");

    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(fixture.lockfile(), before);
}

#[tokio::test]
async fn unknown_upgrade_name_is_member_not_found() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let before = fixture.lockfile();
    let requests = fixture.registry.request_count();

    let error = guild_lock(
        &fixture.context(),
        GuildLockRequest::Upgrade(Some("Reviewer".to_owned())),
    )
    .await
    .expect_err("not a member");

    assert_eq!(error.code(), ErrorCode::MemberNotFound);
    assert_eq!(
        error.to_error_object().details,
        Some(serde_json::json!({
            "name": "Reviewer",
            "members": ["reviewer", "docs-writer", "release-notes"],
        }))
    );
    assert_eq!(fixture.registry.request_count(), requests);
    assert_eq!(fixture.lockfile(), before);
}

/// The lockfile of the guild in `dir`, as a pin records it.
fn lockfile_of(dir: &Path) -> PathBuf {
    fs::canonicalize(dir)
        .expect("a canonical directory")
        .join("pandra-guild.lock")
}

/// The digests the store's pins of `lockfile` hold, sorted.
fn pinned_by(cx: &Context, lockfile: &Path) -> Vec<Digest> {
    let mut digests: Vec<Digest> = Store::read_only(cx.dirs())
        .lockfile_pins()
        .expect("read the pins")
        .remove(lockfile)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, pin)| pin.digest)
        .collect();
    digests.sort();
    digests
}

fn sorted<const N: usize>(mut digests: [Digest; N]) -> Vec<Digest> {
    digests.sort();
    digests.to_vec()
}

#[tokio::test]
async fn a_guild_pin_installs_nothing() {
    let fixture = GuildFixture::new().await;
    let cx = fixture.context();
    guild_add(
        &cx,
        GuildAddRequest {
            name: "reviewer".to_owned(),
            source: format!("{}:1.2.0", fixture.reviewer_repository()),
        },
    )
    .await
    .expect("added");

    let error = resolve_agent(&cx, "reviewer")
        .await
        .expect_err("a pin installs nothing");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::AgentNotFound);
    let lockfile = lockfile_of(&fixture.app());
    assert_eq!(
        object.details.expect("details")["pins"][0]["lockfile"],
        json!(lockfile.to_str().expect("UTF-8"))
    );
}

#[tokio::test]
async fn two_worktrees_keep_their_own_pins() {
    let fixture = GuildFixture::new().await;
    let [one, two, three] = [
        simple("One.\n").await,
        simple("Two.\n").await,
        simple("Three.\n").await,
    ];
    let registry = &fixture.registry.registry;
    registry.put_package("acme/reviewer", Some("stable"), &one);
    registry.put_package("acme/reviewer", Some("2.0.0"), &two);
    fixture.write_guild_file(&fixture.reviewer_member("stable"));
    // A linked worktree of the guild's repository, whose guild shares the repository.
    let app = GitFixture::open(&fixture.app());
    app.commit_all("the guild");
    let other = fixture.root.path().join("other");
    app.git(&[
        "worktree",
        "add",
        "--quiet",
        other.to_str().expect("UTF-8"),
        "-b",
        "other",
    ]);
    fs::write(
        other.join("pandra-guild.toml"),
        fixture.reviewer_member("2.0.0"),
    )
    .expect("write the other guild file");
    fixture.lock().await;
    let in_other = fixture.context_in(&other, ContextOptions::default(), &[]);
    guild_lock(&in_other, GuildLockRequest::Lock)
        .await
        .expect("the other guild locked");
    registry.put_package("acme/reviewer", Some("stable"), &three);

    guild_lock(&fixture.context(), GuildLockRequest::Upgrade(None))
        .await
        .expect("upgraded");

    let cx = fixture.context();
    assert_eq!(
        pinned_by(&cx, &lockfile_of(&fixture.app())),
        vec![three.digest()]
    );
    assert_eq!(pinned_by(&cx, &lockfile_of(&other)), vec![two.digest()]);
    assert_eq!(
        [one, two, three].map(|package| stored_in(&cx, &package.digest())),
        [false, true, true]
    );
}

#[tokio::test]
async fn two_members_of_one_source_keep_both_versions() {
    let fixture = GuildFixture::new().await;
    let newer = simple("Newer.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("2.0.0"), &newer);
    let repository = fixture.reviewer_repository();
    fixture.write_guild_file(&format!(
        "{}\n{}",
        member("old", &[("oci", &format!("{repository}:1.2.0"))]),
        member("new", &[("oci", &format!("{repository}:2.0.0"))]),
    ));

    fixture.lock().await;

    let cx = fixture.context();
    assert_eq!(
        pinned_by(&cx, &lockfile_of(&fixture.app())),
        sorted([fixture.reviewer.digest(), newer.digest()])
    );
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);
    let old = member_run(&offline, &run_of("old"))
        .await
        .expect("the old version resolves offline");
    assert_eq!(
        old.reference,
        format!("{repository}:1.2.0@{}", fixture.reviewer.digest())
    );
}

#[tokio::test]
async fn a_failed_update_keeps_the_old_pins() {
    let fixture = GuildFixture::new().await;
    let [a, newer_a, b] = [
        simple("A.\n").await,
        simple("Newer A.\n").await,
        simple("B.\n").await,
    ];
    let registry = &fixture.registry.registry;
    registry.put_package("acme/a", Some("stable"), &a);
    registry.put_package("acme/b", Some("stable"), &b);
    let host = fixture.registry.host();
    fixture.write_guild_file(&format!(
        "{}\n{}",
        member("a", &[("oci", &format!("{host}/acme/a:stable"))]),
        member("b", &[("oci", &format!("{host}/acme/b:stable"))]),
    ));
    fixture.lock().await;
    registry.put_package("acme/a", Some("stable"), &newer_a);
    registry.set_override("/acme/b/manifests/stable", HttpResponse::new(404));

    guild_lock(&fixture.context(), GuildLockRequest::Upgrade(None))
        .await
        .expect_err("b is no longer served");

    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);
    let run = member_run(&offline, &run_of("a"))
        .await
        .expect("a still runs its old package");
    assert_eq!(
        run.reference,
        format!("{host}/acme/a:stable@{}", a.digest())
    );
    assert!(stored_in(&offline, &a.digest()));
}
