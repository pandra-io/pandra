//! Conversations of an ACP endpoint on the fake harness: several prompts on one harness, and a
//! session left as a run leaves it.

use std::fs;
use std::sync::Arc;

use pandra_fs::CancelToken;
use pandra_ops::{
    BuildOutput, BuildRequest, ClientServer, ClientTransport, Confirmations, Context,
    ContextOptions, Conversation, ConversationStart, Endpoint, EndpointRequest, LockfileMode,
    OpError, OpenSession, Requests, build, resolve_endpoint_in,
};
use pandra_package::ServerName;
use pandra_protocol::testing::run_guild_label;
use pandra_protocol::{
    AddedSource, ErrorCode, Event, GuildLabel, HarnessKind, InteractionMode, IssueCode,
    RuntimeMcpServer, RuntimeTransport, SessionId, SessionState,
};
use pandra_secrets::SecretValue;
use pandra_state::Sessions;
use pandra_test_support::{Scenario, Step, assert_secret_absent};
use serde_json::{Value, json};

use crate::common::Recorder;
use crate::common::guild_label;
use crate::common::runs::RunFixture;

mod backend;
mod installs;
mod warnings;

/// How many times the fake harness was started for a conversation, rather than asked for its
/// version.
fn conversations(f: &RunFixture) -> usize {
    f.harness()
        .invocations()
        .iter()
        .filter(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
        .count()
}

/// An endpoint of the fixture's project with no options of its own.
fn endpoint_request() -> EndpointRequest {
    EndpointRequest {
        reference: ".".to_owned(),
        target: None,
        harness: None,
        provider: None,
        lockfile: LockfileMode::Frozen,
        options: pandra_ops::RunOptions::default(),
    }
}

#[tokio::test]
async fn a_conversation_takes_two_prompts_and_closes_idle() {
    let f = RunFixture::with_scenario(&Scenario::answers(&["one", "two"])).await;
    let cx = f.context(&[]);
    let endpoint = resolve_endpoint_in(&cx, endpoint_request(), f.temp.path())
        .await
        .expect("the endpoint resolves its agent");
    let workspace = f.temp.path().join("work");
    fs::create_dir(&workspace).expect("create the client's directory");
    let start = ConversationStart {
        session: OpenSession::New {
            workspace: workspace.clone(),
        },
        requests: Requests::Headless,
        servers: Vec::new(),
    };

    let mut conversation = Conversation::start(&cx, &endpoint, start)
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();
    let never = CancelToken::new();
    conversation
        .prompt(&cx, "first", &never)
        .await
        .expect("the first turn");
    conversation
        .prompt(&cx, "second", &never)
        .await
        .expect("the second turn");
    conversation.close(&cx).await.expect("closed");

    assert_eq!(conversations(&f), 1, "one harness process");
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let record = sessions
        .read(&session)
        .expect("a readable record")
        .expect("a record");
    assert_eq!(record.state, SessionState::Idle);
    assert_eq!(record.owner, None, "released");
    assert_eq!(
        record.workspace.path,
        workspace
            .canonicalize()
            .expect("canonical")
            .to_str()
            .expect("UTF-8"),
        "the client's directory, as an external workspace"
    );
    let run = record.runs.last().expect("one run");
    let run = sessions
        .read_run(&run.run_id)
        .expect("a readable run record")
        .expect("a run record");
    assert_eq!(run.interaction, InteractionMode::Acp);
}

/// A client that closes a new session before its first prompt leaves no conversation, so the
/// endpoint removes the session.
#[tokio::test]
async fn a_new_session_closed_before_a_prompt_is_removed() {
    let f = RunFixture::with_scenario(&Scenario::answers(&[])).await;
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;
    let conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();

    conversation.close(&cx).await.expect("closed");

    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    assert_eq!(sessions.read(&session).expect("readable"), None);
}

/// A new session whose harness exits before it is ready never had a conversation, so the failed
/// start removes it.
#[tokio::test]
async fn a_failed_start_removes_its_new_session() {
    let f = RunFixture::with_scenario(&Scenario {
        steps: vec![Step::Exit(1)],
        ..Scenario::answers(&[])
    })
    .await;
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;

    start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .expect_err("the harness exited");

    assert_eq!(conversations_of(&f).len(), 1, "the harness started");
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    assert!(sessions.list().expect("list").is_empty(), "no session");
}

/// A resume whose harness lost the conversation fails, and the session it only resumed stays,
/// `unavailable`: a session the endpoint did not create is never removed.
#[tokio::test]
async fn a_resumed_session_without_its_conversation_stays() {
    let f = RunFixture::with_scenario(&Scenario::answers(&["one"])).await;
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;
    let mut conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();
    conversation
        .prompt(&cx, "first", &CancelToken::new())
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");
    f.play(&Scenario::no_conversation());
    let load = ConversationStart {
        session: OpenSession::Resume(session),
        requests: Requests::Headless,
        servers: Vec::new(),
    };

    let error = Conversation::start(&cx, &endpoint, load)
        .await
        .expect_err("the conversation is gone");

    assert_eq!(error.code(), ErrorCode::SessionUnavailable, "{error:?}");
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let record = sessions
        .read(&session)
        .expect("readable")
        .expect("the session stays");
    assert_eq!(record.state, SessionState::Unavailable);
}

/// The endpoint's source flags, which differ from the configuration's empty lists, reach every
/// session it starts or resumes.
#[tokio::test]
async fn an_endpoint_s_sessions_take_its_source_flags() {
    let f = RunFixture::with_scenario(&Scenario::answers(&["one", "two"])).await;
    let cx = f.context(&[]);
    let request = {
        let mut request = endpoint_request();
        request.options.instruction_sources = Some(vec![AddedSource::Pandra]);
        request.options.skill_sources = Some(vec![AddedSource::Pandra]);
        request
    };
    let endpoint = resolve_endpoint_in(&cx, request, f.temp.path())
        .await
        .expect("the endpoint resolves its agent");

    let never = CancelToken::new();
    let mut conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();
    conversation
        .prompt(&cx, "first", &never)
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");
    let resume = ConversationStart {
        session: OpenSession::Resume(session),
        requests: Requests::Headless,
        servers: Vec::new(),
    };
    let mut resumed = Conversation::start(&cx, &endpoint, resume)
        .await
        .unwrap_or_else(|error| panic!("resumed: {error:?}\n{}", f.events()));
    resumed.prompt(&cx, "second", &never).await.expect("a turn");
    resumed.close(&cx).await.expect("closed");

    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let record = sessions
        .read(&session)
        .expect("readable")
        .expect("a record");
    assert_eq!(record.runs.len(), 2, "a start and a resume");
    for run in &record.runs {
        let added = sessions
            .read_run(&run.run_id)
            .expect("readable")
            .expect("a run record")
            .added;
        assert_eq!(
            added.instruction_sources,
            [AddedSource::Pandra],
            "{added:?}"
        );
        assert_eq!(added.skill_sources, [AddedSource::Pandra], "{added:?}");
    }
}

/// An endpoint's label goes on the sessions it creates and on every run it starts, a load's
/// included; a loaded session keeps the label it was created with.
#[tokio::test]
async fn an_endpoint_s_runs_record_its_guild_label() {
    let f = RunFixture::with_scenario(&Scenario::answers(&["one"])).await;
    let cx = f.context(&[]);
    let never = CancelToken::new();
    let unlabeled = endpoint_on(&f, &cx, None).await;
    let mut conversation = start_with(&f, &cx, &unlabeled, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let loaded = *conversation.session_id();
    conversation
        .prompt(&cx, "first", &never)
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");
    let label = guild_label();
    let mut request = endpoint_request();
    request.options.guild = Some(label.clone());
    let labeled = resolve_endpoint_in(&cx, request, f.temp.path())
        .await
        .expect("the endpoint resolves its agent");

    let mut conversation = start_with(&f, &cx, &labeled, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let created = *conversation.session_id();
    // A prompt gives the session a conversation, so it stays.
    conversation
        .prompt(&cx, "second", &never)
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");
    let load = ConversationStart {
        session: OpenSession::Resume(loaded),
        requests: Requests::Headless,
        servers: Vec::new(),
    };
    let conversation = Conversation::start(&cx, &labeled, load)
        .await
        .unwrap_or_else(|error| panic!("loaded: {error:?}\n{}", f.events()));
    conversation.close(&cx).await.expect("closed");

    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let session = |id| sessions.read(id).expect("readable").expect("a record");
    assert_eq!(session(&created).guild, Some(GuildLabel::from(&label)));
    assert_eq!(run_of(&cx, &created).guild, Some(label.clone()));
    assert_eq!(session(&loaded).guild, None, "the loaded session");
    assert_eq!(run_of(&cx, &loaded).guild, Some(label), "the load's run");
}

/// The values of the profile `cross-review` for `second-reviewer`, written in line 12 on.
fn second_reviewer_profile(
    harness: Option<HarnessKind>,
    model: Option<&str>,
) -> pandra_config::MemberProfile {
    let at = |line| pandra_config::Location {
        file: Arc::from(std::path::Path::new("/home/me/app/pandra-guild.toml")),
        line,
    };
    pandra_config::MemberProfile {
        name: "cross-review".to_owned(),
        member: "second-reviewer".to_owned(),
        harness: harness.map(|value| pandra_config::Located { value, at: at(12) }),
        model: model.map(|value| pandra_config::Located {
            value: value.to_owned(),
            at: at(13),
        }),
        effort: Some(pandra_config::Located {
            value: pandra_protocol::Effort::High,
            at: at(14),
        }),
    }
}

/// The endpoint of `second-reviewer` under `cross-review` with `profile`'s values.
async fn profiled_endpoint(
    f: &RunFixture,
    cx: &Context,
    profile: pandra_config::MemberProfile,
) -> Endpoint {
    let mut request = endpoint_request();
    let mut label = run_guild_label("/home/me/app/pandra-guild.toml", "second-reviewer");
    label.guild.profile = Some("cross-review".parse().expect("a profile name"));
    request.options.guild = Some(label);
    request.options.profile = Some(profile);
    resolve_endpoint_in(cx, request, f.temp.path())
        .await
        .expect("the endpoint resolves its agent")
}

/// The sessions an endpoint creates run with its profile's values and record the profile.
#[tokio::test]
async fn an_endpoint_s_sessions_take_the_profile() {
    let f = RunFixture::with_scenario(&Scenario::answers(&["one"]).with_effort(Some("high"))).await;
    let cx = f.context(&[]);
    let endpoint = profiled_endpoint(&f, &cx, second_reviewer_profile(None, None)).await;

    let mut conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let created = *conversation.session_id();
    conversation
        .prompt(&cx, "first", &CancelToken::new())
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");

    assert_eq!(
        run_of(&cx, &created)
            .guild
            .and_then(|label| label.guild.profile)
            .map(|profile| profile.to_string()),
        Some("cross-review".to_owned())
    );
    let [started] = conversations_of(&f).try_into().expect("one start");
    assert!(
        started
            .argv
            .windows(2)
            .any(|pair| pair == ["--effort", "high"]),
        "{:?}",
        started.argv
    );
}

/// An endpoint of `second-reviewer`, whose profile moves it to Codex, can load a session that
/// another member of the same agent created on Claude Code: the session keeps its harness, so the
/// profile's model, which names a Codex model, is not sent, and its effort is.
#[tokio::test]
async fn an_endpoint_loading_another_harness_s_session_takes_no_profile_model() {
    let f = RunFixture::with_scenario(&Scenario::answers(&["one"])).await;
    let cx = f.context(&[]);
    let unlabeled = endpoint_on(&f, &cx, None).await;
    let mut conversation = start_with(&f, &cx, &unlabeled, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let loaded = *conversation.session_id();
    conversation
        .prompt(&cx, "first", &CancelToken::new())
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");
    // Only the scenario changes: installing again would write through the link to the binary.
    f.play(&Scenario::answers(&[]).with_effort(Some("high")));
    let endpoint = profiled_endpoint(
        &f,
        &cx,
        second_reviewer_profile(Some(HarnessKind::Codex), Some("gpt-profile")),
    )
    .await;

    let load = ConversationStart {
        session: OpenSession::Resume(loaded),
        requests: Requests::Headless,
        servers: Vec::new(),
    };
    let conversation = Conversation::start(&cx, &endpoint, load)
        .await
        .unwrap_or_else(|error| panic!("loaded: {error:?}\n{}", f.events()));
    conversation.close(&cx).await.expect("closed");

    let [_, resumed] = conversations_of(&f).try_into().expect("two starts");
    assert!(
        resumed
            .argv
            .windows(2)
            .any(|pair| pair == ["--effort", "high"]),
        "{:?}",
        resumed.argv
    );
    assert!(
        !resumed.argv.iter().any(|arg| arg.starts_with("--model")),
        "{:?}",
        resumed.argv
    );
}

/// An endpoint refused for an unapproved package gives the approval's steps only: an ACP client
/// takes no command line, so no step runs `pandra run`.
#[tokio::test]
async fn an_endpoint_refusal_has_no_run_step() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let built = pandra_ops::build_project(&cx, &f.project(), LockfileMode::Frozen)
        .await
        .expect("build");
    let file = f.temp.path().join("reviewer.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&built.package.to_oci(), None).expect("a package file"),
    )
    .expect("write the package file");

    let error = resolve_endpoint_in(
        &cx,
        EndpointRequest {
            reference: file.to_str().expect("a UTF-8 path").to_owned(),
            ..endpoint_request()
        },
        f.temp.path(),
    )
    .await
    .expect_err("unapproved")
    .to_error_object();

    let verbs: Vec<String> = error
        .remediation
        .iter()
        .map(|step| {
            let command = step.command.as_deref().unwrap_or_default();
            command
                .split(' ')
                .skip(1)
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert_eq!(verbs, ["agent inspect", "agent trust"], "{error:?}");
}

/// A turn that fails on a model the harness rejects gives an ACP client no step that runs
/// `pandra run`, or `pandra guild run` for a member's endpoint, which it takes no command line for.
#[tokio::test]
async fn a_failed_turn_has_no_run_step() {
    let text = "There's an issue with the selected model (claude-nonexistent-9).";
    let mut scenario = Scenario::failed_turn("success", text, 1);
    let result = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == "result"))
        .expect("the scenario ends the turn");
    scenario.steps.insert(
        result,
        Step::Emit(json!({
            "type": "assistant",
            "error": "model_not_found",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
        })),
    );
    let member = run_guild_label("/home/me/app/pandra-guild.toml", "coder");
    for guild in [None, Some(member)] {
        let f = RunFixture::with_scenario(&scenario).await;
        let cx = f.context(&[]);
        let mut request = endpoint_request();
        request.options.guild = guild.clone();
        let endpoint = resolve_endpoint_in(&cx, request, f.temp.path())
            .await
            .expect("the endpoint resolves its agent");
        let workspace = f.temp.path().join("work");
        fs::create_dir(&workspace).expect("create the client's directory");
        let start = ConversationStart {
            session: OpenSession::New { workspace },
            requests: Requests::Headless,
            servers: Vec::new(),
        };
        let mut conversation = Conversation::start(&cx, &endpoint, start)
            .await
            .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));

        let error = conversation
            .prompt(&cx, "first", &CancelToken::new())
            .await
            .expect_err("the model is rejected")
            .to_error_object();

        assert_eq!(error.code, ErrorCode::HarnessModelNotFound, "{error:?}");
        let runs: Vec<_> = error
            .remediation
            .iter()
            .filter_map(|step| step.command.as_deref())
            .filter(|command| command.contains(" run ") || command.contains(" resume "))
            .collect();
        assert_eq!(runs, Vec::<&str>::new(), "guild: {guild:?}: {error:?}");
    }
}

#[tokio::test]
async fn an_endpoint_with_yes_shows_the_summary() {
    let f = RunFixture::new().await;
    build(
        &f.context(&[]),
        BuildRequest {
            project: None,
            output: BuildOutput::File(f.project().join("r.agent.tar")),
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("the project builds");
    let events = Arc::new(Recorder::default());
    let options = ContextOptions {
        confirmations: Confirmations::AssumeYes,
        ..ContextOptions::default()
    };
    let cx = f
        .context_with(options, &[])
        .with_events(Arc::<Recorder>::clone(&events));
    let request = EndpointRequest {
        reference: "./r.agent.tar".to_owned(),
        ..endpoint_request()
    };

    resolve_endpoint_in(&cx, request, f.temp.path())
        .await
        .expect("--yes approves the package file");
    let notices: Vec<Vec<String>> = events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice(lines) => Some(lines),
            _ => None,
        })
        .collect();
    // One block: the approval, the summary below it, then the removal step.
    let [approved] = notices.as_slice() else {
        panic!("one block: {notices:?}");
    };
    assert!(approved[0].starts_with("Approved "), "{approved:?}");
    assert!(
        approved[1].starts_with("  Digest:                sha256:"),
        "{approved:?}"
    );
    assert!(
        approved
            .iter()
            .any(|line| line.starts_with("  Description:")),
        "{approved:?}"
    );
    assert_eq!(
        approved[approved.len() - 3..approved.len() - 1],
        ["", "To remove the approval:"],
        "{approved:?}"
    );
}

#[tokio::test]
async fn a_preflight_failure_leaves_no_session() {
    // On the default file, and on a file named as `--config-file` names it, whose steps then
    // start with `pandra --config-file FILE`.
    for named in [false, true] {
        let f = RunFixture::new().await;
        let definition = f.project().join("pandra.toml");
        let mut text = fs::read_to_string(&definition).expect("read the definition");
        text.push_str("\n[env.GITHUB_TOKEN]\nrequired = true\n");
        fs::write(&definition, text).expect("write the definition");
        let file = f.temp.path().join("team.toml");
        fs::write(&file, "").expect("write the configuration");
        let cx = f.context_on(named.then_some(file), &[]);
        let endpoint = resolve_endpoint_in(&cx, endpoint_request(), f.temp.path())
            .await
            .expect("resolving checks only the package");
        let start = ConversationStart {
            session: OpenSession::New {
                workspace: f.project(),
            },
            requests: Requests::Headless,
            servers: Vec::new(),
        };

        let error = Conversation::start(&cx, &endpoint, start)
            .await
            .expect_err("the variable is missing");

        let object = error.to_error_object();
        assert_eq!(
            object.code,
            ErrorCode::PreflightFailed,
            "named file: {named}"
        );
        let codes: Vec<IssueCode> = object.issues.iter().map(|issue| issue.code).collect();
        assert_eq!(codes, [IssueCode::EnvMissing], "named file: {named}");
        assert!(
            object.remediation.iter().all(|step| !step
                .command
                .as_deref()
                .unwrap_or_default()
                .split(' ')
                .any(|word| word == "run" || word == "resume")),
            "no step runs the agent from the command line (named file: {named}): {:?}",
            object.remediation
        );
        let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
        assert!(
            sessions.list().expect("list").is_empty(),
            "no session record"
        );
        assert_eq!(conversations(&f), 0, "no harness started");
    }
}

/// A token no file, argument, record, or error may hold.
const TOKEN: &str = "canary-client-5e1d";

fn name(text: &str) -> ServerName {
    text.parse().expect("a server name")
}

fn secret(text: &str) -> SecretValue {
    SecretValue::new(text.to_owned())
}

/// A stdio client server `server` whose `TOKEN` is `value`.
fn stdio(server: &str, value: &str) -> ClientServer {
    ClientServer {
        name: name(server),
        transport: ClientTransport::Stdio {
            command: "/usr/bin/notes-mcp".to_owned(),
            args: vec!["--verbose".to_owned()],
            env: vec![("TOKEN".to_owned(), secret(value))],
        },
    }
}

/// An HTTP client server `server` whose `Authorization` header is `value`.
fn http(server: &str, value: &str) -> ClientServer {
    ClientServer {
        name: name(server),
        transport: ClientTransport::Http {
            url: "https://mcp.example.com:8443/mcp?team=a".to_owned(),
            headers: vec![("Authorization".to_owned(), secret(value))],
        },
    }
}

/// Starts a new conversation of `endpoint` in the fixture's work directory with `servers`.
async fn start_with(
    f: &RunFixture,
    cx: &Context,
    endpoint: &Endpoint,
    servers: Vec<ClientServer>,
) -> Result<Conversation, OpError> {
    let workspace = f.temp.path().join("work");
    fs::create_dir_all(&workspace).expect("create the client's directory");
    let start = ConversationStart {
        session: OpenSession::New { workspace },
        requests: Requests::Headless,
        servers,
    };
    Box::pin(Conversation::start(cx, endpoint, start)).await
}

/// The endpoint of the fixture's project on `harness`.
async fn endpoint_on(f: &RunFixture, cx: &Context, harness: Option<HarnessKind>) -> Endpoint {
    let request = EndpointRequest {
        harness,
        ..endpoint_request()
    };
    resolve_endpoint_in(cx, request, f.temp.path())
        .await
        .expect("the endpoint resolves its agent")
}

#[tokio::test]
async fn client_servers_join_the_session() {
    let scenario = Scenario::answers(&["one"]).recording_file("--mcp-config", "mcp.json");
    let f = RunFixture::with_scenario(&scenario).await;
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;

    let mut conversation = start_with(
        &f,
        &cx,
        &endpoint,
        vec![stdio("notes", TOKEN), http("search", "Bearer x")],
    )
    .await
    .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();
    // A prompt gives the session a conversation, so it stays with its run's record.
    conversation
        .prompt(&cx, "first", &CancelToken::new())
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");

    let config: Value = serde_json::from_slice(
        &fs::read(f.harness().path_dir().join("mcp.json")).expect("the recorded mcp.json"),
    )
    .expect("JSON");
    assert_eq!(
        config["mcpServers"]["notes"],
        json!({"type": "stdio", "command": "/usr/bin/notes-mcp", "args": ["--verbose"], "env": {"TOKEN": "${PANDRA_MCP_C1}"}}),
        "{config}"
    );
    assert_eq!(
        config["mcpServers"]["search"]["headers"],
        json!({"Authorization": "${PANDRA_MCP_C2}"}),
        "{config}"
    );
    let [start] = conversations_of(&f).try_into().expect("one start");
    assert_eq!(
        start.env.get("PANDRA_MCP_C1").map(String::as_str),
        Some(TOKEN)
    );
    assert_eq!(
        start.env.get("PANDRA_MCP_C2").map(String::as_str),
        Some("Bearer x")
    );
    assert!(
        !start.argv.iter().any(|arg| arg.contains(TOKEN)),
        "not on the command line"
    );
    assert_secret_absent(cx.dirs().data_dir(), TOKEN);
    let record = run_of(&cx, &session);
    assert_eq!(
        record.runtime_mcp_servers,
        [
            RuntimeMcpServer {
                name: "notes".to_owned(),
                transport: RuntimeTransport::Stdio,
                program_or_origin: "notes-mcp".to_owned(),
            },
            RuntimeMcpServer {
                name: "search".to_owned(),
                transport: RuntimeTransport::Http,
                program_or_origin: "https://mcp.example.com:8443".to_owned(),
            },
        ],
        "names, transports, programs, and origins only"
    );
}

#[tokio::test]
async fn a_colliding_client_server_is_left_out() {
    let scenario = Scenario::answers(&["one"])
        .with_mcp_status(vec![vec![json!({"name": "github", "status": "connected"})]])
        .recording_file("--mcp-config", "mcp.json");
    let f = RunFixture::with_scenario(&scenario).await;
    let definition = f.project().join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str("\n[mcp-servers.github]\nurl = \"https://api.githubcopilot.com/mcp/\"\n");
    fs::write(&definition, text).expect("write the definition");
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;

    // The second of the client's own two `notes` is left out too.
    let servers = vec![
        http("github", TOKEN),
        stdio("notes", "first-5e1d"),
        stdio("notes", "second-5e1d"),
    ];
    let mut conversation = start_with(&f, &cx, &endpoint, servers)
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();
    // A prompt gives the session a conversation, so it stays with its run's record.
    conversation
        .prompt(&cx, "first", &CancelToken::new())
        .await
        .expect("a turn");
    conversation.close(&cx).await.expect("closed");

    let config: Value = serde_json::from_slice(
        &fs::read(f.harness().path_dir().join("mcp.json")).expect("the recorded mcp.json"),
    )
    .expect("JSON");
    assert_eq!(
        config["mcpServers"]["github"]["url"], "https://api.githubcopilot.com/mcp/",
        "the agent's own server"
    );
    assert!(
        f.events().contains(r#"the client's MCP server \"github\" has the name of the agent's own server; using the agent's"#),
        "{}",
        f.events()
    );
    assert!(
        f.events()
            .contains(r#"the client gave MCP server \"notes\" twice; using the first"#),
        "{}",
        f.events()
    );
    let [start] = conversations_of(&f).try_into().expect("one start");
    let values: Vec<&str> = start
        .env
        .iter()
        .filter(|(name, _)| name.starts_with("PANDRA_MCP_C"))
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(values, ["first-5e1d"], "only the first notes runs");
    let recorded: Vec<String> = run_of(&cx, &session)
        .runtime_mcp_servers
        .iter()
        .map(|server| server.name.clone())
        .collect();
    assert_eq!(recorded, ["notes"], "only what ran is recorded");
    assert_secret_absent(cx.dirs().data_dir(), TOKEN);
}

#[tokio::test]
async fn a_blank_header_is_refused_on_codex() {
    let f = RunFixture::builder()
        .program("codex")
        .scenario(&Scenario::codex_headless("unused"))
        .build()
        .await;
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, Some(HarnessKind::Codex)).await;

    let error = start_with(&f, &cx, &endpoint, vec![http("search", "  ")])
        .await
        .expect_err("Codex would drop the header");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::McpValueUndeliverable, "{object:?}");
    assert_eq!(
        object.details.as_ref().map(|d| &d["servers"]),
        Some(&json!(["search"]))
    );
    nothing_started(&f, &cx);
}

#[tokio::test]
async fn colliding_variable_names_are_refused_on_codex() {
    let rows: [(&str, Vec<ClientServer>); 1] = [(
        "two client servers with different values",
        vec![stdio("one", TOKEN), stdio("two", "other-5e1d")],
    )];
    for (case, servers) in rows {
        let f = RunFixture::builder()
            .program("codex")
            .scenario(&Scenario::codex_headless("unused"))
            .build()
            .await;
        let cx = f.context(&[]);
        let endpoint = endpoint_on(&f, &cx, Some(HarnessKind::Codex)).await;

        let error = start_with(&f, &cx, &endpoint, servers)
            .await
            .expect_err(case);

        let object = error.to_error_object();
        assert_eq!(
            object.code,
            ErrorCode::McpValueUndeliverable,
            "{case}: {object:?}"
        );
        let shown = serde_json::to_string(&object).expect("JSON");
        assert!(
            !shown.contains(TOKEN) && !shown.contains("other-5e1d"),
            "{case}: no value is in the error: {shown}"
        );
        nothing_started(&f, &cx);
    }
}

/// The run record of the last run of `session`.
fn run_of(cx: &Context, session: &SessionId) -> pandra_state::RunRecord {
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let record = sessions.read(session).expect("readable").expect("a record");
    let run = record.runs.last().expect("a run");
    sessions
        .read_run(&run.run_id)
        .expect("readable")
        .expect("a run record")
}

/// The starts of the fake harness for a conversation.
fn conversations_of(f: &RunFixture) -> Vec<pandra_test_support::Invocation> {
    f.harness()
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.argv.len() > 2)
        .collect()
}

