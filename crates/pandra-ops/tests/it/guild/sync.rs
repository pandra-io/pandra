//! `guild sync` checks every member first, then prepares each, under one budget.

mod builds;

use std::fs;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::testing::test_guest;
use pandra_ops::{
    ContextOptions, GuildOptions, GuildSyncRequest, LockfileMode, OperationLimits, PromptChoice,
    RunRequest, guild_sync, member_run, run_in,
};
use pandra_package::{Digest, Limits, OciArtifact};
use pandra_protocol::{Backend, ErrorCode, Event, HarnessKind, IssueCode, MemberOutcome};
use pandra_state::VmStore;
use pandra_test_support::{LayerEntry, TempDir, tar_layer};
use serde_json::json;

use crate::common::Recorder;
use crate::common::guild::{GuildFixture, STABLE, agent_manifest, member, network, profile};
use crate::common::runs;
use crate::remote::project;

use super::run::run_of;
use super::{
    approved, big_members, guild_fixture, names, outcomes, pull_in, sync_in, teammate, trust_in,
};

/// The two big members, each with a data file of `large` bytes, pulled and approved one at a
/// time in the fixture's own store.
async fn big_members_approved(fixture: &GuildFixture, large: usize) -> [OciArtifact; 2] {
    let big = big_members(fixture, large).await;
    let yes = fixture.yes();
    for name in ["big-a", "big-b"] {
        pull_in(&yes, &[name]).await.expect("pulled");
        trust_in(&yes, &[name]).await.expect("approved");
    }
    big
}

#[tokio::test]
async fn sync_checks_every_member_first() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let cx = teammate(&fixture, NetworkMode::Online);
    pull_in(&cx, &["docs-writer"]).await.expect("pulled");

    let error = sync_in(&cx, Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("two members are not ready");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::PreflightFailed);
    assert_eq!(
        object
            .issues
            .iter()
            .map(|issue| (
                issue.code,
                issue.details.as_ref().map(|d| d["member"].clone())
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                IssueCode::AgentNotFound,
                Some(serde_json::json!("reviewer"))
            ),
            (
                IssueCode::PackageNotApproved,
                Some(serde_json::json!("docs-writer"))
            ),
        ]
    );
    assert_eq!(
        object
            .remediation
            .iter()
            .map(|step| step.command.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["pandra guild pull", "pandra guild trust"],
        "no step repeats the sync"
    );
    let data = cx.dirs().data_dir().to_owned();
    assert_eq!(names(&data.join("harnesses")), Vec::<String>::new());
    assert_eq!(names(&data.join("environments")), Vec::<String>::new());
    assert_eq!(fixture.servers().releases.requests(), Vec::<String>::new());
}

/// A pinned member whose identity's record cannot be used fails the sync with the record's own
/// error and the step that removes it, which a person reads, rather than as a member not ready.
#[tokio::test]
async fn a_member_s_record_that_cannot_be_used_fails_the_sync_with_its_step() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let cx = teammate(&fixture, NetworkMode::Online);
    pull_in(&cx, &["reviewer"]).await.expect("pulled");
    let references = cx.dirs().data_dir().join("store/references");
    let [record]: [std::path::PathBuf; 1] = fs::read_dir(&references)
        .expect("the records")
        .map(|entry| entry.expect("an entry").path())
        .collect::<Vec<_>>()
        .try_into()
        .expect("one record");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&record).expect("read")).expect("JSON");
    value["pins"] = json!("x");
    fs::write(&record, serde_json::to_vec(&value).expect("JSON")).expect("write");

    let error = sync_in(&cx, Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("the record cannot be used");

    let object = error.to_error_object();
    let steps: Vec<&str> = object
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        (
            object.code,
            object.details.map(|details| details["record"].clone()),
            steps
        ),
        (
            ErrorCode::RecordInvalid,
            Some(json!(record.to_str().expect("UTF-8"))),
            vec![
                format!(
                    "pandra agent remove --force {}",
                    fixture.reviewer_repository()
                )
                .as_str()
            ]
        )
    );
}

#[tokio::test]
async fn sync_prepares_every_member() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;

    let document = sync_in(&fixture.context(), Some(HarnessKind::ClaudeCode))
        .await
        .expect("prepared");

    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::Prepared),
            ("docs-writer", MemberOutcome::Prepared),
            ("release-notes", MemberOutcome::Prepared),
        ]
    );
    let data = fixture.context().dirs().data_dir().to_owned();
    let environments = names(&data.join("environments/agents"));
    assert_eq!(environments.len(), 3, "{environments:?}");

    // A later offline run of each member, with no --harness, finds its environment and
    // downloads nothing.
    let requests = fixture.servers().releases.requests().len();
    let harness = fixture.answer_from_managed(STABLE);
    let events = Arc::new(Recorder::default());
    let offline = fixture
        .context_with(network(NetworkMode::Offline), &[])
        .with_events(Arc::<Recorder>::clone(&events));
    for member in &document.members {
        let reference = member.reference.clone().expect("a reference");
        let outcome = run_in(&offline, run_request(&reference), fixture.root.path()).await;
        assert_eq!(
            outcome.exit_code(),
            0,
            "{}: {:?}; events: {:?}",
            member.name,
            outcome.result,
            events.events()
        );
    }
    assert_eq!(harness.invocations().len(), 3);
    assert_eq!(names(&data.join("environments/agents")), environments);
    assert_eq!(
        fixture.servers().releases.requests().len(),
        requests,
        "no download"
    );
}

