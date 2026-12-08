//! A stored package that cannot be read: the error names the reference the command reached it by
//! and gives the steps that bring that reference back.

use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::pin::Pin;
use std::slice;

use pandra_ops::session::{
    InspectSessionsRequest, ResumePrompt, ResumeRequest, SessionChoice, session_inspect,
};
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Confirmations, Context, ContextOptions, Force,
    GuildOptions, GuildTrustRequest, InspectForm, InspectRequest, LoadRequest, LockfileMode,
    MemberRunRequest, PushRequest, PushSource, RunRequest, SaveRequest, ShownPackage, TrustRequest,
    VmOptions, agent_inspect, agent_load, agent_rm, agent_save, agent_trust, build,
    config_show_agent, dry_run, fitting_mcp_configurations, guild_trust, member_run, push,
};
use pandra_package::{Digest, Limits, Package, read_package_file};
use pandra_protocol::{
    CommandLine, ErrorCode, ErrorObject, Identity, InteractionMode, LocalName, Reference,
};
use pandra_state::RemoteRef;
use pandra_test_support::skip_as_root;

use crate::common::guild::GuildFixture;
use crate::common::runs::{RunFixture, request};
use crate::common::{make_unreadable, make_writable, plant_fetched, stored_package_dir};

/// What a row of the table expects of an error.
struct Case {
    error: ErrorObject,
    /// The message up to and including `cannot be read: `.
    message_start: String,
    /// Each step's command and description.
    steps: Vec<(String, String)>,
    /// Keeps the row's directories until the row is checked.
    _fixture: RunFixture,
}

type Row = Pin<Box<dyn Future<Output = Case>>>;

/// Whether a local name's project directory or package file is still there when the row runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Kept,
    Removed,
}

const PULL: &str = "fetch the agent again into the store";
const BUILD: &str = "build the project again under its local name";
const LOAD: &str = "load the package file again under its local name";

fn name(text: &str) -> LocalName {
    LocalName::try_new(text).expect("a valid name")
}

fn step(words: &[&str], description: &str) -> (String, String) {
    (
        CommandLine::new(words.iter().copied()).render(),
        description.to_owned(),
    )
}

fn shown_steps(error: &ErrorObject) -> Vec<(String, String)> {
    error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.clone().unwrap_or_default(),
                step.description.clone(),
            )
        })
        .collect()
}

/// The message of `error` up to and including `cannot be read: `, or the whole message.
fn message_start(error: &ErrorObject) -> String {
    match error.message.split_once("cannot be read: ") {
        Some((start, _)) => format!("{start}cannot be read: "),
        None => error.message.clone(),
    }
}

/// A context in the fixture's project that answers Pandra's own questions with yes.
fn assume_yes(f: &RunFixture) -> Context {
    f.context_with(
        ContextOptions {
            confirmations: Confirmations::AssumeYes,
            ..f.options()
        },
        &[],
    )
}