/// Asserts that a refused start created no session and started no harness.
fn nothing_started(f: &RunFixture, cx: &Context) {
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    assert!(
        sessions.list().expect("list").is_empty(),
        "no session record"
    );
    assert_eq!(conversations_of(f).len(), 0, "no harness started");
    assert_secret_absent(cx.dirs().data_dir(), TOKEN);
}

/// An ACP conversation's end fills the run record's lists, the only place they show.
#[tokio::test]
async fn an_acp_session_records_its_skills() {
    let load = json!({
        "type": "assistant",
        "isSidechain": false,
        "timestamp": "2999-01-01T00:00:00.000Z",
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_review", "name": "Skill", "input": {"skill": "review"}}
        ]},
    });
    let mut scenario = Scenario::answers(&["one"]);
    scenario.steps.insert(
        0,
        Step::AppendFile {
            path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id}.jsonl".to_owned(),
            text: load.to_string(),
        },
    );
    let f = RunFixture::with_scenario(&scenario).await;
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;
    let mut conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    let session = *conversation.session_id();
    conversation
        .prompt(&cx, "first", &CancelToken::new())
        .await
        .expect("the turn");

    conversation.close(&cx).await.expect("closed");

    let run = run_of(&cx, &session);
    assert_eq!(
        run.skills_of(&session).map(|skills| skills.loaded.clone()),
        Some(vec!["review".to_owned()])
    );
}

#[tokio::test]
async fn a_bundled_server_runs_from_the_conversations_generation() {
    let scenario = Scenario::answers(&["one"])
        .with_mcp_status(vec![vec![json!({"name": "notes", "status": "connected"})]])
        .recording_file("--mcp-config", "mcp.json");
    let f = RunFixture::with_scenario(&scenario).await;
    f.define(&crate::common::bundle::notes(&f.project(), "binary"));
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;

    let conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));
    conversation.close(&cx).await.expect("closed");

    let config: Value = serde_json::from_slice(
        &fs::read(f.harness().path_dir().join("mcp.json")).expect("the recorded mcp.json"),
    )
    .expect("JSON");
    let command = config["mcpServers"]["notes"]["command"]
        .as_str()
        .expect("a command");
    let generations = f.data_dir().join("environments/agents");
    assert!(
        std::path::Path::new(command).starts_with(&generations)
            && command.ends_with("/mcp/notes/bin/notes"),
        "{command}"
    );
    assert_eq!(
        fs::read_to_string(command).expect("the entry point"),
        "binary server\n"
    );
}
