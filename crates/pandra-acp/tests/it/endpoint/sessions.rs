//! Sessions: a stopped harness, close, list, resume, ownership, and the failures that refuse
//! `session/new`.

use super::*;

#[tokio::test]
async fn a_stopped_harness_closes_its_session() {
    // A first turn stores the conversation; the harness exits when the second is interrupted.
    let mut scenario = Scenario::answers(&["stored"]);
    let ends = [Step::WaitEof, Step::Exit(0)];
    scenario.steps.truncate(scenario.steps.len() - ends.len());
    let prompt = after_prompt([]);
    let read = prompt
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { pattern, .. } if pattern["type"] == "user"))
        .expect("the prompt is read");
    scenario
        .steps
        .extend(prompt.steps[read..].iter().cloned().map(|step| match step {
            Step::Expect { pattern, bind, .. } => Step::Expect {
                pattern,
                bind,
                ack: Some("second.ack".to_owned()),
            },
            other => other,
        }));
    scenario.steps.extend([
        Step::Expect {
            pattern: json!({"type": "control_request", "request": {"subtype": "interrupt"}}),
            bind: BTreeMap::new(),
            ack: None,
        },
        Step::Exit(0),
    ]);
    let f = Fixture::new(&scenario).await;

    let session = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let first = send_prompt(client, &session, "first").await;
        client.until_response(&first).await;
        let prompt = send_prompt(client, &session, "one").await;
        f.acknowledged("second.ack").await;
        client
            .notify("session/cancel", json!({"sessionId": session}))
            .await;
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "cancelled");

        let next = send_prompt(client, &session, "two").await;
        let (_, answer) = client.until_response(&next).await;
        assert_eq!(answer["error"]["code"], -32002, "{answer}");
        assert_eq!(answer["error"]["data"]["sessionId"], session.as_str());
        session
    })
    .await;

    let record = f.record(&session);
    assert_eq!(record.owner, None, "the session is free");
    assert_eq!(record.state, SessionState::Idle, "and can be resumed");
}

#[tokio::test]
async fn close_is_idempotent() {
    let f = Fixture::new(&Scenario::answer("done")).await;

    let session = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        // A prompt gives the session a conversation, so it stays to be read.
        let first = send_prompt(client, &session, "first").await;
        let (_, answer) = client.until_response(&first).await;
        assert_eq!(stop_reason(&answer), "end_turn", "{answer}");
        for _ in 0..2 {
            let close = client
                .request("session/close", json!({"sessionId": session}))
                .await;
            let (_, answer) = client.until_response(&close).await;
            assert_eq!(answer["result"], json!({}));
        }
        let prompt = send_prompt(client, &session, "after").await;
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(answer["error"]["code"], -32002);
        session
    })
    .await;

    let record = f.record(&session);
    assert_eq!(record.owner, None);
}

#[tokio::test]
async fn a_forced_removal_stops_an_idle_session() {
    let f = Fixture::new(&Scenario::answers(&[])).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        // As `pandra session remove --force` does: the run is asked to stop through its socket,
        // within the removal's stop timeout.
        let cx = f.context();
        let id = session.parse().expect("a session ID");
        let removal = remove_session_in(&cx, &id, Force::Yes, f.temp.path());
        let removed = tokio::time::timeout(Duration::from_secs(20), removal)
            .await
            .expect("the idle session stops in time")
            .expect("removed");
        assert_eq!(removed.session_id, id);

        let prompt = send_prompt(client, &session, "after").await;
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(answer["error"]["code"], -32002, "{answer}");
    })
    .await;
}

#[tokio::test]
async fn list_filters_by_cwd() {
    let f = Fixture::new(&Scenario::answers(&["ok"])).await;
    let elsewhere = f.temp.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("create another directory");
    let (here, there) = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let here = new_session(client, &f.work_text()).await;
        let there = new_session(client, elsewhere.to_str().expect("UTF-8")).await;
        for session in [&here, &there] {
            let prompt = send_prompt(client, session, "first").await;
            client.until_response(&prompt).await;
        }
        // One that never got a prompt has no conversation to resume.
        new_session(client, &f.work_text()).await;
        (here, there)
    })
    .await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        // One in use by this endpoint, which `session/resume` refuses.
        let busy = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &busy, "first").await;
        client.until_response(&prompt).await;
        let all = client.request("session/list", json!({})).await;
        let (_, all) = client.until_response(&all).await;
        let filtered = client
            .request("session/list", json!({"cwd": f.work_text()}))
            .await;
        let (_, filtered) = client.until_response(&filtered).await;
        let paged = client
            .request("session/list", json!({"cursor": "next"}))
            .await;
        let (_, paged) = client.until_response(&paged).await;

        let ids = |answer: &Value| -> Vec<String> {
            answer["result"]["sessions"]
                .as_array()
                .expect("sessions")
                .iter()
                .map(|session| session["sessionId"].as_str().expect("an ID").to_owned())
                .collect()
        };
        let mut both = ids(&all);
        both.sort();
        let mut expected = vec![here.clone(), there];
        expected.sort();
        assert_eq!(both, expected);
        assert_eq!(ids(&filtered), [here]);
        assert_eq!(filtered["result"]["sessions"][0]["cwd"], f.work_text());
        assert_eq!(filtered["result"]["sessions"][0]["title"], Value::Null);
        assert_eq!(paged["error"]["code"], -32602);
    })
    .await;
}

