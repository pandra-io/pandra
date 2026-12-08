//! Tasks: the task a 2026-07-28 client that declares the extension gets for a run, `tasks/get`
//! answered from the run's records, and the methods a legacy client lacks.
//!
//! A run's owner is simulated as `pandra-ops`' tests of sessions simulate it: a run of this
//! process holds the session's lock. The server's `pandra` is a script that prints the detach
//! document of that run.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use pandra_mcp_server::ServeOptions;
use pandra_ops::session::wait_for_run;
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{
    Context, InitRequest, LockfileMode, NewSession, PlannedWorkspace, Run, RunEnd, RunOwner,
    SessionPackage, allocate_session_id, build_project, init,
};
use pandra_protocol::{
    FinalAnswer, HarnessKind, Identity, InteractionMode, Outcome, RunId, SessionId, StreamEvent,
    Usage, json_line,
};
use pandra_state::{AgentRef, LockAttempt, Sessions, Store};
use pandra_test_support::{TempDir, hermetic_env};
use serde_json::{Value, json};

use crate::fixture::{Served, script, text};

/// How a run that completed ends.
const COMPLETED: RunEnd = RunEnd {
    outcome: Outcome::Completed,
    exit_code: Some(0),
    skills: Vec::new(),
    usage: NO_USAGE,
};

/// How a run that failed ends.
const FAILED: RunEnd = RunEnd {
    outcome: Outcome::Failed,
    exit_code: Some(1),
    skills: Vec::new(),
    usage: NO_USAGE,
};

const NO_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

/// A script that prints `plan.json` for a dry run, `wait.json` for `session wait`, and
/// `detached.json` for any other command.
const PRINTS: &str = r#"dir=$(dirname "$0")
case "$*" in
*--dry-run*) cat "$dir/plan.json";;
*"session wait"*) cat "$dir/wait.json";;
*) cat "$dir/detached.json";;
esac
"#;

/// A project with a session whose runs this test owns, and a server of the same data, whose
/// `pandra` is [`PRINTS`].
struct Owned {
    temp: TempDir,
    cx: Context,
    owner: RunOwner,
    project: PathBuf,
    bin: TempDir,
}

impl Owned {
    async fn new() -> Self {
        let temp = TempDir::new();
        let project = temp.path().join("reviewer");
        fs::create_dir(&project).expect("create the project");
        let cx = ContextBuilder::new(&project)
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        init(&cx, InitRequest::default()).await.expect("init");
        let owner = RunOwner::start_in(&cx, temp.path()).expect("start owning runs");
        let bin = TempDir::new();
        script(bin.path(), PRINTS);
        fs::write(bin.path().join("plan.json"), "{\"plan\":1}\n").expect("write the plan");
        Self {
            temp,
            cx,
            owner,
            project,
            bin,
        }
    }

    /// A run of a new session of the project, which this test owns until it finishes it.
    async fn started(&self) -> (SessionId, Run) {
        let mut run =
            begin_root(&self.cx, &self.owner, InteractionMode::Headless, None).expect("begin");
        let built = build_project(&self.cx, &self.project, LockfileMode::Frozen)
            .await
            .expect("build");
        let staged = Store::open(self.cx.dirs())
            .expect("open the store")
            .stage(&built.package)
            .expect("stage");
        let new = NewSession {
            id: allocate_session_id().expect("an ID"),
            name: None,
            agent: AgentRef {
                identity: Identity::LocalPath(self.project.to_string_lossy().into_owned()),
                package_digest: *staged.digest(),
                approval: pandra_state::PackageApproval::default(),
            },
            target: None,
            harness: HarnessKind::ClaudeCode,
            instructions_mode: None,
            added_instructions: Vec::new(),
            workspace: PlannedWorkspace::Generated,
            package: SessionPackage::Publish(staged),
            lineage: None,
            environment: None,
            shares_with: None,
            preload: None,
            vm: None,
        };
        let id = run.create_session(&self.cx, new).await.expect("created");
        // A run that started a conversation, so that a later run can resume the session.
        run.update_session(&self.cx, &id, |record| record.resumable = true)
            .expect("updated");
        (id, run)
    }

