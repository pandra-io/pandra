//! The session commands through the public operations: what `ps`, `session inspect`, and
//! `session remove` show and remove, against real directories with a clock that moves only when a
//! test moves it.
//!
//! An owner is simulated in the test itself: a run of this process holds the session's lock.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use pandra_ops::session::{
    InspectSessionsRequest, ListRequest, ListScope, RemoveSessionsRequest, session_inspect,
    session_ls, session_rm,
};
use pandra_ops::testing::begin_child;
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Force, LoadRequest, LockfileMode, agent_load,
    agent_ls, agent_rm, build, build_project,
};
use pandra_package::{
    McpServer, Method, MethodBody, MethodId, Package, Provenance, SourceProvenance, Tree,
    write_package_file,
};
use pandra_protocol::{
    AncestryDetail, ErrorCode, HarnessKind, IdentityKind, IssueCode, Outcome, RunId, SessionId,
    SessionState, SessionWorkspaceKind,
};
use pandra_state::{
    EnvironmentRef, Environments, LockAttempt, NativeConversation, Store, WorkspaceOwner,
    environment_id, generated_workspace_dir,
};
use serde_json::{Map, json};

use crate::common::sessions::{COMPLETED, Fixture};

fn no_session() -> InspectSessionsRequest {
    InspectSessionsRequest {
        sessions: Vec::new(),
        run: None,
    }
}

#[tokio::test]
async fn inspect_without_a_session_shows_the_calling_runs_session() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let _first = fixture.create(&mut run, Some("first"), None).await;
    fixture.clock.advance();
    let second = fixture.create(&mut run, Some("second"), None).await;
    fixture.clock.advance();
    let _third = fixture.create(&mut run, Some("third"), None).await;
    // The run works on the second: neither its first session nor its newest.
    run.set_active(&second).expect("activated");
    let run_id = *run.id();
    run.finish(&fixture.cx, COMPLETED).expect("finished");

    let document = session_inspect(&fixture.in_run(&run_id), no_session())
        .await
        .expect("inspected");
    let shown: Vec<SessionId> = document
        .sessions
        .iter()
        .map(|session| session.session_id)
        .collect();
    assert_eq!(shown, [second]);
}

#[tokio::test]
async fn inspect_without_a_session_outside_a_run_is_a_usage_error() {
    let fixture = Fixture::new().await;
    fixture.idle_session(None).await;
    let error = session_inspect(&fixture.cx, no_session())
        .await
        .expect_err("no session named");
    assert_eq!(error.code(), ErrorCode::UsageError);
}

#[tokio::test]
async fn inspect_without_a_session_needs_one_in_the_run() {
    let fixture = Fixture::new().await;
    // A run whose harness has opened no conversation yet.
    let run = fixture.begin();
    let error = session_inspect(&fixture.in_run(run.id()), no_session())
        .await
        .expect_err("no session yet");
    assert_eq!(error.code(), ErrorCode::SessionNotFound);
}

#[tokio::test]
async fn inspect_without_a_session_names_an_unusable_calling_run() {
    let fixture = Fixture::new().await;
    let missing: RunId = format!("{:032x}", 5).parse().expect("32 hex digits");
    let error = session_inspect(&fixture.in_run(&missing), no_session())
        .await
        .expect_err("no such run");
    let object = error.to_error_object();
    let issues: Vec<(IssueCode, Option<serde_json::Value>)> = object
        .issues
        .iter()
        .map(|issue| (issue.code, issue.details.clone()))
        .collect();
    assert_eq!(
        (object.code, issues),
        (
            ErrorCode::SessionNotFound,
            vec![(
                IssueCode::ParentRunNotFound,
                Some(json!({"reason": "no_record"}))
            )]
        )
    );
    // Only the step that lists the sessions: unsetting the variable would lead to a usage error.
    let steps: Vec<Option<&str>> = object
        .remediation
        .iter()
        .map(|step| step.command.as_deref())
        .collect();
    assert_eq!(steps, [Some("pandra ps -a")]);
}