#[tokio::test]
async fn incomplete_lists_items_per_member() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);

    let error = sync_in(&offline, Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("the harness cannot be installed offline");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::SyncIncomplete);
    let members: Vec<_> = object
        .issues
        .iter()
        .map(|issue| issue.details.as_ref().map(|d| d["member"].clone()))
        .collect();
    assert_eq!(
        members,
        vec![
            Some(serde_json::json!("reviewer")),
            Some(serde_json::json!("docs-writer")),
            Some(serde_json::json!("release-notes")),
        ]
    );
    let details = object.details.expect("details");
    let outcomes: Vec<_> = details["members"]
        .as_array()
        .expect("members")
        .iter()
        .map(|member| (member["name"].clone(), member["outcome"].clone()))
        .collect();
    assert_eq!(
        outcomes,
        vec![
            (
                serde_json::json!("reviewer"),
                serde_json::json!("incomplete")
            ),
            (
                serde_json::json!("docs-writer"),
                serde_json::json!("incomplete")
            ),
            (
                serde_json::json!("release-notes"),
                serde_json::json!("incomplete")
            ),
        ]
    );
    assert_eq!(
        object
            .remediation
            .last()
            .map(|step| step.command.as_deref().unwrap_or_default()),
        Some("pandra harness install claude-code")
    );
}