    /// A run that resumes the session `id`, which no run owns.
    fn resumed(&self, id: &SessionId) -> Run {
        let mut run =
            begin_root(&self.cx, &self.owner, InteractionMode::Headless, None).expect("begin");
        let sessions = Sessions::open(self.cx.dirs()).expect("open the sessions");
        let LockAttempt::Acquired(lock) = sessions.try_lock_session(id).expect("tried") else {
            panic!("session {id} is free");
        };
        run.activate_session(&self.cx, id, lock).expect("activated");
        run
    }

    /// Makes the script print the detach document of `run` of the session `session`.
    fn detach(&self, session: &SessionId, run: &RunId) {
        let document = json!({
            "schema_version": "1.0",
            "session": {
                "session_id": session.to_string(),
                "run_id": run.to_string(),
                "name": null,
                "agent": "reviewer",
                "package_digest": format!("sha256:{}", "ab".repeat(32)),
                "harness": "claude-code",
                "workspace": "/w",
                "backend": "host",
                "network": null,
            },
        });
        fs::write(
            self.bin.path().join("detached.json"),
            format!("{document}\n"),
        )
        .expect("write the document");
    }

    /// A server of the same data, initialized with `capabilities` as a client of 2025-11-25, or
    /// not initialized.
    async fn serve(&self, initialize: Option<Value>) -> Served {
        let cx = ContextBuilder::new(&self.project)
            .vars(hermetic_env(self.temp.path()))
            .pandra_bin(self.bin.path().join("pandra"))
            .build()
            .expect("HOME is set");
        Served::serve(TempDir::new(), &cx, ServeOptions::default(), initialize).await
    }
}

/// Every path under `dir`, sorted.
fn tree(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).expect("list a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

/// The `_meta` of a request of `version` whose client declares `capabilities`.
fn meta(version: &str, capabilities: &Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": capabilities,
    })
}

/// The client capabilities that declare the Tasks extension.
fn tasks() -> Value {
    json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
}

/// The answer to a `run_agent` call with `arguments` and `meta`, if any.
async fn run_agent(served: &mut Served, arguments: Value, meta: Option<Value>) -> Value {
    let mut params = json!({"name": "run_agent", "arguments": arguments});
    if let Some(meta) = meta {
        params["_meta"] = meta;
    }
    served.answer("tools/call", params).await
}

/// The answer to `tasks/get` of `task` on 2026-07-28.
async fn get(served: &mut Served, task: &str) -> Value {
    served
        .answer(
            "tasks/get",
            json!({"taskId": task, "_meta": meta("2026-07-28", &tasks())}),
        )
        .await
}

#[tokio::test]
async fn a_client_with_tasks_gets_a_task() {
    let owned = Owned::new().await;
    let (session, run) = owned.started().await;
    let run_id = *run.id();
    owned.detach(&session, &run_id);
    let detached = fs::read_to_string(owned.bin.path().join("detached.json")).expect("read");
    let agent = json!({"agent": "."});

    let mut served = owned.serve(None).await;
    let answer = run_agent(
        &mut served,
        agent.clone(),
        Some(meta("2026-07-28", &tasks())),
    )
    .await;
    let task = &answer["result"];
    assert_eq!(task["resultType"], "task", "{answer}");
    assert_eq!(task["taskId"], run_id.to_string());
    assert_eq!(task["status"], "working");
    assert_eq!(task["ttlMs"], Value::Null);
    assert_eq!(task["pollIntervalMs"], 10_000);

    // Every other client gets the detach document, and a dry run the plan document.
    let rows = [
        (
            "no extension",
            None,
            Some(meta("2026-07-28", &json!({}))),
            &agent,
            detached.trim(),
        ),
        (
            "an initialize client with the extension",
            Some(tasks()),
            None,
            &agent,
            detached.trim(),
        ),
        (
            "a request of 2025-11-25",
            None,
            Some(meta("2025-11-25", &tasks())),
            &agent,
            detached.trim(),
        ),
        (
            "a dry run",
            None,
            Some(meta("2026-07-28", &tasks())),
            &json!({"agent": ".", "dry_run": true}),
            "{\"plan\":1}",
        ),
    ];
    for (name, initialize, meta, arguments, expected) in rows {
        let mut served = owned.serve(initialize).await;
        let answer = run_agent(&mut served, arguments.clone(), meta).await;
        let result = &answer["result"];
        assert_ne!(result["resultType"], "task", "{name}: {answer}");
        assert_eq!(text(result), expected, "{name}");
    }
    run.finish(&owned.cx, COMPLETED).expect("finished");
}