#[tokio::test]
async fn inspect_run_shows_the_named_runs_session() {
    let fixture = Fixture::new().await;
    let mut named = fixture.begin();
    let _first = fixture.create(&mut named, Some("first"), None).await;
    fixture.clock.advance();
    let second = fixture.create(&mut named, Some("second"), None).await;
    fixture.clock.advance();
    let _third = fixture.create(&mut named, Some("third"), None).await;
    // The run works on the second: neither its first session nor its newest.
    named.set_active(&second).expect("activated");
    let named_id = *named.id();
    named.finish(&fixture.cx, COMPLETED).expect("finished");
    let mut calling = fixture.begin();
    let _own = fixture.create(&mut calling, Some("own"), None).await;
    let calling_id = *calling.id();
    calling.finish(&fixture.cx, COMPLETED).expect("finished");

    for (name, cx) in [
        ("outside a run", fixture.cx.clone()),
        ("inside another run", fixture.in_run(&calling_id)),
    ] {
        let document = session_inspect(
            &cx,
            InspectSessionsRequest {
                sessions: Vec::new(),
                run: Some(named_id),
            },
        )
        .await
        .expect("inspected");
        let shown: Vec<SessionId> = document
            .sessions
            .iter()
            .map(|session| session.session_id)
            .collect();
        assert_eq!(shown, [second], "{name}");
    }
}