#[tokio::test]
async fn sync_charges_stored_packages_to_one_budget() {
    // Members of 130 KiB of data each: one fits the 256 KiB budget, two do not.
    let fixture = guild_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    big_members_approved(&fixture, 130 << 10).await;

    let error = sync_in(&fixture.context(), Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("sync reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.to_error_object().message;
    assert!(message.contains("up to the member big-b"), "{message}");
    // Refused while the members are checked: nothing is installed or prepared.
    let data = fixture.context().dirs().data_dir().to_owned();
    assert_eq!(names(&data.join("harnesses")), Vec::<String>::new());
    assert_eq!(names(&data.join("environments")), Vec::<String>::new());
    assert_eq!(fixture.servers().releases.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn sync_charges_a_projects_files_to_the_same_budget() {
    let fixture = guild_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    big_members_approved(&fixture, 130 << 10).await;
    // `big-a`'s 130 KiB and a `path` member's 130 KiB of its own exceed the 256 KiB budget.
    let project = project(
        &fixture.app().join("agents"),
        None,
        "Bash(ls)",
        "Big.\n",
        "",
    );
    let data = project.join("skills/review/data");
    fs::create_dir_all(&data).expect("a directory");
    fs::write(data.join("large.txt"), vec![b'x'; 130 << 10]).expect("a file");
    fixture.write_guild_file(&format!(
        "{}\n{}",
        member(
            "big-a",
            &[(
                "oci",
                &format!("{}/acme/big-a:1.0.0", fixture.registry.host())
            )]
        ),
        member("local", &[("path", "agents/reviewer")])
    ));
    fixture.lock().await;

    let error = sync_in(&fixture.context(), Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("sync reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.to_error_object().message;
    let canonical = fs::canonicalize(&project).expect("canonical");
    assert!(
        message.contains(&format!("up to the project at {}", canonical.display())),
        "{message}"
    );
}

#[tokio::test]
async fn a_stale_path_member_stops_the_sync_first() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;
    // A Git skill the project's pandra.lock does not have.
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
    let git = fixture.servers().git.requests().len();

    let error = sync_in(&fixture.context(), Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("the path member's lockfile is missing");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::PreflightFailed, "{object:?}");
    let canonical = fs::canonicalize(&notes).expect("canonical");
    assert_eq!(
        object
            .issues
            .iter()
            .map(|issue| (issue.code, issue.details.clone()))
            .collect::<Vec<_>>(),
        vec![(
            IssueCode::LockfileMissing,
            Some(serde_json::json!({
                "step": "pandra lock",
                "directory": canonical.to_str().expect("UTF-8"),
                "member": "release-notes",
            }))
        )]
    );
    assert_eq!(
        object
            .remediation
            .iter()
            .map(|step| (
                step.command.as_deref().unwrap_or_default(),
                step.description.clone()
            ))
            .collect::<Vec<_>>(),
        vec![(
            "pandra lock",
            format!(
                "update the pandra.lock of release-notes, run in {}",
                canonical.display()
            )
        )],
        "the member's own lock step, in its directory, and no repeat of the sync"
    );
    // Nothing is prepared for the members before it.
    let data = fixture.context().dirs().data_dir().to_owned();
    assert_eq!(names(&data.join("harnesses")), Vec::<String>::new());
    assert_eq!(names(&data.join("environments")), Vec::<String>::new());
    assert_eq!(fixture.servers().releases.requests(), Vec::<String>::new());
    assert_eq!(fixture.servers().git.requests().len(), git);
}

#[tokio::test]
async fn incomplete_keeps_the_members_warnings() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;
    let notes = fixture.app().join("agents/release-notes");
    fs::write(
        notes.join("pandra.toml"),
        format!(
            "{}\n[env.API_TOKEN]\nrequired = true\n",
            agent_manifest("release-notes")
        ),
    )
    .expect("pandra.toml");
    let events = Arc::new(Recorder::default());
    let offline = fixture
        .context_with(network(NetworkMode::Offline), &[])
        .with_events(Arc::<Recorder>::clone(&events));

    let error = sync_in(&offline, Some(HarnessKind::ClaudeCode))
        .await
        .expect_err("the harness cannot be installed offline");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::SyncIncomplete);
    let details = object.details.expect("details");
    let warnings: Vec<_> = details["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .map(|issue| (issue["code"].clone(), issue["details"]["member"].clone()))
        .collect();
    let gap = (
        serde_json::json!("env_missing"),
        serde_json::json!("release-notes"),
    );
    assert!(warnings.contains(&gap), "{warnings:?}");
    let shown: Vec<IssueCode> = events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some(issue.code),
            _ => None,
        })
        .collect();
    assert_eq!(shown.len(), warnings.len(), "{shown:?}");
    assert!(shown.contains(&IssueCode::EnvMissing), "{shown:?}");
}

/// A headless run of `reference` with a prompt.
fn run_request(reference: &str) -> RunRequest {
    RunRequest {
        reference: reference.to_owned(),
        prompt: PromptChoice::Text("hi".to_owned()),
        ..runs::request()
    }
}

/// `guild sync` prepares a member for its profile's harness, and `--harness` wins over it.
#[tokio::test]
async fn guild_sync_prepares_the_profile_s_harness() {
    let fixture = guild_fixture().await;
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.members("1.2.0"),
        profile("cross-review", "release-notes", &[("harness", "codex")])
    ));
    approved(&fixture).await;
    // Offline, so the install each sync would need is the step it names.
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);
    let sync = async |harness| {
        Box::pin(guild_sync(
            &offline,
            GuildSyncRequest {
                names: vec!["release-notes".to_owned()],
                harness,
                lockfile: LockfileMode::Frozen,
                no_install_project: false,
                guild: GuildOptions {
                    profile: Some("cross-review".to_owned()),
                },
                backend: None,
            },
        ))
        .await
        .expect_err("no harness can be installed offline")
        .to_error_object()
    };

    let profiled = sync(None).await;
    let flagged = sync(Some(HarnessKind::ClaudeCode)).await;

    let install = |error: &pandra_protocol::ErrorObject| {
        error
            .remediation
            .last()
            .and_then(|step| step.command.clone())
    };
    assert_eq!(profiled.code, ErrorCode::SyncIncomplete);
    assert_eq!(
        install(&profiled).as_deref(),
        Some("pandra harness install codex")
    );
    assert_eq!(
        install(&flagged).as_deref(),
        Some("pandra harness install claude-code")
    );
}

/// `guild sync` prepares a member with its `preload-skills`, which are part of the environment's
/// identity, so a later offline run of the member, as `guild run` starts it, launches from the
/// environment the sync prepared.
#[tokio::test]
async fn guild_sync_prepares_the_members_preloads() {
    let fixture = guild_fixture().await;
    let project = fixture.app().join("agents/release-notes");
    fs::write(
        project.join("pandra.toml"),
        format!(
            "{}\n[skills.review]\npath = \"skills/review\"\n",
            agent_manifest("release-notes")
        ),
    )
    .expect("pandra.toml");
    fs::create_dir_all(project.join("skills/review")).expect("the skill");
    fs::write(
        project.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: d\n---\nReview.\n",
    )
    .expect("SKILL.md");
    fixture.write_guild_file(&format!(
        "{}preload-skills = [\"review\"]\n",
        fixture.members("1.2.0")
    ));
    approved(&fixture).await;
    let names_only = |names: &[&str]| GuildSyncRequest {
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        harness: Some(HarnessKind::ClaudeCode),
        lockfile: LockfileMode::Frozen,
        no_install_project: false,
        guild: GuildOptions::default(),
        backend: None,
    };
    Box::pin(guild_sync(
        &fixture.context(),
        names_only(&["release-notes"]),
    ))
    .await
    .expect("prepared");
    let data = fixture.context().dirs().data_dir().to_owned();
    let environments = names(&data.join("environments/agents"));
    assert_eq!(environments.len(), 1, "{environments:?}");

    let _harness = fixture.answer_from_managed(STABLE);
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);
    let member = member_run(&offline, &run_of("release-notes"))
        .await
        .expect("resolved");
    let mut request = run_request(&member.reference);
    request.options.member_preload = member.preload;
    let outcome = run_in(&offline, request, fixture.root.path()).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    assert_eq!(names(&data.join("environments/agents")), environments);
}