#[tokio::test]
async fn tasks_get_follows_the_run() {
    let owned = Owned::new().await;
    let (session, run) = owned.started().await;
    let first = *run.id();
    let mut served = owned.serve(None).await;

    let answer = get(&mut served, &first.to_string()).await;
    assert_eq!(answer["result"]["status"], "working", "{answer}");

    run.finish(&owned.cx, COMPLETED).expect("finished");
    let answer = get(&mut served, &first.to_string()).await;
    let task = &answer["result"];
    assert_eq!(task["status"], "completed", "{answer}");
    assert_eq!(task["result"]["isError"], false);
    let document: Value = serde_json::from_str(text(&task["result"])).expect("a wait document");
    assert_eq!(
        (
            &document["session_id"],
            &document["run_id"],
            &document["outcome"]
        ),
        (
            &json!(session.to_string()),
            &json!(first.to_string()),
            &json!("completed")
        )
    );

    let second = owned.resumed(&session);
    let failed = *second.id();
    second.finish(&owned.cx, FAILED).expect("finished");
    let answer = get(&mut served, &failed.to_string()).await;
    assert_eq!(answer["result"]["status"], "completed", "{answer}");
    assert_eq!(answer["result"]["result"]["isError"], true);
}

#[tokio::test]
async fn a_task_names_the_run_of_the_document() {
    let owned = Owned::new().await;
    let (session, run) = owned.started().await;
    let first = *run.id();
    run.finish(&owned.cx, COMPLETED).expect("finished");
    let later = owned.resumed(&session);
    owned.detach(&session, &first);
    let mut served = owned.serve(None).await;

    let answer = run_agent(
        &mut served,
        json!({"agent": "."}),
        Some(meta("2026-07-28", &tasks())),
    )
    .await;

    assert_eq!(answer["result"]["taskId"], first.to_string(), "{answer}");
    assert_ne!(answer["result"]["taskId"], later.id().to_string());
    later.finish(&owned.cx, COMPLETED).expect("finished");
}

#[tokio::test]
async fn a_task_keeps_its_run_after_a_resume() {
    let owned = Owned::new().await;
    let (session, run) = owned.started().await;
    let first = *run.id();
    let sessions = Sessions::open(owned.cx.dirs()).expect("open the sessions");
    let answer = FinalAnswer {
        text: Some("first".to_owned()),
        data: None,
    };
    sessions
        .keep_events(&session, &first, &[StreamEvent::Answer(answer)])
        .expect("kept");
    run.finish(&owned.cx, COMPLETED).expect("finished");
    let second = owned.resumed(&session);
    second.finish(&owned.cx, FAILED).expect("finished");
    let mut served = owned.serve(None).await;

    let answer = get(&mut served, &first.to_string()).await;

    let result = &answer["result"]["result"];
    assert_eq!(result["isError"], false, "{answer}");
    let document: Value = serde_json::from_str(text(result)).expect("a wait document");
    assert_eq!(document["run_id"], first.to_string());
    assert_eq!(document["outcome"], "completed");
    assert_eq!(document["answer"]["text"], "first");
}

#[tokio::test]
async fn a_tasks_text_is_the_wait_line() {
    let owned = Owned::new().await;
    let (session, run) = owned.started().await;
    let id = *run.id();
    let answer = FinalAnswer {
        text: Some("a\u{7f}b\u{202e}c".to_owned()),
        data: None,
    };
    Sessions::open(owned.cx.dirs())
        .expect("open the sessions")
        .keep_events(&session, &id, &[StreamEvent::Answer(answer)])
        .expect("kept");
    run.finish(&owned.cx, COMPLETED).expect("finished");
    let document = wait_for_run(&owned.cx, session, id, Some(Duration::ZERO))
        .await
        .expect("waited");
    fs::write(owned.bin.path().join("wait.json"), json_line(&document)).expect("write");
    let mut served = owned.serve(None).await;

    let answer = get(&mut served, &id.to_string()).await;
    let task_text = text(&answer["result"]["result"]).to_owned();
    let waited = served
        .answer(
            "tools/call",
            json!({
                "name": "wait_sessions",
                "arguments": {"sessions": [session.to_string()]},
                "_meta": meta("2026-07-28", &tasks()),
            }),
        )
        .await;

    assert!(
        task_text.contains(r"a\u007fb\u202ec"),
        "the answer is escaped: {task_text}"
    );
    assert_eq!(task_text, text(&waited["result"]));
}