#[tokio::test]
async fn an_endpoint_takes_only_its_own_agents_sessions() {
    let f = Fixture::new(&Scenario::answers(&["stored"])).await;
    // A second agent, a project of its own, with an idle session.
    fs::create_dir(f.temp.path().join("other")).expect("create the other project");
    init(&f.context_in("other"), InitRequest::default())
        .await
        .expect("init");
    let mut other = request(None);
    other.reference = "../other".to_owned();
    let others = serving_request(&f, f.context(), other, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "first").await;
        client.until_response(&prompt).await;
        session
    })
    .await;
    // A session of this agent, then the agent edited: its sessions are listed still.
    let own = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "first").await;
        client.until_response(&prompt).await;
        session
    })
    .await;
    f.define("\n# edited\n");

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let list = client.request("session/list", json!({})).await;
        let (_, list) = client.until_response(&list).await;
        let listed: Vec<&str> = list["result"]["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|session| session["sessionId"].as_str().expect("an ID"))
            .collect();
        assert_eq!(listed, [own.as_str()], "only this agent's, of any build");

        let resume = client
            .request(
                "session/resume",
                json!({"sessionId": others, "cwd": f.work_text(), "mcpServers": []}),
            )
            .await;
        let (_, resume) = client.until_response(&resume).await;
        assert_eq!(resume["error"]["code"], -32002, "{resume}");
        assert_eq!(resume["error"]["data"]["sessionId"], others.as_str());
    })
    .await;
    assert_eq!(
        f.conversations().len(),
        2,
        "the other agent's harness never started again"
    );
}

#[tokio::test]
async fn resume_uses_the_recorded_workspace() {
    // The first run stores the conversation with its one turn; the resumed one takes none.
    let f = Fixture::new(&Scenario::answers(&["stored"])).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "one").await;
        client.until_response(&prompt).await;
        let close = client
            .request("session/close", json!({"sessionId": session}))
            .await;
        client.until_response(&close).await;
        let resume = client
            .request(
                "session/resume",
                json!({"sessionId": session, "cwd": "/somewhere/else", "mcpServers": []}),
            )
            .await;
        let (_, answer) = client.until_response(&resume).await;
        assert_eq!(answer["result"], json!({}), "{answer}");
    })
    .await;

    let starts = f.conversations();
    assert_eq!(starts.len(), 2, "started, then resumed");
    let work = f.work().canonicalize().expect("canonical");
    assert!(
        starts.iter().all(|start| start.cwd == work),
        "both in the recorded workspace: {:?}",
        starts.iter().map(|start| &start.cwd).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn resume_of_a_held_session_answers_again() {
    let f = Fixture::new(&Scenario::answers(&[])).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        for _ in 0..2 {
            let resume = client
                .request(
                    "session/resume",
                    json!({"sessionId": session, "cwd": f.work_text(), "mcpServers": [{"name": "x", "command": "y", "args": [], "env": []}]}),
                )
                .await;
            let (_, answer) = client.until_response(&resume).await;
            assert_eq!(answer["result"], json!({}), "{answer}");
        }
    })
    .await;

    assert_eq!(f.conversations().len(), 1, "nothing restarted");
}

#[tokio::test]
async fn a_session_owned_elsewhere_is_busy() {
    let f = Fixture::new(&Scenario::answers(&["one"])).await;
    let session = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        // A prompt gives the session a conversation, so it stays to be resumed.
        let first = send_prompt(client, &session, "first").await;
        let (_, answer) = client.until_response(&first).await;
        assert_eq!(stop_reason(&answer), "end_turn", "{answer}");
        session
    })
    .await;
    let id: SessionId = session.parse().expect("an ID");
    let sessions = Sessions::open(f.context().dirs()).expect("open the sessions");
    let pandra_state::LockAttempt::Acquired(_held) = sessions.try_lock_session(&id).expect("lock")
    else {
        panic!("the session is free");
    };

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let resume = client
            .request(
                "session/resume",
                json!({"sessionId": session, "cwd": f.work_text(), "mcpServers": []}),
            )
            .await;
        let (_, answer) = client.until_response(&resume).await;
        assert_eq!(answer["error"]["code"], -32603, "{answer}");
        assert_eq!(answer["error"]["data"]["code"], "session_busy");
    })
    .await;
}