/// `guild sync --backend vm` prepares the VM's parts for every member: the image, the guest's RAM
/// disk, and the harness's Linux build.
#[tokio::test]
async fn a_guild_sync_prepares_its_members_for_the_vm() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;
    let root = fixture.root.path();
    let layer = tar_layer(&[LayerEntry::file("etc/os-release", b"ID=debian\n")]);
    fixture.registry.registry.put_image(
        "acme/dev",
        "1",
        &[layer],
        json!({"config": {"Labels": {"io.pandra.vm-base": "1"}}}),
    );
    fs::write(root.join("kernel"), b"a kernel").expect("write the kernel");
    fs::write(root.join("guest"), b"a guest").expect("write the guest");
    let config = root.join("vm-config.toml");
    fs::write(
        &config,
        format!(
            "[vm]\nimage = \"{}/acme/dev:1\"\nkernel = \"{}\"\nguest = \"{}\"\n",
            fixture.registry.host(),
            root.join("kernel").display(),
            root.join("guest").display()
        ),
    )
    .expect("write the configuration");
    let guest = TempDir::new();
    let cx = fixture.context_with(
        ContextOptions {
            config_file: Some(config),
            test_guest: Some(test_guest(guest.path())),
            ..ContextOptions::default()
        },
        &[],
    );

    let document = Box::pin(guild_sync(
        &cx,
        GuildSyncRequest {
            names: Vec::new(),
            harness: Some(HarnessKind::ClaudeCode),
            lockfile: LockfileMode::Frozen,
            no_install_project: false,
            guild: GuildOptions::default(),
            backend: Some(Backend::Vm),
        },
    ))
    .await
    .expect("prepared");

    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::Prepared),
            ("docs-writer", MemberOutcome::Prepared),
            ("release-notes", MemberOutcome::Prepared),
        ]
    );
    let data = cx.dirs().data_dir().to_owned();
    assert_eq!(
        names(&data.join("harnesses/claude-code")),
        [STABLE.to_owned(), format!("{STABLE}-linux-arm64")]
    );
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    assert!(
        store
            .initrd(&Digest::sha256(b"pandra-local-guest:a guest"))
            .expect("the lookup")
            .is_some(),
        "the RAM disk is written"
    );
    let image = format!("{}/acme/dev:1", fixture.registry.host());
    assert!(
        store.image_for(&image).expect("the lookup").is_some(),
        "the image is unpacked"
    );
}

/// `guild sync --no-install-project` with a `path` member on the VM backend is refused before
/// any member, the host members included, is prepared.
#[tokio::test]
async fn sources_only_refuses_a_vm_member_first() {
    let fixture = guild_fixture().await;
    approved(&fixture).await;
    let config = fixture.root.path().join("home/.config/pandra");
    fs::create_dir_all(&config).expect("the configuration directory");
    fs::write(
        config.join("config.toml"),
        format!(
            "[agents.\"{}\"]\nbackend = \"vm\"\n",
            fixture.member_dir("release-notes")
        ),
    )
    .expect("write the configuration");
    // A machine that runs a VM, so only the form's own refusal stops the VM member.
    let guest = TempDir::new();
    let cx = fixture.context_with(
        ContextOptions {
            test_guest: Some(test_guest(guest.path())),
            ..ContextOptions::default()
        },
        &[],
    );

    let error = Box::pin(guild_sync(
        &cx,
        GuildSyncRequest {
            names: Vec::new(),
            harness: Some(HarnessKind::ClaudeCode),
            lockfile: LockfileMode::Frozen,
            no_install_project: true,
            guild: GuildOptions::default(),
            backend: None,
        },
    ))
    .await
    .expect_err("refused")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::UsageError, "{error:?}");
    let data = cx.dirs().data_dir().to_owned();
    assert_eq!(names(&data.join("harnesses")), Vec::<String>::new());
    assert_eq!(names(&data.join("environments")), Vec::<String>::new());
}
