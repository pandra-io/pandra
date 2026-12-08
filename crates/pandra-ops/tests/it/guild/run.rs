//! How a member is resolved for a run.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use pandra_config::{Located, Location, MemberProfile};
use pandra_fs::NetworkMode;
use pandra_ops::{
    ContextOptions, GuildOptions, MemberRun, MemberRunRequest, OpError, VmOptions, member_run,
};
use pandra_protocol::testing::run_guild_label;
use pandra_protocol::{Backend, Effort, ErrorCode, HarnessKind, ProfileInUse, RunGuildLabel};
use serde_json::json;

use crate::common::guild::GuildFixture;
use crate::remote::simple;

use super::{approved, guild_fixture, names, stored_in, sync_in, teammate};

/// The fixture's members followed by two profiles, from line 11.
const PROFILES: &str = r#"
[profiles.cross-review.members.release-notes]
harness = "codex"
model = "profile-model"
effort = "high"

[profiles.deep.members.reviewer]
effort = "max"
"#;

/// A request to run the member `name`, with no option of the command line.
pub(super) fn run_of(name: &str) -> MemberRunRequest {
    MemberRunRequest {
        name: name.to_owned(),
        guild: GuildOptions::default(),
        target: None,
        harness: None,
        provider: None,
        backend: None,
        vm: pandra_ops::VmOptions::default(),
        interaction: pandra_protocol::InteractionMode::Headless,
    }
}

/// `member_run` of `request` in the guild's directory with the variables `extra`.
async fn member_with(
    fixture: &GuildFixture,
    extra: &[(&str, &str)],
    request: MemberRunRequest,
) -> Result<MemberRun, OpError> {
    let cx = fixture.context_with(ContextOptions::default(), extra);
    member_run(&cx, &request).await
}

/// A fixture whose guild declares [`PROFILES`].
async fn profiled() -> GuildFixture {
    let fixture = guild_fixture().await;
    fixture.write_guild_file(&format!("{}{PROFILES}", fixture.members("1.2.0")));
    fixture
}

fn guild_file(fixture: &GuildFixture) -> Arc<Path> {
    Arc::from(fixture.app().join("pandra-guild.toml").as_path())
}

fn at<T>(fixture: &GuildFixture, value: T, line: u32) -> Located<T> {
    Located {
        value,
        at: Location {
            file: guild_file(fixture),
            line,
        },
    }
}

/// `cross-review`'s entry for `release-notes`, as the guild file writes it.
fn cross_review(fixture: &GuildFixture) -> MemberProfile {
    MemberProfile {
        name: "cross-review".to_owned(),
        member: "release-notes".to_owned(),
        harness: Some(at(fixture, HarnessKind::Codex, 13)),
        model: Some(at(fixture, "profile-model".to_owned(), 14)),
        effort: Some(at(fixture, Effort::High, 15)),
    }
}

#[tokio::test]
async fn the_flag_chooses_over_the_variable() {
    let fixture = profiled().await;

    let member = member_with(
        &fixture,
        &[("PANDRA_GUILD_PROFILE", "cross-review")],
        MemberRunRequest {
            guild: GuildOptions {
                profile: Some("deep".to_owned()),
            },
            ..run_of("release-notes")
        },
    )
    .await
    .expect("resolved");

    assert_eq!(
        member.label.guild.profile.as_ref().map(ToString::to_string),
        Some("deep".to_owned())
    );
    assert_eq!(member.shown, ProfileInUse::Named("deep".to_owned()));
    assert_eq!(member.profile, None, "deep has no entry for the member");
}

#[tokio::test]
async fn an_empty_variable_chooses_none() {
    let fixture = profiled().await;
    let empty = [("PANDRA_GUILD_PROFILE", "")];

    let with_profiles = member_with(&fixture, &empty, run_of("release-notes"))
        .await
        .expect("resolved");
    fixture.write_guild_file(&fixture.members("1.2.0"));
    let without_profiles = member_with(&fixture, &empty, run_of("release-notes"))
        .await
        .expect("resolved");

    assert_eq!(
        (
            with_profiles.shown,
            with_profiles.label.guild.profile,
            with_profiles.profile
        ),
        (ProfileInUse::NoProfile, None, None)
    );
    assert_eq!(without_profiles.shown, ProfileInUse::Undeclared);
}