#[tokio::test]
async fn inspect_run_fails_with_the_step_that_lists_the_sessions() {
    let fixture = Fixture::new().await;
    let unknown: RunId = format!("{:032x}", 5).parse().expect("32 hex digits");
    let waiting = fixture.begin();
    let waiting_id = *waiting.id();
    let mut emptied = fixture.begin();
    let _kept = fixture.create(&mut emptied, Some("kept"), None).await;
    fixture.clock.advance();
    let removed = fixture.create(&mut emptied, Some("removed"), None).await;
    emptied.set_active(&removed).expect("activated");
    let emptied_id = *emptied.id();
    emptied.finish(&fixture.cx, COMPLETED).expect("finished");
    session_rm(
        &fixture.cx,
        RemoveSessionsRequest {
            sessions: vec![removed.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect("removed");

    for (name, run, message) in [
        (
            "no record",
            unknown,
            "there is no run 00000000000000000000000000000005".to_owned(),
        ),
        (
            "no session yet",
            waiting_id,
            format!("run {waiting_id} has no session yet"),
        ),
        (
            "session removed",
            emptied_id,
            format!("session {removed} of run {emptied_id} was removed"),
        ),
    ] {
        let error = session_inspect(
            &fixture.cx,
            InspectSessionsRequest {
                sessions: Vec::new(),
                run: Some(run),
            },
        )
        .await
        .expect_err(name);
        let object = error.to_error_object();
        let steps: Vec<Option<&str>> = object
            .remediation
            .iter()
            .map(|step| step.command.as_deref())
            .collect();
        assert_eq!(
            (object.code, object.message.as_str(), steps),
            (
                ErrorCode::SessionNotFound,
                message.as_str(),
                vec![Some("pandra ps -a")]
            ),
            "{name}"
        );
    }
    drop(waiting);
}

#[tokio::test]
async fn inspect_shows_the_packages_provenance() {
    let fixture = Fixture::new().await;
    let built = build_project(&fixture.cx, &fixture.dir, LockfileMode::Frozen)
        .await
        .expect("build");
    let mut manifest = built.package.manifest().clone();
    manifest.provenance = Some(Provenance {
        source: Some(SourceProvenance {
            uri: "git+https://github.com/acme/agents".to_owned(),
            revision: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            path: Some("reviewer".to_owned()),
        }),
        base: None,
        dependencies: Vec::new(),
    });
    let package = Package::assemble(&manifest, Tree::new()).expect("a package");
    let mut run = fixture.begin();
    let id = fixture.create_from(&mut run, None, None, &package).await;
    run.finish(&fixture.cx, COMPLETED).expect("finished");
    let request = || InspectSessionsRequest {
        sessions: vec![id.to_string()],
        run: None,
    };

    let document = session_inspect(&fixture.cx, request())
        .await
        .expect("inspected");
    assert_eq!(document.sessions[0].provenance, manifest.provenance);

    // The provenance is read checked against the digest, so a manifest changed in the store is
    // refused rather than shown.
    let digest = fixture
        .sessions()
        .read(&id)
        .expect("a readable record")
        .expect("a record")
        .agent
        .package_digest;
    let stored = Store::open(fixture.cx.dirs())
        .expect("open the store")
        .package(&digest)
        .expect("readable")
        .expect("stored");
    let path = stored.dir().join("agent.json");
    let text = fs::read_to_string(&path).expect("read the manifest");
    let changed = text.replace(
        "0123456789abcdef0123456789abcdef01234567",
        "fedcba9876543210fedcba9876543210fedcba98",
    );
    assert_ne!(changed, text, "the revision is in the manifest");
    // The store writes its files read-only.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("make it writable");
    fs::write(&path, changed).expect("change the manifest");
    let error = session_inspect(&fixture.cx, request())
        .await
        .expect_err("a changed package");
    assert_eq!(error.code(), ErrorCode::StoreCorrupt);
}

#[tokio::test]
async fn ls_shows_active_or_all() {
    let fixture = Fixture::new().await;
    let idle = fixture.idle_session(None).await;
    // The run stays alive, holding the session.
    let mut run = fixture.begin();
    let active = fixture.create(&mut run, None, None).await;

    let default = session_ls(
        &fixture.cx,
        ListRequest {
            all: ListScope::Active,
        },
    )
    .await
    .expect("listed");
    let all = session_ls(
        &fixture.cx,
        ListRequest {
            all: ListScope::All,
        },
    )
    .await
    .expect("listed");

    let ids = |document: &pandra_protocol::SessionListDocument| -> Vec<SessionId> {
        document
            .sessions
            .iter()
            .map(|session| session.session_id)
            .collect()
    };
    assert_eq!(ids(&default), [active]);
    assert_eq!(ids(&all), [active, idle]);
    let idle = &all.sessions[1];
    assert_eq!(idle.state, SessionState::Idle);
    assert_eq!(idle.last_run_outcome, Some(Outcome::Completed));
    assert_eq!(all.sessions[0].last_run_outcome, None);
}

#[tokio::test]
async fn inspect_shows_every_record_field() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let id = fixture.create(&mut run, Some("pr-12"), None).await;
    run.update_session(&fixture.cx, &id, |record| {
        record.resumable = true;
        record.conversation = Some(NativeConversation {
            id: "conv-1".to_owned(),
            path: None,
        });
    })
    .expect("updated");
    fixture.clock.advance();
    run.finish(&fixture.cx, COMPLETED).expect("finished");
    let record = fixture
        .sessions()
        .read(&id)
        .expect("readable")
        .expect("a record");

    for argument in ["pr-12", &id.to_string()[..8]] {
        let document = session_inspect(
            &fixture.cx,
            InspectSessionsRequest {
                sessions: vec![argument.to_owned()],
                run: None,
            },
        )
        .await
        .expect("inspected");
        let [detail] = document.sessions.as_slice() else {
            panic!("one session");
        };
        assert_eq!(detail.session_id, record.id);
        assert_eq!(detail.name, record.name);
        assert_eq!(detail.state, record.state);
        assert_eq!(detail.created_at, record.created_at);
        assert_eq!(detail.updated_at, record.updated_at);
        assert_eq!(detail.workspace, record.workspace.path);
        assert_eq!(detail.package_digest, record.agent.package_digest);
        assert_eq!(detail.identity.key, record.agent.identity.to_string());
        assert!(
            detail.harness_home.ends_with(&id.to_string()),
            "{}",
            detail.harness_home
        );
        let [run] = detail.runs.as_slice() else {
            panic!("one run");
        };
        assert_eq!(run.run_id, record.runs[0].run_id);
        assert_eq!(run.outcome, Some(Outcome::Completed));
        assert_eq!(detail.harness, HarnessKind::ClaudeCode);
        assert_eq!(detail.last_run_outcome, Some(Outcome::Completed));
        assert_eq!(detail.identity.kind, IdentityKind::LocalPath);
        assert_eq!(detail.workspace_kind, SessionWorkspaceKind::Generated);
        assert_eq!(detail.native_conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(
            (&detail.worktree, &detail.lineage, &detail.removal),
            (&None, &None, &None)
        );
        assert_eq!(detail.ancestry, None);
    }

    let error = session_inspect(
        &fixture.cx,
        InspectSessionsRequest {
            sessions: vec!["pr-12".to_owned(), "pr-1".to_owned(), "ffff".to_owned()],
            run: None,
        },
    )
    .await
    .expect_err("two of three are unknown");
    assert_eq!(error.code(), ErrorCode::SessionNotFound);
    let message = error.to_string();
    assert!(
        message.contains("pr-1:") && message.contains("ffff"),
        "{message}"
    );
    // Each issue names the closest names to its own argument.
    let details: Vec<Option<serde_json::Value>> = error
        .to_error_object()
        .issues
        .into_iter()
        .map(|issue| issue.details)
        .collect();
    assert_eq!(
        details,
        [
            Some(json!({"session": "pr-1", "closest": ["pr-12"]})),
            Some(json!({"session": "ffff"})),
        ]
    );
}

/// An unended run is interrupted once no owner holds its session, and has no outcome while one
/// does.
#[tokio::test]
async fn inspect_reads_an_unended_run_by_its_owner() {
    let fixture = Fixture::new().await;
    let mut dead = fixture.begin();
    fixture.create(&mut dead, Some("orphan"), None).await;
    drop(dead);
    let document = session_inspect(
        &fixture.cx,
        InspectSessionsRequest {
            sessions: vec!["orphan".to_owned()],
            run: None,
        },
    )
    .await
    .expect("inspected");
    let runs: Vec<_> = document.sessions[0]
        .runs
        .iter()
        .map(|run| (run.outcome, run.exit_code))
        .collect();
    assert_eq!(runs, [(Some(Outcome::Interrupted), None)]);
    // The run that holds its session is still working: no outcome yet.
    let mut live = fixture.begin();
    fixture.create(&mut live, Some("live"), None).await;
    let document = session_inspect(
        &fixture.cx,
        InspectSessionsRequest {
            sessions: vec!["live".to_owned()],
            run: None,
        },
    )
    .await
    .expect("inspected");
    assert_eq!(document.sessions[0].runs[0].outcome, None);
    drop(live);
}

#[tokio::test]
async fn rm_reports_partial_failures() {
    let fixture = Fixture::new().await;
    let idle = fixture.idle_session(None).await;
    // The run stays alive, so the session is owned.
    let mut run = fixture.begin();
    let owned = fixture.create(&mut run, None, None).await;

    let error = session_rm(
        &fixture.cx,
        RemoveSessionsRequest {
            sessions: vec![idle.to_string(), owned.to_string(), "nosuch".to_owned()],
            force: Force::No,
        },
    )
    .await
    .expect_err("two stay");

    assert_eq!(
        error.code(),
        ErrorCode::SessionBusy,
        "the first failure's code, never one that asks for a retry"
    );
    let object = error.to_error_object();
    let codes: Vec<_> = object.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::SessionBusy, IssueCode::SessionNotFound]);
    let details = object.details.expect("details");
    assert_eq!(details["removed"][0]["session_id"], json!(idle));
    assert_eq!(details["removed"].as_array().map(Vec::len), Some(1));
    assert_eq!(fixture.sessions().read(&idle).expect("readable"), None);
    assert!(fixture.sessions().read(&owned).expect("readable").is_some());
    // Each session that stays is named once; each reason is its issue.
    assert_eq!(
        object.message,
        format!("2 sessions were not removed: {owned}, nosuch")
    );
    let steps: Vec<(Option<&str>, bool)> = object
        .remediation
        .iter()
        .map(|step| (step.command.as_deref(), step.needs_user))
        .collect();
    let force = format!("pandra session remove --force {owned}");
    assert_eq!(
        steps,
        [(Some(force.as_str()), true)],
        "--force only where it works"
    );

    // A lock no run holds: `--force` would be refused again, so no step.
    let locked = fixture.idle_session(None).await;
    let sessions = fixture.sessions();
    let LockAttempt::Acquired(_lock) = sessions.try_lock_session(&locked).expect("tried") else {
        panic!("the idle session's lock is free");
    };
    let error = session_rm(
        &fixture.cx,
        RemoveSessionsRequest {
            sessions: vec![locked.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect_err("it stays");
    assert_eq!(error.to_error_object().remediation, [], "no step");
}

#[tokio::test]
async fn rm_removes_the_home_and_keeps_the_environment() {
    let fixture = Fixture::new().await;
    let built = build_project(&fixture.cx, &fixture.dir, LockfileMode::Frozen)
        .await
        .expect("build");
    let environments = Environments::open(fixture.cx.dirs()).expect("open the environments");
    let id = environment_id(
        &built.artifact.digest(),
        HarnessKind::ClaudeCode,
        &BTreeMap::new(),
    );
    let generation = environments
        .ensure_generation(&id, &json!({}), &Tree::new())
        .expect("a generation");
    let reference = EnvironmentRef {
        environment: id,
        generation: generation.digest,
    };
    let mut ids = Vec::new();
    for _ in 0..2 {
        let mut run = fixture.begin();
        let session = fixture
            .create(&mut run, None, Some(reference.clone()))
            .await;
        fs::create_dir_all(environments.home_dir(&session)).expect("a harness home");
        run.finish(&fixture.cx, COMPLETED).expect("finished");
        ids.push(session);
    }
    // The environment directory holds `generations/<digest>`.
    let environment_dir = generation
        .dir
        .parent()
        .and_then(|generations| generations.parent())
        .expect("the environment directory")
        .to_owned();

    let remove = |session: SessionId| {
        session_rm(
            &fixture.cx,
            RemoveSessionsRequest {
                sessions: vec![session.to_string()],
                force: Force::No,
            },
        )
    };
    remove(ids[0]).await.expect("removed");
    assert!(!environments.home_dir(&ids[0]).exists(), "its home is gone");
    assert!(
        environments.home_dir(&ids[1]).exists(),
        "the other home stays"
    );
    assert!(
        environment_dir.exists(),
        "a session still uses the environment"
    );

    // The home an interrupted removal deleted already is no obstacle.
    fs::remove_dir_all(environments.home_dir(&ids[1])).expect("delete the home");
    remove(ids[1]).await.expect("removed");
    assert!(
        environment_dir.exists(),
        "the environment stays until `pandra system prune`"
    );
    assert!(
        !generated_workspace_dir(
            fixture.cx.dirs().data_dir(),
            &WorkspaceOwner::Session(ids[1])
        )
        .exists(),
        "the workspace is gone"
    );
}

#[tokio::test]
async fn readiness_names_the_harness() {
    let fixture = Fixture::new().await;
    build(
        &fixture.cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some("reviewer".parse().expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build");

    let without = agent_ls(&fixture.cx, pandra_ops::ListScope::Held)
        .await
        .expect("listed")
        .agents;
    assert_eq!(without[0].harness, None);
    assert!(!without[0].ready);
    let codes: Vec<_> = without[0].blockers.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::HarnessNotFound]);

    fixture.install_harness();
    let with = agent_ls(&fixture.cx, pandra_ops::ListScope::Held)
        .await
        .expect("listed")
        .agents;
    assert_eq!(with[0].harness.as_deref(), Some("claude-code"));
    assert!(with[0].ready);

    // A package with an MCP server, loaded from a file, is not approved and not supported.
    let built = build_project(&fixture.cx, &fixture.dir, LockfileMode::Frozen)
        .await
        .expect("build");
    let mut manifest = built.package.manifest().clone();
    let body = Map::from_iter([
        ("type".to_owned(), json!("streamable-http")),
        ("url".to_owned(), json!("https://mcp.example.com/mcp")),
    ]);
    let method = MethodId::for_body(&MethodBody::Remote(body.clone())).expect("an ID");
    manifest.mcp_servers.insert(
        "docs".parse().expect("a server name"),
        McpServer {
            bundle: None,
            methods: vec![Method {
                id: method.clone(),
                body: MethodBody::Remote(body),
            }],
            default: method,
            registry: None,
            required: false,
        },
    );
    let package = Package::assemble(&manifest, Tree::new()).expect("a package");
    let file = fixture.temp.path().join("reviewer.agent.tar");
    fs::write(
        &file,
        write_package_file(&package.to_oci(), None).expect("a package file"),
    )
    .expect("write the package file");
    agent_rm(
        &fixture.cx,
        AgentRemoveRequest {
            references: vec!["reviewer".to_owned()],
            force: Force::No,
        },
    )
    .await
    .expect("removed");
    agent_load(&fixture.cx, LoadRequest { file, name: None })
        .await
        .expect("load");
    let loaded = agent_ls(&fixture.cx, pandra_ops::ListScope::Held)
        .await
        .expect("listed")
        .agents;
    let codes: Vec<_> = loaded[0].blockers.iter().map(|issue| issue.code).collect();
    // A server that needs nothing is no blocker; only the approval is.
    assert_eq!(codes, [IssueCode::PackageNotApproved]);
}

#[tokio::test]
async fn inspect_lists_a_sessions_children() {
    let fixture = Fixture::new().await;
    let mut parent_run = fixture.begin();
    let parent = fixture.create(&mut parent_run, Some("parent"), None).await;
    fixture.create(&mut parent_run, Some("lonely"), None).await;
    let mut children = Vec::new();
    for _ in 0..2 {
        fixture.clock.advance();
        let mut run = begin_child(&fixture.cx, &fixture.owner, &parent_run, parent).expect("begin");
        children.push((fixture.create(&mut run, None, None).await, *parent_run.id()));
        run.finish(&fixture.cx, COMPLETED).expect("finished");
    }

    let document = session_inspect(
        &fixture.cx,
        InspectSessionsRequest {
            sessions: vec!["parent".to_owned(), "lonely".to_owned()],
            run: None,
        },
    )
    .await
    .expect("inspected");

    let [with, without] = document.sessions.as_slice() else {
        panic!("two sessions");
    };
    let listed: Vec<(SessionId, RunId)> = with
        .children
        .iter()
        .map(|child| (child.session_id, child.parent_run))
        .collect();
    // Newest first.
    children.reverse();
    assert_eq!(listed, children);
    let newest = fixture
        .sessions()
        .read(&children[0].0)
        .expect("readable")
        .expect("a record");
    assert_eq!(with.children[0].state, newest.state);
    assert_eq!(without.children, Vec::new());
}

#[tokio::test]
async fn inspect_shows_a_nested_sessions_ancestry_and_depth() {
    let fixture = Fixture::new().await;
    let mut root_run = fixture.begin();
    let top = fixture.create(&mut root_run, Some("top"), None).await;
    let mut child_run = begin_child(&fixture.cx, &fixture.owner, &root_run, top).expect("begin");
    let middle = fixture.create(&mut child_run, Some("middle"), None).await;
    let mut grandchild_run =
        begin_child(&fixture.cx, &fixture.owner, &child_run, middle).expect("begin");
    fixture
        .create(&mut grandchild_run, Some("bottom"), None)
        .await;

    let document = session_inspect(
        &fixture.cx,
        InspectSessionsRequest {
            sessions: vec!["middle".to_owned(), "bottom".to_owned()],
            run: None,
        },
    )
    .await
    .expect("inspected");

    let shown: Vec<_> = document
        .sessions
        .iter()
        .map(|detail| {
            let depths: Vec<u32> = detail.runs.iter().map(|run| run.depth).collect();
            (detail.ancestry, depths)
        })
        .collect();
    // The root of the tree stays the top run two levels down, not the parent run.
    assert_eq!(
        shown,
        [
            (
                Some(AncestryDetail {
                    parent_run: *root_run.id(),
                    parent_session: Some(top),
                    root_run: *root_run.id(),
                }),
                vec![1],
            ),
            (
                Some(AncestryDetail {
                    parent_run: *child_run.id(),
                    parent_session: Some(middle),
                    root_run: *root_run.id(),
                }),
                vec![2],
            ),
        ]
    );
}

/// Every path below `dir`, sorted.
fn tree(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

#[tokio::test]
async fn a_listing_creates_nothing() {
    use pandra_ops::testing::ContextBuilder;
    use pandra_test_support::{TempDir, hermetic_env};

    // A data directory that does not exist, and one that holds nothing yet.
    for (row, make_data) in [
        ("no data directory", false),
        ("an empty data directory", true),
    ] {
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("a context");
        if make_data {
            fs::create_dir_all(cx.dirs().data_dir()).expect("create the data directory");
        }
        let before = tree(temp.path());
        let listed = session_ls(
            &cx,
            ListRequest {
                all: ListScope::All,
            },
        )
        .await
        .expect("listed");
        assert!(listed.sessions.is_empty(), "{row}");
        assert_eq!(tree(temp.path()), before, "{row}");
    }
}