async fn build_to(cx: &Context, output: BuildOutput) {
    build(
        cx,
        BuildRequest {
            project: None,
            output,
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build");
}

/// Builds the fixture's project into the store as `reviewer`.
async fn build_named(f: &RunFixture) -> Digest {
    build_to(
        &f.context(&[]),
        BuildOutput::Store {
            name: Some(name("reviewer")),
        },
    )
    .await;
    let names = pandra_state::Store::open(f.context(&[]).dirs())
        .expect("the store")
        .names()
        .expect("the names");
    names.get(&name("reviewer")).expect("the name").digest
}

/// Writes the project's package file and reads it.
async fn package_file(f: &RunFixture, file: &str) -> (PathBuf, Package) {
    build_to(&f.context(&[]), BuildOutput::File(file.into())).await;
    let path = fs::canonicalize(f.project().join(file)).expect("the package file");
    let bytes = fs::read(&path).expect("read the package file");
    let package = read_package_file(&bytes, &Limits::default())
        .expect("a package file")
        .package;
    (path, package)
}

/// Writes the project's package file and loads it as `reviewer`: its digest and canonical path.
async fn load_named(f: &RunFixture) -> (Digest, PathBuf) {
    let (file, _) = package_file(f, "reviewer.agent.tar").await;
    let digest = agent_load(
        &f.context(&[]),
        LoadRequest {
            file: file.clone(),
            name: Some(name("reviewer")),
        },
    )
    .await
    .expect("load")
    .package
    .package_digest;
    (digest, file)
}

fn run_request(reference: &str) -> RunRequest {
    RunRequest {
        reference: reference.to_owned(),
        ..request()
    }
}

async fn dry_run_error(cx: &Context, reference: &str) -> ErrorObject {
    dry_run(cx, run_request(reference))
        .await
        .expect_err("the package cannot be read")
        .to_error_object()
}

async fn inspect_error(cx: &Context, reference: &str) -> ErrorObject {
    agent_inspect(
        cx,
        InspectRequest {
            reference: reference.to_owned(),
            form: InspectForm::Json,
        },
    )
    .await
    .expect_err("the package cannot be read")
    .to_error_object()
}

fn oci() -> Identity {
    Identity::Oci("ghcr.io/acme/reviewer".to_owned())
}

fn git() -> Identity {
    match Reference::parse("https://git.example/acme/agents.git//reviewer") {
        Ok(Reference::Git(git)) => Identity::of_git(&git),
        other => panic!("a Git reference: {other:?}"),
    }
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// One package installed under `ghcr.io/acme/reviewer` as `tag:1.0.0` and pinned as `tag:latest`.
async fn held_twice(f: &RunFixture) -> Digest {
    let cx = f.context(&[]);
    let (_, package) = package_file(f, "reviewer.agent.tar").await;
    let digest = plant_fetched(
        &cx,
        &package,
        &oci(),
        RemoteRef::Tag("1.0.0".to_owned()),
        None,
    );
    crate::common::record_held(
        &cx,
        (&oci(), RemoteRef::Tag("latest".to_owned())),
        digest,
        None,
        pandra_state::FetchHolder::Pin {
            lockfile: "/w/pandra-guild.lock".into(),
        },
    );
    digest
}

fn a_remote_tag_held_twice() -> Row {
    Box::pin(async {
        let f = RunFixture::new().await;
        let digest = held_twice(&f).await;
        let cx = f.context(&[]);
        make_unreadable(&cx, &digest);
        Case {
            error: dry_run_error(&cx, "ghcr.io/acme/reviewer:1.0.0").await,
            message_start: format!(
                "the local store's copy of ghcr.io/acme/reviewer:1.0.0 ({digest}) cannot be read: "
            ),
            // The installed reference alone: a pull of the pin's tag would replace it.
            steps: vec![step(
                &["pandra", "pull", "ghcr.io/acme/reviewer:1.0.0"],
                PULL,
            )],
            _fixture: f,
        }
    })
}

fn a_bare_identity_with_no_manifest() -> Row {
    Box::pin(async {
        let f = RunFixture::new().await;
        let digest = held_twice(&f).await;
        let cx = f.context(&[]);
        remove_manifest(&cx, &digest);
        Case {
            error: inspect_error(&cx, "ghcr.io/acme/reviewer").await,
            message_start: format!(
                "the local store's copy of ghcr.io/acme/reviewer ({digest}) cannot be read: "
            ),
            steps: vec![step(
                &["pandra", "pull", "ghcr.io/acme/reviewer:1.0.0"],
                PULL,
            )],
            _fixture: f,
        }
    })
}

/// A package recorded under the Git identity as `reference`, run by `run_by`, whose one step
/// pulls `run_by`.
fn a_git_reference(reference: RemoteRef, run_by: &'static str) -> Row {
    Box::pin(async move {
        let f = RunFixture::new().await;
        let cx = f.context(&[]);
        let (_, package) = package_file(&f, "reviewer.agent.tar").await;
        let digest = plant_fetched(&cx, &package, &git(), reference, Some(COMMIT.to_owned()));
        make_unreadable(&cx, &digest);
        Case {
            error: dry_run_error(&cx, run_by).await,
            message_start: format!(
                "the local store's copy of {run_by} ({digest}) cannot be read: "
            ),
            steps: vec![step(&["pandra", "pull", run_by], PULL)],
            _fixture: f,
        }
    })
}

fn a_built_name(project_dir: Source) -> Row {
    Box::pin(async move {
        let f = RunFixture::new().await;
        let digest = build_named(&f).await;
        let project = fs::canonicalize(f.project()).expect("the project");
        make_unreadable(&f.context(&[]), &digest);
        let mut steps = vec![step(
            &[
                "pandra",
                "build",
                project.to_str().expect("UTF-8"),
                "--name",
                "reviewer",
            ],
            BUILD,
        )];
        if project_dir == Source::Removed {
            pandra_fs::remove_tree(&project).expect("remove the project");
            steps.clear();
        }
        let parent = project.parent().expect("a parent").to_path_buf();
        let cx = f.context_in(parent, &[]);
        Case {
            error: dry_run_error(&cx, "reviewer").await,
            message_start: format!(
                "the local store's copy of reviewer ({digest}) cannot be read: "
            ),
            steps,
            _fixture: f,
        }
    })
}

fn a_loaded_name(file: Source) -> Row {
    Box::pin(async move {
        let f = RunFixture::new().await;
        let (digest, package_file) = load_named(&f).await;
        let cx = f.context(&[]);
        make_unreadable(&cx, &digest);
        let mut steps = vec![step(
            &[
                "pandra",
                "agent",
                "load",
                package_file.to_str().expect("UTF-8"),
                "--name",
                "reviewer",
            ],
            LOAD,
        )];
        if file == Source::Removed {
            fs::remove_file(&package_file).expect("remove the package file");
            steps.clear();
        }
        Case {
            error: dry_run_error(&cx, "reviewer").await,
            message_start: format!(
                "the local store's copy of reviewer ({digest}) cannot be read: "
            ),
            steps,
            _fixture: f,
        }
    })
}

fn a_digest_only_a_session_keeps() -> Row {
    Box::pin(async {
        let f = RunFixture::new().await;
        let (digest, _) = load_named(&f).await;
        let cx = assume_yes(&f);
        f.assert_ok(&f.run_in(&cx, run_request("reviewer")).await);
        agent_rm(
            &cx,
            AgentRemoveRequest {
                references: vec!["reviewer".to_owned()],
                force: Force::Yes,
            },
        )
        .await
        .expect("remove the name");
        make_unreadable(&cx, &digest);
        Case {
            error: inspect_error(&cx, &digest.to_string()).await,
            message_start: format!(
                "the local store's copy of the package {digest} cannot be read: "
            ),
            steps: Vec::new(),
            _fixture: f,
        }
    })
}

fn without_a_configuration() -> Row {
    Box::pin(async {
        let f = RunFixture::new().await;
        let (digest, file) = load_named(&f).await;
        let cx = f.context_with(
            ContextOptions {
                no_config: true,
                ..f.options()
            },
            &[],
        );
        make_unreadable(&cx, &digest);
        Case {
            error: dry_run_error(&cx, "reviewer").await,
            message_start: format!(
                "the local store's copy of reviewer ({digest}) cannot be read: "
            ),
            steps: vec![step(
                &[
                    "pandra",
                    "--no-config",
                    "agent",
                    "load",
                    file.to_str().expect("UTF-8"),
                    "--name",
                    "reviewer",
                ],
                LOAD,
            )],
            _fixture: f,
        }
    })
}

#[tokio::test]
async fn the_error_names_the_reference_and_its_steps() {
    let rows: Vec<(&str, Row)> = vec![
        ("a remote tag held twice", a_remote_tag_held_twice()),
        (
            "a bare identity with no manifest",
            a_bare_identity_with_no_manifest(),
        ),
        (
            "a Git ref",
            a_git_reference(
                RemoteRef::GitRef("v1".to_owned()),
                "https://git.example/acme/agents.git//reviewer@v1",
            ),
        ),
        (
            "a Git default branch",
            a_git_reference(
                RemoteRef::DefaultBranch,
                "https://git.example/acme/agents.git//reviewer",
            ),
        ),
        ("a built name", a_built_name(Source::Kept)),
        (
            "a built name whose project is gone",
            a_built_name(Source::Removed),
        ),
        ("a loaded name", a_loaded_name(Source::Kept)),
        (
            "a loaded name whose file is gone",
            a_loaded_name(Source::Removed),
        ),
        (
            "a digest only a session keeps",
            a_digest_only_a_session_keeps(),
        ),
        ("without a configuration", without_a_configuration()),
    ];
    for (label, row) in rows {
        let case = row.await;
        assert_eq!(
            case.error.code,
            ErrorCode::StoreCorrupt,
            "{label}: {:?}",
            case.error
        );
        assert_eq!(message_start(&case.error), case.message_start, "{label}");
        assert_eq!(shown_steps(&case.error), case.steps, "{label}");
    }
}

/// A loaded name with a session, made unreadable by `damage`, the session's ID, and the one step
/// that loads it again.
async fn damaged_load(
    damage: fn(&Context, &Digest),
) -> (RunFixture, Digest, String, (String, String)) {
    let f = RunFixture::new().await;
    let (digest, file) = load_named(&f).await;
    let started = f.run_in(&assume_yes(&f), run_request("reviewer")).await;
    f.assert_ok(&started);
    let session = started
        .result
        .session_id
        .expect("a session was created")
        .to_string();
    damage(&f.context(&[]), &digest);
    let step = step(
        &[
            "pandra",
            "agent",
            "load",
            file.to_str().expect("UTF-8"),
            "--name",
            "reviewer",
        ],
        LOAD,
    );
    (f, digest, session, step)
}

fn remove_manifest(cx: &Context, digest: &Digest) {
    let dir = stored_package_dir(cx, digest);
    make_writable(&dir);
    fs::remove_file(dir.join("agent.json")).expect("remove the manifest");
}

/// A push of `reference` to a registry no request reaches, since the source is read first.
fn push_request(reference: &str) -> PushRequest {
    PushRequest {
        destination: "127.0.0.1:9/acme/reviewer:1.0.0".to_owned(),
        source: PushSource::Stored {
            reference: reference.to_owned(),
        },
    }
}

#[tokio::test]
async fn every_reader_gives_the_steps() {
    let (f, _, session, load) = damaged_load(make_unreadable).await;
    let cx = f.context(&[]);
    let save = f.project().join("saved.agent.tar");
    let readers: Vec<(&str, Result<(), pandra_ops::OpError>)> = vec![
        (
            "session inspect",
            session_inspect(
                &cx,
                InspectSessionsRequest {
                    sessions: vec![session],
                    run: None,
                },
            )
            .await
            .map(drop),
        ),
        ("run", dry_run(&cx, run_request("reviewer")).await.map(drop)),
        (
            "agent inspect",
            agent_inspect(
                &cx,
                InspectRequest {
                    reference: "reviewer".to_owned(),
                    form: InspectForm::Json,
                },
            )
            .await
            .map(drop),
        ),
        (
            "agent trust",
            agent_trust(
                &cx,
                TrustRequest {
                    reference: "reviewer".to_owned(),
                },
            )
            .await
            .map(drop),
        ),
        (
            "agent save",
            agent_save(
                &cx,
                SaveRequest {
                    reference: "reviewer".to_owned(),
                    output: save.clone(),
                },
            )
            .await
            .map(drop),
        ),
        ("push", push(&cx, push_request("reviewer")).await.map(drop)),
        (
            "config show --agent",
            config_show_agent(&cx, "reviewer".to_owned())
                .await
                .map(drop),
        ),
    ];
    for (label, result) in readers {
        let error = result.expect_err(label).to_error_object();
        assert_eq!(error.code, ErrorCode::StoreCorrupt, "{label}: {error:?}");
        assert_eq!(shown_steps(&error), slice::from_ref(&load), "{label}");
    }
    assert!(!save.exists(), "agent save wrote nothing");

    // The readers of the manifest alone, which `initial-prompt.md` leaves readable.
    let (f, digest, _, load) = damaged_load(remove_manifest).await;
    let cx = f.context(&[]);
    let readers: Vec<(&str, Result<(), pandra_ops::OpError>)> = vec![
        (
            "the MCP configurations of a stored package",
            fitting_mcp_configurations(&cx, ShownPackage::Stored { digest: &digest }, "notes")
                .map(drop),
        ),
        ("push", push(&cx, push_request("reviewer")).await.map(drop)),
    ];
    for (label, result) in readers {
        let error = result.expect_err(label).to_error_object();
        assert_eq!(error.code, ErrorCode::StoreCorrupt, "{label}: {error:?}");
        assert_eq!(shown_steps(&error), slice::from_ref(&load), "{label}");
    }
}

/// A guild member's pin, read for its approval, gives a pull of its pinned reference.
#[tokio::test]
async fn a_guild_members_pin_gives_its_pull_steps() {
    let fixture = GuildFixture::new().await;
    fixture.write_guild_file(&fixture.reviewer_member("1.2.0"));
    fixture.lock().await;
    let digest = fixture.reviewer.digest();
    make_unreadable(&fixture.context(), &digest);
    let repository = fixture.reviewer_repository();

    let error = guild_trust(&fixture.yes(), GuildTrustRequest { names: Vec::new() })
        .await
        .expect_err("the pin cannot be read")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(
        message_start(&error),
        format!(
            "the local store's copy of {repository}:1.2.0@{digest} ({digest}) cannot be read: "
        )
    );
    assert_eq!(
        shown_steps(&error),
        [step(
            &["pandra", "pull", &format!("{repository}@{digest}")],
            PULL
        )]
    );
}

#[tokio::test]
async fn a_recorded_unreadable_member_is_not_fetched() {
    let fixture = GuildFixture::new().await;
    fixture.write_guild_file(&fixture.reviewer_member("1.2.0"));
    fixture.lock().await;
    let digest = fixture.reviewer.digest();
    make_unreadable(&fixture.context(), &digest);
    let repository = fixture.reviewer_repository();
    let seen = fixture.registry.request_count();
    let request = MemberRunRequest {
        name: "reviewer".to_owned(),
        guild: GuildOptions::default(),
        target: None,
        harness: None,
        provider: None,
        backend: None,
        vm: VmOptions::default(),
        interaction: InteractionMode::Headless,
    };

    let error = member_run(&fixture.context(), &request)
        .await
        .expect_err("the pin cannot be read")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(
        message_start(&error),
        format!(
            "the local store's copy of {repository}:1.2.0@{digest} ({digest}) cannot be read: "
        )
    );
    assert_eq!(
        shown_steps(&error),
        [step(
            &["pandra", "pull", &format!("{repository}@{digest}")],
            PULL
        )]
    );
    assert_eq!(fixture.registry.requests_after(seen), Vec::<String>::new());
}

fn resume_request(session: &str) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_owned()),
        prompt: ResumePrompt::Text("Now fix it.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

#[tokio::test]
async fn a_resume_gives_the_agents_steps_then_a_new_session() {
    let f = RunFixture::new().await;
    let (digest, file) = load_named(&f).await;
    let cx = assume_yes(&f);
    let started = f.run_in(&cx, run_request("reviewer")).await;
    f.assert_ok(&started);
    let session = started
        .result
        .session_id
        .expect("a session was created")
        .to_string();
    make_unreadable(&cx, &digest);
    let new_session = step(
        &["pandra", "run", "reviewer", "--prompt", "..."],
        "start a new session of the agent",
    );

    f.resume_in(&cx, resume_request(&session)).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(
        message_start(&error),
        format!("the local store's copy of reviewer ({digest}) cannot be read: ")
    );
    assert_eq!(
        shown_steps(&error),
        [
            step(
                &[
                    "pandra",
                    "agent",
                    "load",
                    file.to_str().expect("UTF-8"),
                    "--name",
                    "reviewer",
                ],
                LOAD,
            ),
            new_session.clone(),
        ]
    );

    // The name moves to another package: loading it again would not bring the session's back.
    fs::write(f.project().join("instructions.md"), "Review it twice.\n")
        .expect("change the instructions");
    let (other, _) = load_named(&f).await;
    assert_ne!(other, digest, "the name moved");

    f.resume_in(&cx, resume_request(&session)).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(shown_steps(&error), [new_session]);

    // A resume without a configuration gives a new session without one too.
    let without = f.context_with(
        ContextOptions {
            no_config: true,
            ..f.options()
        },
        &[],
    );
    f.resume_in(&without, resume_request(&session)).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(
        shown_steps(&error),
        [step(
            &[
                "pandra",
                "--no-config",
                "run",
                "reviewer",
                "--prompt",
                "..."
            ],
            "start a new session of the agent",
        )]
    );
}

/// A session of `ghcr.io/acme/reviewer:1.0.0`, run from a recorded package: the fixture, the
/// session's ID, and the package's digest.
async fn oci_session() -> (RunFixture, String, Digest) {
    let f = RunFixture::new().await;
    let (_, package) = package_file(&f, "reviewer.agent.tar").await;
    let cx = assume_yes(&f);
    let digest = plant_fetched(
        &cx,
        &package,
        &oci(),
        RemoteRef::Tag("1.0.0".to_owned()),
        None,
    );
    let started = f
        .run_in(&cx, run_request("ghcr.io/acme/reviewer:1.0.0"))
        .await;
    f.assert_ok(&started);
    let session = started
        .result
        .session_id
        .expect("a session was created")
        .to_string();
    (f, session, digest)
}

/// Another build of the fixture's project, recorded under `ghcr.io/acme/reviewer` as each of
/// `tags`; the first tag that held the session's package releases it.
async fn record_another(f: &RunFixture, tags: &[&str]) {
    fs::write(f.project().join("instructions.md"), "Review it twice.\n")
        .expect("change the instructions");
    let (_, other) = package_file(f, "other.agent.tar").await;
    for tag in tags {
        plant_fetched(
            &f.context(&[]),
            &other,
            &oci(),
            RemoteRef::Tag((*tag).to_owned()),
            None,
        );
    }
}

/// An OCI session's new session runs a tag, which `run` needs: the tag that holds the package, or
/// the record's one tag once it moved, or the placeholder among several.
#[tokio::test]
async fn an_oci_sessions_new_session_names_a_tag() {
    let (f, session, digest) = oci_session().await;
    make_unreadable(&f.context(&[]), &digest);

    f.resume(resume_request(&session)).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    assert_eq!(
        shown_steps(&error),
        [
            step(&["pandra", "pull", "ghcr.io/acme/reviewer:1.0.0"], PULL),
            step(
                &[
                    "pandra",
                    "run",
                    "ghcr.io/acme/reviewer:1.0.0",
                    "--prompt",
                    "...",
                ],
                "start a new session of the agent",
            ),
        ]
    );

    let rows: [(&str, &[&str], &str); 1] =
        [("the tag moved", &["1.0.0"], "ghcr.io/acme/reviewer:1.0.0")];
    for (label, tags, reference) in rows {
        let (f, session, _) = oci_session().await;
        // The record no longer holds the session's package, which the fixture's fetch releases.
        record_another(&f, tags).await;

        f.resume(resume_request(&session)).await;

        let error = f.last_error();
        assert_eq!(error.code, ErrorCode::PackageMissing, "{label}: {error:?}");
        assert_eq!(
            shown_steps(&error),
            [step(
                &["pandra", "run", reference, "--prompt", "..."],
                "start a new session of the agent",
            )],
            "{label}"
        );
    }
}

#[tokio::test]
async fn a_package_that_cannot_be_opened_stays_an_io_error() {
    if skip_as_root() {
        return;
    }
    let f = RunFixture::new().await;
    let (digest, _) = load_named(&f).await;
    let cx = f.context(&[]);
    let dir = stored_package_dir(&cx, &digest);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).expect("close the package");

    let error = dry_run_error(&cx, "reviewer").await;

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("open the package");
    assert_eq!(error.code, ErrorCode::IoError, "{error:?}");
    assert_eq!(shown_steps(&error), []);

    // A resume reads no record for its steps before the package, so a damaged reference record
    // does not hide the package's error.
    let (f, session, digest) = oci_session().await;
    let cx = f.context(&[]);
    let references = cx.dirs().data_dir().join("store/references");
    for entry in fs::read_dir(&references).expect("the reference records") {
        fs::write(entry.expect("a record").path(), "not JSON").expect("damage the record");
    }
    let dir = stored_package_dir(&cx, &digest);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).expect("close the package");

    f.resume(resume_request(&session)).await;

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("open the package");
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::IoError, "{error:?}");
    assert_eq!(shown_steps(&error), []);
}