/// An unknown name fails before a remote member's pin is fetched, naming where it came from.
#[tokio::test]
async fn an_unknown_profile_names_its_source_and_the_profiles() {
    let fixture = profiled().await;
    fixture.lock().await;
    let requests = fixture.registry.request_count();
    let guild = fixture.app().join("pandra-guild.toml");
    let guild = guild.display();
    let refused = |profile: Option<&str>, variable: &str| {
        let profile = profile.map(str::to_owned);
        let teammate = fixture.context_as(
            "teammate",
            &fixture.app(),
            ContextOptions::default(),
            &[("PANDRA_GUILD_PROFILE", variable)],
        );
        async move {
            member_run(
                &teammate,
                &MemberRunRequest {
                    guild: GuildOptions { profile },
                    ..run_of("reviewer")
                },
            )
            .await
            .expect_err("no such profile")
            .to_error_object()
        }
    };

    for (label, error, message, source) in [
        (
            "a flag near a profile",
            refused(Some("cross-reveiw"), "").await,
            format!(
                "--profile cross-reveiw names no profile of {guild}; its profiles are cross-review, deep; did you mean `cross-review`?"
            ),
            "--profile",
        ),
        (
            "the variable near a profile",
            refused(None, "deeep").await,
            format!(
                "PANDRA_GUILD_PROFILE deeep names no profile of {guild}; its profiles are cross-review, deep; did you mean `deep`?"
            ),
            "PANDRA_GUILD_PROFILE",
        ),
        (
            "a flag far from every profile",
            refused(Some("cdoss"), "deep").await,
            format!(
                "--profile cdoss names no profile of {guild}; its profiles are cross-review, deep"
            ),
            "--profile",
        ),
    ] {
        assert_eq!(
            (error.code, error.message.as_str()),
            (ErrorCode::ProfileNotFound, message.as_str()),
            "{label}"
        );
        assert_eq!(
            error
                .details
                .as_ref()
                .and_then(|details| details.get("source")),
            Some(&json!(source)),
            "{label}"
        );
    }
    assert_eq!(
        fixture.registry.request_count(),
        requests,
        "nothing fetched"
    );
}

#[tokio::test]
async fn member_run_carries_the_member_s_entry() {
    let fixture = profiled().await;
    let cross = |name: &str| MemberRunRequest {
        guild: GuildOptions {
            profile: Some("cross-review".to_owned()),
        },
        ..run_of(name)
    };

    let entry = member_with(&fixture, &[], cross("release-notes"))
        .await
        .expect("resolved");

    assert_eq!(entry.profile, Some(cross_review(&fixture)));
    assert_eq!(entry.shown, ProfileInUse::Named("cross-review".to_owned()));
}

/// `--target`, `--harness`, and `--provider` each choose where the run goes, so only the
/// profile's effort stays.
#[tokio::test]
async fn the_command_line_s_choice_keeps_only_the_effort() {
    let fixture = profiled().await;
    let cross = MemberRunRequest {
        guild: GuildOptions {
            profile: Some("cross-review".to_owned()),
        },
        ..run_of("release-notes")
    };
    let effort_only = MemberProfile {
        harness: None,
        model: None,
        ..cross_review(&fixture)
    };

    for (label, request, expected) in [
        (
            "--target",
            MemberRunRequest {
                target: Some("t".to_owned()),
                ..cross.clone()
            },
            effort_only.clone(),
        ),
        (
            "--harness",
            MemberRunRequest {
                harness: Some(HarnessKind::Pi),
                ..cross.clone()
            },
            effort_only.clone(),
        ),
        (
            "--provider",
            MemberRunRequest {
                provider: Some("openai".to_owned()),
                ..cross.clone()
            },
            effort_only.clone(),
        ),
        ("none of them", cross.clone(), cross_review(&fixture)),
    ] {
        let member = member_with(&fixture, &[], request).await.expect(label);
        assert_eq!(member.profile, Some(expected), "{label}");
        assert_eq!(
            member.label.guild.profile.as_ref().map(ToString::to_string),
            Some("cross-review".to_owned()),
            "{label}"
        );
    }
}

#[tokio::test]
async fn lockfile_stops_remote_members_only() {
    let fixture = guild_fixture().await;
    let notes = fs::canonicalize(fixture.app().join("agents/release-notes")).expect("canonical");
    let notes = notes.to_str().expect("UTF-8");
    // A store without the packages, so a fetch would reach the registry.
    let cx = teammate(&fixture, NetworkMode::Online);
    let lock_path = fixture.app().join("pandra-guild.lock");

    let missing = member_run(&cx, &run_of("reviewer"))
        .await
        .expect_err("no lockfile");
    let local_missing = member_run(&cx, &run_of("release-notes"))
        .await
        .expect("a path member");
    fixture.lock().await;
    let requests = fixture.registry.request_count();
    fixture.write_guild_file(&fixture.members("1.3.0"));
    let stale = member_run(&cx, &run_of("reviewer"))
        .await
        .expect_err("a stale lockfile");
    let local_stale = member_run(&cx, &run_of("release-notes"))
        .await
        .expect("a path member");
    fs::write(&lock_path, "not toml").expect("break the lockfile");
    let broken = member_run(&cx, &run_of("reviewer"))
        .await
        .expect_err("a broken lockfile");
    let local_broken = member_run(&cx, &run_of("release-notes"))
        .await
        .expect("a path member");

    assert_eq!(
        [missing.code(), stale.code(), broken.code()],
        [
            ErrorCode::LockfileMissing,
            ErrorCode::LockfileStale,
            ErrorCode::LockfileInvalid
        ]
    );
    for resolved in [local_missing, local_stale, local_broken] {
        assert_eq!(resolved.reference, notes);
    }
    assert_eq!(fixture.registry.request_count(), requests);
}