#[tokio::test]
async fn an_unknown_task_is_minus_32602() {
    let owned = Owned::new().await;
    let mut served = owned.serve(None).await;
    for task in ["00000000000000000000000000000000", "not-a-run"] {
        let answer = get(&mut served, task).await;
        assert_eq!(answer["error"]["code"], -32602, "{task}: {answer}");
    }

    // A data directory that does not exist yet holds no run, and the lookup creates nothing.
    let temp = TempDir::new();
    let cx = ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set");
    let before = tree(temp.path());
    let mut served = Served::serve(TempDir::new(), &cx, ServeOptions::default(), None).await;
    let answer = get(&mut served, "00000000000000000000000000000000").await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert_eq!(tree(temp.path()), before, "nothing was created");
    assert!(!cx.dirs().data_dir().exists());

    // Nor does it create the store's directories in an empty one.
    fs::create_dir_all(cx.dirs().data_dir()).expect("create the data directory");
    let before = tree(temp.path());
    let answer = get(&mut served, "00000000000000000000000000000000").await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert_eq!(tree(temp.path()), before, "nothing was created");

    // A data directory that cannot be read is no unknown task.
    let temp = TempDir::new();
    let cx = ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set");
    let data = cx.dirs().data_dir();
    fs::create_dir_all(data.parent().expect("a parent")).expect("create the parent");
    std::os::unix::fs::symlink(data, data).expect("a link to itself");
    let mut served = Served::serve(TempDir::new(), &cx, ServeOptions::default(), None).await;
    let answer = get(&mut served, "00000000000000000000000000000000").await;
    assert_eq!(answer["error"]["code"], -32603, "{answer}");
}

#[tokio::test]
async fn the_task_methods_answer_by_revision() {
    let owned = Owned::new().await;
    let unknown = "00000000000000000000000000000000";
    let methods = [
        ("tasks/get", json!({"taskId": unknown})),
        (
            "tasks/update",
            json!({"taskId": unknown, "inputResponses": {}}),
        ),
        ("tasks/cancel", json!({"taskId": unknown})),
    ];
    // A client of 2025-11-25 lacks the methods, whether it declared the extension or not; one of
    // 2026-07-28 that did not declare it is told the capability it needs.
    let rows = [
        (
            "a legacy client with the extension",
            Some(tasks()),
            None,
            -32601,
        ),
        ("a legacy client without it", Some(json!({})), None, -32601),
        (
            "a 2026-07-28 request without it",
            None,
            Some(meta("2026-07-28", &json!({}))),
            -32021,
        ),
    ];
    for (name, initialize, meta, code) in rows {
        let mut served = owned.serve(initialize).await;
        for (method, params) in &methods {
            let mut params = params.clone();
            if let Some(meta) = &meta {
                params["_meta"] = meta.clone();
            }
            let answer = served.answer(method, params).await;
            assert_eq!(answer["error"]["code"], code, "{name}, {method}: {answer}");
        }
    }
}

#[tokio::test]
async fn a_task_s_text_past_its_bound_is_an_io_error() {
    // 11 MiB of DEL, kept as they are, which the line writes as 66 MiB of `\u007f`, past the
    // 64 MiB the four slots of a task request keep.
    let owned = Owned::new().await;
    let (session, run) = owned.started().await;
    let id = *run.id();
    let answer = FinalAnswer {
        text: Some("\u{7f}".repeat(11 * 1024 * 1024)),
        data: None,
    };
    Sessions::open(owned.cx.dirs())
        .expect("open the sessions")
        .keep_events(&session, &id, &[StreamEvent::Answer(answer)])
        .expect("kept");
    run.finish(&owned.cx, COMPLETED).expect("finished");
    let mut served = owned.serve(None).await;

    let answer = get(&mut served, &id.to_string()).await;

    let result = &answer["result"]["result"];
    assert_eq!(result["isError"], true, "{}", &answer.to_string()[..300]);
    let document: Value = serde_json::from_str(text(result)).expect("an error document");
    assert_eq!(document["error"]["code"], "io_error");
}