#[tokio::test]
async fn a_preflight_failure_answers_and_keeps_serving() {
    let f = Fixture::new(&Scenario::answers(&[])).await;
    f.define("\n[env.GITHUB_TOKEN]\nrequired = true\n");

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let first = client
            .request(
                "session/new",
                json!({"cwd": f.work_text(), "mcpServers": []}),
            )
            .await;
        let (_, refused) = client.until_response(&first).await;
        assert_eq!(refused["error"]["code"], -32603, "{refused}");
        assert_eq!(refused["error"]["data"]["code"], "preflight_failed");
        assert_eq!(refused["error"]["data"]["issues"][0]["code"], "env_missing");

        f.configure("[defaults.env]\nGITHUB_TOKEN = \"set\"\n");
        new_session(client, &f.work_text()).await;
    })
    .await;
}

#[tokio::test]
async fn a_required_server_failure_fails_session_new() {
    let scenario = Scenario::answers(&[])
        .with_mcp_status(vec![vec![json!({"name": "github", "status": "failed"})]]);
    let f = Fixture::new(&scenario).await;
    f.define(
        "\n[mcp-servers.github]\nurl = \"https://api.githubcopilot.com/mcp/\"\nrequired = true\n",
    );

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let new = client
            .request(
                "session/new",
                json!({"cwd": f.work_text(), "mcpServers": []}),
            )
            .await;
        let (_, answer) = client.until_response(&new).await;
        assert_eq!(answer["error"]["code"], -32603, "{answer}");
        assert_eq!(answer["error"]["data"]["code"], "mcp_server_failed");
    })
    .await;
}

#[tokio::test]
async fn pi_listed_commands_are_refused() {
    let f = Fixture::installed_as("pi", &Scenario::pi_answer("unused")).await;

    serving(&f, Some(HarnessKind::Pi), async |client| {
        initialize(client, Offers::Nothing).await;
        let session = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &session, "/mcp list").await;
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        assert_eq!(answer["error"]["data"]["code"], "prompt_is_command");
    })
    .await;

    let [invocation] = f.conversations().try_into().expect("one harness process");
    assert!(
        !invocation
            .stdin
            .iter()
            .any(|line| line.contains("/mcp list")),
        "the prompt was not handed over"
    );
}

#[tokio::test]
async fn an_sse_client_server_is_refused() {
    let f = Fixture::new(&Scenario::answers(&[])).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let servers = json!([{"type": "sse", "name": "events", "url": "https://mcp.example.com/sse", "headers": []}]);
        let new = client
            .request("session/new", json!({"cwd": f.work_text(), "mcpServers": servers}))
            .await;
        let (_, answer) = client.until_response(&new).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    })
    .await;

    assert_eq!(f.conversations().len(), 0, "nothing started");
}

#[tokio::test]
async fn a_refused_server_answers_invalid_params() {
    let f = Fixture::installed_as("codex", &Scenario::codex_headless("unused")).await;

    serving(&f, Some(HarnessKind::Codex), async |client| {
        initialize(client, Offers::Nothing).await;
        // Codex leaves out a header whose value is blank.
        let servers = json!([{"type": "http", "name": "search", "url": "https://mcp.example.com/mcp", "headers": [{"name": "Authorization", "value": "  "}]}]);
        let new = client
            .request("session/new", json!({"cwd": f.work_text(), "mcpServers": servers}))
            .await;
        let (_, answer) = client.until_response(&new).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        assert_eq!(answer["error"]["data"]["code"], "mcp_value_undeliverable");
        assert_eq!(answer["error"]["data"]["details"]["servers"], json!(["search"]));

        // A name Pandra cannot give a server is the request's fault too.
        let servers = json!([{"name": "My Server", "command": "srv", "args": [], "env": []}]);
        let new = client
            .request("session/new", json!({"cwd": f.work_text(), "mcpServers": servers}))
            .await;
        let (_, answer) = client.until_response(&new).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    })
    .await;

    assert_eq!(f.conversations().len(), 0, "nothing started");
}

#[tokio::test]
async fn resume_of_an_unknown_session_is_not_found() {
    let f = Fixture::new(&Scenario::answers(&[])).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let resume = client
            .request(
                "session/resume",
                json!({"sessionId": "0123456789abcdef0123456789abcdef", "cwd": f.work_text(), "mcpServers": []}),
            )
            .await;
        let (_, answer) = client.until_response(&resume).await;
        assert_eq!(answer["error"]["code"], -32002, "{answer}");
        assert_eq!(answer["error"]["data"]["sessionId"], "0123456789abcdef0123456789abcdef");
    })
    .await;
}