#[tokio::test]
async fn member_run_fetches_by_pin() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let moved = simple("Moved.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.2.0"), &moved);
    let cx = teammate(&fixture, NetworkMode::Online);

    let resolved = member_run(&cx, &run_of("reviewer"))
        .await
        .expect("resolved");
    // From below the guild's directory, in the same repository, the guild file has the same path.
    let below = fixture.app().join("docs");
    fs::create_dir(&below).expect("create a directory below the guild's");
    let from_below = member_run(
        &fixture.context_as("teammate", &below, ContextOptions::default(), &[]),
        &run_of("reviewer"),
    )
    .await
    .expect("resolved from below");

    assert_eq!(from_below, resolved);
    assert_eq!(
        resolved.reference,
        format!(
            "{}:1.2.0@{}",
            fixture.reviewer_repository(),
            fixture.reviewer.digest()
        )
    );
    assert_eq!(resolved.label, label_of(&fixture, "reviewer"));
    assert!(stored_in(&cx, &fixture.reviewer.digest()));
    assert!(!stored_in(&cx, &moved.digest()));
}

#[tokio::test]
async fn a_git_pin_of_another_package_is_refused() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;
    let path = fixture.app().join("pandra-guild.lock");
    let lockfile = fs::read_to_string(&path).expect("the lockfile");
    let docs_digest = lockfile
        .rsplit("digest = \"")
        .next()
        .and_then(|rest| rest.split('"').next())
        .expect("the Git member's digest")
        .to_owned();
    // The commit stays, and the digest is another package's.
    fs::write(
        &path,
        lockfile.replace(&docs_digest, &fixture.reviewer.digest().to_string()),
    )
    .expect("write the lockfile");
    let cx = fixture.context();

    let sync = sync_in(&cx, Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("the store holds another package for the commit");
    let reference = member_run(&cx, &run_of("docs-writer"))
        .await
        .expect_err("the store holds another package for the commit");

    assert_eq!(sync.code(), ErrorCode::DigestMismatch);
    assert_eq!(reference.code(), ErrorCode::DigestMismatch);
    let data = cx.dirs().data_dir().to_owned();
    assert_eq!(names(&data.join("environments")), Vec::<String>::new());
}

/// The label a run of `member` records: the guild file's absolute path, also its identity outside
/// a linked worktree, and the member, with no quest.
fn label_of(fixture: &GuildFixture, member: &str) -> RunGuildLabel {
    let file = fixture.app().join("pandra-guild.toml");
    run_guild_label(file.to_str().expect("UTF-8"), member)
}

/// A run of a member whose backend rules it out is refused before the member's package is
/// fetched: the VM backend, and a VM option on the host.
#[tokio::test]
async fn member_run_refuses_its_backend_before_the_fetch() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let plain = teammate(&fixture, NetworkMode::Online);
    let requests = fixture.registry.request_count();
    let host_cpus = |name: &str| MemberRunRequest {
        backend: Some(Backend::Host),
        vm: VmOptions {
            cpus: Some(2),
            memory: None,
            ..VmOptions::default()
        },
        ..run_of(name)
    };
    let mut rows = vec![
        (
            "--cpus on the host",
            &plain,
            host_cpus("reviewer"),
            ErrorCode::UsageError,
        ),
        // The flag decides before the guild is read for the member.
        (
            "--cpus on the host, a missing member",
            &plain,
            host_cpus("nobody"),
            ErrorCode::UsageError,
        ),
    ];
    // Another platform can run a VM.
    if cfg!(target_os = "linux") {
        for name in ["reviewer", "nobody"] {
            rows.push((
                "the vm backend",
                &plain,
                MemberRunRequest {
                    backend: Some(Backend::Vm),
                    ..run_of(name)
                },
                ErrorCode::PreflightFailed,
            ));
        }
    }
    for (name, cx, request, code) in rows {
        let error = member_run(cx, &request)
            .await
            .expect_err("refused")
            .to_error_object();
        assert_eq!(error.code, code, "{name} ({}): {error:?}", request.name);
    }

    assert_eq!(
        fixture.registry.request_count(),
        requests,
        "nothing fetched"
    );
    assert!(!stored_in(&plain, &fixture.reviewer.digest()));
}

/// A guild member's run runs the guild's pin and leaves the installed reference as it is.
#[tokio::test]
async fn a_guild_run_of_a_pinned_member_installs_nothing() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let newer = simple("Newer.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.3.0"), &newer);
    let cx = fixture.context();
    let repository = fixture.reviewer_repository();
    pandra_ops::pull(
        &cx,
        pandra_ops::PullRequest {
            reference: format!("{repository}:1.3.0"),
        },
    )
    .await
    .expect("pulled 1.3.0");
    let member = member_run(&cx, &run_of("reviewer"))
        .await
        .expect("the member");

    pandra_ops::run_in(
        &cx,
        pandra_ops::RunRequest {
            reference: member.reference.clone(),
            prompt: pandra_ops::PromptChoice::Text("hi".to_owned()),
            options: pandra_ops::RunOptions {
                guild: Some(member.label.clone()),
                ..pandra_ops::RunOptions::default()
            },
            ..crate::common::runs::request()
        },
        fixture.root.path(),
    )
    .await;

    let installed = pandra_state::Store::read_only(cx.dirs())
        .reference_record(&pandra_protocol::Identity::Oci(repository))
        .expect("read the record")
        .and_then(|record| record.installed)
        .map(|held| held.key);
    assert_eq!(installed.as_deref(), Some("tag:1.3.0"));
}

/// The installed key of the fixture's `reviewer` in the store of `cx`.
fn installed_key(cx: &pandra_ops::Context, repository: &str) -> Option<String> {
    pandra_state::Store::read_only(cx.dirs())
        .reference_record(&pandra_protocol::Identity::Oci(repository.to_owned()))
        .expect("read the record")
        .and_then(|record| record.installed)
        .map(|held| held.key)
}

/// A member whose pinned package only a session holds, while another version is installed, is
/// pinned from the store without a request and runs, and the installed reference stays.
#[tokio::test]
async fn a_member_only_a_session_holds_is_pinned_and_runs() {
    let fixture = GuildFixture::new()
        .await
        .with_harness(&pandra_test_support::Scenario::answer("Done."));
    let repository = fixture.reviewer_repository();
    let cx = fixture.yes();
    let run = |reference: String, guild: Option<RunGuildLabel>| {
        pandra_ops::run_in(
            &cx,
            pandra_ops::RunRequest {
                reference,
                prompt: pandra_ops::PromptChoice::Text("hi".to_owned()),
                options: pandra_ops::RunOptions {
                    guild,
                    ..pandra_ops::RunOptions::default()
                },
                ..crate::common::runs::request()
            },
            fixture.root.path(),
        )
    };
    let first = run(format!("{repository}:1.2.0"), None).await;
    assert_eq!(first.exit_code(), 0, "{:?}", first.result);
    let newer = simple("Newer.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.3.0"), &newer);
    pandra_ops::pull(
        &cx,
        pandra_ops::PullRequest {
            reference: format!("{repository}:1.3.0"),
        },
    )
    .await
    .expect("pulled 1.3.0");
    fixture.write_guild_file(&fixture.reviewer_member("1.2.0"));
    fs::write(
        fixture.app().join("pandra-guild.lock"),
        format!(
            "version = 1\n\n[[member]]\nname = \"reviewer\"\noci = \"{repository}:1.2.0\"\ndigest = \"{}\"\n",
            fixture.reviewer.digest()
        ),
    )
    .expect("write the lockfile");
    let requests = fixture.registry.request_count();

    let member = member_run(&cx, &run_of("reviewer"))
        .await
        .expect("the member");
    let outcome = run(member.reference.clone(), Some(member.label.clone())).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    assert_eq!(fixture.registry.request_count(), requests, "no request");
    let lockfile = fs::canonicalize(fixture.app())
        .expect("a canonical directory")
        .join("pandra-guild.lock");
    let pins = pandra_state::Store::read_only(cx.dirs())
        .lockfile_pins()
        .expect("read the pins")
        .remove(&lockfile)
        .unwrap_or_default();
    assert_eq!(
        pins.iter().map(|(_, pin)| pin.digest).collect::<Vec<_>>(),
        vec![fixture.reviewer.digest()]
    );
    assert_eq!(
        installed_key(&cx, &repository).as_deref(),
        Some("tag:1.3.0")
    );
}
